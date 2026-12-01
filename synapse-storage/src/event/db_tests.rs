use super::*;
use sqlx::{Pool, Postgres};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

/// 每个测试一个从迁移 baseline 克隆出来的独立 schema（返回 guard 与 pool）。
///
/// 2026-09-21：原先用共享 `public` 池。共享池的问题：测试结果取决于环境里 `public` 的
/// 状态（本地 `public` 落后于迁移 baseline 时会直接 42P01），且并行测试互相影响。
/// 按铁律 7 消除状态共享：per-test schema 由模板克隆，表一定存在、行数从 0 开始。
pub(super) async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<sqlx::PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

pub(super) async fn ensure_test_room(pool: &Pool<Postgres>, room_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query(
            r#"INSERT INTO rooms (room_id, creator, join_rules, room_version, is_public, history_visibility, created_ts, last_activity_ts)
               VALUES ($1, '@test:example.com', 'invite', '10', false, 'joined', $2, $2)
               ON CONFLICT (room_id) DO NOTHING"#,
        )
        .bind(room_id)
        .bind(now)
        .execute(pool)
        .await
        .expect("failed to create test room");
}

pub(super) async fn ensure_test_user(pool: &Pool<Postgres>, user_id: &str) {
    let now = current_timestamp_millis();
    let username = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or("testuser");
    sqlx::query(
        r#"INSERT INTO users (user_id, username, created_ts)
               VALUES ($1, $2, $3)
               ON CONFLICT (user_id) DO NOTHING"#,
    )
    .bind(user_id)
    .bind(username)
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test user");
}

pub(super) fn test_server_name() -> String {
    "example.com".to_string()
}

// --- Core CRUD ---

#[tokio::test]
async fn test_create_event_returns_valid_record() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_create_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$evt_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@sender:example.com";

    // Cleanup from previous runs
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "hello", "msgtype": "m.text"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };

    let event = storage.create_event(params, None).await.expect("create_event should succeed");
    assert_eq!(event.event_id, event_id);
    assert_eq!(event.room_id, room_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_event_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_get_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$evt_get_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@getter:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "test"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let found = storage.get_event(&event_id).await.expect("get_event should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().event_id, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_event_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let result = storage.get_event("$nonexistent:example.com").await.expect("get_event should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_get_room_events_returns_list() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_list_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@lister:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$list_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("msg {}", i)}),
            state_key: None,
            origin_server_ts: current_timestamp_millis(),
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let events = storage.get_room_events(&room_id, 10).await.expect("get_room_events should succeed");
    assert!(events.len() >= 3);

    let _ = storage.delete_room_events(&room_id).await;
}

// --- Count, Pagination, Delete ---

#[tokio::test]
async fn test_count_room_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_count_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@counter:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let before = storage.count_room_events(&room_id).await.expect("count should succeed");

    let params = CreateEventParams {
        event_id: format!("$count_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "count me"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let after = storage.count_room_events(&room_id).await.expect("count should succeed");
    assert!(after > before);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_events_paginated() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_page_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pager:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let events = storage.get_room_events_paginated(&room_id, None, 5, "b").await.expect("paginated should succeed");
    assert!(events.len() <= 5);

    let _ = storage.delete_room_events(&room_id).await;
}

/// PERF-11: 批量 timeline 查询必须与逐房查询**逐条一致**（顺序、裁剪、水位线过滤），
/// 否则 sliding sync 在「命中批量预取」与「回落逐房」之间会返回不同 timeline。
#[tokio::test]
async fn test_room_events_batch_matches_per_room_queries() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let user_id = "@batch:example.com";
    ensure_test_user(&pool, user_id).await;

    let base = current_timestamp_millis();
    let rooms: Vec<String> = (0..2).map(|i| format!("!evt_batch_{}_{}:example.com", i, uuid::Uuid::new_v4())).collect();
    for (ri, room_id) in rooms.iter().enumerate() {
        ensure_test_room(&pool, room_id).await;
        for i in 0..5i64 {
            let params = CreateEventParams {
                event_id: format!("$batch_{}_{}:example.com", ri, uuid::Uuid::new_v4()),
                room_id: room_id.clone(),
                user_id: user_id.to_string(),
                event_type: "m.room.message".to_string(),
                content: serde_json::json!({ "body": format!("m{i}") }),
                state_key: None,
                origin_server_ts: base + (ri as i64) * 1000 + i,
                redacts: None,
            };
            storage.create_event(params, None).await.expect("seed batch event");
        }
    }

    let spec: Vec<(String, i64)> = rooms.iter().map(|room_id| (room_id.clone(), 3)).collect();

    // 初始语义：每房按 origin_server_ts DESC 取最新 3 条。
    let batch_latest = storage.get_room_events_latest_batch(&spec).await.expect("latest batch");
    for room_id in &rooms {
        let per_room = storage.get_room_events_paginated(room_id, None, 3, "b").await.expect("paginated");
        let expected: Vec<String> = per_room.iter().map(|event| event.event_id.clone()).collect();
        let actual: Vec<String> =
            batch_latest.get(room_id).cloned().unwrap_or_default().iter().map(|event| event.event_id.clone()).collect();
        assert_eq!(actual, expected, "latest batch must match per-room order for {room_id}");
    }

    // 增量语义：水位线之后最新 3 条，升序输出。取第二早事件的 stream_ordering 作为水位线。
    let all_first_room =
        storage.get_room_events_after_stream_ordering(&rooms[0], 0, 10).await.expect("first room events");
    let watermark = all_first_room.get(1).and_then(|event| event.stream_ordering).expect("watermark");
    let batch_incremental =
        storage.get_room_events_after_stream_ordering_batch(&spec, watermark).await.expect("incremental batch");
    for room_id in &rooms {
        let per_room =
            storage.get_room_events_after_stream_ordering(room_id, watermark, 3).await.expect("per-room incremental");
        let expected: Vec<String> = per_room.iter().map(|event| event.event_id.clone()).collect();
        let actual: Vec<String> = batch_incremental
            .get(room_id)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|event| event.event_id.clone())
            .collect();
        assert_eq!(actual, expected, "incremental batch must match per-room order for {room_id}");
    }

    for room_id in &rooms {
        let _ = storage.delete_room_events(room_id).await;
    }
}

/// ISSUE-03: txn 去重的 DB 持久化 —— 同一 (user, room, txn) 只能记录一次，
/// 缓存失效后仍能查到原始 event_id。
#[tokio::test]
async fn test_record_event_txn_dedups_and_lookups() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!txn_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@txnuser:example.com";

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    // 未知三元组 → None
    let miss = storage.get_event_id_by_txn(user_id, &room_id, "txn-unknown").await.expect("lookup should succeed");
    assert!(miss.is_none());

    // 首次记录成功
    let inserted = storage
        .record_event_txn(user_id, &room_id, "txn-1", "$evt_txn_1:example.com")
        .await
        .expect("record should succeed");
    assert!(inserted, "first record_event_txn must insert");

    // 重复记录 → false（ON CONFLICT DO NOTHING），且不覆盖原 event_id
    let dup = storage
        .record_event_txn(user_id, &room_id, "txn-1", "$evt_txn_1_dup:example.com")
        .await
        .expect("dup record should succeed");
    assert!(!dup, "duplicate record_event_txn must not insert");

    let found = storage.get_event_id_by_txn(user_id, &room_id, "txn-1").await.expect("lookup should succeed");
    assert_eq!(found.as_deref(), Some("$evt_txn_1:example.com"), "lookup must return the original event_id");

    // 不同 room / user / txn 互不影响
    let other_txn = storage
        .record_event_txn(user_id, &room_id, "txn-2", "$evt_txn_2:example.com")
        .await
        .expect("other txn should succeed");
    assert!(other_txn);

    let _ = sqlx::query("DELETE FROM room_event_txn_dedup WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
}

#[tokio::test]
async fn test_delete_room_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_del_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@deleter:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: format!("$del_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "delete me"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    storage.delete_room_events(&room_id).await.expect("delete_room_events should succeed");
    let count = storage.count_room_events(&room_id).await.unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn test_get_room_message_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let count =
        storage.get_room_message_count("!any:example.com").await.expect("get_room_message_count should succeed");
    assert!(count >= 0);
}

// --- Ephemeral events, reporting, redaction, signatures ---

#[tokio::test]
async fn test_ephemeral_event_crud() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!eph_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@epher:example.com";

    // Cleanup from previous runs
    let _ = sqlx::query("DELETE FROM room_ephemeral WHERE room_id = $1 AND user_id = $2")
        .bind(&room_id)
        .bind(user_id)
        .execute(&*pool)
        .await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    storage
        .add_ephemeral_event(&room_id, user_id, "m.typing", &serde_json::json!({"typing": true}), 1)
        .await
        .expect("add_ephemeral_event should succeed");

    let now = current_timestamp_millis();
    let events = storage.get_ephemeral_events(&room_id, now, 10).await.expect("get_ephemeral_events should succeed");
    assert!(!events.is_empty());

    storage.delete_ephemeral_event(&room_id, "m.typing", user_id).await.expect("delete_ephemeral_event should succeed");

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_report_event() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!report_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$report_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@reporter:example.com";

    // Cleanup from previous runs
    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "bad content"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    storage
        .report_event(&event_id, &room_id, user_id, user_id, Some("spam"), -50)
        .await
        .expect("report_event should succeed");

    let reports = storage.get_event_report(&event_id).await.expect("get_event_report should succeed");
    assert!(!reports.is_empty());

    // Cleanup: delete reports first (FK constraint with events), then events
    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_redact_event_content() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!redact_{}:example.com", suffix);
    let event_id = format!("$redact_{}:example.com", suffix);
    let redaction_event_id = format!("$redact_evt_{}:example.com", suffix);
    let user_id = "@redactor:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "to be redacted"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    // `redacted_by` is a foreign key to events.event_id, so the redaction
    // event itself must exist before we can record who performed the redact.
    let redaction_params = CreateEventParams {
        event_id: redaction_event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.redaction".to_string(),
        content: serde_json::json!({}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: Some(event_id.clone()),
    };
    storage.create_event(redaction_params, None).await.unwrap();

    storage
        .redact_event_content(&event_id, &room_id, Some(&redaction_event_id))
        .await
        .expect("redact_event_content should succeed");

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_save_and_get_event_signatures() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!sig_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$sig_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@signer:example.com";

    // Cleanup from previous runs
    let _ = sqlx::query("DELETE FROM event_signatures WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "signed"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let now = current_timestamp_millis();
    storage
        .save_event_signature(&event_id, user_id, "DEVICE1", "sig_data", "ed25519:1", now)
        .await
        .expect("save_event_signature should succeed");

    let sigs = storage.get_event_signatures(&event_id).await.expect("get_event_signatures should succeed");
    assert!(!sigs.is_empty());
    assert_eq!(sigs[0].user_id, user_id);

    // Cleanup: delete signatures first, then events
    let _ = sqlx::query("DELETE FROM event_signatures WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}

// --- Other queries ---

#[tokio::test]
async fn test_find_missing_event_ids() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let input = vec![format!("$missing_{}:example.com", uuid::Uuid::new_v4())];
    let missing = storage.find_missing_event_ids(&input).await.expect("find_missing_event_ids should succeed");
    assert_eq!(missing.len(), 1);
}

#[tokio::test]
async fn test_get_total_message_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let count = storage.get_total_message_count().await.expect("get_total_message_count should succeed");
    assert!(count >= 0);
}

#[tokio::test]
async fn test_get_daily_message_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let count = storage.get_daily_message_count().await.expect("get_daily_message_count should succeed");
    assert!(count >= 0);
}

#[tokio::test]
async fn test_delete_remote_events_before() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!evt_old_{}:example.com", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;

    // Delete events before a far-future timestamp — should succeed even if 0 rows
    let _deleted = storage
        .delete_remote_events_before(&room_id, current_timestamp_millis() + 86400000, false)
        .await
        .expect("delete_remote_events_before should succeed");

    let _ = storage.delete_room_events(&room_id).await;
}

/// Security regression test (P0): purge history must preserve local events
/// (origin = 'self' or NULL) and only delete remote/federated events.
///
/// Mirrors the Element Synapse v1.156 fix that prevents accidental deletion
/// of locally-originated outbound events during history purge operations.
#[tokio::test]
async fn test_purge_history_preserves_local_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!purge_sec_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@purger:example.com";
    let local_event_id = format!("$local_{}:example.com", uuid::Uuid::new_v4());
    let remote_event_id = format!("$remote_{}:remote.example.com", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    // Insert a LOCAL event via create_event (origin = 'self')
    let past_ts = current_timestamp_millis() - 60_000;
    let local_params = CreateEventParams {
        event_id: local_event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "local outbound"}),
        state_key: None,
        origin_server_ts: past_ts,
        redacts: None,
    };
    storage.create_event(local_params, None).await.expect("local event insert should succeed");

    // Insert a REMOTE event via direct SQL (origin = 'remote.example.com')
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, state_key, origin_server_ts, is_redacted, origin)
           VALUES ($1, $2, $3, $3, 'm.room.message', $4, NULL, $5, false, 'remote.example.com')"#,
    )
    .bind(&remote_event_id)
    .bind(&room_id)
    .bind(user_id)
    .bind(serde_json::json!({"body": "remote inbound"}))
    .bind(past_ts)
    .execute(&*pool)
    .await
    .expect("remote event insert should succeed");

    // Purge all events before now+1s — both events satisfy the timestamp filter
    let purge_cutoff = current_timestamp_millis() + 1_000;
    let deleted = storage
        .delete_remote_events_before(&room_id, purge_cutoff, false)
        .await
        .expect("delete_remote_events_before should succeed");

    // Exactly one remote event should have been deleted
    assert_eq!(deleted, 1, "purge should delete exactly 1 remote event, got {}", deleted);

    // Local event MUST still exist
    let local_still_exists = storage.get_event(&local_event_id).await.expect("get_event for local should succeed");
    assert!(local_still_exists.is_some(), "LOCAL event must be preserved during purge history (security regression)");

    // Remote event MUST be deleted
    let remote_still_exists = storage.get_event(&remote_event_id).await.expect("get_event for remote should succeed");
    assert!(remote_still_exists.is_none(), "REMOTE event should have been purged");

    let _ = storage.delete_room_events(&room_id).await;
}

