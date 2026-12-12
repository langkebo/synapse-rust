//! 服务层覆盖用例（2026-11-21 从 `mod.rs` 外置：`check_file_size_ratchet.py` 冻结了父文件上限）。
//!
//! 仍是 `membership` 的子模块，`use super::*` 语义不变。

use super::*;
use std::sync::Arc as StdArc;

use synapse_cache::{CacheConfig, CacheManager};
use synapse_common::ApiErrorKind;
use synapse_storage::event::{EventReader, EventWriter};
use synapse_storage::membership::RoomMember;
use synapse_storage::room_summary::RoomSummaryStoreApi;
use synapse_storage::test_mocks::room_summary::InMemoryRoomSummaryStore;
use synapse_storage::test_mocks::{FakeUserStore, InMemoryEventStore, InMemoryMemberStore, InMemoryRoomStore};
use synapse_storage::{MemberStoreApi, RoomStoreApi, UserStore};

use crate::room::membership::service::MembershipServiceConfig;
use crate::room::summary::RoomSummaryService;
use crate::test_mocks::FakeRoomAuth;

const SERVER: &str = "localhost";
const ROOM: &str = "!cov:localhost";

/// Build a [`MembershipService`] over in-memory stores. Caller can pre-seed
/// the `member_store` / `room_store` via the returned [`TestService`] before
/// invoking service methods.
struct TestService {
    svc: MembershipService,
    member_store: InMemoryMemberStore,
    room_store: InMemoryRoomStore,
    summary_store: InMemoryRoomSummaryStore,
}

// reason: 测试装配辅助按 async 约定保留，调用点统一 .await；函数体无异步操作
#[allow(clippy::unused_async)]
async fn build_service() -> TestService {
    let member_store = InMemoryMemberStore::new();
    let room_store = InMemoryRoomStore::new();
    let summary_store = InMemoryRoomSummaryStore::new();

    let event_store = StdArc::new(InMemoryEventStore::new());
    let event_reader: StdArc<dyn EventReader> = event_store.clone();
    let event_writer: StdArc<dyn EventWriter> = event_store;
    let member_storage: StdArc<dyn MemberStoreApi> = StdArc::new(member_store.clone());
    let room_storage: StdArc<dyn RoomStoreApi> = StdArc::new(room_store.clone());
    let user_storage: StdArc<dyn UserStore> = StdArc::new(FakeUserStore::new());

    let room_summary_service = StdArc::new(RoomSummaryService::new(
        StdArc::new(summary_store.clone()),
        event_reader.clone(),
        Some(member_storage.clone()),
    ));

    let svc = MembershipService::new(MembershipServiceConfig {
        member_storage,
        room_storage,
        event_reader,
        event_writer,
        user_storage,
        room_auth: StdArc::new(FakeRoomAuth::new()),
        server_name: SERVER.to_string(),
        federation_client: None,
        key_rotation_manager: None,
        event_broadcaster: None,
        room_summary_service,
        cache: StdArc::new(CacheManager::new(&CacheConfig::default())),
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        key_rotation_storage: None,
        app_service_manager: None,
        db_pool: None,
        device_list_storage: None,
        policy_service: None,
        invite_policy_gate: StdArc::new(crate::test_mocks::FakeInvitePolicyGate::new()),
        event_admission_gate: StdArc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    });

    TestService { svc, member_store, room_store, summary_store }
}

/// Seed a joined member with full profile fields into the in-memory store.
// reason: `seed_joined_member` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
#[allow(clippy::too_many_arguments)]
async fn seed_joined_member(
    store: &InMemoryMemberStore,
    room_id: &str,
    user_id: &str,
    display_name: Option<&str>,
    avatar_url: Option<&str>,
    reason: Option<&str>,
    sender: Option<&str>,
    joined_ts: Option<i64>,
    updated_ts: Option<i64>,
) {
    let mut member = RoomMember {
        room_id: room_id.to_string(),
        user_id: user_id.to_string(),
        sender: sender.map(str::to_string),
        membership: "join".to_string(),
        event_id: Some(format!("$evt:{user_id}")),
        event_type: Some("m.room.member".to_string()),
        display_name: display_name.map(str::to_string),
        avatar_url: avatar_url.map(str::to_string),
        is_banned: Some(false),
        invite_token: None,
        updated_ts,
        joined_ts,
        left_ts: None,
        reason: reason.map(str::to_string),
        banned_by: None,
        ban_reason: None,
        banned_ts: None,
        join_reason: None,
    };
    // Use the store's add_member then overwrite with our rich fields.
    store.add_member(room_id, user_id, "join", display_name).await.unwrap();
    // add_member overwrites with default ts; re-seed via direct insertion using seed_members.
    let _ = &mut member; // suppress unused_mut if feature differs
    store.seed_members(vec![member]).await;
}

