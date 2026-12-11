//! Regression tests for the STO-03/04/05 storage remediation batch.

use super::*;
use sqlx::{Pool, Postgres};
use synapse_common::current_timestamp_millis;

async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<Pool<Postgres>>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

async fn insert_room(pool: &Pool<Postgres>, room_id: &str, created_ts: i64) {
    sqlx::query(
        r#"INSERT INTO rooms (room_id, creator, join_rules, room_version, is_public, history_visibility, created_ts, last_activity_ts)
           VALUES ($1, '@creator:example.com', 'invite', '10', false, 'joined', $2, $2)"#,
    )
    .bind(room_id)
    .bind(created_ts)
    .execute(pool)
    .await
    .expect("insert room");
}

async fn insert_event(pool: &Pool<Postgres>, room_id: &str, event_id: &str) {
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, origin_server_ts)
           VALUES ($1, $2, '@creator:example.com', '@creator:example.com', 'm.room.message', '{}'::jsonb, 1)"#,
    )
    .bind(event_id)
    .bind(room_id)
    .execute(pool)
    .await
    .expect("insert event");
}

async fn count_room_events(pool: &Pool<Postgres>, room_id: &str) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM events WHERE room_id = $1")
        .bind(room_id)
        .fetch_one(pool)
        .await
        .expect("count events")
}

/// STO-03: events are removed in committed batches and the delete is resumable.
#[tokio::test]
async fn delete_room_removes_batched_events_and_is_idempotent() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomStorage::new(&pool);
    let room_id = format!("!sto03_{}:example.com", uuid::Uuid::new_v4());
    let now = current_timestamp_millis();

    insert_room(&pool, &room_id, now).await;
    for i in 0..3 {
        insert_event(&pool, &room_id, &format!("$sto03_{i}_{}:example.com", uuid::Uuid::new_v4())).await;
    }

    let deleted = storage.delete_room(&room_id).await.expect("delete_room");
    assert_eq!(deleted, 3, "all three events must be counted as deleted");
    assert!(!storage.room_exists(&room_id).await.expect("room_exists"));
    assert_eq!(count_room_events(&pool, &room_id).await, 0);

    // A retry after the room is gone must not fail and must delete nothing.
    assert_eq!(storage.delete_room(&room_id).await.expect("second delete_room"), 0);
}

/// STO-04: empty rooms are removed together with their events in one
/// transaction, and the selection is bounded per run.
#[tokio::test]
async fn cleanup_abnormal_data_deletes_empty_rooms_and_keeps_joined_rooms() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomStorage::new(&pool);
    let old_ts = current_timestamp_millis() - 48 * 60 * 60 * 1000;
    let suffix = uuid::Uuid::new_v4();

    let empty_room = format!("!sto04_empty_{suffix}:example.com");
    insert_room(&pool, &empty_room, old_ts).await;
    insert_event(&pool, &empty_room, &format!("$sto04_{suffix}:example.com")).await;

    let joined_room = format!("!sto04_joined_{suffix}:example.com");
    let user_id = format!("@sto04_{suffix}:example.com");
    insert_room(&pool, &joined_room, old_ts).await;
    sqlx::query(
        r#"INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3)
           ON CONFLICT (user_id) DO NOTHING"#,
    )
    .bind(&user_id)
    .bind(user_id.trim_start_matches('@'))
    .bind(old_ts)
    .execute(pool.as_ref())
    .await
    .expect("insert user");
    sqlx::query(
        r#"INSERT INTO room_memberships (room_id, user_id, membership, joined_ts)
           VALUES ($1, $2, 'join', $3)"#,
    )
    .bind(&joined_room)
    .bind(&user_id)
    .bind(old_ts)
    .execute(pool.as_ref())
    .await
    .expect("insert membership");

    let results = storage.cleanup_abnormal_data(Some(24 * 60 * 60 * 1000)).await.expect("cleanup");

    assert_eq!(results["deleted_empty_rooms"], serde_json::json!(1), "only the empty room should be selected");
    assert_eq!(results["deleted_events_in_empty_rooms"], serde_json::json!(1), "its events must be deleted too");
    assert!(!storage.room_exists(&empty_room).await.expect("room_exists"));
    assert_eq!(count_room_events(&pool, &empty_room).await, 0);
    assert!(storage.room_exists(&joined_room).await.expect("room_exists"), "rooms with joined members must survive");
}

/// STO-05: the admin room list reads the maintained `joined_member_count`
/// column instead of aggregating `room_memberships` for every room.
#[tokio::test]
async fn get_all_rooms_with_members_uses_room_summary_counter() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomStorage::new(&pool);
    let room_id = format!("!sto05_{}:example.com", uuid::Uuid::new_v4());
    let now = current_timestamp_millis();

    insert_room(&pool, &room_id, now).await;

    // Two actual joined memberships: the summary counter (5) must win over COUNT(*).
    for i in 0..2 {
        let user_id = format!("@sto05_{i}_{}:example.com", uuid::Uuid::new_v4());
        sqlx::query(
            r#"INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3)
               ON CONFLICT (user_id) DO NOTHING"#,
        )
        .bind(&user_id)
        .bind(user_id.trim_start_matches('@'))
        .bind(now)
        .execute(pool.as_ref())
        .await
        .expect("insert user");
        sqlx::query(
            r#"INSERT INTO room_memberships (room_id, user_id, membership, joined_ts)
               VALUES ($1, $2, 'join', $3)"#,
        )
        .bind(&room_id)
        .bind(&user_id)
        .bind(now)
        .execute(pool.as_ref())
        .await
        .expect("insert membership");
    }

    // Written after the memberships so the INSERT trigger cannot bump these values.
    sqlx::query(
        r#"INSERT INTO room_summaries (room_id, member_count, joined_member_count, updated_ts, created_ts)
           VALUES ($1, 7, 5, $2, $2)"#,
    )
    .bind(&room_id)
    .bind(now)
    .execute(pool.as_ref())
    .await
    .expect("insert room summary");

    let (rooms, _next) =
        storage.get_all_rooms_with_members(10, None, RoomSearchOrder::Created).await.expect("list rooms");
    let (_, joined) = rooms.iter().find(|(room, _)| room.room_id == room_id).expect("room present in list");
    assert_eq!(*joined, 5, "joined_members must come from room_summaries.joined_member_count");
}
