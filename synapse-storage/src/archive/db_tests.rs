use super::*;
use crate::retention::RetentionStorage;
use sqlx::PgPool;
use synapse_common::current_timestamp_millis;

async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

async fn ensure_test_room(pool: &PgPool, room_id: &str) {
    sqlx::query(r#"INSERT INTO rooms (room_id, creator, created_ts) VALUES ($1, $2, $3)"#)
        .bind(room_id)
        .bind("test_creator")
        .bind(current_timestamp_millis())
        .execute(pool)
        .await
        .expect("failed to create test room");
}

async fn insert_event(
    pool: &PgPool,
    event_id: &str,
    room_id: &str,
    event_type: &str,
    state_key: Option<&str>,
    ts: i64,
) {
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, state_key)
           VALUES ($1, $2, '@sender:test.com', $3, '{}'::jsonb, $4, $5)"#,
    )
    .bind(event_id)
    .bind(room_id)
    .bind(event_type)
    .bind(ts)
    .bind(state_key)
    .execute(pool)
    .await
    .expect("failed to insert test event");
}

fn event_id(label: &str) -> String {
    format!("$arch_{}_{}:test.com", label, uuid::Uuid::new_v4().simple())
}

async fn event_ids_in_room(pool: &PgPool, room_id: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT event_id FROM events WHERE room_id = $1 ORDER BY event_id")
        .bind(room_id)
        .fetch_all(pool)
        .await
        .expect("failed to list events")
}

#[tokio::test]
async fn fetch_batch_matches_retention_delete_predicate_with_stable_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventArchiveStorage::new(&pool);
    let retention = RetentionStorage::new(&pool);
    let room_id = format!("!arch_pred_{}:test.com", uuid::Uuid::new_v4().simple());
    let other_room = format!("!arch_other_{}:test.com", uuid::Uuid::new_v4().simple());
    ensure_test_room(&pool, &room_id).await;
    ensure_test_room(&pool, &other_room).await;

    // Three candidates, two sharing the same timestamp to exercise the (ts, id) cursor.
    let e1 = event_id("old1");
    let e2 = event_id("old2");
    let e3 = event_id("old3");
    insert_event(&pool, &e1, &room_id, "m.room.message", None, 1_000).await;
    insert_event(&pool, &e2, &room_id, "m.room.message", None, 1_000).await;
    insert_event(&pool, &e3, &room_id, "m.room.message", None, 2_000).await;

    // Must never be selected or deleted.
    let recent = event_id("recent");
    insert_event(&pool, &recent, &room_id, "m.room.message", None, 5_000).await;
    let mut exempt = Vec::new();
    for (idx, event_type) in
        ["m.room.create", "m.room.power_levels", "m.room.join_rules", "m.room.history_visibility"].iter().enumerate()
    {
        let id = event_id(&format!("exempt{idx}"));
        insert_event(&pool, &id, &room_id, event_type, None, 1_500).await;
        exempt.push(id);
    }
    let state = event_id("state");
    insert_event(&pool, &state, &room_id, "m.room.topic", Some(""), 1_500).await;
    let mut other_room_events = Vec::new();
    for idx in 0..8 {
        let id = event_id(&format!("otherroom{idx}"));
        insert_event(&pool, &id, &other_room, "m.room.message", None, 1_500).await;
        other_room_events.push(id);
    }

    // Page through with limit=2 using (origin_server_ts, event_id) cursor.
    let cutoff = 3_000;
    let mut fetched = Vec::new();
    let mut after_ts = i64::MIN;
    let mut after_id = String::new();
    loop {
        let batch = storage.fetch_archive_batch(&room_id, cutoff, after_ts, &after_id, 2).await.unwrap();
        if batch.is_empty() {
            break;
        }
        let last = batch.last().unwrap();
        after_ts = last.origin_server_ts;
        after_id = last.event_id.clone();
        fetched.extend(batch.into_iter().map(|row| row.event_id));
    }
    let mut expected = vec![e1.clone(), e2.clone(), e3.clone()];
    expected.sort();
    let mut fetched_sorted = fetched.clone();
    fetched_sorted.sort();
    assert_eq!(fetched_sorted, expected, "archive fetch must select exactly the retention candidates");
    assert_eq!(fetched.len(), 3, "cursor pagination must not duplicate rows");

    // Now delete via the retention path and verify identical selection.
    let deleted = retention.delete_local_messages_before(&room_id, cutoff).await.unwrap();
    assert_eq!(deleted, 3, "retention delete count must match archive fetch count");
    let remaining = event_ids_in_room(&pool, &room_id).await;
    let mut expected_remaining = vec![recent, state];
    expected_remaining.extend(exempt);
    expected_remaining.sort();
    assert_eq!(remaining, expected_remaining, "exempt / state / recent rows must survive");
    other_room_events.sort();
    assert_eq!(event_ids_in_room(&pool, &other_room).await, other_room_events);
    assert!(storage.fetch_archive_batch(&room_id, cutoff, i64::MIN, "", 10).await.unwrap().is_empty());
}

