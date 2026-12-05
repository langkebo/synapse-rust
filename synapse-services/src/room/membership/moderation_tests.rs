//! 审核类方法（invite / knock / ban / unban / kick）的单元测试，用内存桩，无需 Postgres。
//!
//! 2026-11-21 从 `moderation.rs` 外置：仍是源码子模块（`use super::*`），
//! 只是因为 `check_file_size_ratchet.py` 冻结了父文件上限。

//! Unit tests for the moderation methods (`invite_user`, `knock_room`,
//! `ban_user`, `unban_user`, `kick_user`) using in-memory mocks.
//!
//! These live in the source file rather than a separate integration test so
//! they can use `super::*` imports without an extra `mod.rs` entry.
//! They exercise the full service layer but against in-memory fakes — no
//! Postgres required, no network I/O, no slow startup.
//!
//! See also: `tests/integration/space_children_service_tests.rs` for the
//! Postgres-backed service-layer tests.

// reason: `tests` 模块：内存替身 + 断言，失败应当直接 panic，不是生产错误路径
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use synapse_storage::event::{EventReader, EventWriter};
use synapse_storage::test_mocks::{
    InMemoryEventStore, InMemoryMemberStore, InMemoryRoomStore, InMemoryRoomSummaryStore,
};
use synapse_storage::MemberStoreApi;
use synapse_storage::RoomStoreApi;
use synapse_storage::UserStore;

use crate::room::membership::service::{MembershipService, MembershipServiceConfig};
use crate::room::summary::RoomSummaryService;
use crate::test_mocks::FakeRoomAuth;

fn build_membership_service() -> (MembershipService, Arc<synapse_storage::test_mocks::FakeUserStore>) {
    let room_store = Arc::new(InMemoryRoomStore::new());
    let member_store = Arc::new(InMemoryMemberStore::new());
    let event_store = Arc::new(InMemoryEventStore::new());
    let summary_store =
        Arc::new(InMemoryRoomSummaryStore::new()) as Arc<dyn synapse_storage::room_summary::RoomSummaryStoreApi>;
    let user_store = Arc::new(synapse_storage::test_mocks::FakeUserStore::new());
    let user_store_dyn: Arc<dyn UserStore> = user_store.clone();
    let room_summary = Arc::new(RoomSummaryService::new(
        summary_store,
        event_store.clone() as Arc<dyn synapse_storage::event::EventReader>,
        None,
    ));
    let cache = Arc::new(synapse_cache::CacheManager::new(&Default::default()));

    let config = MembershipServiceConfig {
        member_storage: member_store as Arc<dyn MemberStoreApi>,
        room_storage: room_store as Arc<dyn RoomStoreApi>,
        event_reader: event_store.clone() as Arc<dyn EventReader>,
        event_writer: event_store as Arc<dyn EventWriter>,
        user_storage: user_store_dyn,
        room_auth: Arc::new(FakeRoomAuth::new()),
        server_name: "test.localhost".to_string(),
        federation_client: None,
        key_rotation_manager: None,
        event_broadcaster: None,
        room_summary_service: room_summary,
        cache,
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        key_rotation_storage: None,
        app_service_manager: None,
        db_pool: None,
        device_list_storage: None,
        policy_service: None,
        invite_policy_gate: Arc::new(crate::test_mocks::FakeInvitePolicyGate::new()),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    };
    (MembershipService::new(config), user_store)
}

#[tokio::test]
async fn knock_room_on_knock_join_rule_succeeds() {
    let (svc, _user_store) = build_membership_service();

    // Create a room with knock join_rule.
    let room_id = "!knockable:test.localhost";
    let user_id = "@alice:test.localhost";
    let room_store = svc.room_storage.clone();
    let mem_store = svc.member_storage.clone();

    // Seed the room.
    room_store.create_room(room_id, "@creator:test.localhost", "knock", "1", false).await.expect("create_room");

    // User is NOT a member yet — knock transitions from (none) to knock.
    svc.knock_room(room_id, user_id, Some("need access")).await.expect("knock_room should succeed");

    // Verify the member state.
    let member = mem_store.get_room_member(room_id, user_id).await.expect("get_room_member");
    assert!(member.as_ref().is_some_and(|m| m.membership == "knock"), "member should be in knock state");
}

