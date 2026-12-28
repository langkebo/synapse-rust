//! Power-level authorization unit tests (moved out of `power_levels.rs` to keep it under the line ratchet).

//! T1 修复的 TDD 测试：对 13 个授权判定函数的真实单元测试。
//!
//! 此前本模块（574 行授权原语）零直接单测，`tests/unit/security_critical_tests.rs`
//! 中的同名测试仅内联重算整数比较、从不调用真实服务。以下测试通过内存 mock
//! （InMemoryMemberStore / InMemoryEventStore）构造房间状态，断言真实放行/拒绝路径。

use super::super::test_harness::{build_test_auth_service, TestAuthHarness};
use super::CREATOR_POWER_LEVEL;
use synapse_storage::event::RoomEvent;
use synapse_storage::membership::RoomMember;

pub(super) const ROOM: &str = "!room:test.server";
pub(super) const ALICE: &str = "@alice:test.server"; // power 100（创建者）
pub(super) const BOB: &str = "@bob:test.server"; // power 50（moderator）
pub(super) const CAROL: &str = "@carol:test.server"; // power 0（普通成员）
pub(super) const DAVE: &str = "@dave:test.server"; // 非成员

pub(super) fn member(room_id: &str, user_id: &str, membership: &str) -> RoomMember {
    RoomMember {
        room_id: room_id.to_string(),
        user_id: user_id.to_string(),
        sender: None,
        membership: membership.to_string(),
        event_id: None,
        event_type: None,
        display_name: None,
        avatar_url: None,
        is_banned: None,
        invite_token: None,
        updated_ts: None,
        joined_ts: None,
        left_ts: None,
        reason: None,
        banned_by: None,
        ban_reason: None,
        banned_ts: None,
        join_reason: None,
    }
}

pub(super) fn state_event(
    room_id: &str,
    event_id: &str,
    sender: &str,
    event_type: &str,
    content: serde_json::Value,
) -> RoomEvent {
    RoomEvent {
        event_id: event_id.to_string(),
        room_id: room_id.to_string(),
        user_id: sender.to_string(),
        event_type: event_type.to_string(),
        content,
        state_key: Some(String::new()),
        depth: 1,
        origin_server_ts: 1_700_000_000_000,
        processed_ts: 1_700_000_000_000,
        not_before: 0,
        status: None,
        origin: "test.server".to_string(),
        stream_ordering: None,
        redacts: None,
        unsigned: None,
    }
}

pub(super) fn default_power_levels() -> serde_json::Value {
    serde_json::json!({
        "users": { ALICE: 100, BOB: 50 },
        "users_default": 0,
        "events_default": 0,
        "state_default": 50,
        "ban": 50,
        "kick": 50,
        "redact": 50,
        "invite": 0
    })
}

/// 标准房间：alice 创建（create 事件提供创建者），power_levels 如上。
pub(super) async fn harness_with_room() -> TestAuthHarness {
    let h = build_test_auth_service();
    h.member_store
        .seed_members(vec![member(ROOM, ALICE, "join"), member(ROOM, BOB, "join"), member(ROOM, CAROL, "join")])
        .await;
    h.event_store
        .seed_events(vec![
            state_event(
                ROOM,
                "$create",
                ALICE,
                "m.room.create",
                serde_json::json!({"creator": ALICE, "room_version": "10"}),
            ),
            state_event(ROOM, "$pl", ALICE, "m.room.power_levels", default_power_levels()),
        ])
        .await;
    h
}

// ── get_user_power_level ─────────────────────────────────────────

#[tokio::test]
async fn power_level_explicit_entry_wins() {
    let h = harness_with_room().await;
    assert_eq!(h.service.get_user_power_level(ROOM, ALICE).await.unwrap(), 100);
    assert_eq!(h.service.get_user_power_level(ROOM, BOB).await.unwrap(), 50);
}

#[tokio::test]
async fn power_level_falls_back_to_users_default() {
    let h = harness_with_room().await;
    // CAROL 在 users 中无条目 → users_default = 0
    assert_eq!(h.service.get_user_power_level(ROOM, CAROL).await.unwrap(), 0);
}

#[tokio::test]
async fn power_level_non_member_is_minus_one() {
    let h = harness_with_room().await;
    assert_eq!(h.service.get_user_power_level(ROOM, DAVE).await.unwrap(), -1);
}