#[tokio::test]
async fn delete_archived_events_marks_self_destruct_rows_vanished() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventArchiveStorage::new(&pool);
    let room_id = format!("!arch_vanish_{}:test.com", uuid::Uuid::new_v4().simple());
    ensure_test_room(&pool, &room_id).await;
    let done = event_id("vanish");
    let keep = event_id("keep");
    insert_event(&pool, &done, &room_id, "m.room.message", None, 1_000).await;
    insert_event(&pool, &keep, &room_id, "m.room.message", None, 5_000).await;

    let now = current_timestamp_millis();
    for id in [&done, &keep] {
        sqlx::query(
            r#"INSERT INTO event_self_destruct (event_id, room_id, expiry_ts, created_ts)
               VALUES ($1, $2, $3, $4)"#,
        )
        .bind(id)
        .bind(&room_id)
        .bind(now + 60_000)
        .bind(now)
        .execute(&*pool)
        .await
        .unwrap();
    }

    let deleted = storage.delete_archived_events_before(&room_id, 3_000).await.unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(event_ids_in_room(&pool, &room_id).await, vec![keep.clone()]);

    let vanished: Option<i64> = sqlx::query_scalar("SELECT vanished_ts FROM event_self_destruct WHERE event_id = $1")
        .bind(&done)
        .fetch_one(&*pool)
        .await
        .unwrap();
    assert!(vanished.is_some(), "deleted archived event must be marked vanished");
    let keep_vanished: Option<i64> =
        sqlx::query_scalar("SELECT vanished_ts FROM event_self_destruct WHERE event_id = $1")
            .bind(&keep)
            .fetch_one(&*pool)
            .await
            .unwrap();
    assert!(keep_vanished.is_none(), "retained event must stay scheduled");
}

#[tokio::test]
async fn manifest_lifecycle_and_illegal_transitions() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventArchiveStorage::new(&pool);
    let room_id = format!("!arch_life_{}:test.com", uuid::Uuid::new_v4().simple());
    let manifest = storage.start_manifest(&room_id, 3_000, "room/3000-1.ndjson.zst", "ndjson.zst", 100).await.unwrap();
    assert_eq!(manifest.status, "exporting");
    assert_eq!(manifest.row_count, 0);
    assert!(manifest.completed_ts.is_none());

    // Same room cannot have a second active manifest.
    let conflict = storage.start_manifest(&room_id, 4_000, "room/4000-2.ndjson.zst", "ndjson.zst", 101).await;
    assert!(conflict.is_err(), "partial unique index must reject a second active manifest");

    let active = storage.active_manifest_for_room(&room_id).await.unwrap().expect("active manifest");
    assert_eq!(active.id, manifest.id);
    let pending = storage.pending_manifests(10).await.unwrap();
    assert!(pending.iter().any(|row| row.id == manifest.id));

    // Illegal transitions from `exporting` are rejected fail-closed.
    assert!(matches!(storage.mark_deleting(manifest.id).await, Err(sqlx::Error::Protocol(_))));
    assert!(matches!(storage.mark_deleted(manifest.id, 200).await, Err(sqlx::Error::Protocol(_))));

    storage.mark_exported(manifest.id, 42, 1_024, "deadbeef", 150).await.unwrap();
    let exported = storage.active_manifest_for_room(&room_id).await.unwrap().unwrap();
    assert_eq!(exported.status, "exported");
    assert_eq!(exported.row_count, 42);
    assert_eq!(exported.bytes, 1_024);
    assert_eq!(exported.checksum, "deadbeef");
    assert_eq!(exported.completed_ts, Some(150));
    assert!(matches!(storage.mark_exported(manifest.id, 1, 1, "x", 151).await, Err(sqlx::Error::Protocol(_))));

    storage.mark_deleting(manifest.id).await.unwrap();
    assert_eq!(storage.active_manifest_for_room(&room_id).await.unwrap().unwrap().status, "deleting");
    storage.mark_deleted(manifest.id, 200).await.unwrap();
    assert!(storage.active_manifest_for_room(&room_id).await.unwrap().is_none());
    assert!(storage.pending_manifests(10).await.unwrap().iter().all(|row| row.id != manifest.id));
    assert!(matches!(storage.mark_failed(manifest.id, "late").await, Err(sqlx::Error::Protocol(_))));

    let completed: Option<i64> = sqlx::query_scalar("SELECT completed_ts FROM event_archive_manifests WHERE id = $1")
        .bind(manifest.id)
        .fetch_one(&*pool)
        .await
        .unwrap();
    assert_eq!(completed, Some(200));
}