/// Verify `count_events_before` returns the number of remote events that
/// would be purged, and that `delete_remote_events_before` with `dry_run=true`
/// returns the same count without deleting anything.
#[tokio::test]
async fn test_count_events_before_and_dry_run() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!dryrun_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@dryrunner:example.com";
    let remote_event_id = format!("$remote_dry_{}:remote.example.com", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let past_ts = current_timestamp_millis() - 60_000;
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, state_key, origin_server_ts, is_redacted, origin)
           VALUES ($1, $2, $3, $3, 'm.room.message', $4, NULL, $5, false, 'remote.example.com')"#,
    )
    .bind(&remote_event_id)
    .bind(&room_id)
    .bind(user_id)
    .bind(serde_json::json!({"body": "remote"}))
    .bind(past_ts)
    .execute(&*pool)
    .await
    .expect("remote event insert should succeed");

    let purge_cutoff = current_timestamp_millis() + 1_000;

    // count_events_before should report exactly 1 deletable remote event
    let count = storage.count_events_before(&room_id, purge_cutoff).await.expect("count_events_before should succeed");
    assert_eq!(count, 1, "count_events_before should report 1 remote event");

    // dry_run=true should return the same count but NOT delete
    let dry_count = storage
        .delete_remote_events_before(&room_id, purge_cutoff, true)
        .await
        .expect("dry-run delete_remote_events_before should succeed");
    assert_eq!(dry_count, 1, "dry-run should report 1 deletable event");

    // Event must still exist after dry-run
    let still_exists = storage.get_event(&remote_event_id).await.expect("get_event should succeed");
    assert!(still_exists.is_some(), "dry-run must not delete the event");

    // Now actually delete with dry_run=false
    let deleted = storage
        .delete_remote_events_before(&room_id, purge_cutoff, false)
        .await
        .expect("delete_remote_events_before should succeed");
    assert_eq!(deleted, 1, "actual delete should remove 1 event");

    let gone = storage.get_event(&remote_event_id).await.expect("get_event should succeed");
    assert!(gone.is_none(), "event should be deleted after non-dry-run purge");

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_create_event_none_for_non_existent() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let result =
        storage.get_room_create_event("!nonexistent:example.com").await.expect("get_room_create_event should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_get_events_batch_empty_input() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let results = storage.get_events_batch(&[]).await.expect("get_events_batch should succeed");
    assert!(results.is_empty());
}

#[tokio::test]
async fn test_get_forward_extremities_in_room_tracks_the_dag_not_the_clock() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!extremities_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@grapher:example.com";

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = |event_id: &str, ts: i64| CreateEventParams {
        event_id: event_id.to_string(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": event_id}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };
    let now = current_timestamp_millis();

    // The events table enforces `ck_events_event_id_format`, so use realistic ids.
    let id = |name: &str| format!("${name}_{}:example.com", uuid::Uuid::new_v4());
    let root = id("root");
    let a = id("a");
    let b = id("b");
    let merge = id("merge");

    // A root, then two concurrent children of the root: both children are tips.
    storage.create_event_with_graph(params(&root, now), &[], &[], 1, None).await.expect("root");
    storage.create_event_with_graph(params(&a, now + 1), std::slice::from_ref(&root), &[], 2, None).await.expect("a");
    // `b` is newer by timestamp but must not be treated as the only tip.
    storage.create_event_with_graph(params(&b, now + 2), std::slice::from_ref(&root), &[], 2, None).await.expect("b");

    let mut tips = storage.get_forward_extremities_in_room(&room_id, 10).await.expect("extremities");
    tips.sort();
    let mut expected = vec![a.clone(), b.clone()];
    expected.sort();
    assert_eq!(tips, expected, "the root is an ancestor, not a tip");

    // A merge child referencing both branches leaves exactly one tip.
    storage
        .create_event_with_graph(params(&merge, now + 3), &[a.clone(), b.clone()], &[], 3, None)
        .await
        .expect("merge");
    let tips = storage.get_forward_extremities_in_room(&room_id, 10).await.expect("extremities");
    assert_eq!(tips, vec![merge.clone()]);

    // A timestamp-ordered query returns the newest events, which after the merge
    // included the non-tip `b`; pin the difference so the two reads cannot be
    // conflated again.
    let by_clock = storage.get_latest_event_ids_in_room(&room_id, 2).await.expect("latest");
    assert_eq!(by_clock.first(), Some(&merge));
    assert_ne!(by_clock.len(), 1, "the clock-ordered query is not an extremity query");
    assert!(by_clock.contains(&b), "the timestamp read includes the stale branch tip `b`");
}

/// An inbound PDU's `(hashes, signatures)` must survive the exact sequence the
/// `/send` and backfill paths now perform: extract with the shared predicate,
/// persist, then read back for a later projection.
#[tokio::test]
async fn inbound_pdu_signature_material_round_trips() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!inbound_sig_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@remote:example.com";
    let event_id = format!("$inbound_{}:example.com", uuid::Uuid::new_v4());

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    storage
        .create_event_with_graph(
            CreateEventParams {
                event_id: event_id.clone(),
                room_id: room_id.clone(),
                user_id: user_id.to_string(),
                event_type: "m.room.name".to_string(),
                content: serde_json::json!({"name": "inbound"}),
                state_key: Some(String::new()),
                origin_server_ts: current_timestamp_millis(),
                redacts: None,
            },
            &[],
            &[],
            1,
            None,
        )
        .await
        .expect("persist the inbound event");

    // What the handler receives from the origin.
    let signatures = serde_json::json!({"remote.example.com": {"ed25519:1": "c2ln"}});
    let hashes = serde_json::json!({"sha256": "aGFzaA"});
    let received_pdu = serde_json::json!({"hashes": hashes, "signatures": signatures});

    let (extracted_hashes, extracted_signatures) =
        synapse_common::event_utils::signature_material(received_pdu.get("hashes"), received_pdu.get("signatures"))
            .expect("a properly signed PDU must yield usable material");

    storage
        .update_event_signatures_and_hashes(&event_id, &extracted_signatures, &extracted_hashes)
        .await
        .expect("persist the origin material");

    // The projection path reads the pair back off the row.
    let stored = storage
        .get_state_events_by_type(&room_id, "m.room.name")
        .await
        .expect("read back")
        .into_iter()
        .next()
        .expect("the event row must exist");
    assert_eq!(stored.hashes, Some(hashes), "the origin's hashes must round-trip");
    assert_eq!(stored.signatures, Some(signatures), "the origin's signatures must round-trip");
    assert!(
        synapse_common::event_utils::signature_material(stored.hashes.as_ref(), stored.signatures.as_ref()).is_some(),
        "the stored pair must be usable by the projector"
    );
}

/// D-92：`get_forward_extremities_count` 必须与 `get_forward_extremities_in_room` **同一定义**
/// （`event_edges` 上的 DAG 叶节点），而不是"状态事件数"。
///
/// 旧实现读 `content->>'prev_event_id'` —— 那是旧 JSONB 内容约定，现代写入路径
/// （`create_event_with_graph` / `create_event_with_pdu`）只写 `event_edges`，于是该子查询
/// 恒为空集、`NOT IN (空)` 恒真，再加上额外的 `state_key IS NOT NULL`，它实际数的是**状态事件**。
/// 旧用例只断言 `count >= 0`（恒真，永远不会红）。这里用**消息**事件（`state_key` 为 NULL）
/// 构造线性 DAG 与分叉，让"叶节点计数"与"状态事件计数"给出不同答案。
#[tokio::test]
async fn test_get_forward_extremities_count_counts_dag_tips() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!extremity_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;

    // 空房间 ⇒ 0（旧用例唯一能证明的事，保留）。
    assert_eq!(storage.get_forward_extremities_count(&room_id).await.unwrap(), 0);

    // e1 ← e2 ← e3（边方向：event_id 依赖 prev_event_id）⇒ 唯一叶节点 e3。
    for (i, opaque) in ["$extremity_1", "$extremity_2", "$extremity_3"].iter().enumerate() {
        let event_id = format!("{opaque}:example.com");
        sqlx::query(
            "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts) \
             VALUES ($1, $2, '@test:example.com', 'm.room.message', '{}'::jsonb, $3)",
        )
        .bind(&event_id)
        .bind(&room_id)
        .bind(1000 + i as i64)
        .execute(&*pool)
        .await
        .expect("insert event");
        if i > 0 {
            sqlx::query("INSERT INTO event_edges (event_id, prev_event_id) VALUES ($1, $2)")
                .bind(&event_id)
                .bind(format!("$extremity_{i}:example.com"))
                .execute(&*pool)
                .await
                .expect("insert edge");
        }
    }
    assert_eq!(storage.get_forward_extremities_count(&room_id).await.unwrap(), 1);
    assert_eq!(storage.get_forward_extremities_in_room(&room_id, 10).await.unwrap().len() as i64, 1);

    // 从 e2 再分叉一条 e4 ⇒ 两个叶节点；count 必须与列表长度一致。
    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts) \
         VALUES ('$extremity_4:example.com', $1, '@test:example.com', 'm.room.message', '{}'::jsonb, 2000)",
    )
    .bind(&room_id)
    .execute(&*pool)
    .await
    .expect("insert forked event");
    sqlx::query("INSERT INTO event_edges (event_id, prev_event_id) VALUES ('$extremity_4:example.com', '$extremity_2:example.com')")
        .execute(&*pool)
        .await
        .expect("insert fork edge");
    assert_eq!(storage.get_forward_extremities_count(&room_id).await.unwrap(), 2);
    assert_eq!(storage.get_forward_extremities_in_room(&room_id, 10).await.unwrap().len() as i64, 2);
}

/// `get_event_graph_fields` 此前**零覆盖**（`event/db_tests.rs` 里连名字都没出现过），
/// 而它是 PDU 构建读 `depth` / `prev_events` / `auth_events` 的唯一入口 —— 三列都可空，
/// 正是宏转换最容易搞错可空性的形状。
#[tokio::test]
async fn test_get_event_graph_fields_round_trip() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!graphfields_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;

    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, depth, prev_events, auth_events) \
         VALUES ('$graphfields_1:example.com', $1, '@test:example.com', 'm.room.message', '{}'::jsonb, 100, 7, $2, $3)",
    )
    .bind(&room_id)
    .bind(serde_json::json!(["$prev:example.com"]))
    .bind(serde_json::json!(["$auth:example.com"]))
    .execute(&*pool)
    .await
    .expect("insert event with graph fields");

    let fields = storage.get_event_graph_fields("$graphfields_1:example.com").await.unwrap().expect("graph fields");
    assert_eq!(fields.depth, Some(7));
    assert_eq!(fields.prev_events, Some(serde_json::json!(["$prev:example.com"])));
    assert_eq!(fields.auth_events, Some(serde_json::json!(["$auth:example.com"])));

    // 走 plain 写入路径（无图元数据）的事件：三列都是 None，而不是"没有这个事件"。
    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts) \
         VALUES ('$graphfields_2:example.com', $1, '@test:example.com', 'm.room.message', '{}'::jsonb, 200)",
    )
    .bind(&room_id)
    .execute(&*pool)
    .await
    .expect("insert bare event");
    let bare = storage.get_event_graph_fields("$graphfields_2:example.com").await.unwrap().expect("row");
    assert_eq!((bare.depth, bare.prev_events, bare.auth_events), (None, None, None));

    // 缺事件 ⇒ None（不是报错）。
    assert!(storage.get_event_graph_fields("$graphfields_absent:example.com").await.unwrap().is_none());
}

// --- create_event_with_graph / signatures_and_hashes ---

#[tokio::test]
async fn test_create_event_with_graph_no_prev_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!graph_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$graph_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@grapher:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "graph"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    let event = storage
        .create_event_with_graph(params, &[], &[], 1, None)
        .await
        .expect("create_event_with_graph should succeed");
    assert_eq!(event.event_id, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_create_event_with_graph_with_prev_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!graphp_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@grapherp:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    // Create a parent event first.
    let parent_id = format!("$parent_{}:example.com", uuid::Uuid::new_v4());
    let parent_params = CreateEventParams {
        event_id: parent_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "parent"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(parent_params, None).await.unwrap();

    let child_id = format!("$child_{}:example.com", uuid::Uuid::new_v4());
    let child_params = CreateEventParams {
        event_id: child_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "child"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage
        .create_event_with_graph(child_params, std::slice::from_ref(&parent_id), &[], 2, None)
        .await
        .expect("create_event_with_graph with prev should succeed");

    // event_edges should have a row linking child -> parent.
    let edge_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM event_edges WHERE event_id = $1 AND prev_event_id = $2")
            .bind(&child_id)
            .bind(&parent_id)
            .fetch_one(&*pool)
            .await
            .expect("edge count query should succeed");
    assert!(edge_count >= 1);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_create_event_with_graph_in_transaction() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!graphtx_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@graphtx:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let event_id = format!("$graphtx_{}:example.com", uuid::Uuid::new_v4());
    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "tx"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };

    let mut tx = pool.begin().await.expect("begin tx should succeed");
    let event = storage
        .create_event_with_graph(params, &[], &[], 1, Some(&mut tx))
        .await
        .expect("create_event_with_graph in tx should succeed");
    tx.commit().await.expect("commit should succeed");
    assert_eq!(event.event_id, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

/// U-13-R9 后续回归：`create_event_with_pdu` 除了写 `depth` / `prev_events` /
/// `auth_events`，还必须写 `event_edges`。
///
/// `get_forward_extremities_in_room` **只**依据 `event_edges` 判定尖端
/// （`dag.rs` 的 `NOT EXISTS (… g.prev_event_id = e.event_id)`），所以缺边等于把
/// 每个本地事件永久当成 forward extremity：`prev_events` 无限膨胀，
/// `/get_missing_events` 也无从回溯。回归后（`11bf5455d`）服务层对**所有**已知
/// 房间版本都改走 `create_event_with_pdu`，于是每个本地事件都落进这个洞。
///
/// 两条入口都覆盖：`tx = None`（自动提交；客户端 state 事件走这条）与
/// `tx = Some(..)`（`MessagingService::send_message` 走这条）。
///
/// 断言只走生产侧静态查询（`get_forward_extremities_in_room`），不新增
/// `#[cfg(test)]` 动态 SQL —— 测试动态棘轮不得上抬。
#[tokio::test]
async fn create_event_with_pdu_persists_event_edges_on_both_paths() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pduedges_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pduedges:example.com";

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let message = |event_id: &str, body: &str, ts: i64, state_key: Option<String>| CreateEventParams {
        event_id: event_id.to_string(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "body": body }),
        state_key,
        origin_server_ts: ts,
        redacts: None,
    };

    // 父事件：用既有图写路径落库（本用例只验证 pdu 路径的边）。
    let parent_id = format!("$pdu_parent_{}:example.com", uuid::Uuid::new_v4());
    storage
        .create_event_with_graph(message(&parent_id, "parent", current_timestamp_millis(), None), &[], &[], 1, None)
        .await
        .expect("parent insert");

    // 入口 1：tx = None（自动提交）。
    let auto_id = format!("$pdu_auto_{}:example.com", uuid::Uuid::new_v4());
    storage
        .create_event_with_pdu(
            message(&auto_id, "auto", current_timestamp_millis() + 1, None),
            PduGraphFields { depth: Some(2), prev_events: Some(vec![parent_id.clone()]), auth_events: Some(vec![]) },
            None,
        )
        .await
        .expect("auto-commit pdu insert");

    let extremities = storage.get_forward_extremities_in_room(&room_id, 10).await.expect("extremities readable");
    assert!(
        !extremities.contains(&parent_id),
        "tx=None 的 create_event_with_pdu 必须写 event_edges，否则父事件永远是尖端，got {extremities:?}"
    );
    assert!(extremities.contains(&auto_id), "最新事件应当是尖端，got {extremities:?}");

    // 入口 2：tx = Some(..)（send_message 的形态；边必须随调用方事务一起落库）。
    let tx_id = format!("$pdu_tx_{}:example.com", uuid::Uuid::new_v4());
    let mut tx = pool.begin().await.expect("begin tx");
    storage
        .create_event_with_pdu(
            message(&tx_id, "tx", current_timestamp_millis() + 2, None),
            PduGraphFields { depth: Some(3), prev_events: Some(vec![auto_id.clone()]), auth_events: Some(vec![]) },
            Some(&mut tx),
        )
        .await
        .expect("tx pdu insert");
    tx.commit().await.expect("commit");

    let extremities = storage.get_forward_extremities_in_room(&room_id, 10).await.expect("extremities readable");
    assert!(
        !extremities.contains(&auto_id),
        "tx=Some 的 create_event_with_pdu 必须写 event_edges，否则父事件永远是尖端，got {extremities:?}"
    );
    assert!(extremities.contains(&tx_id), "最新事件应当是唯一尖端，got {extremities:?}");

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_update_event_signatures_and_hashes() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!sighash_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$sighash_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@sighasher:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "sign me"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let signatures = serde_json::json!({"example.com": {"ed25519:1": "abc"}});
    let hashes = serde_json::json!({"sha256": "def"});
    storage
        .update_event_signatures_and_hashes(&event_id, &signatures, &hashes)
        .await
        .expect("update_event_signatures_and_hashes should succeed");

    let _ = storage.delete_room_events(&room_id).await;
}

// --- find_missing_event_ids / get_missing_events_between ---

#[tokio::test]
async fn test_find_missing_event_ids_empty_input() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let missing =
        storage.find_missing_event_ids(&[]).await.expect("find_missing_event_ids with empty input should succeed");
    assert!(missing.is_empty());
}