#[tokio::test]
async fn power_level_creator_fallback_when_no_power_levels_event() {
    let h = build_test_auth_service();
    let room2 = "!room2:test.server";
    h.member_store.seed_members(vec![member(room2, DAVE, "join"), member(room2, BOB, "join")]).await;
    // 只有 create 事件，无 power_levels 事件：创建者 100，其他成员 0
    h.event_store
        .seed_events(vec![state_event(
            room2,
            "$create2",
            DAVE,
            "m.room.create",
            serde_json::json!({"creator": DAVE, "room_version": "10"}),
        )])
        .await;
    assert_eq!(h.service.get_user_power_level(room2, DAVE).await.unwrap(), 100);
    assert_eq!(h.service.get_user_power_level(room2, BOB).await.unwrap(), 0);
}

// ── verify_message_event_write / verify_state_event_write ────────

#[tokio::test]
async fn message_write_allowed_for_joined_member() {
    let h = harness_with_room().await;
    assert!(h.service.verify_message_event_write(ROOM, CAROL, "m.room.message").await.is_ok());
}

#[tokio::test]
async fn message_write_rejected_for_non_member() {
    let h = harness_with_room().await;
    assert!(h.service.verify_message_event_write(ROOM, DAVE, "m.room.message").await.is_err());
}

#[tokio::test]
async fn state_write_respects_state_default() {
    let h = harness_with_room().await;
    // state_default = 50：BOB(50) 放行，CAROL(0) 拒绝
    assert!(h.service.verify_state_event_write(ROOM, BOB, "m.room.topic").await.is_ok());
    assert!(h.service.verify_state_event_write(ROOM, CAROL, "m.room.topic").await.is_err());
}

#[tokio::test]
async fn state_write_respects_events_override() {
    let h = build_test_auth_service();
    let room = "!room3:test.server";
    h.member_store.seed_members(vec![member(room, BOB, "join")]).await;
    let mut pl = default_power_levels();
    pl["events"] = serde_json::json!({"m.room.topic": 75});
    h.event_store
        .seed_events(vec![
            state_event(room, "$create3", BOB, "m.room.create", serde_json::json!({"creator": BOB})),
            state_event(room, "$pl3", BOB, "m.room.power_levels", pl),
        ])
        .await;
    // events["m.room.topic"] = 75 > BOB(50) → 拒绝
    assert!(h.service.verify_state_event_write(room, BOB, "m.room.topic").await.is_err());
}

// ── verify_power_levels_change ───────────────────────────────────

#[tokio::test]
async fn power_levels_change_cannot_elevate_above_self() {
    let h = harness_with_room().await;
    // BOB(50) 试图把 CAROL 提到 75（超过自己）→ 拒绝
    let new = serde_json::json!({"users": {CAROL: 75}});
    assert!(h.service.verify_power_levels_change(ROOM, BOB, &new).await.is_err());
    // ALICE(100) 把 BOB 提到 75 → 放行
    let ok = serde_json::json!({"users": {BOB: 75}});
    assert!(h.service.verify_power_levels_change(ROOM, ALICE, &ok).await.is_ok());
}

#[tokio::test]
async fn power_levels_change_cannot_touch_equal_or_higher_user() {
    let h = harness_with_room().await;
    // BOB(50) 试图改动 ALICE(100) 的等级 → 拒绝
    let new = serde_json::json!({"users": {ALICE: 0}});
    assert!(h.service.verify_power_levels_change(ROOM, BOB, &new).await.is_err());
}

#[tokio::test]
async fn power_levels_change_scalar_above_self_rejected() {
    let h = harness_with_room().await;
    // BOB(50) 试图把 kick 阈值改成 75（超过自己）→ 拒绝
    let new = serde_json::json!({"kick": 75});
    assert!(h.service.verify_power_levels_change(ROOM, BOB, &new).await.is_err());
}

// ── verify_room_moderator / verify_room_admin ────────────────────

#[tokio::test]
async fn moderator_check_uses_state_default() {
    let h = harness_with_room().await;
    assert!(h.service.verify_room_moderator(ROOM, BOB).await.is_ok());
    assert!(h.service.verify_room_moderator(ROOM, CAROL).await.is_err());
}

#[tokio::test]
async fn admin_check_requires_100() {
    let h = harness_with_room().await;
    assert!(h.service.verify_room_admin(ROOM, ALICE).await.is_ok());
    assert!(h.service.verify_room_admin(ROOM, BOB).await.is_err());
}