#[tokio::test]
async fn mark_failed_releases_room_for_retry_and_rejects_terminal_rows() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventArchiveStorage::new(&pool);
    let room_id = format!("!arch_fail_{}:test.com", uuid::Uuid::new_v4().simple());
    let first = storage.start_manifest(&room_id, 3_000, "room/3000-1.ndjson.zst", "ndjson.zst", 100).await.unwrap();
    storage.mark_failed(first.id, "sink put failed").await.unwrap();
    let failed: ArchiveManifest = sqlx::query_as(
        r#"
        SELECT id, room_id, cutoff_ts, object_key, format, row_count, bytes, checksum,
               status, started_ts, completed_ts, error_message
        FROM event_archive_manifests WHERE id = $1
        "#,
    )
    .bind(first.id)
    .fetch_one(&*pool)
    .await
    .unwrap();
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.error_message.as_deref(), Some("sink put failed"));
    assert!(storage.active_manifest_for_room(&room_id).await.unwrap().is_none());
    assert!(matches!(storage.mark_failed(first.id, "again").await, Err(sqlx::Error::Protocol(_))));

    // A failed manifest no longer blocks a fresh attempt for the same room.
    let second = storage.start_manifest(&room_id, 5_000, "room/5000-2.ndjson.zst", "ndjson.zst", 300).await.unwrap();
    assert_ne!(second.id, first.id);
    assert_eq!(second.status, "exporting");

    // `exported -> failed` is allowed and clears the active slot too.
    storage.mark_exported(second.id, 1, 10, "sum", 350).await.unwrap();
    storage.mark_failed(second.id, "verify failed").await.unwrap();
    assert!(storage.active_manifest_for_room(&room_id).await.unwrap().is_none());
}

#[tokio::test]
async fn manifest_summary_counts_statuses_and_oldest_active_started_ts() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventArchiveStorage::new(&pool);
    let room = |label: &str| format!("!arch_sum_{label}_{}:test.com", uuid::Uuid::new_v4().simple());

    // 空闲状态：所有计数为 0 且无活跃时间戳。
    let empty = storage.manifest_summary().await.unwrap();
    assert_eq!(empty, ArchiveManifestSummary::default());
    assert_eq!(empty.oldest_active_started_ts, None);

    let exporting = storage.start_manifest(&room("exp"), 1_000, "k1", "ndjson.zst", 1_000).await.unwrap();
    assert_eq!(exporting.status, "exporting");

    let exported = storage.start_manifest(&room("exported"), 2_000, "k2", "ndjson.zst", 900).await.unwrap();
    storage.mark_exported(exported.id, 1, 10, "s2", 950).await.unwrap();

    let deleting = storage.start_manifest(&room("deleting"), 3_000, "k3", "ndjson.zst", 1_100).await.unwrap();
    storage.mark_exported(deleting.id, 1, 10, "s3", 1_150).await.unwrap();
    storage.mark_deleting(deleting.id).await.unwrap();

    let failed = storage.start_manifest(&room("failed"), 4_000, "k4", "ndjson.zst", 400).await.unwrap();
    storage.mark_failed(failed.id, "boom").await.unwrap();

    let deleted = storage.start_manifest(&room("deleted"), 5_000, "k5", "ndjson.zst", 300).await.unwrap();
    storage.mark_exported(deleted.id, 1, 10, "s5", 350).await.unwrap();
    storage.mark_deleting(deleted.id).await.unwrap();
    storage.mark_deleted(deleted.id, 400).await.unwrap();

    let summary = storage.manifest_summary().await.unwrap();
    assert_eq!(
        summary,
        ArchiveManifestSummary {
            exporting: 1,
            exported: 1,
            deleting: 1,
            deleted: 1,
            failed: 1,
            // 终态（failed/deleted）的时间戳更老，但 lag 只统计非终态。
            oldest_active_started_ts: Some(900),
        }
    );
}

