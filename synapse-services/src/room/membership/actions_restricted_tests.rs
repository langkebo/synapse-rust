//! BE-07: MSC3083 restricted-join allow-list authorization tests.
//!
//! The fixture lives here rather than in `actions_tests.rs` so that file stays
//! under the 600-line ceiling.

use super::*;

const SPACE_ID: &str = "!space:localhost";

/// Build a restricted room whose `allow` list names `SPACE_ID`, with `@bob`
/// holding a `join` row for that space. `replicate_space` controls whether the
/// space has a local room record: `false` simulates a stale membership row for
/// a space we no longer hold.
async fn build_restricted_allow_service(replicate_space: bool) -> MembershipService {
    let member_store = InMemoryMemberStore::new();
    member_store.add_member(SPACE_ID, USER_ID, "join", None).await.unwrap();

    let event_store = Arc::new(InMemoryEventStore::new());
    let room_store = InMemoryRoomStore::new();
    room_store.create_room(ROOM_ID, "@alice:localhost", "restricted", "10", false).await.unwrap();
    if replicate_space {
        room_store.create_room(SPACE_ID, "@alice:localhost", "public", "10", false).await.unwrap();
    }
    event_store
        .create_event(synapse_storage::CreateEventParams {
            event_id: "$join_rules:localhost".to_string(),
            room_id: ROOM_ID.to_string(),
            user_id: "@alice:localhost".to_string(),
            event_type: "m.room.join_rules".to_string(),
            content: serde_json::json!({
                "join_rule": "restricted",
                "allow": [{ "type": "m.room_membership", "room_id": SPACE_ID }],
            }),
            state_key: Some("".to_string()),
            origin_server_ts: 1_000,
            redacts: None,
        })
        .await
        .unwrap();

    assemble_join_service(member_store, event_store, room_store, permissive_gate()).await
}

/// A user joined to a space named in the `allow` list may join the restricted
/// room without an invite, provided the space is locally replicated.
#[tokio::test]
async fn restricted_join_with_joined_space_succeeds() {
    let svc = build_restricted_allow_service(true).await;

    let result = svc.join_room(ROOM_ID, USER_ID).await;
    assert!(result.is_ok(), "join via a locally replicated allow space should succeed");
}

/// A stale `join` row for an allow-listed space we no longer replicate must not
/// authorise the join — without the space's state we cannot verify the
/// membership, so the predicate fails closed.
#[tokio::test]
async fn restricted_join_with_unreplicated_space_fails_closed() {
    let svc = build_restricted_allow_service(false).await;

    let err = svc.join_room(ROOM_ID, USER_ID).await.unwrap_err();
    assert_eq!(err, ApiError::forbidden("You are not invited to this room"));
}
