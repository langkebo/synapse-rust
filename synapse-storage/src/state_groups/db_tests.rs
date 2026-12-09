use super::*;
use sqlx::{Pool, Postgres};

/// 每个测试一个从迁移 baseline 克隆出来的独立 schema（返回 guard 与 pool）。
///
/// 2026-09-21：原先用共享 `public` 池。共享池的两个问题：测试结果取决于环境里
/// `public` 的残渣（本地 `public` 落后于迁移 baseline 时会直接 42P01），且并行测试
/// 互相影响。按铁律 7 消除状态共享：per-test schema 由模板克隆，表一定存在、行数从 0 开始。
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<sqlx::PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

async fn ensure_test_room(pool: &Pool<Postgres>, room_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query(
        r#"INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts)
               VALUES ($1, '10', false, $2, $3)
               ON CONFLICT (room_id) DO NOTHING"#,
    )
    .bind(room_id)
    .bind("@test:localhost")
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test room");
}

async fn ensure_test_event(pool: &Pool<Postgres>, event_id: &str, room_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, state_key, depth)
               VALUES ($1, $2, '@test:localhost', 'm.room.message', '{}', $3, '', 0)
               ON CONFLICT (event_id) DO NOTHING"#,
    )
    .bind(event_id)
    .bind(room_id)
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test event");
}

async fn ensure_test_room_and_event(pool: &Pool<Postgres>, room_id: &str, event_id: &str) {
    ensure_test_room(pool, room_id).await;
    ensure_test_event(pool, event_id, room_id).await;
}