#[tokio::test]
async fn test_find_missing_event_ids_partial_existing() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!miss_{}:example.com", uuid::Uuid::new_v4());
    let existing_id = format!("$exists_{}:example.com", uuid::Uuid::new_v4());
    let missing_id = format!("$nope_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@missr:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: existing_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "exists"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let missing = storage
        .find_missing_event_ids(&[existing_id, missing_id.clone()])
        .await
        .expect("find_missing_event_ids should succeed");
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0], missing_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_missing_events_between_empty_latest() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let result = storage
        .get_missing_events_between("!any:example.com", &["$a:example.com".to_string()], &[], 10)
        .await
        .expect("get_missing_events_between with empty latest should succeed");
    assert!(result.is_empty());
}

#[tokio::test]
async fn test_get_missing_events_between_walks_dag() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!dag_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@dagger:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    // Build a small DAG: root -> middle -> leaf
    let root_id = format!("$root_{}:example.com", uuid::Uuid::new_v4());
    let middle_id = format!("$middle_{}:example.com", uuid::Uuid::new_v4());
    let leaf_id = format!("$leaf_{}:example.com", uuid::Uuid::new_v4());

    let mk = |eid: String, ts: i64| CreateEventParams {
        event_id: eid,
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "node"}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };
    storage.create_event(mk(root_id.clone(), 1000), None).await.unwrap();
    storage
        .create_event_with_graph(mk(middle_id.clone(), 2000), std::slice::from_ref(&root_id), &[], 1, None)
        .await
        .unwrap();
    storage
        .create_event_with_graph(mk(leaf_id.clone(), 3000), std::slice::from_ref(&middle_id), &[], 2, None)
        .await
        .unwrap();

    // Walk back from leaf, with root as earliest — should collect middle.
    let missing = storage
        .get_missing_events_between(&room_id, &[root_id], &[leaf_id], 10)
        .await
        .expect("get_missing_events_between should succeed");
    let ids: Vec<&str> = missing.iter().filter_map(|v| v["event_id"].as_str()).collect();
    assert!(ids.contains(&middle_id.as_str()));

    let _ = storage.delete_room_events(&room_id).await;
}

// --- upsert_ephemeral_event / get_ephemeral_events_batch ---

#[tokio::test]
async fn test_upsert_ephemeral_event_updates_existing() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!ephup_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@ephup:example.com";

    let _ = sqlx::query("DELETE FROM room_ephemeral WHERE room_id = $1 AND user_id = $2")
        .bind(&room_id)
        .bind(user_id)
        .execute(&*pool)
        .await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let now = current_timestamp_millis();
    storage
        .upsert_ephemeral_event(&room_id, user_id, "m.typing", &serde_json::json!({"typing": false}), 1, now, None)
        .await
        .expect("first upsert should succeed");
    storage
        .upsert_ephemeral_event(&room_id, user_id, "m.typing", &serde_json::json!({"typing": true}), 2, now, None)
        .await
        .expect("second upsert should succeed");

    let events = storage.get_ephemeral_events(&room_id, now, 10).await.unwrap();
    // Should only have one row (upserted), with stream_id == 2.
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].stream_id, 2);

    storage.delete_ephemeral_event(&room_id, "m.typing", user_id).await.unwrap();
    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_ephemeral_events_filters_expired() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!ephexp_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@ephexp:example.com";

    let _ = sqlx::query("DELETE FROM room_ephemeral WHERE room_id = $1 AND user_id = $2")
        .bind(&room_id)
        .bind(user_id)
        .execute(&*pool)
        .await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let now = current_timestamp_millis();
    let past_expiry = now - 1000;
    // Insert an expired ephemeral event directly via upsert (expires_at in the past).
    storage
        .upsert_ephemeral_event(
            &room_id,
            user_id,
            "m.typing",
            &serde_json::json!({"typing": true}),
            1,
            now,
            Some(past_expiry),
        )
        .await
        .expect("upsert expired ephemeral should succeed");

    // Querying at `now` should exclude the expired row.
    let events = storage.get_ephemeral_events(&room_id, now, 10).await.unwrap();
    assert!(events.is_empty());

    storage.delete_ephemeral_event(&room_id, "m.typing", user_id).await.unwrap();
    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_ephemeral_events_batch_empty_rooms() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let now = current_timestamp_millis();
    let result = storage
        .get_ephemeral_events_batch(&[], now, 10)
        .await
        .expect("get_ephemeral_events_batch with empty rooms should succeed");
    assert!(result.is_empty());
}

#[tokio::test]
async fn test_get_ephemeral_events_batch_multiple_rooms() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room1 = format!("!ephb1_{}:example.com", uuid::Uuid::new_v4());
    let room2 = format!("!ephb2_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@ephbatch:example.com";

    for r in [&room1, &room2] {
        let _ = sqlx::query("DELETE FROM room_ephemeral WHERE room_id = $1 AND user_id = $2")
            .bind(r)
            .bind(user_id)
            .execute(&*pool)
            .await;
        let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(r).execute(&*pool).await;
        ensure_test_room(&pool, r).await;
    }
    ensure_test_user(&pool, user_id).await;

    let now = current_timestamp_millis();
    storage.add_ephemeral_event(&room1, user_id, "m.typing", &serde_json::json!({"typing": true}), 1).await.unwrap();
    storage.add_ephemeral_event(&room2, user_id, "m.typing", &serde_json::json!({"typing": false}), 2).await.unwrap();

    let result = storage
        .get_ephemeral_events_batch(&[room1.clone(), room2.clone()], now, 10)
        .await
        .expect("get_ephemeral_events_batch should succeed");
    assert_eq!(result.len(), 2);
    assert!(result.contains_key(&room1));
    assert!(result.contains_key(&room2));
    assert!(!result[&room1].is_empty());
    assert!(!result[&room2].is_empty());

    for r in [&room1, &room2] {
        storage.delete_ephemeral_event(r, "m.typing", user_id).await.unwrap();
        let _ = storage.delete_room_events(r).await;
    }
}

// --- pagination (forward / backward) ---

#[tokio::test]
async fn test_get_room_events_paginated_forward_with_from() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pagef_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pagef:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = 1_000_000_i64;
    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$pf_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("msg {i}")}),
            state_key: None,
            origin_server_ts: base + i,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    // Forward from base+1 should return events with ts > base+1.
    let events = storage
        .get_room_events_paginated(&room_id, Some(base + 1), 10, "f")
        .await
        .expect("forward paginated should succeed");
    assert!(!events.is_empty());
    for e in &events {
        assert!(e.origin_server_ts > base + 1);
    }

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_events_paginated_forward_no_from() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pagefn_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pagefn:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    for i in 0..2 {
        let params = CreateEventParams {
            event_id: format!("$pfn_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("m {i}")}),
            state_key: None,
            origin_server_ts: current_timestamp_millis(),
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let events = storage
        .get_room_events_paginated(&room_id, None, 10, "f")
        .await
        .expect("forward paginated no from should succeed");
    assert!(events.len() >= 2);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_events_paginated_backward_with_from() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pageb_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pageb:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = 5_000_000_i64;
    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$pb_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("m {i}")}),
            state_key: None,
            origin_server_ts: base + i,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    // Backward from base+2 should return events with ts < base+2.
    let events = storage
        .get_room_events_paginated(&room_id, Some(base + 2), 10, "b")
        .await
        .expect("backward paginated should succeed");
    assert!(!events.is_empty());
    for e in &events {
        assert!(e.origin_server_ts < base + 2);
    }

    let _ = storage.delete_room_events(&room_id).await;
}

/// ISSUE-06: 同一毫秒内的多条事件在 /messages 翻页边界不得丢失或重复。
/// 旧实现 token 只有 `t{ts}` 且用严格不等号，同毫秒事件会被跳过；
/// 新的游标 API 以 (origin_server_ts, stream_ordering) 复合游标精确翻页。
#[tokio::test]
async fn test_paginated_cursor_same_millisecond_no_loss_no_dup() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pagems_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pagems:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    // 三条事件共享完全相同的 origin_server_ts
    let same_ts = current_timestamp_millis();
    let mut inserted_ids = Vec::new();
    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$pagems_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("same-ms {i}")}),
            state_key: None,
            origin_server_ts: same_ts,
            redacts: None,
        };
        let event = storage.create_event(params, None).await.unwrap();
        assert!(event.stream_ordering.is_some(), "stream_ordering must be assigned by the DB");
        inserted_ids.push(event.event_id.clone());
    }

    // 第一页：取最新 2 条
    let page1 =
        storage.get_room_events_paginated_cursor(&room_id, None, 2, "b").await.expect("cursor page1 should succeed");
    assert_eq!(page1.len(), 2, "page1 must contain 2 events");

    // 用页尾（最旧一条）的复合游标翻第二页
    let boundary = page1.last().expect("page1 non-empty");
    let cursor = (boundary.origin_server_ts, boundary.stream_ordering);
    let page2 = storage
        .get_room_events_paginated_cursor(&room_id, Some(cursor), 2, "b")
        .await
        .expect("cursor page2 should succeed");

    let mut seen: Vec<String> = page1.iter().chain(page2.iter()).map(|e| e.event_id.clone()).collect();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 3, "two pages must cover all 3 same-ms events without duplicates, got {seen:?}");
    for id in &inserted_ids {
        assert!(seen.contains(id), "event {id} must appear exactly once across pages");
    }

    // 前向翻页同样不得丢失
    let fwd1 = storage
        .get_room_events_paginated_cursor(&room_id, None, 2, "f")
        .await
        .expect("cursor fwd page1 should succeed");
    assert_eq!(fwd1.len(), 2);
    let fwd_boundary = fwd1.last().expect("fwd page1 non-empty");
    let fwd_cursor = (fwd_boundary.origin_server_ts, fwd_boundary.stream_ordering);
    let fwd2 = storage
        .get_room_events_paginated_cursor(&room_id, Some(fwd_cursor), 2, "f")
        .await
        .expect("cursor fwd page2 should succeed");
    let mut fwd_seen: Vec<String> = fwd1.iter().chain(fwd2.iter()).map(|e| e.event_id.clone()).collect();
    fwd_seen.sort();
    fwd_seen.dedup();
    assert_eq!(fwd_seen.len(), 3, "forward pages must cover all 3 same-ms events without duplicates");

    // legacy 语义保持：stream 为 None 时退化为旧的严格时间戳比较
    let legacy = storage
        .get_room_events_paginated_cursor(&room_id, Some((same_ts, None)), 10, "b")
        .await
        .expect("legacy cursor should succeed");
    assert!(legacy.is_empty(), "legacy (ts-only) backward cursor keeps strict < ts semantics");

    let _ = storage.delete_room_events(&room_id).await;
}

// --- timestamp lookups ---

