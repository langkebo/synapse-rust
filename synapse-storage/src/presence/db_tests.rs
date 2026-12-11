//! presence 单行读写的 DB 测试（set_presence / touch_presence / get_presence* / set_typing）。
//!
//! 2026-12-11（CQ-04）：从 `presence/mod.rs` 拆出；夹具在 `test_support`，断言不变。

use super::test_support::{cleanup_presence_data, ensure_test_user, test_cache, test_pool, PRESENCE_SELECT_BY_USER};
use super::PresenceStorage;

// ================================================================
// set_presence
// ================================================================

#[tokio::test]
async fn test_set_presence_online() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_online_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user_id, "online", None).await.expect("set_presence should succeed");

    let row = sqlx::query_as::<_, (String, Option<String>, Option<i64>)>(PRESENCE_SELECT_BY_USER)
        .bind(&user_id)
        .fetch_one(&*pool)
        .await
        .expect("should find presence row");

    assert_eq!(row.0, "online");
    assert!(row.1.is_none());
    assert!(row.2.is_some());

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_set_presence_offline() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_offline_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user_id, "offline", None).await.expect("set_presence should succeed");

    let row = sqlx::query_as::<_, (String, Option<String>, Option<i64>)>(PRESENCE_SELECT_BY_USER)
        .bind(&user_id)
        .fetch_one(&*pool)
        .await
        .expect("should find presence row");

    assert_eq!(row.0, "offline");

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_set_presence_unavailable_with_status() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_unavail_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage
        .set_presence(&user_id, "unavailable", Some("Away from keyboard"))
        .await
        .expect("set_presence should succeed");

    let row = sqlx::query_as::<_, (String, Option<String>, Option<i64>)>(PRESENCE_SELECT_BY_USER)
        .bind(&user_id)
        .fetch_one(&*pool)
        .await
        .expect("should find presence row");

    assert_eq!(row.0, "unavailable");
    assert_eq!(row.1.as_deref(), Some("Away from keyboard"));
    assert!(row.2.is_some());

    cleanup_presence_data(&pool, &suffix).await;
}

// ================================================================
// touch_presence
// ================================================================

/// BE-11: `touch_presence` refreshes presence/last_active_ts but keeps
/// `status_msg`, and the cache it writes back must agree with the DB.
#[tokio::test]
async fn test_touch_presence_preserves_status_msg() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_touch_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user_id, "away", Some("busy coding")).await.expect("set_presence should succeed");

    storage.touch_presence(&user_id, "online").await.expect("touch_presence should succeed");

    // DB truth via a cold cache (cache miss ⇒ SQL read), so this test adds no
    // dynamic SQL site to the ratchet.
    let verifier = PresenceStorage::new(pool.clone(), test_cache());
    let (db_presence, db_status, _) = verifier
        .get_presence_with_meta(&user_id)
        .await
        .expect("get_presence_with_meta should succeed")
        .expect("should find presence row");
    assert_eq!(db_presence, "online", "touch must refresh the presence state");
    assert_eq!(db_status.as_deref(), Some("busy coding"), "BE-11: touch must keep status_msg");

    let cached = storage
        .get_presence_with_meta(&user_id)
        .await
        .expect("get_presence_with_meta should succeed")
        .expect("presence row must exist");
    assert_eq!(cached.0, "online", "write-through cache must mirror the DB");
    assert_eq!(cached.1.as_deref(), Some("busy coding"), "write-through cache must keep status_msg");

    cleanup_presence_data(&pool, &suffix).await;
}

/// BE-11: touching a user without a presence row still inserts one (NULL status).
#[tokio::test]
async fn test_touch_presence_creates_row_when_absent() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_touch_new_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.touch_presence(&user_id, "online").await.expect("touch_presence should succeed");

    let verifier = PresenceStorage::new(pool.clone(), test_cache());
    let (db_presence, db_status, last_active_ts) = verifier
        .get_presence_with_meta(&user_id)
        .await
        .expect("get_presence_with_meta should succeed")
        .expect("touch must create the presence row");
    assert_eq!(db_presence, "online");
    assert!(db_status.is_none(), "a fresh row has no status message");
    assert!(last_active_ts.is_some(), "last_active_ts must be set");

    cleanup_presence_data(&pool, &suffix).await;
}

// ================================================================
// get_presence
// ================================================================