// ── can_kick_user / can_ban_user / can_unban_user ────────────────

#[tokio::test]
async fn kick_allowed_for_moderator_on_lower_power_member() {
    let h = harness_with_room().await;
    assert!(h.service.can_kick_user(ROOM, BOB, CAROL).await.is_ok());
}

#[tokio::test]
async fn kick_rejected_when_actor_below_kick_threshold() {
    let h = harness_with_room().await;
    // CAROL(0) < kick(50)
    assert!(h.service.can_kick_user(ROOM, CAROL, BOB).await.is_err());
}

#[tokio::test]
async fn kick_rejected_when_target_equal_or_higher_power() {
    let h = harness_with_room().await;
    // BOB(50) 不能踢 ALICE(100)
    assert!(h.service.can_kick_user(ROOM, BOB, ALICE).await.is_err());
    // 同等级也不可（严格大于才可踢）
    assert!(h.service.can_kick_user(ROOM, BOB, BOB).await.is_err());
}

#[tokio::test]
async fn kick_rejected_when_target_is_room_creator() {
    let h = harness_with_room().await;
    // ALICE(100) 权力足够，但目标是创建者（create 事件 creator = ALICE 自身不行；
    // 构造 BOB 为创建者、ALICE 为管理员的房间来验证创建者豁免）
    let room = "!room4:test.server";
    h.member_store.seed_members(vec![member(room, ALICE, "join"), member(room, BOB, "join")]).await;
    h.event_store
        .seed_events(vec![
            state_event(
                room,
                "$create4",
                BOB,
                "m.room.create",
                serde_json::json!({"creator": BOB, "room_version": "10"}),
            ),
            state_event(room, "$pl4", BOB, "m.room.power_levels", default_power_levels()),
        ])
        .await;
    assert!(h.service.can_kick_user(room, ALICE, BOB).await.is_err(), "创建者不可被踢");
    assert!(h.service.can_ban_user(room, ALICE, BOB).await.is_err(), "创建者不可被封禁");
}

#[tokio::test]
async fn ban_allowed_and_threshold_enforced() {
    let h = harness_with_room().await;
    assert!(h.service.can_ban_user(ROOM, BOB, CAROL).await.is_ok());
    assert!(h.service.can_ban_user(ROOM, CAROL, BOB).await.is_err());
    assert!(h.service.can_ban_user(ROOM, BOB, ALICE).await.is_err());
}

#[tokio::test]
async fn unban_requires_ban_threshold_and_strictly_higher_power() {
    let h = harness_with_room().await;
    assert!(h.service.can_unban_user(ROOM, BOB, CAROL).await.is_ok());
    assert!(h.service.can_unban_user(ROOM, CAROL, BOB).await.is_err());
    assert!(h.service.can_unban_user(ROOM, BOB, ALICE).await.is_err());
}

// ── can_redact_event（v1-v10 vs v11+ 规则）────────────────────────

#[tokio::test]
async fn redact_v10_requires_redact_threshold_even_for_self() {
    let h = harness_with_room().await;
    // v10 房间：无自我撤回豁免。BOB(50) >= redact(50) 放行；CAROL(0) 即使撤回自己的也拒绝
    assert!(h.service.can_redact_event(ROOM, BOB, CAROL).await.is_ok());
    assert!(h.service.can_redact_event(ROOM, CAROL, CAROL).await.is_err());
}

#[tokio::test]
async fn redact_v11_allows_self_redaction_below_threshold() {
    let h = build_test_auth_service();
    let room = "!room5:test.server";
    h.member_store.seed_members(vec![member(room, CAROL, "join"), member(room, BOB, "join")]).await;
    h.event_store
        .seed_events(vec![
            state_event(
                room,
                "$create5",
                BOB,
                "m.room.create",
                serde_json::json!({"creator": BOB, "room_version": "11"}),
            ),
            state_event(room, "$pl5", BOB, "m.room.power_levels", default_power_levels()),
        ])
        .await;
    // v11（MSC2174）：CAROL(0) 可撤回自己的事件，但不能撤回他人的
    assert!(h.service.can_redact_event(room, CAROL, CAROL).await.is_ok());
    assert!(h.service.can_redact_event(room, CAROL, BOB).await.is_err());
}

#[tokio::test]
async fn redact_rejected_for_non_member() {
    let h = harness_with_room().await;
    assert!(h.service.can_redact_event(ROOM, DAVE, DAVE).await.is_err());
}