#[tokio::test]
async fn test_find_event_by_timestamp_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!tsfind_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$tsfind_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@tsfinder:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let ts = 2_000_000_i64;
    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "ts"}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let found = storage.find_event_by_timestamp(&room_id, ts).await.expect("find_event_by_timestamp should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap()["event_id"], event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_find_event_by_timestamp_none() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let result = storage
        .find_event_by_timestamp("!nonexistent:example.com", 1_000_000)
        .await
        .expect("find_event_by_timestamp should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_find_event_id_by_timestamp_forward() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!tsfwd_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$tsfwd_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@tsfwd:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let ts = 3_000_000_i64;
    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "fwd"}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    // Forward from ts-1 should find the event at ts.
    let found = storage
        .find_event_id_by_timestamp(&room_id, ts - 1, true)
        .await
        .expect("find_event_id_by_timestamp forward should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().0, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_find_event_id_by_timestamp_backward() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!tsbwd_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$tsbwd_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@tsbwd:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let ts = 4_000_000_i64;
    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "bwd"}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    // Backward from ts+1 should find the event at ts.
    let found = storage
        .find_event_id_by_timestamp(&room_id, ts + 1, false)
        .await
        .expect("find_event_id_by_timestamp backward should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().0, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

// --- type / sender filters ---

#[tokio::test]
async fn test_get_room_events_by_type_filters() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!type_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@typer:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let mk = |eid: &str, et: &str| CreateEventParams {
        event_id: eid.to_string(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: et.to_string(),
        content: serde_json::json!({}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage
        .create_event(mk(&format!("$t1_{}:example.com", uuid::Uuid::new_v4()), "m.room.message"), None)
        .await
        .unwrap();
    storage
        .create_event(mk(&format!("$t2_{}:example.com", uuid::Uuid::new_v4()), "m.room.member"), None)
        .await
        .unwrap();

    let messages = storage
        .get_room_events_by_type(&room_id, "m.room.message", 10, 0)
        .await
        .expect("get_room_events_by_type should succeed");
    assert!(messages.iter().all(|e| e.event_type == "m.room.message"));

    let members = storage
        .get_room_events_by_type(&room_id, "m.room.member", 10, 0)
        .await
        .expect("get_room_events_by_type member should succeed");
    assert!(members.iter().all(|e| e.event_type == "m.room.member"));

    let _ = storage.delete_room_events(&room_id).await;
}

/// PERF-08 gate: `offset` is applied in SQL, so a deep page costs one query that
/// returns only `limit` rows instead of reading every skipped row into memory and
/// slicing there.
#[tokio::test]
async fn test_get_room_events_by_type_applies_offset_in_sql() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!type_offset_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@typer:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base_ts = current_timestamp_millis() - 10_000;
    let mut event_ids = Vec::new();
    for index in 0..5i64 {
        let event_id = format!("$off{index}_{}:example.com", uuid::Uuid::new_v4());
        storage
            .create_event(
                CreateEventParams {
                    event_id: event_id.clone(),
                    room_id: room_id.clone(),
                    user_id: user_id.to_string(),
                    event_type: "m.room.encrypted".to_string(),
                    content: serde_json::json!({ "index": index }),
                    state_key: None,
                    origin_server_ts: base_ts + index,
                    redacts: None,
                },
                None,
            )
            .await
            .unwrap();
        event_ids.push(event_id);
    }

    // Newest first: index 4, 3, 2, 1, 0 — so offset 2 / limit 2 is indexes 2 and 1.
    let page = storage
        .get_room_events_by_type(&room_id, "m.room.encrypted", 2, 2)
        .await
        .expect("get_room_events_by_type should succeed");
    let page_ids: Vec<&str> = page.iter().map(|event| event.event_id.as_str()).collect();
    assert_eq!(page_ids, vec![event_ids[2].as_str(), event_ids[1].as_str()]);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_sender_events_filters() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!sender_{}:example.com", uuid::Uuid::new_v4());
    let user_id = format!("@sender_{}:example.com", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    let params = CreateEventParams {
        event_id: format!("$send_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.clone(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "from sender"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let events = storage.get_sender_events(&user_id, 10).await.expect("get_sender_events should succeed");
    assert!(events.iter().all(|e| e.user_id == user_id));

    let _ = storage.delete_room_events(&room_id).await;
}

// --- report score updates ---

#[tokio::test]
async fn test_update_event_report_score_by_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!rscore_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$rscore_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@reporter2:example.com";

    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "report me"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let report_id = storage
        .report_event(&event_id, &room_id, user_id, user_id, Some("bad"), -10)
        .await
        .expect("report_event should succeed");

    storage.update_event_report_score(report_id, -100).await.expect("update_event_report_score should succeed");

    let reports = storage.get_event_report(&event_id).await.unwrap();
    let updated = reports.iter().find(|r| r.id == report_id).expect("report should exist");
    assert_eq!(updated.score, -100);

    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_update_event_report_score_by_event() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!rscoreev_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$rscoreev_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@reporter3:example.com";

    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "report me by event"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    storage.report_event(&event_id, &room_id, user_id, user_id, Some("bad"), 0).await.unwrap();
    storage
        .update_event_report_score_by_event(&event_id, -42)
        .await
        .expect("update_event_report_score_by_event should succeed");

    let reports = storage.get_event_report(&event_id).await.unwrap();
    assert!(reports.iter().all(|r| r.score == -42));

    let _ = sqlx::query("DELETE FROM event_reports WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}

// --- power levels / context / search / latest ---

#[tokio::test]
async fn test_upsert_power_levels_event_insert_and_update() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pl_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$pl_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@power:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let content = serde_json::json!({"ban": 50, "kick": 50});
    storage
        .upsert_power_levels_event(&event_id, &room_id, user_id, content.clone(), 1_000, user_id)
        .await
        .expect("upsert_power_levels_event insert should succeed");

    // Upsert again to update content.
    let new_content = serde_json::json!({"ban": 75});
    storage
        .upsert_power_levels_event(&event_id, &room_id, user_id, new_content.clone(), 2_000, user_id)
        .await
        .expect("upsert_power_levels_event update should succeed");

    let event = storage.get_event(&event_id).await.unwrap().expect("power_levels event should exist");
    assert_eq!(event.event_type, "m.room.power_levels");
    assert_eq!(event.content, new_content);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_events_before_context() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!ctxb_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@ctxb:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = 6_000_000_i64;
    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$ctxb_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("ctx {i}")}),
            state_key: None,
            origin_server_ts: base + i,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let before = storage
        .get_events_before_context(&room_id, base + 2, 10)
        .await
        .expect("get_events_before_context should succeed");
    assert!(!before.is_empty());
    assert!(before.iter().all(|e| e["origin_server_ts"].as_i64().unwrap_or(0) < base + 2));

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_events_after_context() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!ctxa_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@ctxa:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = 7_000_000_i64;
    for i in 0..3 {
        let params = CreateEventParams {
            event_id: format!("$ctxa_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("ctxa {i}")}),
            state_key: None,
            origin_server_ts: base + i,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let after =
        storage.get_events_after_context(&room_id, base, 10).await.expect("get_events_after_context should succeed");
    assert!(!after.is_empty());
    assert!(after.iter().all(|e| e["origin_server_ts"].as_i64().unwrap_or(0) > base));

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_search_room_messages_admin_matches() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!adminsearch_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@adminsearch:example.com";
    let needle = format!("uniqueneedle_{}", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: format!("$as_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": needle.clone()}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let pattern = format!("%{}%", needle.to_lowercase());
    let results = storage
        .search_room_messages_admin(&room_id, &pattern, 10, None, None)
        .await
        .expect("search_room_messages_admin should succeed");
    assert!(!results.is_empty());

    let _ = storage.delete_room_events(&room_id).await;
}

/// `start_date` / `end_date`（管理端 `POST …/rooms/{room_id}/search`）此前被
/// `deny_unknown_fields` 接受却从未参与查询；本测试锁定时间窗真的生效。
#[tokio::test]
async fn test_search_room_messages_admin_date_window() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!adminsearchwin_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@adminsearchwin:example.com";
    let needle = format!("windowneedle_{}", uuid::Uuid::new_v4());

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = current_timestamp_millis() - 10_000;
    for offset in [0_i64, 1_000, 2_000] {
        let params = CreateEventParams {
            event_id: format!("$asw_{}_{}:example.com", offset, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": needle.clone()}),
            state_key: None,
            origin_server_ts: base + offset,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let pattern = format!("%{}%", needle.to_lowercase());

    let unbounded =
        storage.search_room_messages_admin(&room_id, &pattern, 10, None, None).await.expect("unbounded search");
    assert_eq!(unbounded.len(), 3, "未传时间窗时必须返回全部命中");

    let windowed = storage
        .search_room_messages_admin(&room_id, &pattern, 10, Some(base + 1_000), Some(base + 2_000))
        .await
        .expect("windowed search");
    assert_eq!(windowed.len(), 2, "start_date / end_date 必须按 origin_server_ts 过滤");

    let before_window = storage
        .search_room_messages_admin(&room_id, &pattern, 10, None, Some(base - 1))
        .await
        .expect("end-only search");
    assert!(before_window.is_empty(), "end_date 早于全部事件时必须过滤掉全部命中");

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_latest_event_ids_in_room() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!latest_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@latest:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let base = 8_000_000_i64;
    let last_id = format!("$last_{}:example.com", uuid::Uuid::new_v4());
    for i in 0..3 {
        let eid = if i == 2 { last_id.clone() } else { format!("$l_{}_{}:example.com", i, uuid::Uuid::new_v4()) };
        let params = CreateEventParams {
            event_id: eid,
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": "latest"}),
            state_key: None,
            origin_server_ts: base + i,
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let ids =
        storage.get_latest_event_ids_in_room(&room_id, 1).await.expect("get_latest_event_ids_in_room should succeed");
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0], last_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_events_paginated_with_filter_no_filter() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!filt_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@filt:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    for i in 0..2 {
        let params = CreateEventParams {
            event_id: format!("$filt_{}_{}:example.com", i, uuid::Uuid::new_v4()),
            room_id: room_id.clone(),
            user_id: user_id.to_string(),
            event_type: "m.room.message".to_string(),
            content: serde_json::json!({"body": format!("f {i}")}),
            state_key: None,
            origin_server_ts: current_timestamp_millis(),
            redacts: None,
        };
        storage.create_event(params, None).await.unwrap();
    }

    let events = storage
        .get_room_events_paginated_with_filter(&room_id, None, None, 10, None)
        .await
        .expect("get_room_events_paginated_with_filter should succeed");
    assert!(events.len() >= 2);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_create_event_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!createev_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$createev_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@creator:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.create".to_string(),
        content: serde_json::json!({"creator": user_id}),
        state_key: Some("".to_string()),
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let found = storage.get_room_create_event(&room_id).await.expect("get_room_create_event should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().event_id, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_search_room_postgres_messages_matches() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pgfts_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pgfts:example.com";
    let term = format!("zxcvunique_{}", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: format!("$pgfts_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": term.clone()}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let results = storage
        .search_room_postgres_messages(&room_id, &term, 10)
        .await
        .expect("search_room_postgres_messages should succeed");
    assert!(results.iter().any(|e| e.event_type == "m.room.message"));

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_search_joined_room_events_empty_joined() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let results = storage
        .search_joined_room_events(&[], "%anything%", None, None, None, None, None, 10)
        .await
        .expect("search_joined_room_events with empty joined should succeed");
    assert!(results.is_empty());
}

#[tokio::test]
async fn test_search_joined_room_events_matches() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!jrsearch_{}:example.com", uuid::Uuid::new_v4());
    let user_id = format!("@jrsearch_{}:example.com", uuid::Uuid::new_v4());
    let needle = format!("jrneedle_{}", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    let params = CreateEventParams {
        event_id: format!("$jr_{}:example.com", uuid::Uuid::new_v4()),
        room_id: room_id.clone(),
        user_id: user_id.clone(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": needle.clone()}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let pattern = format!("%{}%", needle.to_lowercase());
    let results = storage
        .search_joined_room_events(std::slice::from_ref(&room_id), &pattern, None, None, None, None, None, 10)
        .await
        .expect("search_joined_room_events should succeed");
    assert!(!results.is_empty());

    let _ = storage.delete_room_events(&room_id).await;
}

// --- P1-7: notification count bloat after purge_history ---

/// Helper: insert a remote-origin event from `sender` at `ts`.
async fn insert_remote_event(
    pool: &Pool<Postgres>,
    event_id: &str,
    room_id: &str,
    sender: &str,
    ts: i64,
    origin: &str,
) {
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, state_key, origin_server_ts, is_redacted, origin)
           VALUES ($1, $2, $3, $3, 'm.room.message', $4, NULL, $5, false, $6)"#,
    )
    .bind(event_id)
    .bind(room_id)
    .bind(sender)
    .bind(serde_json::json!({"body": "msg"}))
    .bind(ts)
    .bind(origin)
    .execute(pool)
    .await
    .expect("insert event should succeed");
}

/// P1-7 RED test: After `purge_history` deletes the event referenced by
/// `read_markers.event_id`, `get_unread_counts` must NOT bloat.
///
/// Scenario:
/// - e1_local  @ ts=1000  (origin='self', sender=@other) — survives purge
/// - e2_remote @ ts=2000  (origin='remote', sender=@other) — MARKER event, purged
/// - e3_remote @ ts=3000  (origin='remote', sender=@other) — unread, survives purge
/// - Reader @me sets read marker to e2 → e3 is the only unread (count=1)
/// - Purge before ts=2500 → deletes e2_remote (marker). e1_local + e3_remote remain.
/// - Expected: count still 1 (only e3; e1_local was already read before marker e2)
/// - BUG (current): last_read_ts=0 because e2 is gone, so e1_local (ts=1000 > 0)
///   is counted as unread → count=2 (bloat)
#[tokio::test]
async fn test_p1_7_unread_count_not_bloated_after_purge_history() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_storage = crate::room::RoomStorage::new(&pool);

    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!p17_{}:example.com", suffix);
    let reader = format!("@p17me_{}:example.com", suffix);
    let other = format!("@p17other_{}:example.com", suffix);
    let e1_id = format!("$p17_e1_{}:example.com", suffix);
    let e2_id = format!("$p17_e2_{}:remote.example.com", suffix);
    let e3_id = format!("$p17_e3_{}:remote.example.com", suffix);

    // Cleanup
    let _ = sqlx::query("DELETE FROM read_markers WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &reader).await;
    join_room(&pool, &room_id, &reader).await;
    ensure_test_user(&pool, &other).await;

    // e1: LOCAL event from @other (origin='self', survives purge)
    insert_remote_event(&pool, &e1_id, &room_id, &other, 1_000_000, "self").await;
    // e2: REMOTE event from @other (origin='remote', will be purged) — MARKER
    insert_remote_event(&pool, &e2_id, &room_id, &other, 1_000_001, "remote.example.com").await;
    // e3: REMOTE event from @other (origin='remote', after cutoff, survives)
    insert_remote_event(&pool, &e3_id, &room_id, &other, 1_000_002, "remote.example.com").await;

    // Reader @me sets read marker to e2 (read up to e2; e3 is unread)
    room_storage.update_read_marker(&room_id, &reader, &e2_id).await.expect("update_read_marker should succeed");

    // Baseline: only e3 is unread (e1 is before marker e2)
    let baseline =
        storage.get_unread_counts(&room_id, &reader, 0).await.expect("baseline get_unread_counts should succeed");
    assert_eq!(baseline.notification_count, 1, "baseline: only e3 should be unread (e1 is before marker e2)");

    // Purge history before ts=1_000_002 → deletes e2 (ts=1_000_001 < cutoff, origin=remote)
    // e1 survives (origin='self'), e3 survives (ts=1_000_002 is NOT < cutoff)
    let purge_cutoff = 1_000_002;
    let deleted = storage
        .delete_remote_events_before(&room_id, purge_cutoff, false)
        .await
        .expect("delete_remote_events_before should succeed");
    assert_eq!(deleted, 1, "purge should delete exactly 1 remote event (e2, the marker)");

    // Verify e2 is gone and e1/e3 remain
    assert!(storage.get_event(&e2_id).await.unwrap().is_none(), "e2 (marker) should be purged");
    assert!(storage.get_event(&e1_id).await.unwrap().is_some(), "e1 (local) should survive purge");
    assert!(storage.get_event(&e3_id).await.unwrap().is_some(), "e3 (after cutoff) should survive purge");

    // P1-7 assertion: count must still be 1 (only e3), NOT 2 (e1+e3)
    let after_purge =
        storage.get_unread_counts(&room_id, &reader, 0).await.expect("post-purge get_unread_counts should succeed");
    assert_eq!(
        after_purge.notification_count, 1,
        "P1-7: after purge_history deletes the marker event, unread count must NOT bloat. \
         Expected 1 (only e3), got {}. e1_local was already read before marker e2 and must not be recounted.",
        after_purge.notification_count
    );

    // Cleanup
    let _ = sqlx::query("DELETE FROM read_markers WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}

/// B8：`create_event_with_graph` 的 `tx=None` 分支必须原子。
///
/// 注入手段：`fk_event_edges_prev` 外键拒绝不存在的 `prev_event_id`
/// （migrations/00000000_unified_schema_v12.sql:5161-5168）。修复前 events 行先以
/// autocommit 落库、随后 edges 插入失败 ⇒ 留下孤立事件行；修复后整笔回滚。
#[tokio::test]
async fn create_event_with_graph_rolls_back_event_when_edges_insert_fails() {
    let (_guard, pool) = test_pool().await;
    let room_id = "!dag_rollback:example.com";
    ensure_test_room(&pool, room_id).await;
    let storage = EventStorage::new(&pool, test_server_name());

    // 对照组：无 prev_events 时该路径必须成功。否则"失败后没有残留"可能只是第一个
    // INSERT 就失败了，测试会假绿。
    let control = CreateEventParams {
        event_id: "$dag_control:example.com".to_string(),
        room_id: room_id.to_string(),
        user_id: "@test:example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "body": "control" }),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event_with_graph(control, &[], &[], 0, None).await.expect("control insert must succeed");

    let params = CreateEventParams {
        event_id: "$dag_rollback:example.com".to_string(),
        room_id: room_id.to_string(),
        user_id: "@test:example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "body": "hello" }),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    let result =
        storage.create_event_with_graph(params, &["$missing_prev:example.com".to_string()], &[], 1, None).await;
    assert!(result.is_err(), "event_edges 外键失败必须让整笔写入失败");

    // 用既有 reader 断言行不存在：不新增动态 SQL 调用点（SQLx 棘轮会把
    // `#[cfg(test)]` 内联模块里的 `sqlx::query_scalar` 计入 dynamic）。
    let persisted = storage.get_event("$dag_rollback:example.com").await.expect("get_event");
    assert!(persisted.is_none(), "events 行不得在 event_edges 失败后残留（半写窗口）");
}

/// B8 的第三条同型路径：`create_event_with_pdu` 修好"写边"之后，`tx=None` 分支
/// 同样必须把 `events` 行与 `event_edges` 放进**同一个**本地事务。
/// 注入手段与断言与上面两条用例完全对齐：不存在的 `prev_event_id` 触发
/// `fk_event_edges_prev`，修复后整笔回滚（否则又是一次"事件行落了、边没落"）。
#[tokio::test]
async fn create_event_with_pdu_rolls_back_event_when_edges_insert_fails() {
    let (_guard, pool) = test_pool().await;
    let room_id = "!pdu_rollback:example.com";
    ensure_test_room(&pool, room_id).await;
    let storage = EventStorage::new(&pool, test_server_name());

    // 对照组：无 prev_events 时该路径必须成功；否则"失败后无残留"可能只是第一个
    // INSERT 就失败了，测试会假绿。
    let control = CreateEventParams {
        event_id: "$pdu_control:example.com".to_string(),
        room_id: room_id.to_string(),
        user_id: "@test:example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "body": "control" }),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage
        .create_event_with_pdu(
            control,
            PduGraphFields { depth: Some(1), prev_events: Some(vec![]), auth_events: Some(vec![]) },
            None,
        )
        .await
        .expect("control insert must succeed");

    let params = CreateEventParams {
        event_id: "$pdu_rollback:example.com".to_string(),
        room_id: room_id.to_string(),
        user_id: "@test:example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "body": "hello" }),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    let result = storage
        .create_event_with_pdu(
            params,
            PduGraphFields {
                depth: Some(2),
                prev_events: Some(vec!["$missing_prev:example.com".to_string()]),
                auth_events: Some(vec![]),
            },
            None,
        )
        .await;
    assert!(result.is_err(), "event_edges 外键失败必须让整笔写入失败");

    let persisted = storage.get_event("$pdu_rollback:example.com").await.expect("get_event");
    assert!(persisted.is_none(), "events 行不得在 event_edges 失败后残留（半写窗口）");
}

/// B11：`/search` 在客户端未显式传 `filter.types` 时，默认必须覆盖房间名与主题，
/// 而不是硬编码只搜 `m.room.message`（上游 v1.161 #20119 的同类修复）。
#[tokio::test]
async fn test_search_joined_room_events_default_types_include_name_and_topic() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!nametopic_{}:example.com", uuid::Uuid::new_v4());
    let user_id = format!("@nametopic_{}:example.com", uuid::Uuid::new_v4());
    let needle = format!("ztopic{}", uuid::Uuid::new_v4().simple());

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    for (event_type, content) in [
        ("m.room.name", serde_json::json!({ "name": needle.clone() })),
        ("m.room.topic", serde_json::json!({ "topic": needle.clone() })),
    ] {
        let params = CreateEventParams {
            event_id: format!("$nametopic_{}:example.com", uuid::Uuid::new_v4().simple()),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            event_type: event_type.to_string(),
            content,
            state_key: Some(String::new()),
            origin_server_ts: current_timestamp_millis(),
            redacts: None,
        };
        storage.create_event(params, None).await.expect("insert name/topic event");
    }

    let pattern = format!("%{}%", needle.to_lowercase());
    let results = storage
        .search_joined_room_events(std::slice::from_ref(&room_id), &pattern, None, None, None, None, None, 10)
        .await
        .expect("search_joined_room_events should succeed");
    assert_eq!(results.len(), 2, "默认搜索必须同时覆盖 m.room.name 与 m.room.topic，实际 {} 条", results.len());

    let _ = storage.delete_room_events(&room_id).await;
}

// ─────────────────────────────────────────────────────────────────────────
// soft_failed 消费者读路径回归（v1.4 P0-3）
// ─────────────────────────────────────────────────────────────────────────
//
// `mark_event_soft_failed` 只负责"写"标记（`UPDATE events SET soft_failed = TRUE`），
// 败方事件行**仍然留在 events 表里**；因此每一条面向客户端的读取路径都必须
// 主动带上 `soft_failed = FALSE`。任何漏网的读取方法都会让客户端看到重复事件，
// 并使 Phase 2 B9 的"标记失败即 soft-fail 已提交事件"补偿形同虚设。
//
// 本用例是**行为回归**（不是 SQL 文本断言）：写入一条 winner（FALSE）与一条
// loser（TRUE），逐一调用客户端可见的读取方法，断言 loser 的 event_id 从不出现。
//
// Red→Green：修复前 `get_room_events_paginated_cursor` 的带游标分支、
// `get_room_events_after_stream_ordering`、`get_room_events_batch_inner`
//（即 `/sync`）、`has_room_events_since`、`find_event_*_by_timestamp`、
// 四个 `search_*`、`get_unread_counts*`
// 都会把 loser 返回给调用方。

/// 直接插入一行 `events`（绕过 `create_event` 的 DAG/签名校验），
/// 便于构造"同一 (user, room, txn) 去重竞争"的 winner/loser 两个事件行。
// reason: `insert_soft_fail_event_row` 是测试夹具：逐列构造数据行/对齐 trait 方法签名，打包只会增加无谓间接
#[allow(clippy::too_many_arguments)]
async fn insert_soft_fail_event_row(
    pool: &Pool<Postgres>,
    room_id: &str,
    event_id: &str,
    sender: &str,
    content: serde_json::Value,
    origin_server_ts: i64,
    stream_ordering: i64,
    soft_failed: bool,
) {
    sqlx::query(
        r"
        INSERT INTO events (event_id, room_id, sender, user_id, event_type, content,
                            origin_server_ts, stream_ordering, is_redacted, soft_failed)
        VALUES ($1, $2, $3, $3, 'm.room.message', $4, $5, $6, false, $7)
        ",
    )
    .bind(event_id)
    .bind(room_id)
    .bind(sender)
    .bind(content)
    .bind(origin_server_ts)
    .bind(stream_ordering)
    .bind(soft_failed)
    .execute(pool)
    .await
    .expect("insert soft-fail fixture event row");
}

#[tokio::test]
async fn test_soft_failed_events_hidden_from_all_consumer_read_paths() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!softfail_{suffix}:example.com");
    let sender_id = format!("@softfail_sender_{suffix}:example.com");
    let reader_id = format!("@softfail_reader_{suffix}:example.com");
    let winner_id = format!("$softfail_win_{suffix}:example.com");
    let loser_id = format!("$softfail_lose_{suffix}:example.com");
    let needle = format!("softfailneedle{}", suffix.to_lowercase());
    let base_ts = current_timestamp_millis();
    // winner 在 (ts, stream) 上都早于 loser，两个游标分支都能命中 loser。
    let winner_stream = 900_001_i64;
    let loser_stream = 900_002_i64;

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &sender_id).await;
    ensure_test_user(&pool, &reader_id).await;
    join_room(&pool, &room_id, &reader_id).await;

    // `get_unread_counts*` 需要 `read_markers` 的 LEFT JOIN 有一行可连接，
    // 否则 last_read CTE 为空、计数恒为 0，断言将失去区分度。
    //
    // `event_id` 故意指向一个不存在的 id：`last_read_ts` 取
    // `COALESCE(MAX(e.origin_server_ts), MAX(rm.origin_server_ts), 0)`，
    // 若指向 winner 就会把水位线抬到 winner 的 ts，窗口里只剩 loser，
    // 计数在过滤前后都可能是 0（断言失去区分度）。指向不存在的 id 才能让
    // 水位线落到 `rm` 的 0，两个事件都在窗口内。
    let marker_event_id = format!("$softfail_marker_absent_{suffix}:example.com");
    sqlx::query(
        r"
        INSERT INTO read_markers (room_id, user_id, event_id, marker_type, created_ts, updated_ts, origin_server_ts)
        VALUES ($1, $2, $3, 'm.read', $4, $4, 0)
        ON CONFLICT (room_id, user_id, marker_type) DO NOTHING
        ",
    )
    .bind(&room_id)
    .bind(&reader_id)
    .bind(&marker_event_id)
    .bind(base_ts)
    .execute(&*pool)
    .await
    .expect("insert read marker");

    // `search_postgres_messages` 通过 room_memberships 过滤"已加入的房间"。
    sqlx::query(
        r"
        INSERT INTO room_memberships (room_id, user_id, membership, updated_ts)
        VALUES ($1, $2, 'join', $3)
        ON CONFLICT (room_id, user_id) DO NOTHING
        ",
    )
    .bind(&room_id)
    .bind(&reader_id)
    .bind(base_ts)
    .execute(&*pool)
    .await
    .expect("insert reader membership");

    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &winner_id,
        &sender_id,
        serde_json::json!({ "body": format!("{needle} winner"), "msgtype": "m.text" }),
        base_ts,
        winner_stream,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &loser_id,
        &sender_id,
        serde_json::json!({ "body": format!("{needle} loser"), "msgtype": "m.text" }),
        base_ts + 1,
        loser_stream,
        true,
    )
    .await;

    // 前置断言：loser 确实存在于表中（soft-fail 不是物理删除），
    // 否则后面的"读不到"可能是删除而不是过滤造成的假绿。
    let loser_row: (bool,) = sqlx::query_as("SELECT soft_failed FROM events WHERE event_id = $1")
        .bind(&loser_id)
        .fetch_one(&*pool)
        .await
        .expect("loser row must still exist");
    assert!(loser_row.0, "precondition: loser row must exist with soft_failed = TRUE");

    let assert_hidden = |label: &str, ids: Vec<String>| {
        assert!(
            !ids.iter().any(|id| id == &loser_id),
            "{label}: soft-failed loser must not be returned to clients (got {ids:?})"
        );
        assert!(
            ids.iter().any(|id| id == &winner_id),
            "{label}: the non-soft-failed winner must still be returned (got {ids:?})"
        );
    };

    // 1) /messages 时间线：无游标 + 两个复合游标分支。
    let page_back =
        storage.get_room_events_paginated(&room_id, None, 10, "b").await.expect("get_room_events_paginated");
    assert_hidden("get_room_events_paginated(b, none)", page_back.iter().map(|e| e.event_id.clone()).collect());

    let cursor_back = storage
        .get_room_events_paginated_cursor(&room_id, Some((base_ts + 5, Some(loser_stream + 1))), 10, "b")
        .await
        .expect("get_room_events_paginated_cursor(b, cursor)");
    assert_hidden(
        "get_room_events_paginated_cursor(b, cursor)",
        cursor_back.iter().map(|e| e.event_id.clone()).collect(),
    );

    let cursor_fwd = storage
        .get_room_events_paginated_cursor(&room_id, Some((base_ts - 5, Some(winner_stream - 1))), 10, "f")
        .await
        .expect("get_room_events_paginated_cursor(f, cursor)");
    assert_hidden(
        "get_room_events_paginated_cursor(f, cursor)",
        cursor_fwd.iter().map(|e| e.event_id.clone()).collect(),
    );

    // 2) /context 前后窗口。
    let ctx_before =
        storage.get_events_before_context(&room_id, base_ts + 5, 10).await.expect("get_events_before_context");
    let ids: Vec<String> = ctx_before.iter().filter_map(|v| v.get("event_id")?.as_str().map(str::to_string)).collect();
    assert_hidden("get_events_before_context", ids);

    let ctx_after =
        storage.get_events_after_context(&room_id, base_ts - 5, 10).await.expect("get_events_after_context");
    let ids: Vec<String> = ctx_after.iter().filter_map(|v| v.get("event_id")?.as_str().map(str::to_string)).collect();
    assert_hidden("get_events_after_context", ids);

    // 3) sliding sync 增量时间线。
    let after = storage
        .get_room_events_after_stream_ordering(&room_id, winner_stream, 10)
        .await
        .expect("get_room_events_after_stream_ordering");
    let ids: Vec<String> = after.iter().map(|e| e.event_id.clone()).collect();
    assert!(
        !ids.iter().any(|id| id == &loser_id),
        "get_room_events_after_stream_ordering: loser must be hidden (got {ids:?})"
    );

    // 4) /sync 房间时间线（两种 since 维度）与"是否有新事件"判定。
    for (label, since) in [
        ("batch_since(stream)", SinceFilter::StreamOrdering(winner_stream - 1)),
        ("batch_since(ts)", SinceFilter::OriginServerTs(base_ts - 1)),
    ] {
        let batch = storage
            .get_room_events_batch_since(std::slice::from_ref(&room_id), since, 10)
            .await
            .expect("get_room_events_batch_since");
        let ids: Vec<String> =
            batch.get(&room_id).map(|events| events.iter().map(|e| e.event_id.clone()).collect()).unwrap_or_default();
        assert_hidden(label, ids);
    }

    // winner 之后的唯一事件是 loser ⇒ 过滤后必须报告"没有新事件"。
    let has_after_winner = storage
        .has_room_events_since(std::slice::from_ref(&room_id), winner_stream)
        .await
        .expect("has_room_events_since");
    assert!(!has_after_winner, "has_room_events_since: a soft-failed-only tail must not mark the room as updated");

    // 5) MSC3030 timestamp_to_event。
    let (ts_event_id, _) = storage
        .find_event_id_by_timestamp(&room_id, base_ts + 1, false)
        .await
        .expect("find_event_id_by_timestamp")
        .expect("an event must be found");
    assert_eq!(
        ts_event_id, winner_id,
        "find_event_id_by_timestamp: must skip the soft-failed newer event and return the winner"
    );
    let ts_event = storage
        .find_event_by_timestamp(&room_id, base_ts + 1)
        .await
        .expect("find_event_by_timestamp")
        .expect("an event must be found");
    let body = ts_event.get("body").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    assert!(
        body.contains("winner"),
        "find_event_by_timestamp: must resolve to the winner, not the soft-failed loser (body={body:?})"
    );

    // 6) 搜索：四种生产搜索路径。
    let like_pattern = format!("%{needle}%");
    let joined = storage
        .search_joined_room_events(std::slice::from_ref(&room_id), &like_pattern, None, None, None, None, None, 10)
        .await
        .expect("search_joined_room_events");
    assert_hidden("search_joined_room_events", joined.iter().map(|row| row.0.clone()).collect());

    let admin = storage
        .search_room_messages_admin(&room_id, &like_pattern, 10, None, None)
        .await
        .expect("search_room_messages_admin");
    let ids: Vec<String> = admin.iter().filter_map(|v| v.get("event_id")?.as_str().map(str::to_string)).collect();
    assert_hidden("search_room_messages_admin", ids);

    let room_fts =
        storage.search_room_postgres_messages(&room_id, &needle, 10).await.expect("search_room_postgres_messages");
    assert_hidden("search_room_postgres_messages", room_fts.iter().map(|e| e.event_id.clone()).collect());

    let user_fts = storage
        .search_postgres_messages(&reader_id, &needle, None, None, None, 10)
        .await
        .expect("search_postgres_messages");
    assert_hidden("search_postgres_messages", user_fts.iter().map(|row| row.0.clone()).collect());

    // 7) 未读计数与消息计数。
    let unread = storage.get_unread_counts(&room_id, &reader_id, 0).await.expect("get_unread_counts");
    assert_eq!(
        unread.notification_count, 1,
        "get_unread_counts: the soft-failed loser must not inflate the notification count"
    );

    let unread_batch =
        storage.get_unread_counts_batch(&[(room_id.clone(), 0)], &reader_id).await.expect("get_unread_counts_batch");
    let batch_row = unread_batch.first().expect("one unread row per requested room");
    assert_eq!(
        batch_row.notification_count, 1,
        "get_unread_counts_batch: the soft-failed loser must not inflate the notification count"
    );
}

// ---------------------------------------------------------------------------
// C38-0：C38 转换前补齐"零覆盖"路径
//
// 背景：`event/basic.rs` / `event/redaction.rs` / `event/batch.rs` 三个文件本身没有测试，
// 它们的 DB 往返集中在本文件里。C38 要转换的 25 处里，有 6 个方法在本文件中**零引用**
// （`find_event_ids_for_redaction` 的 4 个时间窗分支 + `get_max_stream_ordering` /
// `get_max_origin_server_ts_for_room` / `check_room_has_encryption` /
// `get_pending_room_events` / `count_room_events_by_status`）—— 直接转换会重演 D-15.6
// （宏只证明"能 describe"，证不了"行为没变"）。本段先把这 6 条路径补齐。
// ---------------------------------------------------------------------------

/// 插入一条最小 `events` 行（未列出的列走 schema 默认值）。
// reason: `seed_event_row` 是测试夹具：逐列构造数据行/对齐 trait 方法签名，打包只会增加无谓间接
#[allow(clippy::too_many_arguments)]
async fn seed_event_row(
    pool: &Pool<Postgres>,
    room_id: &str,
    event_id: &str,
    event_type: &str,
    ts: i64,
    state_key: Option<&str>,
    is_redacted: bool,
    status: Option<&str>,
    stream_ordering: Option<i64>,
) {
    sqlx::query(
        r"
        INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, state_key,
                           origin_server_ts, is_redacted, status, stream_ordering)
        VALUES ($1, $2, '@sender:example.com', '@sender:example.com', $3, '{}'::jsonb, $4, $5, $6, $7, $8)
        ",
    )
    .bind(event_id)
    .bind(room_id)
    .bind(event_type)
    .bind(state_key)
    .bind(ts)
    .bind(is_redacted)
    .bind(status)
    .bind(stream_ordering)
    .execute(pool)
    .await
    .expect("seed events row");
}

/// `find_event_ids_for_redaction` 的**四个时间窗分支**各走一遍：排除 `m.room.create`
/// （否则撤销房间创建事件会毁掉房间）与已撤销事件；`before`/`after` 半开区间按
/// `origin_server_ts` 过滤；`limit` 生效；结果按 ts 升序。
#[tokio::test]
async fn test_find_event_ids_for_redaction_covers_all_time_window_branches() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!c380_redact_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;

    seed_event_row(&pool, &room_id, "$c380_create:example.com", "m.room.create", 500, Some(""), false, None, Some(1))
        .await;
    seed_event_row(&pool, &room_id, "$c380_ev1000:example.com", "m.room.message", 1000, None, false, None, Some(2))
        .await;
    seed_event_row(&pool, &room_id, "$c380_ev2000:example.com", "m.room.message", 2000, None, false, None, Some(3))
        .await;
    // 已撤销：任何分支都不得返回。
    seed_event_row(
        &pool,
        &room_id,
        "$c380_ev2500_redacted:example.com",
        "m.room.message",
        2500,
        None,
        true,
        None,
        Some(4),
    )
    .await;
    seed_event_row(&pool, &room_id, "$c380_ev3000:example.com", "m.room.message", 3000, None, false, None, Some(5))
        .await;

    let all = storage.find_event_ids_for_redaction(&room_id, None, None, 10).await.expect("(None, None) branch");
    assert_eq!(
        all,
        vec!["$c380_ev1000:example.com", "$c380_ev2000:example.com", "$c380_ev3000:example.com"],
        "排除 create 与已撤销，按 ts 升序"
    );

    let before_only =
        storage.find_event_ids_for_redaction(&room_id, Some(3000), None, 10).await.expect("(Some, None) branch");
    assert_eq!(before_only, vec!["$c380_ev1000:example.com", "$c380_ev2000:example.com"], "before 是严格小于");

    let after_only =
        storage.find_event_ids_for_redaction(&room_id, None, Some(1000), 10).await.expect("(None, Some) branch");
    assert_eq!(after_only, vec!["$c380_ev2000:example.com", "$c380_ev3000:example.com"], "after 是严格大于");

    let both =
        storage.find_event_ids_for_redaction(&room_id, Some(3000), Some(1000), 10).await.expect("(Some, Some) branch");
    assert_eq!(both, vec!["$c380_ev2000:example.com"], "双端都夹紧");

    let limited = storage.find_event_ids_for_redaction(&room_id, None, None, 2).await.expect("limit branch");
    assert_eq!(limited.len(), 2, "limit 必须生效");
}

/// `get_max_stream_ordering`：空表返回 0（`COALESCE(MAX(...), 0)`），否则取最大值。
#[tokio::test]
async fn test_get_max_stream_ordering_tracks_the_maximum() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    assert_eq!(storage.get_max_stream_ordering().await.expect("empty"), 0, "空表必须是 0");

    let room_id = format!("!c380_maxstream_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;
    seed_event_row(&pool, &room_id, "$c380_s5:example.com", "m.room.message", 1000, None, false, None, Some(5)).await;
    seed_event_row(&pool, &room_id, "$c380_s9:example.com", "m.room.message", 2000, None, false, None, Some(9)).await;

    assert_eq!(storage.get_max_stream_ordering().await.expect("max"), 9);
}

/// `get_max_origin_server_ts_for_room`：按房间隔离；未知房间返回 0。
#[tokio::test]
async fn test_get_max_origin_server_ts_for_room_is_scoped_to_the_room() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_a = format!("!c380_ts_a_{}:example.com", uuid::Uuid::new_v4());
    let room_b = format!("!c380_ts_b_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_a).await;
    ensure_test_room(&pool, &room_b).await;

    seed_event_row(&pool, &room_a, "$c380_a1:example.com", "m.room.message", 1111, None, false, None, Some(1)).await;
    seed_event_row(&pool, &room_a, "$c380_a2:example.com", "m.room.message", 2222, None, false, None, Some(2)).await;
    seed_event_row(&pool, &room_b, "$c380_b1:example.com", "m.room.message", 999, None, false, None, Some(3)).await;

    assert_eq!(storage.get_max_origin_server_ts_for_room(&room_a).await.expect("room a"), 2222);
    assert_eq!(storage.get_max_origin_server_ts_for_room(&room_b).await.expect("room b"), 999);
    assert_eq!(storage.get_max_origin_server_ts_for_room("!c380_unknown:example.com").await.expect("unknown"), 0);
}

/// `check_room_has_encryption`：只有**带 state_key 的** `m.room.encryption` **状态事件**
/// 才算数（同 event_type 的普通消息不算）。
#[tokio::test]
async fn test_check_room_has_encryption_requires_a_state_event() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!c380_enc_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;

    assert!(!storage.check_room_has_encryption(&room_id).await.expect("empty room"), "初始必须为 false");

    // state_key 为 NULL 的同名事件不算（这是本方法区别于"看事件类型"的关键）。
    seed_event_row(&pool, &room_id, "$c380_enc_msg:example.com", "m.room.encryption", 1000, None, false, None, Some(1))
        .await;
    assert!(
        !storage.check_room_has_encryption(&room_id).await.expect("message-shaped event"),
        "state_key IS NULL 的 m.room.encryption 不得算作已加密"
    );

    seed_event_row(
        &pool,
        &room_id,
        "$c380_enc_state:example.com",
        "m.room.encryption",
        2000,
        Some(""),
        false,
        None,
        Some(2),
    )
    .await;
    assert!(storage.check_room_has_encryption(&room_id).await.expect("state event"), "状态事件必须为 true");
}

/// `get_pending_room_events`：只取 `status = 'pending'`，按 ts 升序，`limit` 生效。
#[tokio::test]
async fn test_get_pending_room_events_filters_by_status_and_orders_by_ts() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!c380_pending_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;

    seed_event_row(
        &pool,
        &room_id,
        "$c380_p2000:example.com",
        "m.room.message",
        2000,
        None,
        false,
        Some("pending"),
        Some(3),
    )
    .await;
    seed_event_row(
        &pool,
        &room_id,
        "$c380_p1000:example.com",
        "m.room.message",
        1000,
        None,
        false,
        Some("pending"),
        Some(1),
    )
    .await;
    seed_event_row(
        &pool,
        &room_id,
        "$c380_sent:example.com",
        "m.room.message",
        500,
        None,
        false,
        Some("sent"),
        Some(2),
    )
    .await;

    let pending = storage.get_pending_room_events(&room_id, 10).await.expect("pending list");
    let ids: Vec<&str> = pending.iter().map(|e| e.event_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["$c380_p1000:example.com", "$c380_p2000:example.com"],
        "只含 pending，按 ts 升序；sent 必须被排除"
    );
    // 顺带钉住投影里的兜底表达式（`COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self')` 等）。
    assert_eq!(pending[0].status.as_deref(), Some("pending"));
    assert!(!pending[0].origin.is_empty(), "origin 兜底后不得为空");

    let limited = storage.get_pending_room_events(&room_id, 1).await.expect("limited");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].event_id, "$c380_p1000:example.com");
}

/// `count_room_events_by_status`：同时按房间与状态收敛。
#[tokio::test]
async fn test_count_room_events_by_status_scopes_room_and_status() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_a = format!("!c380_cnt_a_{}:example.com", uuid::Uuid::new_v4());
    let room_b = format!("!c380_cnt_b_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_a).await;
    ensure_test_room(&pool, &room_b).await;

    seed_event_row(
        &pool,
        &room_a,
        "$c380_a1:example.com",
        "m.room.message",
        1000,
        None,
        false,
        Some("pending"),
        Some(1),
    )
    .await;
    seed_event_row(
        &pool,
        &room_a,
        "$c380_a2:example.com",
        "m.room.message",
        2000,
        None,
        false,
        Some("pending"),
        Some(2),
    )
    .await;
    seed_event_row(
        &pool,
        &room_a,
        "$c380_a3:example.com",
        "m.room.message",
        3000,
        None,
        false,
        Some("failed"),
        Some(3),
    )
    .await;
    seed_event_row(
        &pool,
        &room_b,
        "$c380_b1:example.com",
        "m.room.message",
        1000,
        None,
        false,
        Some("pending"),
        Some(4),
    )
    .await;

    assert_eq!(storage.count_room_events_by_status(&room_a, "pending").await.expect("a/pending"), 2);
    assert_eq!(storage.count_room_events_by_status(&room_a, "failed").await.expect("a/failed"), 1);
    assert_eq!(storage.count_room_events_by_status(&room_b, "pending").await.expect("b/pending"), 1);
    assert_eq!(storage.count_room_events_by_status(&room_b, "failed").await.expect("b/failed"), 0);
}

/// A room whose state has ever been resolved reads its current state from the
/// **resolved-state record** (`state_groups` + `state_group_state`), not from
/// the event log's `origin_server_ts` derivation.
///
/// This is the read half of F-1's wiring: the record is written when a room's
/// branches conflict, and from then on it — not the timestamp — names the
/// winner for each `(event_type, state_key)`.
#[tokio::test]
#[serial_test::serial(state_ts_fallback)]
async fn test_current_state_prefers_the_resolved_state_record() {
    use crate::state_groups::StateGroupStorage;

    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let groups = StateGroupStorage::new(&pool);
    let room_id = format!("!resolved_state_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@resolver:example.com";
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let now = current_timestamp_millis();
    let suffix = uuid::Uuid::new_v4();
    let id = |name: &str| format!("${name}_{suffix}:example.com");
    let by_timestamp = id("by_timestamp");
    let by_resolution = id("by_resolution");
    let topic_only = id("topic_only");

    let params = |event_id: &str, event_type: &str, state_key: &str, ts: i64, body: &str| CreateEventParams {
        event_id: event_id.to_string(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: event_type.to_string(),
        content: serde_json::json!({ "topic": body }),
        state_key: Some(state_key.to_string()),
        origin_server_ts: ts,
        redacts: None,
    };

    // Two candidates for the same key. The event log's derivation prefers the
    // larger `origin_server_ts`; the resolved record will name the other one.
    storage
        .create_event_with_graph(params(&by_timestamp, "m.room.topic", "", now + 10, "by-timestamp"), &[], &[], 1, None)
        .await
        .expect("timestamp winner");
    storage
        .create_event_with_graph(
            params(&by_resolution, "m.room.topic", "", now + 5, "by-resolution"),
            &[],
            &[],
            1,
            None,
        )
        .await
        .expect("resolution winner");
    // A key the resolved record does **not** cover, to pin that the record is
    // the whole current state rather than an overlay on the log derivation.
    storage
        .create_event_with_graph(params(&topic_only, "m.room.name", "", now + 1, "log-only"), &[], &[], 1, None)
        .await
        .expect("log-only key");

    // A1：没有记录 ⇒ 两条"当前状态"读路径都 fail-closed。推导仍可显式取得（写路径播种用的
    // 就是它），而它给出的正是**错误**的赢家（发送方时钟）。
    let error = storage
        .get_state_event(&room_id, "m.room.topic", "")
        .await
        .expect_err("a room with no record must not answer a current-state read");
    assert!(matches!(error, sqlx::Error::Protocol(_)), "{error:?}");
    assert!(error.to_string().contains("no state group record"), "{error}");
    let error = storage
        .get_state_events(&room_id)
        .await
        .expect_err("a room with no record must not answer a current-state read");
    assert!(matches!(error, sqlx::Error::Protocol(_)), "{error:?}");

    let by_log = storage.derive_state_from_event_log(&room_id).await.expect("explicit derivation");
    assert_eq!(by_log.len(), 2, "{by_log:?}");
    assert!(
        by_log.iter().any(|event| event.event_id == by_timestamp),
        "the explicit derivation is timestamp-ordered: {by_log:?}"
    );

    // Resolve: the record names `by_resolution` — the *older* event.
    let group_id = groups
        .create_state_group(&room_id, &by_resolution, &format!("resolved_{suffix}"), now)
        .await
        .expect("create_state_group");
    groups.set_state_entry(group_id, "m.room.topic", "", &by_resolution).await.expect("set_state_entry");

    let resolved = storage
        .get_state_event(&room_id, "m.room.topic", "")
        .await
        .expect("get_state_event")
        .expect("the record names a topic event");
    assert_eq!(
        resolved.event_id, by_resolution,
        "the resolved record must override the timestamp derivation, even for the older event"
    );

    let all = storage.get_state_events(&room_id).await.expect("get_state_events");
    assert_eq!(all.len(), 1, "the record is the whole current state: {all:?}");
    assert_eq!(all[0].event_id, by_resolution);

    // The log-only key is intentionally absent: the record, not the log, is the
    // room's current state once resolution has run.
    groups
        .set_state_entries(
            group_id,
            &[
                crate::state_groups::StateGroupStateEntry {
                    event_type: "m.room.topic".to_string(),
                    state_key: String::new(),
                    event_id: by_resolution.clone(),
                },
                crate::state_groups::StateGroupStateEntry {
                    event_type: "m.room.name".to_string(),
                    state_key: String::new(),
                    event_id: topic_only.clone(),
                },
            ],
        )
        .await
        .expect("set_state_entries");
    let all = storage.get_state_events(&room_id).await.expect("get_state_events");
    assert_eq!(all.len(), 2);
    assert!(all.iter().any(|event| event.event_id == topic_only), "record entries are served: {all:?}");

    // The type-scoped read serves the record too: it is the room's current state
    // for every key the record covers, not only for the whole-state projection.
    let topics = storage.get_state_events_by_type(&room_id, "m.room.topic").await.expect("by type");
    assert_eq!(
        topics.iter().map(|event| event.event_id.as_str()).collect::<Vec<_>>(),
        vec![by_resolution.as_str()],
        "a type-scoped read must not fall back to the losing branch"
    );
}

/// A1 的逃生开关：`SYNAPSE_ALLOW_STATE_TS_FALLBACK` 存在时，无记录的房间回落到旧推导；
/// 不存在时同一房间直接 `Err`。
///
/// 上面的用例钉住"默认必须失败"，这一条钉住"回填期间开关真的救得回存量房" —— 两者缺一，
/// A1 就退化成"要么永远红、要么永远绿"。开关是进程级环境变量，所以两条用例都带
/// `serial(state_ts_fallback)`，且本条自带"关 → 开"两段断言，不依赖执行顺序。
#[tokio::test]
#[serial_test::serial(state_ts_fallback)]
async fn test_state_ts_fallback_env_var_restores_the_derivation() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!ts_fallback_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@fallback:example.com";
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let event_id = format!("$fallback_{}:example.com", uuid::Uuid::new_v4());
    storage
        .create_event_with_graph(
            CreateEventParams {
                event_id: event_id.clone(),
                room_id: room_id.clone(),
                user_id: user_id.to_string(),
                event_type: "m.room.name".to_string(),
                content: serde_json::json!({"name": "fallback"}),
                state_key: Some(String::new()),
                origin_server_ts: current_timestamp_millis(),
                redacts: None,
            },
            &[],
            &[],
            1,
            None,
        )
        .await
        .expect("persist the state event");

    // 开关关闭（默认）：无记录 ⇒ fail-closed。
    let error = storage
        .get_state_event(&room_id, "m.room.name", "")
        .await
        .expect_err("without the escape hatch a room with no record must fail closed");
    assert!(matches!(error, sqlx::Error::Protocol(_)), "{error:?}");
    assert!(storage.get_state_events(&room_id).await.is_err(), "get_state_events must fail closed too");

    let _restore = EnvVarRestore::set(super::state::STATE_TS_FALLBACK_ENV, "1");

    let restored = storage
        .get_state_event(&room_id, "m.room.name", "")
        .await
        .expect("with the escape hatch the derivation answers")
        .expect("the state event exists");
    assert_eq!(restored.event_id, event_id);
    let all = storage.get_state_events(&room_id).await.expect("with the escape hatch the derivation answers");
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].event_id, event_id);
}

/// Save/restore one environment variable around a test (the process shares it).
struct EnvVarRestore {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVarRestore {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarRestore {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

// =============================================================================
// C56-0: D-98（highlight 用 LIKE 匹配 user_id ⇒ `_` 通配符虚高）
// =============================================================================

/// D-98 RED→GREEN：`highlight_count` 原先用 `ev.content::text LIKE '%<user_id>%'` 判定
/// "内容提到我"。`LIKE` 的 `_` 是**单字符通配符**、`%` 是**任意串长通配符**，而 Matrix
/// localpart 允许 `_` ⇒ **只在 `_` 位置差一个字符的别人的 user_id 也会被判成"提到我"**
/// （highlight 虚高；`%` 更会让模式退化成"匹配一切"）。
///
/// 本用例用"只差一个字符"的诱饵内容钉住这一点：修复（改 `strpos(...)` 字面量包含判定）前
/// `highlight_count` 会是 3 而不是 2。
#[tokio::test]
async fn test_unread_highlight_counts_match_user_id_literally() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!hl_{suffix}:example.com");
    let reader = format!("@hl_r_{suffix}:example.com");
    let sender = format!("@hl_s_{suffix}:example.com");
    let absent_marker = format!("$hl_absent_{suffix}:example.com");
    let base_ts = current_timestamp_millis();

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &reader).await;
    join_room(&pool, &room_id, &reader).await;
    ensure_test_user(&pool, &sender).await;

    // 读标记指向**不存在**的事件：`last_read_ts` 落到 read_markers.origin_server_ts（0），
    // 窗口覆盖全部四条消息（与 soft-fail 用例同一手法，保证断言有区分度）。
    sqlx::query(
        r"
        INSERT INTO read_markers (room_id, user_id, event_id, marker_type, created_ts, updated_ts, origin_server_ts)
        VALUES ($1, $2, $3, 'm.read', $4, $4, 0)
        ON CONFLICT (room_id, user_id, marker_type) DO NOTHING
        ",
    )
    .bind(&room_id)
    .bind(&reader)
    .bind(&absent_marker)
    .bind(base_ts)
    .execute(&*pool)
    .await
    .expect("insert read marker");

    // 1) 真正提到 reader
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &format!("$hl1_{suffix}:example.com"),
        &sender,
        serde_json::json!({ "body": format!("hi {reader} ping") }),
        base_ts + 1,
        930_001,
        false,
    )
    .await;
    // 2) 诱饵：把 reader 里第一个 `_` 换成 `Q` —— 只差一个字符，LIKE 下 `_` 通配会误判
    let decoy = reader.replacen('_', "Q", 1);
    assert_ne!(decoy, reader);
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &format!("$hl2_{suffix}:example.com"),
        &sender,
        serde_json::json!({ "body": format!("hi {decoy} ping") }),
        base_ts + 2,
        930_002,
        false,
    )
    .await;
    // 3) `@room` 提及（有意保留的宽匹配）
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &format!("$hl3_{suffix}:example.com"),
        &sender,
        serde_json::json!({ "body": "attention @room please" }),
        base_ts + 3,
        930_003,
        false,
    )
    .await;
    // 4) 无提及
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &format!("$hl4_{suffix}:example.com"),
        &sender,
        serde_json::json!({ "body": "nothing to see" }),
        base_ts + 4,
        930_004,
        false,
    )
    .await;

    let counts = storage.get_unread_counts(&room_id, &reader, 0).await.expect("get_unread_counts should succeed");
    assert_eq!(counts.room_id, room_id, "room_id 由参数回填");
    assert_eq!(counts.notification_count, 4, "四条来自他人的未读消息都算 notification");
    assert_eq!(
        counts.highlight_count, 2,
        "只有真提到 reader 的那条与 @room 那条算 highlight；`_` 位置差一个字符的诱饵不算（D-98）"
    );

    let batch = storage
        .get_unread_counts_batch(&[(room_id.clone(), 0)], &reader)
        .await
        .expect("get_unread_counts_batch should succeed");
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].room_id, room_id);
    assert_eq!(batch[0].notification_count, 4, "批量变体与单房间变体口径必须一致");
    assert_eq!(batch[0].highlight_count, 2, "批量变体同样不得被 `_` 通配符污染（D-98）");
}

/// C57-0 补覆盖：`find_related_events`（MSC3912 关系反查 + `origin_server_ts`/
/// `stream_ordering` 决胜排序 + `LIMIT`）与 `find_cascade_targets`（BFS 根节点保留、
/// 深度受限）。此前这两个方法**没有任何 storage 级用例** —— 只有 admin 路由级
/// `api_msc3912_redaction_cascade_tests.rs` 间接覆盖 `find_related_events_single_layer`。
#[tokio::test]
async fn test_find_related_events_and_cascade_targets() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!casc_{suffix}:example.com");
    let sender = format!("@casc_{suffix}:example.com");
    let root = format!("$casc_root_{suffix}:example.com");
    let reply = format!("$casc_reply_{suffix}:example.com");
    let reaction = format!("$casc_react_{suffix}:example.com");
    let unrelated = format!("$casc_unrel_{suffix}:example.com");
    let base = 1_000_000_i64;

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &sender).await;

    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &root,
        &sender,
        serde_json::json!({ "body": "root" }),
        base,
        950_001,
        false,
    )
    .await;
    // reply 走 `m.in_reply_to`，ts 最晚
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &reply,
        &sender,
        serde_json::json!({ "m.in_reply_to": { "event_id": root } }),
        base + 2,
        950_004,
        false,
    )
    .await;
    // reaction 走 `m.relates_to`，ts 最早但 stream_ordering 居中 ⇒ 必须按 ts 排在前面
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &reaction,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.annotation" } }),
        base - 5,
        950_002,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &unrelated,
        &sender,
        serde_json::json!({ "body": "unrelated" }),
        base + 1,
        950_003,
        false,
    )
    .await;

    let related = storage.find_related_events(&room_id, &root, 100).await.expect("find_related_events");
    assert_eq!(related, vec![reaction.clone(), reply.clone()], "两条关系事件按 origin_server_ts ASC 排序");

    let limited = storage.find_related_events(&room_id, &root, 1).await.expect("find_related_events with LIMIT");
    assert_eq!(limited, vec![reaction.clone()], "LIMIT $2 取 ts 最早的一条");

    let none = storage.find_related_events(&room_id, &unrelated, 100).await.expect("find_related_events for unrelated");
    assert!(none.is_empty(), "无关事件不得被反查命中");

    // 根事件必须留在 cascade 目标里（防回归：曾因预置 visited 让根被静默丢弃）
    let targets = storage.find_cascade_targets(&room_id, &root, 2).await.expect("find_cascade_targets");
    assert!(targets.contains(&root), "根事件必须在 cascade 目标里: {targets:?}");
    assert!(targets.contains(&reply) && targets.contains(&reaction), "关系事件必须在目标里: {targets:?}");
    assert!(!targets.contains(&unrelated), "无关事件不得进目标: {targets:?}");

    let depth1 = storage.find_cascade_targets(&room_id, &root, 1).await.expect("find_cascade_targets depth 1");
    assert_eq!(depth1, vec![root.clone()], "max_depth=1 时只有根节点");
}

