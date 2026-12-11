//! BE-07: MSC3083 restricted-join allow-list authorization tests.
//!
//! The fixture lives here rather than in `actions_tests.rs` so that file stays
//! under the 600-line ceiling.

use super::*;

const SPACE_ID: &str = "!space:localhost";

/// Build a restricted room whose `allow` list names `SPACE_ID`, with `@bob`
/// holding a `join` row for that space. `replicate_space` controls whether the
/// space has a local room record: `false` simulates a stale membership row for
/// a space we no longer hold. `with_authorising_user` additionally joins the
/// room creator to `ROOM_ID`, making them a candidate authorising user.
async fn build_restricted_allow_service(
    replicate_space: bool,
    with_authorising_user: bool,
) -> (MembershipService, Arc<InMemoryEventStore>) {
    let member_store = InMemoryMemberStore::new();
    member_store.add_member(SPACE_ID, USER_ID, "join", None).await.unwrap();
    if with_authorising_user {
        member_store.add_member(SPACE_ID, "@alice:localhost", "join", None).await.unwrap();
        member_store.add_member(ROOM_ID, "@alice:localhost", "join", None).await.unwrap();
    }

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

    let svc = assemble_join_service(member_store, event_store.clone(), room_store, permissive_gate()).await;
    (svc, event_store)
}

/// A user joined to a space named in the `allow` list may join the restricted
/// room without an invite, provided the space is locally replicated.
#[tokio::test]
async fn restricted_join_with_joined_space_succeeds() {
    let (svc, _) = build_restricted_allow_service(true, false).await;

    let result = svc.join_room(ROOM_ID, USER_ID).await;
    assert!(result.is_ok(), "join via a locally replicated allow space should succeed");
}

/// BIZ-01 回归：受限加入落库的 `m.room.member` 必须带
/// `join_authorised_via_users_server`。缺这个键时，对端 `state_map_auth` 会以
/// "Join event is missing authorising user" 拒绝该 join，两边状态从此分叉。
#[tokio::test]
async fn restricted_join_writes_authorising_user_into_member_event() {
    let (svc, event_store) = build_restricted_allow_service(true, true).await;

    svc.join_room(ROOM_ID, USER_ID).await.expect("成员空间内的受限加入应成功");

    let events = event_store.get_room_events(ROOM_ID, 50).await.unwrap();
    let join_event = events
        .iter()
        .find(|event| event.event_type == "m.room.member" && event.user_id == USER_ID)
        .expect("join 的 m.room.member 应已落库");
    assert_eq!(join_event.content["membership"], "join");
    assert_eq!(
        join_event.content["join_authorised_via_users_server"], "@alice:localhost",
        "BIZ-01: 受限加入必须写入授权用户，否则对端无法校验（内容：{}）",
        join_event.content
    );
}

/// A stale `join` row for an allow-listed space we no longer replicate must not
/// authorise the join — without the space's state we cannot verify the
/// membership, so the predicate fails closed.
#[tokio::test]
async fn restricted_join_with_unreplicated_space_fails_closed() {
    let (svc, _) = build_restricted_allow_service(false, false).await;

    let err = svc.join_room(ROOM_ID, USER_ID).await.unwrap_err();
    assert_eq!(err, ApiError::forbidden("You are not invited to this room"));
}