// ── get_required_*_power_level ───────────────────────────────────

#[tokio::test]
async fn required_levels_follow_content_and_defaults() {
    let h = harness_with_room().await;
    // state_default = 50
    assert_eq!(h.service.get_required_state_event_power_level(ROOM, "m.room.topic").await.unwrap(), 50);
    // m.room.power_levels 在有 power_levels 事件时走 state_default（50），
    // 特例 100 仅在无 power_levels 事件时作为兜底。
    assert_eq!(h.service.get_required_state_event_power_level(ROOM, "m.room.power_levels").await.unwrap(), 50);
    // events_default = 0
    assert_eq!(h.service.get_required_message_event_power_level(ROOM, "m.room.message").await.unwrap(), 0);
}

#[tokio::test]
async fn required_state_event_power_level_fallback_100_when_no_pl_event() {
    // 无 power_levels 事件时，m.room.power_levels 特例返回 100
    let h = build_test_auth_service();
    let room = "!no_pl:test.server";
    h.member_store.seed_members(vec![member(room, ALICE, "join")]).await;
    h.event_store
        .seed_events(vec![state_event(
            room,
            "$create_no_pl",
            ALICE,
            "m.room.create",
            serde_json::json!({"creator": ALICE}),
        )])
        .await;
    assert_eq!(h.service.get_required_state_event_power_level(room, "m.room.power_levels").await.unwrap(), 100);
}

// ── E-2 / MSC4289: creators have unlimited power in v12+ ───────────────

/// A v12 room whose create event names `additional_creators` and whose
/// power_levels tries to demote them.
async fn v12_harness(create_content: serde_json::Value, pl: serde_json::Value) -> TestAuthHarness {
    let h = build_test_auth_service();
    h.member_store
        .seed_members(vec![member(ROOM, ALICE, "join"), member(ROOM, BOB, "join"), member(ROOM, CAROL, "join")])
        .await;
    h.event_store
        .seed_events(vec![
            state_event(ROOM, "$create", ALICE, "m.room.create", create_content),
            state_event(ROOM, "$pl", ALICE, "m.room.power_levels", pl),
        ])
        .await;
    h
}

/// The creator cannot be demoted by a power_levels event: the check runs
/// before the event is read, so `users: {ALICE: 0}` has no effect. (Before
/// E-2 the PL entry was read first, which is G-32.)
#[tokio::test]
async fn v12_creator_cannot_be_demoted_by_power_levels() {
    let mut pl = default_power_levels();
    pl["users"] = serde_json::json!({ALICE: 0, BOB: 50});
    let h = v12_harness(serde_json::json!({"creator": ALICE, "room_version": "12"}), pl).await;

    assert_eq!(
        h.service.get_user_power_level(ROOM, ALICE).await.unwrap(),
        CREATOR_POWER_LEVEL,
        "a v12 creator keeps unlimited power even when power_levels names them"
    );
    // A non-creator is unaffected.
    assert_eq!(h.service.get_user_power_level(ROOM, BOB).await.unwrap(), 50);
}

/// MSC4289: every `additional_creators` entry is a creator too.
#[tokio::test]
async fn v12_additional_creators_are_unlimited_too() {
    let h = v12_harness(
        serde_json::json!({"creator": ALICE, "room_version": "12", "additional_creators": [CAROL]}),
        default_power_levels(),
    )
    .await;

    assert_eq!(h.service.get_user_power_level(ROOM, CAROL).await.unwrap(), CREATOR_POWER_LEVEL);
    assert_eq!(h.service.get_user_power_level(ROOM, ALICE).await.unwrap(), CREATOR_POWER_LEVEL);
}

/// Below v12 there is no unlimited-creator concept: the power_levels event
/// wins (the long-standing behaviour must not change).
#[tokio::test]
async fn pre_v12_creator_is_still_demotable_by_power_levels() {
    let mut pl = default_power_levels();
    pl["users"] = serde_json::json!({ALICE: 0, BOB: 50});
    let h = v12_harness(serde_json::json!({"creator": ALICE, "room_version": "11"}), pl).await;

    assert_eq!(
        h.service.get_user_power_level(ROOM, ALICE).await.unwrap(),
        0,
        "v11 keeps the power_levels entry: no unlimited creator below v12"
    );
}