/// C57-0 补覆盖（续）：`find_related_events_single_layer` 的三条过滤规则
/// —— `rel_type` 白名单、`"*"` 通配只匹配 `m.relates_to`（MSC3912）、
/// 已撤回事件与跨房事件必须排除。此前该方法只有 admin 路由级间接覆盖，
/// storage 层没有用例。
#[tokio::test]
async fn test_find_related_events_single_layer_filters_by_rel_type_wildcard_and_redaction() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!casc1_{suffix}:example.com");
    let other_room = format!("!casc1_other_{suffix}:example.com");
    let sender = format!("@casc1_{suffix}:example.com");
    let root = format!("$casc1_root_{suffix}:example.com");
    let annotation = format!("$casc1_annot_{suffix}:example.com");
    let replace = format!("$casc1_replace_{suffix}:example.com");
    let no_rel_type = format!("$casc1_norelt_{suffix}:example.com");
    let legacy_reply = format!("$casc1_legacy_{suffix}:example.com");
    let redacted_related = format!("$casc1_redacted_{suffix}:example.com");
    let foreign_related = format!("$casc1_foreign_{suffix}:example.com");
    let base = 1_100_000_i64;

    ensure_test_room(&pool, &room_id).await;
    ensure_test_room(&pool, &other_room).await;
    ensure_test_user(&pool, &sender).await;

    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &root,
        &sender,
        serde_json::json!({ "body": "root" }),
        base,
        960_001,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &annotation,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.annotation" } }),
        base + 1,
        960_002,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &replace,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.replace" } }),
        base + 2,
        960_003,
        false,
    )
    .await;
    // 有 `m.relates_to` 但没有 `rel_type`：通配必须命中，白名单必须跳过
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &no_rel_type,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root } }),
        base + 3,
        960_004,
        false,
    )
    .await;
    // 传统 `m.in_reply_to`：MSC3912 的通配**只**认 `m.relates_to`，这条不得出现
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &legacy_reply,
        &sender,
        serde_json::json!({ "m.in_reply_to": { "event_id": root } }),
        base + 4,
        960_005,
        false,
    )
    .await;
    // 已撤回的关系事件：不得进任何一档结果
    sqlx::query(
        r"
        INSERT INTO events (event_id, room_id, sender, user_id, event_type, content,
                            origin_server_ts, stream_ordering, is_redacted, soft_failed)
        VALUES ($1, $2, $3, $3, 'm.room.message', $4, $5, $6, true, false)
        ",
    )
    .bind(&redacted_related)
    .bind(&room_id)
    .bind(&sender)
    .bind(serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.annotation" } }))
    .bind(base + 5)
    .bind(960_006_i64)
    .execute(&*pool)
    .await
    .expect("insert already-redacted relation fixture");
    // 指向同一个 event_id 但落在别的房间：不得被拖进本房的级联
    insert_soft_fail_event_row(
        &pool,
        &other_room,
        &foreign_related,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.annotation" } }),
        base + 6,
        960_007,
        false,
    )
    .await;

    let annotations = storage
        .find_related_events_single_layer(&room_id, &root, &["m.annotation".to_string()])
        .await
        .expect("single layer by rel_type");
    assert_eq!(annotations, vec![annotation.clone()], "白名单必须滤掉 m.replace 与无 rel_type 的关系");

    let two_types = storage
        .find_related_events_single_layer(&room_id, &root, &["m.replace".to_string(), "m.annotation".to_string()])
        .await
        .expect("single layer by two rel_types");
    assert_eq!(two_types, vec![annotation.clone(), replace.clone()], "多条 rel_type 按 origin_server_ts ASC 排序");

    let wildcard = storage
        .find_related_events_single_layer(&room_id, &root, &["*".to_string()])
        .await
        .expect("single layer wildcard");
    assert_eq!(
        wildcard,
        vec![annotation.clone(), replace.clone(), no_rel_type.clone()],
        "通配只认 m.relates_to（含无 rel_type 者），且排除已撤回、跨房与传统 m.in_reply_to"
    );

    let legacy_only = storage
        .find_related_events_single_layer(&room_id, &root, &["m.in_reply_to".to_string()])
        .await
        .expect("single layer by legacy rel_type");
    assert!(legacy_only.is_empty(), "传统回复没有 m.relates_to，显式按 m.in_reply_to 过滤应得空集");

    let unmatched = storage
        .find_related_events_single_layer(&room_id, &root, &["m.thread".to_string()])
        .await
        .expect("single layer unmatched rel_type");
    assert!(unmatched.is_empty(), "无匹配 rel_type 时必须为空");
}

