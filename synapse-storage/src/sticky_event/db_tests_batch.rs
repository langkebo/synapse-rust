// PERF-13: batched sticky read used by sliding sync's room prefetch.

use super::db_tests::{ensure_test_room, ensure_test_user, test_pool};
use super::*;

/// The batch read must return exactly what per-room reads return:
/// same dedup/visibility precedence, same expiry filtering, grouped by room,
/// and untouched by duplicate ids.
#[tokio::test]
async fn test_get_all_is_sticky_events_batch_matches_per_room_reads() {
    let (_isolated, pool) = test_pool().await;
    let storage = StickyEventStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4();
    let room_a = format!("!sticky_batch_a_{suffix}:test.com");
    let room_b = format!("!sticky_batch_b_{suffix}:test.com");
    let room_empty = format!("!sticky_batch_empty_{suffix}:test.com");
    let user_id = format!("@sticky_batch_user_{suffix}:test.com");
    let origin = "remote-batch.example";

    ensure_test_user(&pool, &user_id).await;
    for room in [&room_a, &room_b, &room_empty] {
        ensure_test_room(&pool, room).await;
    }

    // Room A: one room-level pin, one user pin overriding the same event_type,
    // plus an expired user pin that must be filtered out.
    storage
        .set_is_sticky_event(&room_a, origin, "$batch_a_msg_origin:test.com", "m.room.message", true, None)
        .await
        .unwrap();
    storage
        .set_is_sticky_event(&room_a, &user_id, "$batch_a_msg_own:test.com", "m.room.message", true, None)
        .await
        .unwrap();
    storage
        .set_is_sticky_event(&room_a, &user_id, "$batch_a_topic:test.com", "m.room.topic", true, None)
        .await
        .unwrap();
    storage
        .set_is_sticky_event(&room_a, &user_id, "$batch_a_expired:test.com", "m.room.name", true, Some(60_000))
        .await
        .unwrap();
    sqlx::query("UPDATE room_sticky_events SET expires_at = $1 WHERE room_id = $2 AND event_type = 'm.room.name'")
        .bind(current_timestamp_millis() - 1_000)
        .bind(&room_a)
        .execute(&*pool)
        .await
        .unwrap();

    // Room B: only a room-level pin.
    storage.set_is_sticky_event(&room_b, origin, "$batch_b_msg:test.com", "m.room.message", true, None).await.unwrap();

    let requested = vec![room_a.clone(), room_b.clone(), room_a.clone(), room_empty.clone()];
    let batch = storage.get_all_is_sticky_events_batch(&requested, &user_id).await.unwrap();

    assert_eq!(
        batch.keys().cloned().collect::<std::collections::HashSet<_>>(),
        [room_a.clone(), room_b.clone()].into_iter().collect(),
        "only rooms with live pins may appear; empty room and duplicate ids fold"
    );

    for room in [&room_a, &room_b] {
        let per_room = storage.get_all_is_sticky_events(room, &user_id).await.unwrap();
        let batched = batch.get(room).cloned().unwrap_or_default();
        let summarize = |events: &[StickyEvent]| -> Vec<(String, String, String, bool)> {
            events.iter().map(|e| (e.room_id.clone(), e.event_type.clone(), e.event_id.clone(), e.is_sticky)).collect()
        };
        assert_eq!(summarize(&batched), summarize(&per_room), "batch and per-room reads must agree for {room}");
    }

    let room_a_rows = &batch[&room_a];
    assert_eq!(room_a_rows.len(), 2, "m.room.message and m.room.topic only; expired m.room.name is gone");
    let msg = room_a_rows.iter().find(|e| e.event_type == "m.room.message").expect("message pin");
    assert_eq!(msg.event_id, "$batch_a_msg_own:test.com", "user row must outrank the room-level row");
    let topic = room_a_rows.iter().find(|e| e.event_type == "m.room.topic").expect("topic pin");
    assert_eq!(topic.event_id, "$batch_a_topic:test.com");
    assert_eq!(batch[&room_b][0].event_id, "$batch_b_msg:test.com");
    assert_eq!(
        storage.get_all_is_sticky_events_batch(&[], &user_id).await.unwrap().len(),
        0,
        "empty input -> empty map"
    );
}