/// An unknown room version must not be assumed to be v12+ — granting
/// unlimited power there would be a fail-open privilege escalation.
#[tokio::test]
async fn unknown_room_version_does_not_grant_unlimited_power() {
    let mut pl = default_power_levels();
    pl["users"] = serde_json::json!({ALICE: 0, BOB: 50});
    // No `room_version` key on the create event.
    let h = v12_harness(serde_json::json!({"creator": ALICE}), pl).await;

    assert_eq!(h.service.get_user_power_level(ROOM, ALICE).await.unwrap(), 0);
}

/// The kick/ban creator protection covers the whole creator set, not just
/// the single `content.creator`.
#[tokio::test]
async fn v12_additional_creator_cannot_be_kicked_or_banned() {
    let h = v12_harness(
        serde_json::json!({"creator": ALICE, "room_version": "12", "additional_creators": [CAROL]}),
        default_power_levels(),
    )
    .await;

    assert!(h.service.can_kick_user(ROOM, ALICE, CAROL).await.is_err(), "an additional creator must not be kickable");
    assert!(h.service.can_ban_user(ROOM, ALICE, CAROL).await.is_err(), "an additional creator must not be bannable");
    // Positive control: BOB is an ordinary member and can be kicked.
    assert!(h.service.can_kick_user(ROOM, ALICE, BOB).await.is_ok());
}

/// The pure helper exposes the same set the authorisation path uses.
#[tokio::test]
async fn resolve_room_creators_is_the_sender_union_additional_creators() {
    let h = v12_harness(
        serde_json::json!({"creator": ALICE, "room_version": "12", "additional_creators": [CAROL, BOB]}),
        default_power_levels(),
    )
    .await;

    let creators = h.service.resolve_room_creators(ROOM).await.unwrap();
    assert!(creators.contains(ALICE) && creators.contains(CAROL) && creators.contains(BOB));
}

// ── E-3 / MSC4289 rule 10.4: power_levels.users must not name a creator ──

/// v12+: naming the creator in `users` is rejected. A creator's power is
/// unlimited, so the entry could never be enforced.
#[tokio::test]
async fn v12_power_levels_naming_the_creator_is_rejected() {
    let h = v12_harness(serde_json::json!({"creator": ALICE, "room_version": "12"}), default_power_levels()).await;
    let new = serde_json::json!({"users": {ALICE: 100, BOB: 50}});
    let err = h.service.verify_power_levels_change(ROOM, ALICE, &new).await.unwrap_err();
    assert!(err.message().contains("rule 10.4"), "unexpected error: {err:?}");
}

/// v12+: an `additional_creators` entry is a creator too.
#[tokio::test]
async fn v12_power_levels_naming_an_additional_creator_is_rejected() {
    let h = v12_harness(
        serde_json::json!({"creator": ALICE, "room_version": "12", "additional_creators": [CAROL]}),
        default_power_levels(),
    )
    .await;
    let new = serde_json::json!({"users": {CAROL: 100}});
    assert!(h.service.verify_power_levels_change(ROOM, ALICE, &new).await.is_err());
}

/// Positive control: a non-creator in `users` is still fine.
#[tokio::test]
async fn v12_power_levels_naming_a_non_creator_is_allowed() {
    let h = v12_harness(serde_json::json!({"creator": ALICE, "room_version": "12"}), default_power_levels()).await;
    let new = serde_json::json!({"users": {BOB: 75}});
    assert!(h.service.verify_power_levels_change(ROOM, ALICE, &new).await.is_ok());
}

/// Below v12 the creator *should* appear in `users` — that is how the
/// creator's power was expressed before MSC4289, so the rule must not apply.
#[tokio::test]
async fn pre_v12_power_levels_may_name_the_creator() {
    let h = v12_harness(serde_json::json!({"creator": ALICE, "room_version": "11"}), default_power_levels()).await;
    let new = serde_json::json!({"users": {ALICE: 100, BOB: 50}});
    assert!(h.service.verify_power_levels_change(ROOM, ALICE, &new).await.is_ok());
}

/// v12 semantics (both the unlimited creator of E-2 and this restriction)
/// apply only when the create event **states** v12+. An unknown version
/// keeps the pre-v12 behaviour rather than guessing.
#[tokio::test]
async fn unknown_version_applies_no_v12_creator_rule() {
    let h = v12_harness(serde_json::json!({"creator": ALICE}), default_power_levels()).await;
    let new = serde_json::json!({"users": {ALICE: 100}});
    assert!(h.service.verify_power_levels_change(ROOM, ALICE, &new).await.is_ok());
}