#[tokio::test]
async fn knock_room_fails_on_private_join_rule() {
    let (svc, _user_store) = build_membership_service();

    let room_id = "!private:test.localhost";
    let user_id = "@bob:test.localhost";

    let room_store = svc.room_storage.clone();
    room_store.create_room(room_id, "@creator:test.localhost", "invite", "1", false).await.expect("create_room");

    let err = svc.knock_room(room_id, user_id, None).await.expect_err("knock on invite-only room should fail");
    assert!(
        err.to_string().to_lowercase().contains("transition") || err.to_string().to_lowercase().contains("not allowed"),
        "expected transition/forbidden error, got: {}",
        err
    );
}

#[tokio::test]
async fn knock_room_fails_when_room_missing() {
    let (svc, _user_store) = build_membership_service();
    let err = svc
        .knock_room("!nonexistent:test.localhost", "@alice:test.localhost", None)
        .await
        .expect_err("knock nonexistent room should fail");
    assert!(err.to_string().to_lowercase().contains("not found"), "expected not_found error, got: {}", err);
}

/// B-3: a blocked user must not be admitted through the knock path either,
/// even when the room's join rule would otherwise allow knocking.
#[tokio::test]
async fn knock_room_denied_by_policy_gate_is_rejected() {
    let (mut svc, _user_store) = build_membership_service();
    svc.invite_policy_gate = Arc::new(crate::test_mocks::FakeInvitePolicyGate::denying());

    let room_id = "!knockblocked:test.localhost";
    let user_id = "@blocked:test.localhost";
    svc.room_storage.create_room(room_id, "@creator:test.localhost", "knock", "1", false).await.expect("create_room");

    let err = svc.knock_room(room_id, user_id, None).await.expect_err("a blocked user must not be allowed to knock");
    assert_eq!(err.code, synapse_common::MatrixErrorCode::Forbidden, "expected M_FORBIDDEN, got: {err:?}");

    let member = svc.member_storage.get_room_member(room_id, user_id).await.expect("get_room_member");
    assert!(member.is_none(), "a rejected knock must not be persisted, got: {member:?}");
}

#[tokio::test]
async fn ban_user_happy_path_updates_membership() {
    let (svc, user_store) = build_membership_service();

    let room_id = "!mod:test.localhost";
    let target = "@bad:test.localhost";
    let moderator = "@mod:test.localhost";

    let room_store = svc.room_storage.clone();
    let mem_store = svc.member_storage.clone();

    room_store.create_room(room_id, moderator, "invite", "1", false).await.expect("create_room");
    mem_store.add_member(room_id, moderator, "join", None, None, None, None).await.expect("mod join");
    mem_store.add_member(room_id, target, "join", None, None, None, None).await.expect("target join");

    // Seed the target user so ban_user's active_user_exists check passes.
    let username = target.trim_start_matches('@').split(':').next().unwrap_or(target).to_string();
    user_store.create_user(target, &username, None, false).await.expect("create_user");

    svc.ban_user(room_id, target, moderator, Some("repeated spam")).await.expect("ban_user should succeed");

    let member = mem_store.get_room_member(room_id, target).await.expect("get_room_member");
    assert!(member.as_ref().is_some_and(|m| m.membership == "ban"), "target should be banned, got: {member:?}");
    // The reason is persisted on the membership row, not only in the event.
    assert_eq!(
        member.as_ref().and_then(|m| m.ban_reason.as_deref()),
        Some("repeated spam"),
        "ban reason should be recorded on the membership row"
    );
}