/// C57-0 补覆盖（续）：`cascade_redact_event` —— BFS 目标真的被逐条撤回、
/// 返回计数与目标数一致、`max_depth=0` 时不碰任何行（含根）。
#[tokio::test]
async fn test_cascade_redact_event_redacts_targets_and_respects_max_depth() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!cascrx_{suffix}:example.com");
    let sender = format!("@cascrx_{suffix}:example.com");
    let root = format!("$cascrx_root_{suffix}:example.com");
    let reply = format!("$cascrx_reply_{suffix}:example.com");
    let reaction = format!("$cascrx_react_{suffix}:example.com");
    let unrelated = format!("$cascrx_unrel_{suffix}:example.com");
    let base = 1_200_000_i64;

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &sender).await;

    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &root,
        &sender,
        serde_json::json!({ "body": "root" }),
        base,
        970_001,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &reply,
        &sender,
        serde_json::json!({ "m.in_reply_to": { "event_id": root } }),
        base + 1,
        970_002,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &reaction,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.annotation" } }),
        base + 2,
        970_003,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &unrelated,
        &sender,
        serde_json::json!({ "body": "unrelated" }),
        base + 3,
        970_004,
        false,
    )
    .await;

    async fn is_redacted(pool: &Pool<Postgres>, event_id: &str) -> bool {
        sqlx::query_scalar::<_, bool>("SELECT is_redacted FROM events WHERE event_id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .expect("read is_redacted")
    }

    // max_depth=0 ⇒ 连根都不进目标，返回 0 且一行都不改
    let zero =
        storage.cascade_redact_event(&room_id, &root, None, 0).await.expect("cascade_redact_event with max_depth=0");
    assert_eq!(zero, 0, "max_depth=0 时没有目标");
    assert!(!is_redacted(&pool, &root).await, "max_depth=0 不得改任何行");

    let redacted = storage.cascade_redact_event(&room_id, &root, None, 3).await.expect("cascade_redact_event");
    assert_eq!(redacted, 3, "根 + reply + reaction 共三条");
    assert!(is_redacted(&pool, &root).await, "根必须被撤回");
    assert!(is_redacted(&pool, &reply).await, "m.in_reply_to 指向根的事件必须被撤回");
    assert!(is_redacted(&pool, &reaction).await, "m.relates_to 指向根的事件必须被撤回");
    assert!(!is_redacted(&pool, &unrelated).await, "无关事件不得被波及");

    // 再次级联：目标都已是 is_redacted 且内容被清空 ⇒ 应只剩根（幂等，不重复计数）
    let again = storage.cascade_redact_event(&room_id, &root, None, 3).await.expect("cascade_redact_event idempotent");
    assert_eq!(again, 1, "第二次只剩根自身，不得重复计已撤回的关系事件");
}