// =========================================================================
// get_room_members — error paths
// =========================================================================

#[tokio::test]
async fn get_room_members_returns_not_found_when_room_missing() {
    let ctx = build_service().await;
    // No room seeded.
    let err = ctx.svc.get_room_members(ROOM, "@alice:localhost").await.unwrap_err();
    assert!(matches!(err.kind, ApiErrorKind::NotFound), "expected NotFound, got {err:?}");
}

#[tokio::test]
async fn get_room_members_returns_forbidden_when_user_not_member() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@creator:localhost", "public", "1", true).await.unwrap();

    let err = ctx.svc.get_room_members(ROOM, "@stranger:localhost").await.unwrap_err();
    assert!(matches!(err.kind, ApiErrorKind::Forbidden), "expected Forbidden, got {err:?}");
}

// =========================================================================
// get_room_members — JSON building (happy paths + field fallbacks)
// =========================================================================

#[tokio::test]
async fn get_room_members_happy_path_with_member_displayname_and_avatar() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@alice:localhost", "public", "1", true).await.unwrap();
    seed_joined_member(
        &ctx.member_store,
        ROOM,
        "@alice:localhost",
        Some("Alice"),
        Some("mxc://localhost/alice"),
        None,
        Some("@alice:localhost"),
        Some(1_700_000_000_000),
        Some(1_700_000_000_000),
    )
    .await;

    let result = ctx.svc.get_room_members(ROOM, "@alice:localhost").await.unwrap();
    let chunk = result.get("chunk").and_then(|c| c.as_array()).expect("chunk array");
    assert_eq!(chunk.len(), 1);

    let entry = &chunk[0];
    assert_eq!(entry["type"], "m.room.member");
    assert_eq!(entry["state_key"], "@alice:localhost");
    assert_eq!(entry["room_id"], ROOM);
    assert_eq!(entry["sender"], "@alice:localhost");
    // seed_joined_member sets event_id = format!("$evt:{user_id}").
    assert_eq!(entry["event_id"], "$evt:@alice:localhost");
    assert_eq!(entry["origin_server_ts"], 1_700_000_000_000_i64);
    assert_eq!(entry["content"]["membership"], "join");
    assert_eq!(entry["content"]["displayname"], "Alice");
    assert_eq!(entry["content"]["avatar_url"], "mxc://localhost/alice");
    // No reason seeded → reason field must be absent.
    assert!(entry["content"].get("reason").is_none(), "reason must be absent when None");
}

#[tokio::test]
async fn get_room_members_includes_reason_when_present() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@bob:localhost", "public", "1", true).await.unwrap();
    seed_joined_member(
        &ctx.member_store,
        ROOM,
        "@bob:localhost",
        None,
        None,
        Some("Invited by admin"),
        None,
        Some(1_700_000_000_000),
        Some(1_700_000_000_000),
    )
    .await;

    let result = ctx.svc.get_room_members(ROOM, "@bob:localhost").await.unwrap();
    let entry = &result["chunk"][0];
    assert_eq!(entry["content"]["reason"], "Invited by admin");
    // displayname / avatar_url absent (both None on member AND on user profile).
    assert!(entry["content"].get("displayname").is_none());
    assert!(entry["content"].get("avatar_url").is_none());
}

#[tokio::test]
async fn get_room_members_falls_back_to_updated_ts_when_joined_ts_none() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@carol:localhost", "public", "1", true).await.unwrap();
    // joined_ts=None, updated_ts=Some(999) → origin_server_ts must be 999.
    seed_joined_member(&ctx.member_store, ROOM, "@carol:localhost", None, None, None, None, None, Some(999)).await;

    let result = ctx.svc.get_room_members(ROOM, "@carol:localhost").await.unwrap();
    assert_eq!(result["chunk"][0]["origin_server_ts"], 999);
}

