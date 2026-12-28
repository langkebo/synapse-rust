//! Tests for single-DM `com.hula.privacy` state write relaxation (B-18).

use super::super::test_harness::build_test_auth_service;
use super::tests::{default_power_levels, member, state_event, ALICE, BOB, CAROL};

#[tokio::test]
async fn dm_member_can_write_privacy_state_when_events_override_is_missing() {
    let h = build_test_auth_service();
    let room = "!dm-privacy:test.server";
    h.member_store.seed_members(vec![member(room, ALICE, "join"), member(room, CAROL, "join")]).await;
    h.event_store
        .seed_events(vec![
            state_event(
                room,
                "$create_dm",
                ALICE,
                "m.room.create",
                serde_json::json!({"creator": ALICE, "is_direct": true, "room_version": "12"}),
            ),
            state_event(
                room,
                "$pl_dm",
                ALICE,
                "m.room.power_levels",
                serde_json::json!({
                    "users": {},
                    "users_default": 0,
                    "events_default": 0,
                    "state_default": 50
                }),
            ),
        ])
        .await;
    assert_eq!(h.service.get_required_state_event_power_level(room, "com.hula.privacy").await.unwrap(), 0);
    // 非创建者普通成员（PL 0）可以恢复/切换私密状态
    assert!(h.service.verify_state_event_write(room, CAROL, "com.hula.privacy").await.is_ok());
    // 其他状态事件仍受 state_default(50) 约束
    assert!(h.service.verify_state_event_write(room, CAROL, "m.room.topic").await.is_err());
}

#[tokio::test]
async fn privacy_state_relaxation_does_not_apply_to_group_or_non_direct_rooms() {
    let h = build_test_auth_service();
    let group = "!group-privacy:test.server";
    h.member_store
        .seed_members(vec![member(group, ALICE, "join"), member(group, BOB, "join"), member(group, CAROL, "join")])
        .await;
    h.event_store
        .seed_events(vec![
            state_event(
                group,
                "$create_group",
                ALICE,
                "m.room.create",
                serde_json::json!({"creator": ALICE, "is_direct": true, "room_version": "12"}),
            ),
            state_event(group, "$pl_group", ALICE, "m.room.power_levels", default_power_levels()),
        ])
        .await;
    assert_eq!(h.service.get_required_state_event_power_level(group, "com.hula.privacy").await.unwrap(), 50);
    assert!(h.service.verify_state_event_write(group, CAROL, "com.hula.privacy").await.is_err());

    let room = "!non-direct-privacy:test.server";
    h.member_store.seed_members(vec![member(room, ALICE, "join"), member(room, CAROL, "join")]).await;
    h.event_store
        .seed_events(vec![
            state_event(
                room,
                "$create_room",
                ALICE,
                "m.room.create",
                serde_json::json!({"creator": ALICE, "room_version": "12"}),
            ),
            state_event(
                room,
                "$pl_room",
                ALICE,
                "m.room.power_levels",
                serde_json::json!({"users": {}, "users_default": 0, "state_default": 50}),
            ),
        ])
        .await;
    assert_eq!(h.service.get_required_state_event_power_level(room, "com.hula.privacy").await.unwrap(), 50);
    assert!(h.service.verify_state_event_write(room, CAROL, "com.hula.privacy").await.is_err());
}

#[tokio::test]
async fn dm_privacy_respects_explicit_events_override() {
    let h = build_test_auth_service();
    let room = "!dm-explicit-privacy:test.server";
    h.member_store.seed_members(vec![member(room, ALICE, "join"), member(room, CAROL, "join")]).await;
    h.event_store
        .seed_events(vec![
            state_event(
                room,
                "$create_dm_explicit",
                ALICE,
                "m.room.create",
                serde_json::json!({"creator": ALICE, "is_direct": true, "room_version": "12"}),
            ),
            state_event(
                room,
                "$pl_dm_explicit",
                ALICE,
                "m.room.power_levels",
                serde_json::json!({
                    "users": {},
                    "users_default": 0,
                    "events": {"com.hula.privacy": 50},
                    "state_default": 50
                }),
            ),
        ])
        .await;
    assert_eq!(h.service.get_required_state_event_power_level(room, "com.hula.privacy").await.unwrap(), 50);
    assert!(h.service.verify_state_event_write(room, CAROL, "com.hula.privacy").await.is_err());
}