/// BUS-15: deactivated accounts can still be joined members, so moderation must
/// not reject them with "User not found" (active-only existence predicate).
#[tokio::test]
async fn deactivated_member_can_be_banned_and_kicked() {
    let (svc, user_store) = build_membership_service();

    let room_id = "!deact:test.localhost";
    let moderator = "@mod:test.localhost";
    let banned_target = "@deact_ban:test.localhost";
    let kicked_target = "@deact_kick:test.localhost";
    let room_store = svc.room_storage.clone();
    let mem_store = svc.member_storage.clone();

    room_store.create_room(room_id, moderator, "invite", "1", false).await.expect("create_room");
    mem_store.add_member(room_id, moderator, "join", None, None, None, None).await.expect("mod join");
    for target in [banned_target, kicked_target] {
        mem_store.add_member(room_id, target, "join", None, None, None, None).await.expect("target join");
        let username = target.trim_start_matches('@').split(':').next().unwrap_or(target).to_string();
        user_store.create_user(target, &username, None, false).await.expect("create_user");
        user_store.set_deactivation_status(target, true).await.expect("deactivate target");
    }

    svc.ban_user(room_id, banned_target, moderator, Some("deactivated spammer"))
        .await
        .expect("deactivated member must still be bannable");
    let member = mem_store.get_room_member(room_id, banned_target).await.expect("get member");
    assert!(member.as_ref().is_some_and(|m| m.membership == "ban"), "target should be banned");

    svc.kick_user(room_id, kicked_target, moderator, None).await.expect("deactivated member must still be kickable");
    let member = mem_store.get_room_member(room_id, kicked_target).await.expect("get member");
    assert!(member.as_ref().is_none_or(|m| m.membership != "join"), "target should no longer be joined");
}

#[tokio::test]
async fn ban_user_fails_when_target_not_found() {
    let (svc, _user_store) = build_membership_service();

    let room_id = "!test:test.localhost";
    let moderator = "@mod:test.localhost";

    let room_store = svc.room_storage.clone();
    room_store.create_room(room_id, moderator, "invite", "1", false).await.expect("create_room");

    let err = svc
        .ban_user(room_id, "@ghost:test.localhost", moderator, None)
        .await
        .expect_err("ban nonexistent user should fail");
    assert!(
        err.to_string().to_lowercase().contains("not found")
            || err.to_string().to_lowercase().contains("user not found"),
        "expected not_found error, got: {}",
        err
    );
}

#[tokio::test]
async fn unban_user_happy_path_restores_access() {
    let (svc, _user_store) = build_membership_service();

    let room_id = "!unban:test.localhost";
    let target = "@was_banned:test.localhost";
    let unbanner = "@admin:test.localhost";

    let room_store = svc.room_storage.clone();
    let mem_store = svc.member_storage.clone();

    room_store.create_room(room_id, unbanner, "invite", "1", false).await.expect("create_room");
    mem_store.add_member(room_id, unbanner, "join", None, None, None, None).await.expect("admin join");
    mem_store.add_member(room_id, target, "ban", None, None, None, None).await.expect("ban target");
    svc.set_ban_reason(room_id, target, Some("stale reason")).await.expect("seed ban reason");

    svc.unban_user(room_id, target, unbanner, None).await.expect("unban_user should succeed");

    let member = mem_store.get_room_member(room_id, target).await.expect("get_room_member");
    // After unban, membership row is deleted (not present).
    assert!(
        member.as_ref().is_some_and(|m| m.membership == "leave"),
        "unbanned user should have leave membership (mock converts ban→leave), got: {member:?}"
    );
    // The reason is cleared with the ban, so a later reasonless ban cannot
    // inherit it.
    assert_eq!(
        member.as_ref().and_then(|m| m.ban_reason.as_deref()),
        None,
        "unban should clear the recorded ban reason"
    );
}

#[tokio::test]
async fn unban_user_allows_reinvite_after_unban() {
    let (svc, _user_store) = build_membership_service();

    let room_id = "!reinvite:test.localhost";
    let target = "@reinvited:test.localhost";
    let admin = "@admin:test.localhost";

    let room_store = svc.room_storage.clone();
    let mem_store = svc.member_storage.clone();
    let user_store = svc.user_storage.clone();

    room_store.create_room(room_id, admin, "invite", "1", false).await.expect("create_room");
    mem_store.add_member(room_id, admin, "join", None, None, None, None).await.expect("admin join");
    mem_store.add_member(room_id, target, "ban", None, None, None, None).await.expect("ban");
    // Seed the user so invite_user's active_user_exists check passes.
    let username = target.trim_start_matches('@').split(':').next().unwrap_or(target).to_string();
    user_store.create_user(target, &username, None, false).await.expect("create_user");

    svc.unban_user(room_id, target, admin, None).await.expect("unban");

    // After unban, invite should succeed (FakeRoomAuth allows it).
    svc.invite_user(room_id, admin, target, None).await.expect("invite after unban");

    let member = mem_store.get_room_member(room_id, target).await.expect("get_room_member");
    assert!(
        member.as_ref().is_some_and(|m| m.membership == "invite"),
        "should be invited after unban, got: {member:?}"
    );
}