#[tokio::test]
async fn get_room_members_falls_back_to_zero_when_both_ts_none() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@dave:localhost", "public", "1", true).await.unwrap();
    seed_joined_member(&ctx.member_store, ROOM, "@dave:localhost", None, None, None, None, None, None).await;

    let result = ctx.svc.get_room_members(ROOM, "@dave:localhost").await.unwrap();
    assert_eq!(result["chunk"][0]["origin_server_ts"], 0);
}

#[tokio::test]
async fn get_room_members_uses_user_id_when_sender_none() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@eve:localhost", "public", "1", true).await.unwrap();
    seed_joined_member(
        &ctx.member_store,
        ROOM,
        "@eve:localhost",
        None,
        None,
        None,
        None, // sender = None → fallback to user_id
        Some(1),
        Some(1),
    )
    .await;

    let result = ctx.svc.get_room_members(ROOM, "@eve:localhost").await.unwrap();
    assert_eq!(result["chunk"][0]["sender"], "@eve:localhost");
}

#[tokio::test]
async fn get_room_members_returns_multiple_members_in_chunk() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@alice:localhost", "public", "1", true).await.unwrap();
    seed_joined_member(&ctx.member_store, ROOM, "@alice:localhost", Some("Alice"), None, None, None, Some(1), Some(1))
        .await;
    seed_joined_member(&ctx.member_store, ROOM, "@bob:localhost", Some("Bob"), None, None, None, Some(2), Some(2))
        .await;
    // Alice must be a member to call get_room_members; both seeded above.
    let result = ctx.svc.get_room_members(ROOM, "@alice:localhost").await.unwrap();
    let chunk = result["chunk"].as_array().unwrap();
    assert_eq!(chunk.len(), 2, "expected 2 joined members");
}

// =========================================================================
// get_joined_rooms / share_common_room / share_common_rooms_batch
// =========================================================================

#[tokio::test]
async fn get_joined_rooms_returns_only_rooms_where_user_is_joined() {
    let ctx = build_service().await;
    // Seed user joined to two rooms, left one room, banned in another.
    seed_joined_member(&ctx.member_store, "!r1:localhost", "@u:localhost", None, None, None, None, Some(1), Some(1))
        .await;
    seed_joined_member(&ctx.member_store, "!r2:localhost", "@u:localhost", None, None, None, None, Some(2), Some(2))
        .await;
    ctx.member_store.add_member("!r3:localhost", "@u:localhost", "leave", None).await.unwrap();
    ctx.member_store.add_member("!r4:localhost", "@u:localhost", "ban", None).await.unwrap();

    let rooms = ctx.svc.get_joined_rooms("@u:localhost").await.unwrap();
    let mut sorted = rooms;
    sorted.sort();
    assert_eq!(sorted, vec!["!r1:localhost", "!r2:localhost"]);
}

#[tokio::test]
async fn share_common_room_true_when_both_joined_same_room() {
    let ctx = build_service().await;
    seed_joined_member(
        &ctx.member_store,
        "!shared:localhost",
        "@alice:localhost",
        None,
        None,
        None,
        None,
        Some(1),
        Some(1),
    )
    .await;
    seed_joined_member(
        &ctx.member_store,
        "!shared:localhost",
        "@bob:localhost",
        None,
        None,
        None,
        None,
        Some(1),
        Some(1),
    )
    .await;

    assert!(ctx.svc.share_common_room("@alice:localhost", "@bob:localhost").await.unwrap());
}

#[tokio::test]
async fn share_common_room_false_when_no_shared_room() {
    let ctx = build_service().await;
    seed_joined_member(&ctx.member_store, "!a:localhost", "@alice:localhost", None, None, None, None, Some(1), Some(1))
        .await;
    seed_joined_member(&ctx.member_store, "!b:localhost", "@bob:localhost", None, None, None, None, Some(1), Some(1))
        .await;

    assert!(!ctx.svc.share_common_room("@alice:localhost", "@bob:localhost").await.unwrap());
}

