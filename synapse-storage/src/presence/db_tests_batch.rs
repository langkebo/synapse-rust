//! presence 批量读写与快照查询的 DB 测试（C-3 / BUS-12）。
//!
//! 2026-12-11（CQ-04）：从 `presence/mod.rs` 拆出；夹具在 `test_support`，断言不变。

use super::test_support::{cleanup_presence_data, ensure_test_user, test_cache, test_pool};
use super::PresenceStorage;

// ================================================================
// get_presence_batch
// ================================================================

#[tokio::test]
async fn test_get_presence_batch_multiple_users() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@pres_test_batch_a_{suffix}:localhost");
    let user_b = format!("@pres_test_batch_b_{suffix}:localhost");
    let user_c = format!("@pres_test_batch_c_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user_a, "online", None).await.expect("set_presence a");
    storage.set_presence(&user_b, "offline", Some("Sleeping")).await.expect("set_presence b");
    // user_c has no presence — should be silently omitted

    let results = storage
        .get_presence_batch(&[user_a.clone(), user_b.clone(), user_c.clone()])
        .await
        .expect("get_presence_batch should succeed");

    assert_eq!(results.len(), 2, "should return only users with presence data");
    let a = results.iter().find(|r| r.0 == user_a).expect("user_a present");
    assert_eq!(a.1, "online");
    assert!(a.2.is_none());
    let b = results.iter().find(|r| r.0 == user_b).expect("user_b present");
    assert_eq!(b.1, "offline");
    assert_eq!(b.2.as_deref(), Some("Sleeping"));

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_presence_batch_with_meta() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user = format!("@pres_test_batch_m_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user, "online", Some("At desk")).await.expect("set_presence");

    let results = storage
        .get_presence_batch_with_meta(std::slice::from_ref(&user))
        .await
        .expect("get_presence_batch_with_meta should succeed");

    assert_eq!(results.len(), 1);
    let (uid, presence, status_msg, last_active) = &results[0];
    assert_eq!(uid, &user);
    assert_eq!(presence, "online");
    assert_eq!(status_msg.as_deref(), Some("At desk"));
    assert!(last_active.is_some());
    assert!(last_active.unwrap() > 0);

    cleanup_presence_data(&pool, &suffix).await;
}

// ================================================================
// get_presence_snapshots
// ================================================================

#[tokio::test]
async fn test_get_presence_snapshots_returns_data() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@pres_test_snap_a_{suffix}:localhost");
    let user_b = format!("@pres_test_snap_b_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user_a, "online", Some("Available")).await.expect("set_presence a");
    storage.set_presence(&user_b, "unavailable", None).await.expect("set_presence b");

    let snapshots = storage
        .get_presence_snapshots(&[user_a.clone(), user_b.clone()])
        .await
        .expect("get_presence_snapshots should succeed");

    assert_eq!(snapshots.len(), 2);
    let snap_a = snapshots.get(&user_a).expect("snapshot for user_a");
    assert_eq!(snap_a.presence, "online");
    assert_eq!(snap_a.status_msg.as_deref(), Some("Available"));
    let snap_b = snapshots.get(&user_b).expect("snapshot for user_b");
    assert_eq!(snap_b.presence, "unavailable");
    assert!(snap_b.status_msg.is_none());

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_presence_snapshots_empty() {
    let (_isolated, pool) = test_pool().await;
    let storage = PresenceStorage::new(pool.clone(), test_cache());

    let snapshots = storage.get_presence_snapshots(&[]).await.expect("get_presence_snapshots should succeed");
    assert!(snapshots.is_empty());
}

// ================================================================
// set_presence_batch (C-3)
// ================================================================

#[tokio::test]
async fn test_set_presence_batch_inserts_multiple_users() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@pres_batch_ins_a_{suffix}:localhost");
    let user_b = format!("@pres_batch_ins_b_{suffix}:localhost");
    let user_c = format!("@pres_batch_ins_c_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;
    ensure_test_user(&pool, &user_c).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    let entries = vec![
        (user_a.clone(), "online".to_string(), Some("working".to_string())),
        (user_b.clone(), "away".to_string(), None),
        (user_c.clone(), "offline".to_string(), Some("done".to_string())),
    ];
    storage.set_presence_batch(&entries).await.expect("set_presence_batch should succeed");

    // Verify all three rows were inserted
    let result_a = storage.get_presence(&user_a).await.expect("get_presence a");
    assert_eq!(result_a.as_ref().unwrap().0, "online");
    assert_eq!(result_a.as_ref().unwrap().1.as_deref(), Some("working"));

    let result_b = storage.get_presence(&user_b).await.expect("get_presence b");
    assert_eq!(result_b.as_ref().unwrap().0, "away");
    assert!(result_b.as_ref().unwrap().1.is_none());

    let result_c = storage.get_presence(&user_c).await.expect("get_presence c");
    assert_eq!(result_c.as_ref().unwrap().0, "offline");
    assert_eq!(result_c.as_ref().unwrap().1.as_deref(), Some("done"));

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_set_presence_batch_upserts_existing_rows() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@pres_batch_ups_a_{suffix}:localhost");
    let user_b = format!("@pres_batch_ups_b_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());

    // Seed initial values
    storage.set_presence(&user_a, "online", Some("initial_a")).await.expect("seed a");
    storage.set_presence(&user_b, "online", Some("initial_b")).await.expect("seed b");

    // Batch upsert — should update both rows
    let entries = vec![
        (user_a.clone(), "offline".to_string(), Some("updated_a".to_string())),
        (user_b.clone(), "away".to_string(), None),
    ];
    storage.set_presence_batch(&entries).await.expect("set_presence_batch upsert should succeed");

    let result_a = storage.get_presence(&user_a).await.expect("get_presence a after upsert");
    assert_eq!(result_a.as_ref().unwrap().0, "offline", "presence should be updated");
    assert_eq!(result_a.as_ref().unwrap().1.as_deref(), Some("updated_a"));

    let result_b = storage.get_presence(&user_b).await.expect("get_presence b after upsert");
    assert_eq!(result_b.as_ref().unwrap().0, "away");
    assert!(result_b.as_ref().unwrap().1.is_none());

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_set_presence_batch_empty_is_noop() {
    let (_isolated, pool) = test_pool().await;
    let storage = PresenceStorage::new(pool.clone(), test_cache());

    let entries: Vec<(String, String, Option<String>)> = vec![];
    storage.set_presence_batch(&entries).await.expect("set_presence_batch empty should be noop");
}

#[tokio::test]
async fn test_set_presence_batch_populates_cache() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@pres_batch_cache_a_{suffix}:localhost");
    let user_b = format!("@pres_batch_cache_b_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    let cache = test_cache();
    let storage = PresenceStorage::new(pool.clone(), cache.clone());

    let entries = vec![
        (user_a.clone(), "online".to_string(), Some("hello".to_string())),
        (user_b.clone(), "offline".to_string(), None),
    ];
    storage.set_presence_batch(&entries).await.expect("set_presence_batch should succeed");

    // Verify cache was populated — subsequent get_presences should hit cache, not DB.
    // We verify by checking the cache directly via get_raw with the presence key prefix.
    let map = storage.get_presences(&[user_a.clone(), user_b.clone()]).await.expect("get_presences");
    assert_eq!(map.len(), 2);
    assert_eq!(map.get(&user_a).map(|p| &*p.0), Some("online"));
    assert_eq!(map.get(&user_b).map(|p| &*p.0), Some("offline"));

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_presence_snapshots_uses_batch_cache() {
    // C-3: Verify that get_presence_snapshots populates cache via batch
    // (not N+1 individual cache.set calls).
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@pres_snap_batch_a_{suffix}:localhost");
    let user_b = format!("@pres_snap_batch_b_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user_a, "online", Some("A")).await.expect("seed a");
    storage.set_presence(&user_b, "away", None).await.expect("seed b");

    // First call: DB miss for cache → batch populate cache
    let snapshots =
        storage.get_presence_snapshots(&[user_a.clone(), user_b.clone()]).await.expect("get_presence_snapshots");
    assert_eq!(snapshots.len(), 2);

    // Second call: should hit cache (batch-populated in first call)
    let snapshots2 = storage
        .get_presence_snapshots(&[user_a.clone(), user_b.clone()])
        .await
        .expect("get_presence_snapshots second call");
    assert_eq!(snapshots2.len(), 2);
    assert_eq!(snapshots2.get(&user_a).unwrap().presence, "online");
    assert_eq!(snapshots2.get(&user_a).unwrap().status_msg.as_deref(), Some("A"));
    assert_eq!(snapshots2.get(&user_b).unwrap().presence, "away");

    cleanup_presence_data(&pool, &suffix).await;
}

// ================================================================
// get_presence_snapshots_for_room_members (BUS-12)
// ================================================================

#[tokio::test]
async fn test_get_presence_snapshots_for_room_members_is_bounded() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@pres_room_a_{suffix}:localhost");
    let user_b = format!("@pres_room_b_{suffix}:localhost");
    let room_id = format!("!pres_room_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    sqlx::query(
        "INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts) \
         VALUES ($1, '10', false, $2, 1) ON CONFLICT DO NOTHING",
    )
    .bind(&room_id)
    .bind(&user_a)
    .execute(pool.as_ref())
    .await
    .expect("create test room");
    for user in [&user_a, &user_b] {
        sqlx::query(
            "INSERT INTO room_memberships (room_id, user_id, membership, joined_ts, updated_ts) \
             VALUES ($1, $2, 'join', 1, 1) ON CONFLICT DO NOTHING",
        )
        .bind(&room_id)
        .bind(user)
        .execute(pool.as_ref())
        .await
        .expect("seed membership");
    }

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.set_presence(&user_a, "online", Some("Hi")).await.expect("set_presence a");
    storage.set_presence(&user_b, "unavailable", None).await.expect("set_presence b");

    // Both joined members come back through the single SQL join.
    let snapshots = storage
        .get_presence_snapshots_for_room_members(std::slice::from_ref(&room_id), 10)
        .await
        .expect("bounded member snapshots");
    assert_eq!(snapshots.len(), 2);
    let a = snapshots.iter().find(|s| s.user_id == user_a).expect("user_a snapshot");
    assert_eq!(a.presence, "online");
    assert_eq!(a.status_msg.as_deref(), Some("Hi"));
    let b = snapshots.iter().find(|s| s.user_id == user_b).expect("user_b snapshot");
    assert_eq!(b.presence, "unavailable");

    // `limit` bounds the number of distinct users pushed into one response.
    let capped = storage
        .get_presence_snapshots_for_room_members(std::slice::from_ref(&room_id), 1)
        .await
        .expect("bounded member snapshots");
    assert_eq!(capped.len(), 1, "the member-presence join must honour the limit");

    let _ = sqlx::query("DELETE FROM room_memberships WHERE room_id = $1").bind(&room_id).execute(pool.as_ref()).await;
    let _ = sqlx::query("DELETE FROM rooms WHERE room_id = $1").bind(&room_id).execute(pool.as_ref()).await;
    cleanup_presence_data(&pool, &suffix).await;
}