#[tokio::test]
async fn kick_user_happy_path_removes_join() {
    let (svc, user_store) = build_membership_service();

    let room_id = "!kick:test.localhost";
    let target = "@kicked:test.localhost";
    let actor = "@mod:test.localhost";

    let room_store = svc.room_storage.clone();
    let mem_store = svc.member_storage.clone();

    room_store.create_room(room_id, actor, "invite", "1", false).await.expect("create_room");
    mem_store.add_member(room_id, actor, "join", None, None, None, None).await.expect("mod join");
    mem_store.add_member(room_id, target, "join", None, None, None, None).await.expect("target join");

    // Seed the target user so kick_user's active_user_exists check passes.
    let username = target.trim_start_matches('@').split(':').next().unwrap_or(target).to_string();
    user_store.create_user(target, &username, None, false).await.expect("create_user");

    svc.kick_user(room_id, target, actor, Some("behaving badly")).await.expect("kick_user should succeed");

    let member = mem_store.get_room_member(room_id, target).await.expect("get_room_member");
    assert!(
        member.as_ref().is_some_and(|m| m.membership == "leave"),
        "kicked user should have leave membership (mock converts join→leave), got: {member:?}"
    );
}

#[tokio::test]
async fn invite_user_happy_path_sets_invite_membership() {
    let (svc, _user_store) = build_membership_service();

    let room_id = "!invite:test.localhost";
    let inviter = "@inviter:test.localhost";
    let invitee = "@invitee:test.localhost";

    let room_store = svc.room_storage.clone();
    let mem_store = svc.member_storage.clone();
    let user_store = svc.user_storage.clone();

    room_store.create_room(room_id, inviter, "invite", "1", false).await.expect("create_room");
    mem_store.add_member(room_id, inviter, "join", None, None, None, None).await.expect("inviter join");
    // Seed the user so invite_user's active_user_exists check passes.
    let username = invitee.trim_start_matches('@').split(':').next().unwrap_or(invitee).to_string();
    user_store.create_user(invitee, &username, None, false).await.expect("create_user");

    svc.invite_user(room_id, inviter, invitee, None).await.expect("invite_user should succeed");

    let member = mem_store.get_room_member(room_id, invitee).await.expect("get_room_member");
    assert!(
        member.as_ref().is_some_and(|m| m.membership == "invite"),
        "invitee should be in invite state, got: {member:?}"
    );
}

#[tokio::test]
async fn invite_user_denied_by_policy_gate_is_rejected() {
    let (mut svc, _user_store) = build_membership_service();
    svc.invite_policy_gate = Arc::new(crate::test_mocks::FakeInvitePolicyGate::denying());

    let room_id = "!denied:test.localhost";
    let inviter = "@inviter:test.localhost";
    let invitee = "@invitee:test.localhost";

    let room_store = svc.room_storage.clone();
    let mem_store = svc.member_storage.clone();
    let user_store = svc.user_storage.clone();

    room_store.create_room(room_id, inviter, "invite", "1", false).await.expect("create_room");
    mem_store.add_member(room_id, inviter, "join", None, None, None, None).await.expect("inviter join");
    let username = invitee.trim_start_matches('@').split(':').next().unwrap_or(invitee).to_string();
    user_store.create_user(invitee, &username, None, false).await.expect("create_user");

    let err =
        svc.invite_user(room_id, inviter, invitee, None).await.expect_err("the policy gate must reject this invite");
    assert_eq!(err.code, synapse_common::MatrixErrorCode::Forbidden, "expected M_FORBIDDEN, got: {err:?}");

    let member = mem_store.get_room_member(room_id, invitee).await.expect("get_room_member");
    assert!(
        member.as_ref().is_none_or(|m| m.membership != "invite"),
        "a rejected invite must not be persisted, got: {member:?}"
    );
}