#[tokio::test]
async fn manifest_lookup_list_and_count_support_filters_and_keyset_pagination() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventArchiveStorage::new(&pool);
    let room = |label: &str| format!("!arch_q_{label}_{}:test.com", uuid::Uuid::new_v4().simple());

    let room1 = room("1");
    let room2 = room("2");
    let room3 = room("3");
    let room4 = room("4");
    let room5 = room("5");

    let m1 = storage.start_manifest(&room1, 1_000, "k1", "ndjson.zst", 100).await.unwrap();
    let m2 = storage.start_manifest(&room2, 2_000, "k2", "ndjson.zst", 200).await.unwrap();
    storage.mark_exported(m2.id, 1, 10, "s2", 250).await.unwrap();
    let m3 = storage.start_manifest(&room3, 3_000, "k3", "ndjson.zst", 300).await.unwrap();
    storage.mark_failed(m3.id, "boom").await.unwrap();
    let m4 = storage.start_manifest(&room4, 4_000, "k4", "ndjson.zst", 400).await.unwrap();
    let m5 = storage.start_manifest(&room5, 5_000, "k5", "ndjson.zst", 500).await.unwrap();
    storage.mark_failed(m5.id, "boom").await.unwrap();

    // 主键查询：存在返回对应行，不存在返回 None。
    let fetched = storage.manifest_by_id(m3.id).await.unwrap().expect("manifest by id");
    assert_eq!(fetched.id, m3.id);
    assert_eq!(fetched.room_id, room3);
    assert_eq!(fetched.status, "failed");
    assert_eq!(fetched.error_message.as_deref(), Some("boom"));
    assert!(storage.manifest_by_id(i64::MAX).await.unwrap().is_none());
    assert!(storage.manifest_by_id(-1).await.unwrap().is_none());

    // 无过滤列表按 id DESC 排序。
    let all = storage.list_manifests(None, None, None, 10).await.unwrap();
    let all_ids: Vec<i64> = all.iter().map(|row| row.id).collect();
    assert_eq!(all_ids, vec![m5.id, m4.id, m3.id, m2.id, m1.id]);

    // 房间过滤与状态过滤，以及 total 忽略游标。
    let by_room = storage.list_manifests(Some(&room2), None, None, 10).await.unwrap();
    assert_eq!(by_room.iter().map(|row| row.id).collect::<Vec<_>>(), vec![m2.id]);
    assert_eq!(storage.count_manifests(Some(&room2), None).await.unwrap(), 1);
    let failed = storage.list_manifests(None, Some("failed"), None, 10).await.unwrap();
    assert_eq!(failed.iter().map(|row| row.id).collect::<Vec<_>>(), vec![m5.id, m3.id]);
    assert_eq!(storage.count_manifests(None, Some("failed")).await.unwrap(), 2);
    let combined = storage.list_manifests(Some(&room3), Some("failed"), None, 10).await.unwrap();
    assert_eq!(combined.iter().map(|row| row.id).collect::<Vec<_>>(), vec![m3.id]);
    assert_eq!(storage.count_manifests(Some(&room3), Some("failed")).await.unwrap(), 1);
    assert!(storage.list_manifests(Some(&room3), Some("exporting"), None, 10).await.unwrap().is_empty());
    assert_eq!(storage.count_manifests(Some(&room3), Some("exporting")).await.unwrap(), 0);
    assert_eq!(storage.count_manifests(None, None).await.unwrap(), 5);
    assert_eq!(storage.count_manifests(None, None).await.unwrap(), 5, "cursor must not affect total");

    // keyset 分页：从最后一条继续向前推进，直到耗尽且不重复。
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = storage.list_manifests(None, None, cursor, 2).await.unwrap();
        if page.is_empty() {
            break;
        }
        cursor = page.last().map(|row| row.id);
        seen.extend(page.iter().map(|row| row.id));
    }
    assert_eq!(seen, vec![m5.id, m4.id, m3.id, m2.id, m1.id]);
}