/// MSC4222 / 上游 Synapse #20081：增量 `/sync` 的 `state_after` 不得丢掉
/// **离开者本人**的 `m.room.member` leave 事件 —— 边界情形是离开者为该房
/// **最后一个本地用户**（上游 2026-10 的修复正是针对它）。
///
/// 本仓这条链路结构上更安全：`get_state_events_since_batch` 是 `{col} > since`
/// **无上界**、且**不按当前成员过滤**的查询（见 `event/state.rs`），所以只要离开
/// 事件的 `stream_ordering > since`，它就必然进入 `state_after`。本用例把这个
/// 不变量钉住：将来若有人给该查询加上"只看仍是成员的 state_key"之类的过滤、
/// 或补上时间上界，这里会红。
#[tokio::test]
async fn state_events_since_batch_keeps_the_last_local_users_leave() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!lastlocal_{}:example.com", uuid::Uuid::new_v4());
    let alice = "@lastlocal:example.com";

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, alice).await;

    let member_event = |event_id: String, membership: &str, ts: i64| CreateEventParams {
        event_id,
        room_id: room_id.clone(),
        user_id: alice.to_string(),
        event_type: "m.room.member".to_string(),
        content: serde_json::json!({ "membership": membership }),
        state_key: Some(alice.to_string()),
        origin_server_ts: ts,
        redacts: None,
    };

    let base = current_timestamp_millis();
    let join_id = format!("$join_{}:example.com", uuid::Uuid::new_v4());
    storage
        .create_event_with_graph(member_event(join_id.clone(), "join", base), &[], &[], 1, None)
        .await
        .expect("insert join");

    // 增量游标取"join 之后、leave 之前"的 stream_ordering。
    let since: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(stream_ordering), 0) FROM events WHERE room_id = $1")
        .bind(&room_id)
        .fetch_one(&*pool)
        .await
        .expect("read max stream_ordering");

    let leave_id = format!("$leave_{}:example.com", uuid::Uuid::new_v4());
    storage
        .create_event_with_graph(member_event(leave_id.clone(), "leave", base + 1), &[], &[], 2, None)
        .await
        .expect("insert leave");

    let by_room = storage
        .get_state_events_since_batch(std::slice::from_ref(&room_id), SinceFilter::StreamOrdering(since))
        .await
        .expect("state events since batch");

    let events = by_room.get(&room_id).expect("room should be present in the batch");
    let alice_member = events
        .iter()
        .find(|event| event.state_key.as_deref() == Some(alice))
        .expect("最后一个本地用户的 m.room.member 必须出现在 state_after 的取数结果里");

    assert_eq!(
        alice_member.content.get("membership").and_then(serde_json::Value::as_str),
        Some("leave"),
        "DISTINCT ON 必须取该 state_key 的最新一条（leave），实际：{}",
        alice_member.content
    );
    assert_eq!(alice_member.event_id, leave_id);
    assert!(
        events.iter().all(|event| event.event_id != join_id),
        "`since` 之前的 join 不得出现 —— 证明下界生效，结果是 state_after 而非全量状态"
    );

    let _ = storage.delete_room_events(&room_id).await;
}