#[tokio::test]
async fn share_common_rooms_batch_returns_only_users_with_shared_room() {
    let ctx = build_service().await;
    seed_joined_member(
        &ctx.member_store,
        "!shared:localhost",
        "@alice:localhost",
        None,
        None,
        None,
        None,
        Some(1),
        Some(1),
    )
    .await;
    seed_joined_member(
        &ctx.member_store,
        "!shared:localhost",
        "@bob:localhost",
        None,
        None,
        None,
        None,
        Some(1),
        Some(1),
    )
    .await;
    seed_joined_member(
        &ctx.member_store,
        "!shared:localhost",
        "@carol:localhost",
        None,
        None,
        None,
        None,
        Some(1),
        Some(1),
    )
    .await;
    // dave is NOT in the shared room.
    seed_joined_member(
        &ctx.member_store,
        "!other:localhost",
        "@dave:localhost",
        None,
        None,
        None,
        None,
        Some(1),
        Some(1),
    )
    .await;

    let shared = ctx
        .svc
        .share_common_rooms_batch(
            "@alice:localhost",
            &["@bob:localhost".to_string(), "@carol:localhost".to_string(), "@dave:localhost".to_string()],
        )
        .await
        .unwrap();
    let mut sorted = shared;
    sorted.sort();
    assert_eq!(sorted, vec!["@bob:localhost", "@carol:localhost"]);
}

// =========================================================================
// get_invited_members_count — delegates to room_summary_service
// =========================================================================

#[tokio::test]
async fn get_invited_members_count_returns_zero_when_no_summary() {
    let ctx = build_service().await;
    // No summary seeded → unwrap_or(0) branch.
    let count = ctx.svc.get_invited_members_count(ROOM).await.unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn get_invited_members_count_returns_summary_invited_count_when_summary_exists() {
    let ctx = build_service().await;
    // Seed a summary via the public RoomSummaryStoreApi. create_summary
    // initialises invited_member_count = Some(0); the test verifies the
    // Some(summary) branch of get_invited_members_count (not the unwrap_or
    // fallback). The mock's create_summary does not increment on add_member,
    // so we assert 0 — what matters is that the summary path is exercised.
    ctx.summary_store
        .create_summary(synapse_storage::room_summary::CreateRoomSummaryRequest {
            room_id: ROOM.to_string(),
            room_type: None,
            name: Some("Cov Room".to_string()),
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: Some("invite".to_string()),
            history_visibility: None,
            guest_access: None,
            is_direct: Some(false),
            is_space: Some(false),
        })
        .await
        .unwrap();

    // Verify the summary actually exists (sanity check the seed).
    let seeded = ctx.summary_store.get_summary(ROOM).await.unwrap();
    assert!(seeded.is_some(), "summary must exist after create_summary");

    let count = ctx.svc.get_invited_members_count(ROOM).await.unwrap();
    // Mock create_summary initialises invited_member_count = 0.
    assert_eq!(count, 0);
    // Distinguish from the no-summary test: if the service had taken the
    // None branch incorrectly, the result would still be 0, so we additionally
    // assert the path by checking that get_summary on the service returns Some.
    let svc_summary = ctx.svc.room_summary_service.get_summary(ROOM).await.unwrap();
    assert!(svc_summary.is_some(), "service must see the seeded summary");
}

// =========================================================================
// admin_ban_user_membership / admin_unban_user_membership / set_ban_reason
// =========================================================================

#[tokio::test]
async fn admin_ban_user_membership_marks_member_as_banned() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@spammer:localhost", "join", None).await.unwrap();

    ctx.svc.admin_ban_user_membership(ROOM, "@spammer:localhost", "@admin:localhost", None).await.unwrap();

    let member = ctx.member_store.get_member(ROOM, "@spammer:localhost").await.unwrap().expect("member present");
    assert_eq!(member.membership, "ban");
    assert_eq!(member.is_banned, Some(true));
    assert_eq!(member.banned_by.as_deref(), Some("@admin:localhost"));
    assert!(member.banned_ts.is_some(), "banned_ts must be set");
}

#[tokio::test]
async fn admin_unban_user_membership_clears_ban_state() {
    let ctx = build_service().await;
    // ban_member only mutates an existing member; seed one first.
    ctx.member_store.add_member(ROOM, "@user:localhost", "join", None).await.unwrap();
    ctx.member_store.ban_member(ROOM, "@user:localhost", "@admin:localhost").await.unwrap();

    ctx.svc.admin_unban_user_membership(ROOM, "@user:localhost", "@admin:localhost").await.unwrap();

    // InMemoryMemberStore.unban_member sets membership to "leave" and is_banned to false.
    let member = ctx.member_store.get_member(ROOM, "@user:localhost").await.unwrap().expect("member present");
    assert_ne!(member.membership, "ban");
    assert_eq!(member.is_banned, Some(false));
}

