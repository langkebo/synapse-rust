use super::*;
use synapse_common::current_timestamp_millis;

use sqlx::postgres::PgPool;

/// Each test gets its own isolated schema; the guard is returned alongside
/// the pool so the schema outlives the whole test (dropping it early spawns
/// a background `DROP SCHEMA` that races with in-flight queries).
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

async fn insert_row(
    storage: &AdminMediaStorage,
    media_id: &str,
    content_hash: Option<&str>,
    quarantine_status: Option<&str>,
) {
    storage
        .upsert_media_metadata(
            media_id,
            "test.server",
            "image/png",
            "photo.png",
            4,
            "@alice:test.server",
            current_timestamp_millis(),
            content_hash,
            quarantine_status,
        )
        .await
        .expect("upsert must succeed against the migrated schema");
}

async fn stored_hash(pool: &PgPool, media_id: &str) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>("SELECT content_hash FROM media_metadata WHERE media_id = $1")
        .bind(media_id)
        .fetch_one(pool)
        .await
        .expect("hash read must succeed")
}

#[tokio::test]
async fn upsert_persists_content_hash() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let media_id = format!("m_hash_{}", uuid::Uuid::new_v4().simple());

    insert_row(&storage, &media_id, Some("AAAA+BBB/CCC"), None).await;
    assert_eq!(stored_hash(&pool, &media_id).await.as_deref(), Some("AAAA+BBB/CCC"));
}

#[tokio::test]
async fn hash_is_quarantined_when_any_matching_row_is_quarantined() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let hash = format!("QUARANTINED+{suffix}/HASH");

    // One quarantined row and one clean row carry the same hash. The
    // upstream semantics are "the content is quarantined", so a single hit
    // must flip the answer for the whole hash.
    insert_row(&storage, &format!("m_q_{suffix}"), Some(&hash), Some("quarantined")).await;
    insert_row(&storage, &format!("m_clean_{suffix}"), Some(&hash), None).await;

    assert!(storage.get_is_hash_quarantined(&hash).await.expect("lookup must succeed"));
}

#[tokio::test]
async fn hash_is_not_quarantined_for_unquarantined_rows_with_same_hash() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let hash = format!("CLEAN+{suffix}/HASH");

    insert_row(&storage, &format!("m_a_{suffix}"), Some(&hash), None).await;
    insert_row(&storage, &format!("m_b_{suffix}"), Some(&hash), Some("")).await;
    insert_row(&storage, &format!("m_c_{suffix}"), Some(&hash), Some("no")).await;

    assert!(
        !storage.get_is_hash_quarantined(&hash).await.expect("lookup must succeed"),
        "NULL / '' / 'no' must not count as quarantined (same predicate as quarantine_status_to_bool)"
    );
}

#[tokio::test]
async fn unknown_hash_is_not_quarantined() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);

    assert!(!storage
        .get_is_hash_quarantined(&format!("UNKNOWN+{}", uuid::Uuid::new_v4().simple()))
        .await
        .expect("lookup must succeed"));
}

#[tokio::test]
async fn rows_without_a_hash_never_match() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4().simple().to_string();

    // A pre-column row: no hash, quarantined status. It cannot and must not
    // be reachable by hash lookup (documented limitation).
    insert_row(&storage, &format!("m_legacy_{suffix}"), None, Some("quarantined")).await;

    assert!(!storage.get_is_hash_quarantined(&suffix).await.expect("lookup must succeed"));
}

#[tokio::test]
async fn hash_quarantine_survives_a_manual_unquarantine() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let hash = format!("UNQUARANTINE+{suffix}/HASH");
    let media_id = format!("m_unq_{suffix}");

    insert_row(&storage, &media_id, Some(&hash), Some("quarantined")).await;
    assert!(storage.get_is_hash_quarantined(&hash).await.expect("lookup must succeed"));

    // The admin unquarantine path writes '' (see `unquarantine_media`).
    let quarantine_storage = crate::media::QuarantinedMediaChangeStorage::new(&pool);
    quarantine_storage
        .set_media_quarantine_status(&media_id, "test.server", "")
        .await
        .expect("status update must succeed");

    assert!(
        !storage.get_is_hash_quarantined(&hash).await.expect("lookup must succeed"),
        "an unquarantined row must stop matching, otherwise the hash stays poisoned forever"
    );
}

// ── get_room_media / delete_room_media ─────────────────────────

/// Insert a room + event + media_metadata row.
/// Uses `upsert_media_metadata` for media_metadata; direct SQL for room_events.
async fn insert_room_media_row(
    storage: &AdminMediaStorage,
    pool: &PgPool,
    room_id: &str,
    media_id: &str,
    user_id: &str,
) {
    // Insert the media metadata row.
    storage
        .upsert_media_metadata(
            media_id,
            "test.server",
            "image/png",
            "photo.png",
            1024,
            user_id,
            current_timestamp_millis(),
            None,
            None,
        )
        .await
        .expect("upsert_media_metadata must succeed");

    // Insert a room event pointing to the media via mxc:// URL.
    // mxc:// URL format: mxc://server_name/media_id
    // SUBSTRING(url FROM 7) strips the mxc:// prefix (6 chars), yielding
    // server_name/media_id. SPLIT_PART(..., '/', 2) extracts media_id.
    let event_id = format!("ev_rm_{}", uuid::Uuid::new_v4().simple());
    let content = serde_json::json!({
        "body": "test image",
        "url": format!("mxc://test.server/{}", media_id),
        "msgtype": "m.image"
    });
    sqlx::query(
            "INSERT INTO room_events (event_id, room_id, sender, event_type, content, prev_event_id, origin_server_ts, created_ts) \
             VALUES ($1, $2, $3, $4, $5, NULL, $6, $6)",
        )
        .bind(&event_id)
        .bind(room_id)
        .bind(user_id)
        .bind("m.room.message")
        .bind(content)
        .bind(current_timestamp_millis())
        .execute(pool)
        .await
        .expect("room_events insert must succeed");
}