// --- §11.10：unread 以"当前是成员"为前提 ---

/// Helper: seed a `join` membership so `user_id` counts as *being in* the room.
///
/// `get_unread_counts` now requires this (see `unread.rs`): the rule upstream gets
/// for free from push actions has to be spelled out here.
async fn join_room(pool: &Pool<Postgres>, room_id: &str, user_id: &str) {
    sqlx::query(
        r#"INSERT INTO room_memberships (room_id, user_id, membership, joined_ts, sender)
           VALUES ($1, $2, 'join', $3, $2)"#,
    )
    .bind(room_id)
    .bind(user_id)
    .bind(synapse_common::current_timestamp_millis())
    .execute(pool)
    .await
    .expect("seed join membership should succeed");
}

/// A non-member has **no** unread, however readable the room's history is.
///
/// Upstream derives unread from push actions, and
/// `BulkPushRuleEvaluator.action_for_pushing_events` only iterates
/// `get_local_users_in_room` (release-v1.161, `bulk_push_rule_evaluator.py:189`)
/// ⇒ someone who never joined has no push actions ⇒ `notification_count == 0`.
///
/// This was reachable, not theoretical: `GET /rooms/{roomId}/unread_count` gates
/// on `ensure_room_view_access` (visibility, **not** membership), so in a
/// `world_readable` room a stranger passed the gate and — with `last_read_ts = 0`
/// because a non-member has no read marker — was told the room's entire non-state
/// history was their unread count.
///
/// Both directions are asserted so the guard cannot be satisfied by "return 0
/// always": joining must make the very same events countable, and leaving must
/// stop it again.
#[tokio::test]
async fn test_unread_counts_require_current_membership() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!unread_member_{suffix}:example.com");
    let reader = format!("@unread_member_r_{suffix}:example.com");
    let sender = format!("@unread_member_s_{suffix}:example.com");
    let base = 1_700_000_000_000i64;

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &reader).await;
    ensure_test_user(&pool, &sender).await;
    for index in 0..3i64 {
        insert_remote_event(
            &pool,
            &format!("$unread_member_e{index}_{suffix}:remote.example.com"),
            &room_id,
            &sender,
            base + index * 1000,
            "remote",
        )
        .await;
    }

    // --- 非成员：历史可读，但一条都不算"未读" ---
    let before = storage.get_unread_counts(&room_id, &reader, 0).await.expect("unread counts");
    assert_eq!(before.notification_count, 0, "非成员不得有未读（上游：不为其生成推送动作）");
    let batch_before =
        storage.get_unread_counts_batch(&[(room_id.clone(), 0)], &reader).await.expect("batch unread counts");
    assert_eq!(batch_before[0].notification_count, 0, "批量变体必须应用同一条规则");

    // --- 加入之后：同样这三条开始计入（证明闸门是"成员"，不是"恒为 0"）---
    join_room(&pool, &room_id, &reader).await;
    let after = storage.get_unread_counts(&room_id, &reader, 0).await.expect("unread counts");
    assert_eq!(after.notification_count, 3, "加入后同一批事件才是未读");

    // --- 离开之后：不再累积 ---
    sqlx::query("UPDATE room_memberships SET membership = 'leave' WHERE room_id = $1 AND user_id = $2")
        .bind(&room_id)
        .bind(&reader)
        .execute(&*pool)
        .await
        .expect("mark reader as left");
    let left = storage.get_unread_counts(&room_id, &reader, 0).await.expect("unread counts");
    assert_eq!(left.notification_count, 0, "已离开者不再是成员 ⇒ 不得有未读");
}