// =========================================================================
// add_member — room-summary update path (no-tx branch)
// =========================================================================

#[tokio::test]
async fn add_member_without_tx_updates_room_summary() {
    let ctx = build_service().await;
    // Pre-create the room summary so add_member's summary update has a row to mutate.
    ctx.summary_store
        .create_summary(synapse_storage::room_summary::CreateRoomSummaryRequest {
            room_id: ROOM.to_string(),
            room_type: None,
            name: Some("Add Member Cov".to_string()),
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: Some("public".to_string()),
            history_visibility: None,
            guest_access: None,
            is_direct: Some(false),
            is_space: Some(false),
        })
        .await
        .unwrap();

    let member = ctx.svc.add_member(ROOM, "@new:localhost", "join", Some("New User"), None, None).await.unwrap();
    assert_eq!(member.user_id, "@new:localhost");
    assert_eq!(member.membership, "join");

    // Summary member row must have been inserted by room_summary_service.add_member.
    // Verify via the public RoomSummaryStoreApi::get_members (not private field access).
    let summary_members = ctx.summary_store.get_members(ROOM).await.unwrap();
    let found = summary_members.iter().any(|m| m.user_id == "@new:localhost");
    assert!(found, "summary member row must be inserted when tx is None; got {summary_members:?}");
}

#[tokio::test]
async fn add_member_does_not_panic_when_summary_missing() {
    let ctx = build_service().await;
    // No summary seeded — add_member's summary update should log warning, not panic.
    let member = ctx.svc.add_member(ROOM, "@lone:localhost", "join", None, None, None).await.unwrap();
    assert_eq!(member.user_id, "@lone:localhost");
}

// =========================================================================
// force_leave_membership / decrement_member_count / remove_member_record
// =========================================================================

#[tokio::test]
async fn remove_member_record_delegates_to_storage() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@gone:localhost", "join", None).await.unwrap();
    // Sanity: member is initially "join".
    assert_eq!(ctx.svc.get_room_membership(ROOM, "@gone:localhost").await.unwrap().as_deref(), Some("join"));

    // remove_member in both real DB and mock sets membership="leave" (soft delete),
    // it does NOT delete the row. Verify the state transition.
    ctx.svc.remove_member_record(ROOM, "@gone:localhost").await.unwrap();

    assert_eq!(ctx.svc.get_room_membership(ROOM, "@gone:localhost").await.unwrap().as_deref(), Some("leave"));
}

#[tokio::test]
async fn get_room_membership_returns_state_string() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@u:localhost", "invite", None).await.unwrap();

    let state = ctx.svc.get_room_membership(ROOM, "@u:localhost").await.unwrap();
    assert_eq!(state.as_deref(), Some("invite"));
}

#[tokio::test]
async fn get_room_membership_returns_none_for_unknown_user() {
    let ctx = build_service().await;
    let state = ctx.svc.get_room_membership(ROOM, "@ghost:localhost").await.unwrap();
    assert_eq!(state, None);
}

/// STO-06: the storage-layer over-cap signal must surface as a 4xx with a
/// pagination hint, not as the generic 500 the storage-to-ApiError conversion
/// would otherwise produce.
#[test]
fn unpaginated_cap_maps_to_client_error() {
    let err = sqlx::Error::Protocol(format!(
        "{}: room has more than 10000 members; use the paginated members endpoint",
        synapse_storage::membership::UNPAGINATED_MEMBERS_CAP_MARKER
    ));

    let api_error = member_read_api_error("Failed to get joined members", err);

    assert_eq!(api_error.http_status().as_u16(), 400, "over-cap reads must be a client error");
    assert!(api_error.message().contains("paginated members endpoint"));
}

/// STO-06: unrelated storage failures must keep their 500 classification — the
/// mapping only special-cases the explicit cap marker.
#[test]
fn unrelated_storage_errors_stay_internal() {
    let api_error = member_read_api_error("Failed to get joined members", sqlx::Error::RowNotFound);

    assert_eq!(api_error.http_status().as_u16(), 500);
}

#[path = "coverage_tests_more.rs"]
mod more;