#[tokio::test]
async fn get_room_media_finds_media_in_room() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!rm_{suffix}:test.server");
    let media_id = format!("rm_media_{suffix}");
    let user_id = "@rm_user:test.server";

    insert_room_media_row(&storage, &pool, &room_id, &media_id, user_id).await;

    let page = storage.get_room_media(&room_id, 100, None).await.expect("get_room_media must succeed");
    assert_eq!(page.media.len(), 1, "expected exactly one media row in room");
    assert_eq!(page.media[0].media_id, media_id);
    assert_eq!(page.media[0].content_type.as_deref(), Some("image/png"));
    assert!(page.next_batch.is_none(), "page with one row and limit 100 must have no cursor");
}

#[tokio::test]
async fn get_room_media_excludes_media_in_other_rooms() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_a = format!("!rm_a_{suffix}:test.server");
    let room_b = format!("!rm_b_{suffix}:test.server");
    let media_id_a = format!("rm_a_{suffix}");
    let user_id = "@rm_excl:test.server";

    insert_room_media_row(&storage, &pool, &room_a, &media_id_a, user_id).await;
    insert_room_media_row(&storage, &pool, &room_b, &format!("rm_b_{suffix}"), user_id).await;

    // Query room B: should not return room A's media.
    let page = storage.get_room_media(&room_b, 100, None).await.expect("get_room_media must succeed");
    assert_eq!(page.media.len(), 1);
    assert_ne!(page.media[0].media_id, media_id_a, "room B must not see room A's media");
}

#[tokio::test]
async fn get_room_media_pagination_with_cursor() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!rm_page_{suffix}:test.server");
    let user_id = "@rm_page:test.server";

    // Insert 3 media rows in the room with distinct created_ts.
    for i in 1..=3 {
        let mid = format!("rm_pg_{suffix}_{i}");
        insert_room_media_row(&storage, &pool, &room_id, &mid, user_id).await;
    }

    // Page 1: limit=2 → should return 2 rows + a next_batch cursor.
    let page1 = storage.get_room_media(&room_id, 2, None).await.expect("page 1 must succeed");
    assert_eq!(page1.media.len(), 2, "first page must have exactly 2 rows");
    let cursor = page1.next_batch.clone().expect("page 1 of 2 must have a next_batch cursor");

    // Page 2: limit=2, start from cursor → should return 1 row, no cursor.
    let decoded = decode_media_cursor(Some(&cursor));
    let page2 = storage.get_room_media(&room_id, 2, decoded).await.expect("page 2 must succeed");
    assert_eq!(page2.media.len(), 1, "second page must have exactly 1 remaining row");
    assert!(page2.next_batch.is_none(), "last page must have no next_batch cursor");
}

#[tokio::test]
async fn delete_room_media_removes_media() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!rm_del_{suffix}:test.server");
    let media_id = format!("rm_del_{suffix}");
    let user_id = "@rm_del:test.server";

    insert_room_media_row(&storage, &pool, &room_id, &media_id, user_id).await;

    // Confirm media is present before delete.
    let before = storage.get_room_media(&room_id, 100, None).await.expect("get_room_media before must succeed");
    assert_eq!(before.media.len(), 1, "media must exist before delete");

    let deleted = storage.delete_room_media(&room_id, &media_id).await.expect("delete_room_media must succeed");
    assert!(deleted, "delete_room_media must return true for existing media");

    // Confirm media is gone after delete.
    let after = storage.get_room_media(&room_id, 100, None).await.expect("get_room_media after must succeed");
    assert_eq!(after.media.len(), 0, "media must be absent after delete");
}

#[tokio::test]
async fn delete_room_media_returns_false_for_missing_media() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let room_id = format!("!rm_missing_{}:test.server", uuid::Uuid::new_v4().simple());

    let deleted = storage.delete_room_media(&room_id, "nonexistent").await.expect("delete must not error");
    assert!(!deleted, "delete_room_media must return false for non-existent media");
}

#[tokio::test]
async fn delete_room_media_returns_false_when_room_has_no_media() {
    let (_iso, pool) = test_pool().await;
    let storage = AdminMediaStorage::new(&pool);
    let room_id = format!("!rm_empty_{}:test.server", uuid::Uuid::new_v4().simple());

    // A room with no room_events rows at all → no media in this room.
    let deleted = storage.delete_room_media(&room_id, "rm_empty_media_id").await.expect("delete must not error");
    assert!(!deleted, "no room_events row → media not in room → false");
}