/// The remote-invite branch returns early, so the gate has to run before
/// it — otherwise inviting a remote user would be a way around the lists.
#[tokio::test]
async fn invite_user_gate_runs_before_the_remote_branch() {
    let (mut svc, _user_store) = build_membership_service();
    svc.invite_policy_gate = Arc::new(crate::test_mocks::FakeInvitePolicyGate::denying());

    let room_id = "!remote:test.localhost";
    let inviter = "@inviter:test.localhost";
    svc.room_storage.create_room(room_id, inviter, "invite", "1", false).await.expect("create_room");

    let err = svc
        .invite_user(room_id, inviter, "@remote:other.example", None)
        .await
        .expect_err("a remote invitee must not bypass the policy gate");
    assert_eq!(
        err.code,
        synapse_common::MatrixErrorCode::Forbidden,
        "expected the gate's M_FORBIDDEN, not a federation-client error: {err:?}"
    );
}

// ── I-01: moderation must keep the `room_summary_members` projection clean ──

async fn seed_summary_member(svc: &MembershipService, room_id: &str, user_id: &str, membership: &str) {
    svc.room_summary_service
        .add_member(synapse_storage::room_summary::CreateSummaryMemberRequest {
            room_id: room_id.to_string(),
            user_id: user_id.to_string(),
            display_name: None,
            avatar_url: None,
            membership: membership.to_string(),
            is_hero: None,
            last_active_ts: None,
        })
        .await
        .expect("seed summary member");
}

#[tokio::test]
async fn ban_user_removes_summary_projection() {
    let (svc, user_store) = build_membership_service();

    let room_id = "!ban-summary:test.localhost";
    let target = "@banned:test.localhost";
    let moderator = "@mod:test.localhost";

    svc.room_storage.create_room(room_id, moderator, "invite", "1", false).await.expect("create_room");
    svc.member_storage.add_member(room_id, moderator, "join", None, None, None, None).await.expect("mod join");
    svc.member_storage.add_member(room_id, target, "join", None, None, None, None).await.expect("target join");
    seed_summary_member(&svc, room_id, target, "join").await;

    let username = target.trim_start_matches('@').split(':').next().unwrap_or(target).to_string();
    user_store.create_user(target, &username, None, false).await.expect("create_user");

    svc.ban_user(room_id, target, moderator, Some("spam")).await.expect("ban_user should succeed");

    let members = svc.room_summary_service.get_members(room_id).await.expect("get_members");
    assert!(
        members.iter().all(|m| m.user_id != target),
        "a banned user must disappear from the summary projection, got: {members:?}"
    );
}

#[tokio::test]
async fn kick_user_removes_summary_projection() {
    let (svc, user_store) = build_membership_service();

    let room_id = "!kick-summary:test.localhost";
    let target = "@kicked:test.localhost";
    let actor = "@mod:test.localhost";

    svc.room_storage.create_room(room_id, actor, "invite", "1", false).await.expect("create_room");
    svc.member_storage.add_member(room_id, actor, "join", None, None, None, None).await.expect("mod join");
    svc.member_storage.add_member(room_id, target, "join", None, None, None, None).await.expect("target join");
    seed_summary_member(&svc, room_id, target, "join").await;

    let username = target.trim_start_matches('@').split(':').next().unwrap_or(target).to_string();
    user_store.create_user(target, &username, None, false).await.expect("create_user");

    svc.kick_user(room_id, target, actor, Some("behaving badly")).await.expect("kick_user should succeed");

    let members = svc.room_summary_service.get_members(room_id).await.expect("get_members");
    assert!(
        members.iter().all(|m| m.user_id != target),
        "a kicked user must disappear from the summary projection, got: {members:?}"
    );
}

// =========================================================================
// friend-DM moderation mirroring hook
// =========================================================================

#[cfg(feature = "friends")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedSync {
    room_id: String,
    user_id: String,
    state: &'static str,
    changed_by: Option<String>,
    reason: Option<String>,
}

#[cfg(feature = "friends")]
#[derive(Default)]
struct RecordingFriendDmSync {
    calls: std::sync::Mutex<Vec<RecordedSync>>,
    fail: bool,
}

