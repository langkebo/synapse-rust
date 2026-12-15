use super::*;

/// A room whose state has ever been resolved reads its current state from the
/// **resolved-state record** (`state_groups` + `state_group_state`), not from
/// the event log's `origin_server_ts` derivation.
///
/// This is the read half of F-1's wiring: the record is written when a room's
/// branches conflict, and from then on it — not the timestamp — names the
/// winner for each `(event_type, state_key)`.
///
/// A room with no record fails both current-state reads closed (A1); the explicit
/// derivation is still reachable for the write path's seeding, and it is what
/// names the *wrong* winner (the sender's clock).
#[tokio::test]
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

    // A1：没有记录 ⇒ 两条"当前状态"读路径都 fail-closed。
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

#[tokio::test]
async fn test_delete_room_events_does_not_delete_other_room_across_partitions() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let target_room = format!("!evt_del_target_{}:example.com", uuid::Uuid::new_v4());
    let other_room = format!("!evt_del_other_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@deleter:example.com";

    ensure_test_room(&pool, &target_room).await;
    ensure_test_room(&pool, &other_room).await;
    ensure_test_user(&pool, user_id).await;

    // 两个房间各写入足够多的行，确保分布在多个 HASH(event_id) 分区且存在
    // 跨分区相同 ctid；旧 ctid 谓词会连带删掉其他房间的行。
    let mut other_ids = Vec::new();
    for idx in 0..64 {
        for (prefix, room_id, record) in [("t", &target_room, false), ("o", &other_room, true)] {
            let event_id = format!("$del_{prefix}_{idx}_{}:example.com", uuid::Uuid::new_v4());
            let params = CreateEventParams {
                event_id: event_id.clone(),
                room_id: room_id.clone(),
                user_id: user_id.to_string(),
                event_type: "m.room.message".to_string(),
                content: serde_json::json!({"body": "partition regression"}),
                state_key: None,
                origin_server_ts: current_timestamp_millis(),
                redacts: None,
            };
            storage.create_event(params, None).await.unwrap();
            if record {
                other_ids.push(event_id);
            }
        }
    }

    storage.delete_room_events(&target_room).await.expect("delete_room_events should succeed");
    assert_eq!(storage.count_room_events(&target_room).await.unwrap(), 0, "target room must be fully deleted");
    assert_eq!(
        storage.count_room_events(&other_room).await.unwrap(),
        other_ids.len() as i64,
        "other room events must survive cross-partition deletion"
    );
}