#[tokio::test]
async fn test_get_presence_found() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_get_found_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user_id, "online", Some("Hello")).await.expect("set_presence should succeed");

    let result = storage.get_presence(&user_id).await.expect("get_presence should succeed");

    assert!(result.is_some());
    let (presence, status_msg) = result.unwrap();
    assert_eq!(presence, "online");
    assert_eq!(status_msg.as_deref(), Some("Hello"));

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_presence_not_found() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_get_miss_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    // Note: intentionally NOT creating the user so presence is truly missing

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    let result = storage.get_presence(&user_id).await.expect("get_presence should succeed");
    assert!(result.is_none());

    // get_presence_with_meta should also return None for unknown user
    let meta_result = storage.get_presence_with_meta(&user_id).await.expect("get_presence_with_meta should succeed");
    assert!(meta_result.is_none());

    cleanup_presence_data(&pool, &suffix).await;
}

// ================================================================
// get_presence_with_meta
// ================================================================

#[tokio::test]
async fn test_get_presence_with_meta_found() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_meta_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user_id, "online", Some("Working")).await.expect("set_presence should succeed");

    let result = storage.get_presence_with_meta(&user_id).await.expect("get_presence_with_meta should succeed");

    assert!(result.is_some());
    let (presence, status_msg, last_active_ts) = result.unwrap();
    assert_eq!(presence, "online");
    assert_eq!(status_msg.as_deref(), Some("Working"));
    assert!(last_active_ts.is_some());
    assert!(last_active_ts.unwrap() > 0);

    cleanup_presence_data(&pool, &suffix).await;
}

// ================================================================
// get_presences
// ================================================================

#[tokio::test]
async fn test_get_presences_multiple_users() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@pres_test_bulk_a_{suffix}:localhost");
    let user_b = format!("@pres_test_bulk_b_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user_a, "online", None).await.expect("set_presence a");
    storage.set_presence(&user_b, "offline", Some("Busy")).await.expect("set_presence b");

    let map = storage.get_presences(&[user_a.clone(), user_b.clone()]).await.expect("get_presences should succeed");

    assert_eq!(map.len(), 2);
    assert_eq!(map.get(&user_a).map(|p| &*p.0), Some("online"));
    assert_eq!(map.get(&user_b).map(|p| &*p.0), Some("offline"));
    assert_eq!(map.get(&user_b).and_then(|p| p.1.as_deref()), Some("Busy"));

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_presences_empty_batch() {
    let (_isolated, pool) = test_pool().await;
    let storage = PresenceStorage::new(pool.clone(), test_cache());

    let map = storage.get_presences(&[]).await.expect("get_presences should succeed");
    assert!(map.is_empty());
}

// ================================================================
// set_typing
// ================================================================

#[tokio::test]
async fn test_set_typing_true() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_typing_t_{suffix}:localhost");
    let room_id = format!("!test_room_typing_t_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_typing(&room_id, &user_id, true).await.expect("set_typing should succeed");

    let row = sqlx::query_as::<_, (bool, i64)>(
        "SELECT is_typing, last_active_ts FROM typing WHERE user_id = $1 AND room_id = $2",
    )
    .bind(&user_id)
    .bind(&room_id)
    .fetch_one(&*pool)
    .await
    .expect("should find typing row");

    assert!(row.0, "is_typing should be true");
    assert!(row.1 > 0);

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_set_typing_false_removes_row() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_typing_f_{suffix}:localhost");
    let room_id = format!("!test_room_typing_f_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_typing(&room_id, &user_id, true).await.expect("set_typing true");
    storage.set_typing(&room_id, &user_id, false).await.expect("set_typing false");

    let row = sqlx::query_as::<_, (bool,)>("SELECT is_typing FROM typing WHERE user_id = $1 AND room_id = $2")
        .bind(&user_id)
        .bind(&room_id)
        .fetch_optional(&*pool)
        .await
        .expect("query should succeed");

    assert!(row.is_none(), "typing row should be deleted");

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_set_typing_updates_timestamp() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@pres_test_typing_upd_{suffix}:localhost");
    let room_id = format!("!test_room_typing_upd_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_typing(&room_id, &user_id, true).await.expect("first set_typing");

    let first_ts = sqlx::query_as::<_, (i64,)>("SELECT last_active_ts FROM typing WHERE user_id = $1 AND room_id = $2")
        .bind(&user_id)
        .bind(&room_id)
        .fetch_one(&*pool)
        .await
        .expect("query first ts")
        .0;

    // Small sleep to ensure different timestamps
    // sleep-reason: 时间戳铺开（让相邻 presence 的 ts 不同）
    tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;

    storage.set_typing(&room_id, &user_id, true).await.expect("second set_typing");

    let second_ts =
        sqlx::query_as::<_, (i64,)>("SELECT last_active_ts FROM typing WHERE user_id = $1 AND room_id = $2")
            .bind(&user_id)
            .bind(&room_id)
            .fetch_one(&*pool)
            .await
            .expect("query second ts")
            .0;

    assert!(second_ts >= first_ts, "timestamp should be updated ({} >= {})", second_ts, first_ts);

    cleanup_presence_data(&pool, &suffix).await;
}
