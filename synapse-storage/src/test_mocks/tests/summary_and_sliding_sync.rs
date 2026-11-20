//! InMemoryRoomSummaryStore / InMemorySlidingSyncStore 用例。

use super::*;

// ── InMemoryRoomSummaryStore tests ────────────────────────────────

#[tokio::test]
async fn room_summary_create_and_get() {
    let store = InMemoryRoomSummaryStore::new();
    let summary = store
        .create_summary(crate::room_summary::CreateRoomSummaryRequest {
            room_id: "!r:example.com".into(),
            name: Some("Test Room".into()),
            topic: None,
            room_type: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();
    assert_eq!(summary.room_id, "!r:example.com");
    assert_eq!(summary.name.as_deref(), Some("Test Room"));

    let fetched = store.get_summary("!r:example.com").await.unwrap().unwrap();
    assert_eq!(fetched.room_id, "!r:example.com");
}

#[tokio::test]
async fn room_summary_add_and_get_members() {
    let store = InMemoryRoomSummaryStore::new();
    store
        .create_summary(crate::room_summary::CreateRoomSummaryRequest {
            room_id: "!r:example.com".into(),
            name: None,
            topic: None,
            room_type: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();

    let member = store
        .add_member(crate::room_summary::CreateSummaryMemberRequest {
            room_id: "!r:example.com".into(),
            user_id: "@alice:example.com".into(),
            display_name: Some("Alice".into()),
            avatar_url: None,
            membership: "join".into(),
            is_hero: Some(true),
            last_active_ts: None,
        })
        .await
        .unwrap();
    assert_eq!(member.user_id, "@alice:example.com");
    assert!(member.is_hero);

    let members = store.get_members("!r:example.com").await.unwrap();
    assert_eq!(members.len(), 1);
}

#[tokio::test]
async fn room_summary_state_round_trip() {
    let store = InMemoryRoomSummaryStore::new();
    let state =
        store.set_state("!r:example.com", "m.room.name", "", None, serde_json::json!({"name": "Lobby"})).await.unwrap();
    assert_eq!(state.event_type, "m.room.name");

    let fetched = store.get_state("!r:example.com", "m.room.name", "").await.unwrap().unwrap();
    assert_eq!(fetched.content, serde_json::json!({"name": "Lobby"}));
}

#[tokio::test]
async fn room_summary_stats_update_and_get() {
    let store = InMemoryRoomSummaryStore::new();
    let stats = store.update_stats("!r:example.com", 10, 2, 8, 1, 1024).await.unwrap();
    assert_eq!(stats.total_events, 10);

    let fetched = store.get_stats("!r:example.com").await.unwrap().unwrap();
    assert_eq!(fetched.total_messages, 8);
}

#[tokio::test]
async fn room_summary_queue_lifecycle() {
    let store = InMemoryRoomSummaryStore::new();
    store.queue_update("!r:example.com", "$ev1", "m.room.message", None, 10).await.unwrap();
    store.queue_update("!r:example.com", "$ev2", "m.room.member", Some("@a:ex.com"), 5).await.unwrap();

    let pending = store.get_pending_updates(10).await.unwrap();
    assert_eq!(pending.len(), 2);
    // Highest priority first
    assert_eq!(pending[0].event_id, "$ev1");
    assert_eq!(pending[0].priority, 10);

    store.mark_update_processed(pending[0].id).await.unwrap();
    let remaining = store.get_pending_updates(10).await.unwrap();
    assert_eq!(remaining.len(), 1);
}

// ── InMemorySlidingSyncStore tests ────────────────────────────────

#[tokio::test]
async fn sliding_sync_token_create_and_get() {
    let store = InMemorySlidingSyncStore::new();
    let token = store.create_or_update_token("@alice:ex.com", "DEV1", Some("conn1"), 0).await.unwrap();
    assert_eq!(token.user_id, "@alice:ex.com");
    assert!(token.token.starts_with("sst_"));

    let fetched = store.get_token("@alice:ex.com", "DEV1", Some("conn1")).await.unwrap().unwrap();
    assert_eq!(fetched.id, token.id);

    // B9: 已签发的位点可续传，并返回它自己的 timeline 水位线
    assert_eq!(
        store
            .resolve_pos("@alice:ex.com", "DEV1", Some("conn1"), &token.pos.to_string())
            .await
            .unwrap()
            .map(|t| t.event_stream_pos),
        Some(token.event_stream_pos)
    );
    assert!(store.resolve_pos("@alice:ex.com", "DEV1", Some("conn1"), "bad_pos").await.unwrap().is_none());
}

#[tokio::test]
async fn sliding_sync_list_save_and_get() {
    let store = InMemorySlidingSyncStore::new();
    let list = store
        .save_list("@alice:ex.com", "DEV1", Some("conn1"), "my_list", &["by_name".to_string()], None, None, &[(0, 10)])
        .await
        .unwrap();
    assert_eq!(list.list_key, "my_list");

    let lists = store.get_lists("@alice:ex.com", "DEV1", Some("conn1")).await.unwrap();
    assert_eq!(lists.len(), 1);

    store.delete_list("@alice:ex.com", "DEV1", Some("conn1"), "my_list").await.unwrap();
    let empty = store.get_lists("@alice:ex.com", "DEV1", Some("conn1")).await.unwrap();
    assert!(empty.is_empty());
}

#[tokio::test]
async fn sliding_sync_room_upsert_and_get() {
    let store = InMemorySlidingSyncStore::new();
    let room = store
        .upsert_room(
            "@alice:ex.com",
            "DEV1",
            "!r:ex.com",
            Some("conn1"),
            Some("my_list"),
            100,
            0,
            2,
            true,
            false,
            false,
            false,
            Some("Test Room"),
            None,
            200,
        )
        .await
        .unwrap();
    assert_eq!(room.room_id, "!r:ex.com");
    assert!(room.is_dm);

    let fetched = store.get_room("@alice:ex.com", "DEV1", "!r:ex.com", Some("conn1")).await.unwrap().unwrap();
    assert_eq!(fetched.bump_stamp, Some(100));
    assert_eq!(fetched.notification_count, 2);
}

#[tokio::test]
async fn sliding_sync_rooms_for_list() {
    let store = InMemorySlidingSyncStore::new();
    store
        .upsert_room(
            "@alice:ex.com",
            "DEV1",
            "!r:ex.com",
            Some("conn1"),
            Some("my_list"),
            200,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("Room A"),
            None,
            200,
        )
        .await
        .unwrap();
    store
        .upsert_room(
            "@alice:ex.com",
            "DEV1",
            "!r2:ex.com",
            Some("conn1"),
            Some("my_list"),
            100,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("Room B"),
            None,
            100,
        )
        .await
        .unwrap();

    let rooms = store
        .get_rooms_for_list(crate::sliding_sync::SlidingSyncListQuery {
            user_id: "@alice:ex.com",
            device_id: "DEV1",
            conn_id: Some("conn1"),
            list_key: "my_list",
            start: 0,
            end: 10,
            filters: None,
        })
        .await
        .unwrap();
    assert_eq!(rooms.len(), 2);
    // Higher bump_stamp first
    assert_eq!(rooms[0].room_id, "!r:ex.com");
}

#[tokio::test]
async fn sliding_sync_notification_counts_and_bump() {
    let store = InMemorySlidingSyncStore::new();
    store
        .upsert_room(
            "@alice:ex.com",
            "DEV1",
            "!r:ex.com",
            Some("conn1"),
            Some("my_list"),
            0,
            0,
            0,
            false,
            false,
            false,
            false,
            None,
            None,
            0,
        )
        .await
        .unwrap();

    store.update_notification_counts("@alice:ex.com", "DEV1", "!r:ex.com", Some("conn1"), 5, 10).await.unwrap();
    store.bump_room("@alice:ex.com", "DEV1", "!r:ex.com", Some("conn1"), 42).await.unwrap();

    let room = store.get_room("@alice:ex.com", "DEV1", "!r:ex.com", Some("conn1")).await.unwrap().unwrap();
    assert_eq!(room.highlight_count, 5);
    assert_eq!(room.notification_count, 10);
    assert_eq!(room.bump_stamp, Some(42));
}

#[tokio::test]
async fn sliding_sync_token_cleanup() {
    let store = InMemorySlidingSyncStore::new();
    store.create_or_update_token("@alice:ex.com", "DEV1", Some("conn1"), 0).await.unwrap();
    // Token has a future expiry, so cleanup should remove none
    let removed = store.cleanup_expired_tokens().await.unwrap();
    assert_eq!(removed, 0);
    assert!(store.get_token("@alice:ex.com", "DEV1", Some("conn1")).await.unwrap().is_some());
}

#[tokio::test]
async fn sliding_sync_delete_connection_data() {
    let store = InMemorySlidingSyncStore::new();
    store.create_or_update_token("@alice:ex.com", "DEV1", Some("conn1"), 0).await.unwrap();
    store.save_list("@alice:ex.com", "DEV1", Some("conn1"), "l1", &[], None, None, &[(0, 5)]).await.unwrap();

    store.delete_connection_data("@alice:ex.com", "DEV1", Some("conn1")).await.unwrap();

    assert!(store.get_token("@alice:ex.com", "DEV1", Some("conn1")).await.unwrap().is_none());
    assert!(store.get_lists("@alice:ex.com", "DEV1", Some("conn1")).await.unwrap().is_empty());
}