#[cfg(feature = "friends")]
impl RecordingFriendDmSync {
    fn calls(&self) -> Vec<RecordedSync> {
        self.calls.lock().expect("lock").clone()
    }
}

#[cfg(feature = "friends")]
#[async_trait::async_trait]
impl crate::room::membership::friend_dm_sync::FriendDmMembershipSync for RecordingFriendDmSync {
    async fn sync_membership_state(
        &self,
        room_id: &str,
        affected_user_id: &str,
        state: crate::room::membership::friend_dm_sync::ModerationState,
        changed_by: Option<&str>,
        reason: Option<&str>,
    ) -> Result<usize, String> {
        self.calls.lock().expect("lock").push(RecordedSync {
            room_id: room_id.to_string(),
            user_id: affected_user_id.to_string(),
            state: state.as_str(),
            changed_by: changed_by.map(str::to_string),
            reason: reason.map(str::to_string),
        });
        if self.fail {
            Err("hook failure".to_string())
        } else {
            Ok(1)
        }
    }
}

#[cfg(feature = "friends")]
async fn seed_moderation_fixture(
    svc: &MembershipService,
    user_store: &synapse_storage::test_mocks::FakeUserStore,
    room_id: &str,
    target: &str,
    actor: &str,
) {
    svc.room_storage.create_room(room_id, actor, "invite", "1", false).await.expect("create_room");
    svc.member_storage.add_member(room_id, actor, "join", None, None, None, None).await.expect("actor join");
    svc.member_storage.add_member(room_id, target, "join", None, None, None, None).await.expect("target join");
    let username = target.trim_start_matches('@').split(':').next().unwrap_or(target).to_string();
    user_store.create_user(target, &username, None, false).await.expect("create_user");
}

#[cfg(feature = "friends")]
#[tokio::test]
async fn ban_and_unban_dispatch_friend_dm_sync() {
    let (svc, user_store) = build_membership_service();
    let hook = Arc::new(RecordingFriendDmSync::default());
    svc.install_friend_dm_sync(
        &(hook.clone() as Arc<dyn crate::room::membership::friend_dm_sync::FriendDmMembershipSync>),
    );

    let room_id = "!hook-ban:test.localhost";
    let target = "@hookbad:test.localhost";
    let actor = "@mod:test.localhost";
    seed_moderation_fixture(&svc, &user_store, room_id, target, actor).await;

    svc.ban_user(room_id, target, actor, Some("spam")).await.expect("ban_user");
    svc.unban_user(room_id, target, actor, None).await.expect("unban_user");

    assert_eq!(
        hook.calls(),
        vec![
            RecordedSync {
                room_id: room_id.to_string(),
                user_id: target.to_string(),
                state: "banned",
                changed_by: Some(actor.to_string()),
                reason: Some("spam".to_string()),
            },
            RecordedSync {
                room_id: room_id.to_string(),
                user_id: target.to_string(),
                state: "unbanned",
                changed_by: Some(actor.to_string()),
                reason: None,
            },
        ]
    );
}

#[cfg(feature = "friends")]
#[tokio::test]
async fn kick_dispatch_friend_dm_sync() {
    let (svc, user_store) = build_membership_service();
    let hook = Arc::new(RecordingFriendDmSync::default());
    svc.install_friend_dm_sync(
        &(hook.clone() as Arc<dyn crate::room::membership::friend_dm_sync::FriendDmMembershipSync>),
    );

    let room_id = "!hook-kick:test.localhost";
    let target = "@hookkicked:test.localhost";
    let actor = "@mod:test.localhost";
    seed_moderation_fixture(&svc, &user_store, room_id, target, actor).await;

    svc.kick_user(room_id, target, actor, Some("behaving badly")).await.expect("kick_user");

    assert_eq!(
        hook.calls(),
        vec![RecordedSync {
            room_id: room_id.to_string(),
            user_id: target.to_string(),
            state: "kicked",
            changed_by: Some(actor.to_string()),
            reason: Some("behaving badly".to_string()),
        }]
    );
}

#[path = "moderation_tests_more.rs"]
mod more;
