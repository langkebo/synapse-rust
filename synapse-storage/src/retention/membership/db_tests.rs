//! F4 成员墓碑清理的真库谓词测试（隔离 schema）。

use super::*;
use sqlx::PgPool;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

async fn ensure_room(pool: &PgPool, room_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query(
        r#"INSERT INTO rooms (room_id, creator, created_ts) VALUES ($1, 'test_creator', $2)
           ON CONFLICT (room_id) DO NOTHING"#,
    )
    .bind(room_id)
    .bind(now)
    .execute(pool)
    .await
    .expect("create test room");
}

async fn ensure_user(pool: &PgPool, user_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query(
        r#"INSERT INTO users (user_id, username, created_ts) VALUES ($1, $1, $2)
           ON CONFLICT (user_id) DO NOTHING"#,
    )
    .bind(user_id)
    .bind(now)
    .execute(pool)
    .await
    .expect("create test user");
}

async fn insert_member(pool: &PgPool, room_id: &str, user_id: &str, membership: &str, updated_ts: i64) {
    ensure_user(pool, user_id).await;
    sqlx::query(
        r#"INSERT INTO room_memberships (room_id, user_id, membership, updated_ts)
           VALUES ($1, $2, $3, $4)"#,
    )
    .bind(room_id)
    .bind(user_id)
    .bind(membership)
    .bind(updated_ts)
    .execute(pool)
    .await
    .expect("insert membership row");
}

async fn insert_event(pool: &PgPool, event_id: &str, room_id: &str, origin_server_ts: i64) {
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts)
           VALUES ($1, $2, '@sender:test', 'm.room.message', '{}'::jsonb, $3)"#,
    )
    .bind(event_id)
    .bind(room_id)
    .bind(origin_server_ts)
    .execute(pool)
    .await
    .expect("insert event row");
}

async fn membership_state(pool: &PgPool, room_id: &str, user_id: &str) -> Option<String> {
    let membership: Option<String> =
        sqlx::query_scalar("SELECT membership FROM room_memberships WHERE room_id = $1 AND user_id = $2")
            .bind(room_id)
            .bind(user_id)
            .fetch_optional(pool)
            .await
            .expect("query membership state");
    membership
}

#[tokio::test]
async fn test_delete_membership_tombstones_only_hits_leave_ttl_inactive() {
    let (_isolated, pool) = test_pool().await;
    let storage = RetentionStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4().to_string();
    let event_suffix = suffix.replace('-', "");
    let cutoff = 1_700_000_000_000_i64;
    let old = cutoff - 10_000;

    // 命中：旧 leave、无 join 成员、无近期事件。
    let clean_room = format!("!m_clean_{suffix}:test");
    ensure_room(&pool, &clean_room).await;
    insert_member(&pool, &clean_room, "@leave_a:test", "leave", old).await;
    insert_event(&pool, &format!("$m_clean_ev_{event_suffix}:example.com"), &clean_room, old).await;

    // 未命中：墓碑时间等于 cutoff（要求严格小于）。
    let boundary_ts_room = format!("!m_ts_{suffix}:test");
    ensure_room(&pool, &boundary_ts_room).await;
    insert_member(&pool, &boundary_ts_room, "@leave_b:test", "leave", cutoff).await;

    // 未命中：房间存在近期事件（origin_server_ts == cutoff 也算近期）。
    let recent_event_room = format!("!m_recent_{suffix}:test");
    ensure_room(&pool, &recent_event_room).await;
    insert_member(&pool, &recent_event_room, "@leave_c:test", "leave", old).await;
    insert_event(&pool, &format!("$m_recent_ev_{event_suffix}:example.com"), &recent_event_room, cutoff).await;

    // 未命中：房间存在当前 join 成员，保护同房间其他用户的 leave 墓碑。
    let active_room = format!("!m_active_{suffix}:test");
    ensure_room(&pool, &active_room).await;
    insert_member(&pool, &active_room, "@leave_d:test", "leave", old).await;
    insert_member(&pool, &active_room, "@join_a:test", "join", old).await;

    // 未命中：非 leave 墓碑（ban / invite / join）即使在非活跃房间也永不清。
    let keep_room = format!("!m_keep_{suffix}:test");
    ensure_room(&pool, &keep_room).await;
    insert_member(&pool, &keep_room, "@ban_a:test", "ban", old).await;
    insert_member(&pool, &keep_room, "@invite_a:test", "invite", old).await;
    insert_member(&pool, &keep_room, "@join_b:test", "join", old).await;

    let deleted = storage.delete_membership_tombstones_before(cutoff).await.expect("delete tombstones");
    assert_eq!(deleted, 1, "only the eligible leave tombstone should be deleted");

    assert_eq!(membership_state(&pool, &clean_room, "@leave_a:test").await, None, "eligible leave removed");
    assert_eq!(
        membership_state(&pool, &boundary_ts_room, "@leave_b:test").await.as_deref(),
        Some("leave"),
        "tombstone at cutoff must stay"
    );
    assert_eq!(
        membership_state(&pool, &recent_event_room, "@leave_c:test").await.as_deref(),
        Some("leave"),
        "room with event at cutoff must stay"
    );
    assert_eq!(
        membership_state(&pool, &active_room, "@leave_d:test").await.as_deref(),
        Some("leave"),
        "room with join member must stay"
    );
    assert_eq!(membership_state(&pool, &keep_room, "@ban_a:test").await.as_deref(), Some("ban"));
    assert_eq!(membership_state(&pool, &keep_room, "@invite_a:test").await.as_deref(), Some("invite"));
    assert_eq!(membership_state(&pool, &keep_room, "@join_b:test").await.as_deref(), Some("join"));

    // 事件与房间状态不受成员清理影响。
    let clean_events: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE room_id = $1")
        .bind(&clean_room)
        .fetch_one(pool.as_ref())
        .await
        .expect("count events");
    assert_eq!(clean_events, 1, "events must not be deleted by membership cleanup");
    let recent_events: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE room_id = $1")
        .bind(&recent_event_room)
        .fetch_one(pool.as_ref())
        .await
        .expect("count events");
    assert_eq!(recent_events, 1, "recent events must remain untouched");
    let room_exists: i64 = sqlx::query_scalar("SELECT count(*) FROM rooms WHERE room_id = $1")
        .bind(&clean_room)
        .fetch_one(pool.as_ref())
        .await
        .expect("count rooms");
    assert_eq!(room_exists, 1, "room row must remain untouched");
}

#[tokio::test]
async fn test_delete_membership_tombstones_returns_zero_without_candidates() {
    let (_isolated, pool) = test_pool().await;
    let storage = RetentionStorage::new(&pool);
    let cutoff = 1_700_000_000_000_i64;
    let suffix = uuid::Uuid::new_v4().to_string();

    let room_id = format!("!m_empty_{suffix}:test");
    ensure_room(&pool, &room_id).await;

    let deleted = storage.delete_membership_tombstones_before(cutoff).await.expect("delete tombstones");
    assert_eq!(deleted, 0);
}