async fn cleanup_test_data(pool: &Pool<Postgres>, room_id: &str) {
    // Delete FK children first, then parents
    sqlx::query(
        "DELETE FROM state_group_state WHERE state_group_id IN (SELECT id FROM state_groups WHERE room_id = $1)",
    )
    .bind(room_id)
    .execute(pool)
    .await
    .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query(
        "DELETE FROM event_to_state_groups WHERE state_group_id IN (SELECT id FROM state_groups WHERE room_id = $1)",
    )
    .bind(room_id)
    .execute(pool)
    .await
    .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query(
        "DELETE FROM state_group_edges WHERE state_group_id IN (SELECT id FROM state_groups WHERE room_id = $1)",
    )
    .bind(room_id)
    .execute(pool)
    .await
    .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query(
        "DELETE FROM state_group_edges WHERE prev_state_group_id IN (SELECT id FROM state_groups WHERE room_id = $1)",
    )
    .bind(room_id)
    .execute(pool)
    .await
    .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query("DELETE FROM state_groups WHERE room_id = $1")
        .bind(room_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query("DELETE FROM events WHERE room_id = $1")
        .bind(room_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
    sqlx::query("DELETE FROM rooms WHERE room_id = $1")
        .bind(room_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

// ---- state_groups CRUD ---- //

#[tokio::test]
async fn test_create_state_group() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_create_sg_{suffix}:localhost");
    let event_id = format!("$create_sg_ev_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &event_id).await;

    let now = current_timestamp_millis();
    let state_hash = format!("hash_create_{suffix}");
    let id = storage
        .create_state_group(&room_id, &event_id, &state_hash, now)
        .await
        .expect("create_state_group should succeed");

    assert!(id > 0, "created state group ID should be positive");

    cleanup_test_data(&pool, &room_id).await;
}

#[tokio::test]
async fn test_get_state_group_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_get_sg_{suffix}:localhost");
    let event_id = format!("$get_sg_ev_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &event_id).await;

    let now = current_timestamp_millis();
    let state_hash = format!("hash_get_{suffix}");
    let id = storage.create_state_group(&room_id, &event_id, &state_hash, now).await.expect("create should succeed");

    let found = storage
        .get_state_group(id)
        .await
        .expect("get_state_group query should succeed")
        .expect("state group should be found");

    assert_eq!(found.id, id);
    assert_eq!(found.room_id, room_id);
    assert_eq!(found.event_id, event_id);
    assert_eq!(found.state_hash, state_hash);

    cleanup_test_data(&pool, &room_id).await;
}

#[tokio::test]
async fn test_get_state_group_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);

    let result = storage.get_state_group(99999999).await.expect("query should succeed");

    assert!(result.is_none(), "nonexistent state group should return None");
}

#[tokio::test]
async fn test_get_state_group_by_event() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_sg_by_ev_{suffix}:localhost");
    let event_id = format!("$sg_by_ev_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &event_id).await;

    let now = current_timestamp_millis();
    let state_hash = format!("hash_by_ev_{suffix}");
    let id = storage.create_state_group(&room_id, &event_id, &state_hash, now).await.expect("create should succeed");

    let found = storage
        .get_state_group_by_event(&event_id)
        .await
        .expect("query should succeed")
        .expect("state group should be found by event_id");

    assert_eq!(found.id, id);
    assert_eq!(found.event_id, event_id);

    // Test not found by nonexistent event_id
    let not_found = storage.get_state_group_by_event("$nonexistent_event").await.expect("query should succeed");
    assert!(not_found.is_none());

    cleanup_test_data(&pool, &room_id).await;
}

#[tokio::test]
async fn test_get_room_state_groups() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_room_sgs_{suffix}:localhost");
    let event_id1 = format!("$room_sg_ev1_{suffix}:localhost");
    let event_id2 = format!("$room_sg_ev2_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &event_id1).await;
    ensure_test_event(&pool, &event_id2, &room_id).await;

    let now = current_timestamp_millis();
    let id1 =
        storage.create_state_group(&room_id, &event_id1, &format!("hash_a_{suffix}"), now).await.expect("create sg1");
    let id2 =
        storage.create_state_group(&room_id, &event_id2, &format!("hash_b_{suffix}"), now).await.expect("create sg2");

    let results = storage.get_room_state_groups(&room_id, 10).await.expect("get_room_state_groups should succeed");

    assert!(results.len() >= 2);
    let ids: Vec<i64> = results.iter().map(|sg| sg.id).collect();
    assert!(ids.contains(&id1));
    assert!(ids.contains(&id2));

    // Test with limit
    let limited = storage.get_room_state_groups(&room_id, 1).await.expect("limited query should succeed");
    assert_eq!(limited.len(), 1);

    // Test empty room
    let empty_room = format!("!empty_room_{suffix}:localhost");
    ensure_test_room(&pool, &empty_room).await;
    let empty_results = storage.get_room_state_groups(&empty_room, 10).await.expect("query should succeed");
    assert!(empty_results.is_empty());

    cleanup_test_data(&pool, &room_id).await;
    cleanup_test_data(&pool, &empty_room).await;
}

// ---- state_group_edges ---- //

#[tokio::test]
async fn test_add_state_group_edge() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_edge_{suffix}:localhost");
    let ev_a = format!("$edge_ev_a_{suffix}:localhost");
    let ev_b = format!("$edge_ev_b_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &ev_a).await;
    ensure_test_event(&pool, &ev_b, &room_id).await;

    let now = current_timestamp_millis();
    let sg_a =
        storage.create_state_group(&room_id, &ev_a, &format!("edge_hash_a_{suffix}"), now).await.expect("create sg_a");
    let sg_b =
        storage.create_state_group(&room_id, &ev_b, &format!("edge_hash_b_{suffix}"), now).await.expect("create sg_b");

    storage.add_state_group_edge(sg_a, sg_b).await.expect("add_state_group_edge should succeed");

    let prev = storage.get_prev_state_groups(sg_a).await.expect("get_prev_state_groups should succeed");
    assert_eq!(prev, vec![sg_b]);

    cleanup_test_data(&pool, &room_id).await;
}

#[tokio::test]
async fn test_add_state_group_edges_batch() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_batch_edges_{suffix}:localhost");
    let ev_main = format!("$batch_ev_main_{suffix}:localhost");
    let ev_p1 = format!("$batch_ev_p1_{suffix}:localhost");
    let ev_p2 = format!("$batch_ev_p2_{suffix}:localhost");
    let ev_p3 = format!("$batch_ev_p3_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &ev_main).await;
    for ev in &[&ev_p1, &ev_p2, &ev_p3] {
        ensure_test_event(&pool, ev, &room_id).await;
    }

    let now = current_timestamp_millis();
    let sg_main = storage
        .create_state_group(&room_id, &ev_main, &format!("batch_main_{suffix}"), now)
        .await
        .expect("create sg_main");
    let sg_p1 =
        storage.create_state_group(&room_id, &ev_p1, &format!("batch_p1_{suffix}"), now).await.expect("create sg_p1");
    let sg_p2 =
        storage.create_state_group(&room_id, &ev_p2, &format!("batch_p2_{suffix}"), now).await.expect("create sg_p2");
    let sg_p3 =
        storage.create_state_group(&room_id, &ev_p3, &format!("batch_p3_{suffix}"), now).await.expect("create sg_p3");

    let prev_ids = vec![sg_p1, sg_p2, sg_p3];
    storage.add_state_group_edges(sg_main, &prev_ids).await.expect("batch add should succeed");

    let mut prev = storage.get_prev_state_groups(sg_main).await.expect("get_prev should succeed");
    prev.sort();
    let mut expected = prev_ids.clone();
    expected.sort();
    assert_eq!(prev, expected);

    // Test empty batch (no-op)
    storage.add_state_group_edges(sg_main, &[]).await.expect("empty batch should succeed");

    cleanup_test_data(&pool, &room_id).await;
}

#[tokio::test]
async fn test_get_prev_state_groups() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_prev_{suffix}:localhost");
    let ev_cur = format!("$prev_ev_cur_{suffix}:localhost");
    let ev_old = format!("$prev_ev_old_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &ev_cur).await;
    ensure_test_event(&pool, &ev_old, &room_id).await;

    let now = current_timestamp_millis();
    let sg_cur =
        storage.create_state_group(&room_id, &ev_cur, &format!("prev_cur_{suffix}"), now).await.expect("create sg_cur");
    let sg_old =
        storage.create_state_group(&room_id, &ev_old, &format!("prev_old_{suffix}"), now).await.expect("create sg_old");

    storage.add_state_group_edge(sg_cur, sg_old).await.expect("add edge");

    let prev = storage.get_prev_state_groups(sg_cur).await.expect("get_prev should succeed");
    assert_eq!(prev, vec![sg_old]);

    // State group with no previous groups
    let no_prev = storage.get_prev_state_groups(sg_old).await.expect("query should succeed");
    assert!(no_prev.is_empty());

    cleanup_test_data(&pool, &room_id).await;
}

#[tokio::test]
async fn test_get_next_state_groups() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_next_{suffix}:localhost");
    let ev_a = format!("$next_ev_a_{suffix}:localhost");
    let ev_b = format!("$next_ev_b_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &ev_a).await;
    ensure_test_event(&pool, &ev_b, &room_id).await;

    let now = current_timestamp_millis();
    let sg_a =
        storage.create_state_group(&room_id, &ev_a, &format!("next_a_{suffix}"), now).await.expect("create sg_a");
    let sg_b =
        storage.create_state_group(&room_id, &ev_b, &format!("next_b_{suffix}"), now).await.expect("create sg_b");

    // sg_b -> sg_a (sg_a is prev of sg_b)
    storage.add_state_group_edge(sg_b, sg_a).await.expect("add edge");

    let next = storage.get_next_state_groups(sg_a).await.expect("get_next should succeed");
    assert_eq!(next, vec![sg_b]);

    // State group with no next groups
    let no_next = storage.get_next_state_groups(sg_b).await.expect("query should succeed");
    assert!(no_next.is_empty());

    cleanup_test_data(&pool, &room_id).await;
}

// ---- event_to_state_groups ---- //

#[tokio::test]
async fn test_bind_event_to_state_group() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_bind_{suffix}:localhost");
    let sg_ev = format!("$bind_sg_ev_{suffix}:localhost");
    let bind_ev = format!("$bind_ev_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &sg_ev).await;
    ensure_test_event(&pool, &bind_ev, &room_id).await;

    let now = current_timestamp_millis();
    let sg_id =
        storage.create_state_group(&room_id, &sg_ev, &format!("bind_hash_{suffix}"), now).await.expect("create sg");

    storage.bind_event_to_state_group(&bind_ev, sg_id).await.expect("bind should succeed");

    let found = storage
        .get_state_group_for_event(&bind_ev)
        .await
        .expect("lookup should succeed")
        .expect("should find state group for event");
    assert_eq!(found, sg_id);

    // Re-binding the same event should update (upsert)
    let sg_id2 =
        storage.create_state_group(&room_id, &bind_ev, &format!("bind_hash2_{suffix}"), now).await.expect("create sg2");
    storage.bind_event_to_state_group(&bind_ev, sg_id2).await.expect("re-bind should succeed");
    let updated = storage
        .get_state_group_for_event(&bind_ev)
        .await
        .expect("lookup should succeed")
        .expect("should find updated mapping");
    assert_eq!(updated, sg_id2);

    cleanup_test_data(&pool, &room_id).await;
}

// ---- state_group_state ---- //

#[tokio::test]
async fn test_set_state_entry() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_state_entry_{suffix}:localhost");
    let sg_ev = format!("$state_entry_sg_ev_{suffix}:localhost");
    let state_ev = format!("$state_entry_ev_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &sg_ev).await;
    ensure_test_event(&pool, &state_ev, &room_id).await;

    let now = current_timestamp_millis();
    let sg_id =
        storage.create_state_group(&room_id, &sg_ev, &format!("se_hash_{suffix}"), now).await.expect("create sg");

    storage.set_state_entry(sg_id, "m.room.name", "", &state_ev).await.expect("set_state_entry should succeed");

    let event_id = storage
        .get_state_entry(sg_id, "m.room.name", "")
        .await
        .expect("get_state_entry query should succeed")
        .expect("should find state entry");
    assert_eq!(event_id, state_ev);

    // Test missing entry
    let missing = storage.get_state_entry(sg_id, "m.room.topic", "").await.expect("query should succeed");
    assert!(missing.is_none());

    // Test upsert (update existing)
    let state_ev2 = format!("$state_entry_ev2_{suffix}:localhost");
    ensure_test_event(&pool, &state_ev2, &room_id).await;
    storage.set_state_entry(sg_id, "m.room.name", "", &state_ev2).await.expect("upsert should succeed");
    let updated = storage
        .get_state_entry(sg_id, "m.room.name", "")
        .await
        .expect("query should succeed")
        .expect("should find updated entry");
    assert_eq!(updated, state_ev2);

    cleanup_test_data(&pool, &room_id).await;
}

#[tokio::test]
async fn test_set_state_entries_batch() {
    let (_isolated, pool) = test_pool().await;
    let storage = StateGroupStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!test_batch_state_{suffix}:localhost");
    let sg_ev = format!("$batch_state_sg_ev_{suffix}:localhost");
    let ev1 = format!("$batch_state_ev1_{suffix}:localhost");
    let ev2 = format!("$batch_state_ev2_{suffix}:localhost");
    let ev3 = format!("$batch_state_ev3_{suffix}:localhost");

    cleanup_test_data(&pool, &room_id).await;
    ensure_test_room_and_event(&pool, &room_id, &sg_ev).await;
    for ev in &[&ev1, &ev2, &ev3] {
        ensure_test_event(&pool, ev, &room_id).await;
    }

    let now = current_timestamp_millis();
    let sg_id =
        storage.create_state_group(&room_id, &sg_ev, &format!("bs_hash_{suffix}"), now).await.expect("create sg");

    let entries = vec![
        StateGroupStateEntry {
            event_type: "m.room.name".to_string(),
            state_key: "".to_string(),
            event_id: ev1.clone(),
        },
        StateGroupStateEntry {
            event_type: "m.room.topic".to_string(),
            state_key: "".to_string(),
            event_id: ev2.clone(),
        },
        StateGroupStateEntry {
            event_type: "m.room.member".to_string(),
            state_key: "@user:localhost".to_string(),
            event_id: ev3.clone(),
        },
    ];

    storage.set_state_entries(sg_id, &entries).await.expect("batch set_state_entries should succeed");

    let all_state = storage.get_state_at_group(sg_id).await.expect("get_state_at_group should succeed");
    assert_eq!(all_state.len(), 3);

    let found_ev1 = storage.get_state_entry(sg_id, "m.room.name", "").await.expect("query").expect("should find");
    assert_eq!(found_ev1, ev1);

    let found_ev2 = storage.get_state_entry(sg_id, "m.room.topic", "").await.expect("query").expect("should find");
    assert_eq!(found_ev2, ev2);

    let found_ev3 =
        storage.get_state_entry(sg_id, "m.room.member", "@user:localhost").await.expect("query").expect("should find");
    assert_eq!(found_ev3, ev3);

    // Test empty batch (no-op)
    storage.set_state_entries(sg_id, &[]).await.expect("empty batch should succeed");

    cleanup_test_data(&pool, &room_id).await;
}

async fn lock_session(isolated: &crate::test_isolation::IsolatedTestPool) -> sqlx::PgConnection {
    use sqlx::Connection as _;

    let mut conn = sqlx::PgConnection::connect(&synapse_common::test_isolation::test_database_url())
        .await
        .expect("lock session must connect");
    sqlx::query(sqlx::AssertSqlSafe(format!(r#"SET search_path TO "{}", public"#, isolated.schema_name())))
        .execute(&mut conn)
        .await
        .expect("lock session must use the test schema");
    conn
}

/// BUS-06：状态记录维护的串行化必须跨连接生效，而不只是同进程 Mutex。
#[tokio::test]
async fn room_maintenance_lock_serialises_across_connections() {
    let (isolated, pool) = test_pool().await;
    let room_id = "!maintenance_lock:localhost";

    let mut blocker = lock_session(&isolated).await;
    sqlx::query("BEGIN").execute(&mut blocker).await.expect("begin blocker");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('room_state_record:' || $1)::bigint)")
        .bind(room_id)
        .execute(&mut blocker)
        .await
        .expect("the blocker must hold the room maintenance lock");

    let mut waiter = {
        let storage = StateGroupStorage::new(&pool);
        let room_id = room_id.to_string();
        tokio::spawn(async move { storage.lock_room_maintenance(&room_id).await })
    };

    // 用 timeout 判定阻塞：锁生效时 waiter 会一直卡到 1s 超时（`Err`）；
    // 锁未生效则它会立即完成（`Ok`）。不用固定窗口 sleep，慢机器上也不会假绿。
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), &mut waiter).await;
    assert!(outcome.is_err(), "the second acquisition must block while another connection holds the lock");

    sqlx::query("ROLLBACK").execute(&mut blocker).await.expect("release the blocker");
    let tx = waiter.await.expect("waiter must not panic").expect("lock must be acquired after release");
    tx.rollback().await.expect("release the acquired lock");
}
