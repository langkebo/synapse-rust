//! `actions.rs` 的单元测试（2026-11-21 外置：`check_file_size_ratchet.py` 冻结了父文件上限）。
//!
//! 仍是 `actions` 的子模块，`use super::*` 语义不变。

use std::sync::Arc;
use synapse_common::error::ApiError;

use synapse_cache::{CacheConfig, CacheManager};
use synapse_e2ee::test_mocks::InMemoryKeyRotationStorage;
use synapse_storage::event::{EventReader, EventWriter};
use synapse_storage::test_mocks::room_summary::InMemoryRoomSummaryStore;
use synapse_storage::test_mocks::{FakeUserStore, InMemoryEventStore, InMemoryMemberStore, InMemoryRoomStore};
use synapse_storage::{MemberStoreApi, RoomStoreApi, UserStore};

use crate::room::summary::RoomSummaryService;
use crate::test_mocks::FakeRoomAuth;

use super::super::service::{MembershipService, MembershipServiceConfig, RoomLocality};

const ROOM_ID: &str = "!enc:localhost";
const USER_ID: &str = "@bob:localhost";

/// Build a [`MembershipService`] wired with in-memory mocks and the given
/// key-rotation spy, seeded with `@bob:localhost` joined to `!enc:localhost`.
///
/// The `m.room.create` event is seeded too: locality is decided from room
/// ownership (G-21), so a fixture that wants a *local* room must record a
/// create event that originated here.
async fn build_service(spy: Arc<InMemoryKeyRotationStorage>) -> MembershipService {
    let member_store = InMemoryMemberStore::new();
    member_store.add_member(ROOM_ID, USER_ID, "join", None).await.unwrap();

    let event_store = Arc::new(InMemoryEventStore::new());
    event_store
        .create_event(synapse_storage::CreateEventParams {
            event_id: "$create:localhost".to_string(),
            room_id: ROOM_ID.to_string(),
            user_id: "@alice:localhost".to_string(),
            event_type: "m.room.create".to_string(),
            content: serde_json::json!({ "room_version": "10" }),
            state_key: Some(String::new()),
            origin_server_ts: 1_000,
            redacts: None,
        })
        .await
        .unwrap();
    let room_store = InMemoryRoomStore::new();

    let event_reader: Arc<dyn EventReader> = event_store.clone();
    let event_writer: Arc<dyn EventWriter> = event_store.clone();
    let member_storage: Arc<dyn MemberStoreApi> = Arc::new(member_store);
    let room_storage: Arc<dyn RoomStoreApi> = Arc::new(room_store);
    let user_storage: Arc<dyn UserStore> = Arc::new(FakeUserStore::new());
    let room_summary_service = Arc::new(RoomSummaryService::new(
        Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader.clone(),
        Some(member_storage.clone()),
    ));

    MembershipService::new(MembershipServiceConfig {
        member_storage,
        room_storage,
        event_reader,
        event_writer,
        user_storage,
        room_auth: Arc::new(FakeRoomAuth::new()),
        server_name: "localhost".to_string(),
        federation_client: None,
        key_rotation_manager: None,
        event_broadcaster: None,
        room_summary_service,
        cache: Arc::new(CacheManager::new(&CacheConfig::default())),
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        key_rotation_storage: Some(spy),
        app_service_manager: None,
        db_pool: None,
        device_list_storage: None,
        policy_service: None,
        invite_policy_gate: Arc::new(crate::test_mocks::FakeInvitePolicyGate::new()),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    })
}

/// Seed an `m.room.encryption` state event into the service's event store.
async fn seed_encryption_event(svc: &MembershipService) {
    svc.event_writer
        .create_event(
            synapse_storage::CreateEventParams {
                event_id: "$enc:localhost".to_string(),
                room_id: ROOM_ID.to_string(),
                user_id: USER_ID.to_string(),
                event_type: "m.room.encryption".to_string(),
                content: serde_json::json!({ "algorithm": "m.megolm.v1.aes-sha2" }),
                state_key: Some("".to_string()),
                origin_server_ts: 1_000,
                redacts: None,
            },
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn leave_encrypted_room_marks_key_rotation() {
    let spy = Arc::new(InMemoryKeyRotationStorage::new());
    let svc = build_service(spy.clone()).await;
    seed_encryption_event(&svc).await;

    svc.leave_room(ROOM_ID, USER_ID).await.unwrap();

    assert_eq!(spy.marked_rotations().await, vec![(ROOM_ID.to_string(), USER_ID.to_string())]);
}

#[tokio::test]
async fn leave_unencrypted_room_does_not_mark_rotation() {
    let spy = Arc::new(InMemoryKeyRotationStorage::new());
    let svc = build_service(spy.clone()).await;
    // No m.room.encryption state event seeded.

    svc.leave_room(ROOM_ID, USER_ID).await.unwrap();

    assert!(spy.marked_rotations().await.is_empty());
}

/// A rule-less admission gate: the same zero-cost fast path a module-less
/// production server takes. Used by tests that are not about admission.
fn permissive_gate() -> Arc<dyn crate::module_service::EventAdmissionGate> {
    Arc::new(crate::test_mocks::FakeEventAdmissionGate::new())
}

/// Build a service for *join* tests: creates a room with the given
/// join_rule, seeds the `m.room.join_rules` state event, and optionally
/// pre-seeds `@bob` with a membership state (e.g. "invite").
async fn build_join_service(
    join_rule: &str,
    seed_bob_membership: Option<&str>,
    event_admission_gate: Arc<dyn crate::module_service::EventAdmissionGate>,
) -> MembershipService {
    let member_store = InMemoryMemberStore::new();
    if let Some(mem) = seed_bob_membership {
        member_store.add_member(ROOM_ID, USER_ID, mem, None).await.unwrap();
    }

    let event_store = Arc::new(InMemoryEventStore::new());
    let room_store = InMemoryRoomStore::new();
    // Seed a room with the specified join_rule.
    room_store.create_room(ROOM_ID, "@alice:localhost", join_rule, "10", false).await.unwrap();
    // Seed the m.room.join_rules state event so resolve_join_rule picks it up.
    event_store
        .create_event(synapse_storage::CreateEventParams {
            event_id: "$join_rules:localhost".to_string(),
            room_id: ROOM_ID.to_string(),
            user_id: "@alice:localhost".to_string(),
            event_type: "m.room.join_rules".to_string(),
            content: serde_json::json!({ "join_rule": join_rule }),
            state_key: Some("".to_string()),
            origin_server_ts: 1_000,
            redacts: None,
        })
        .await
        .unwrap();

    assemble_join_service(member_store, event_store, room_store, event_admission_gate).await
}

/// Assemble a [`MembershipService`] from stores the caller has already seeded.
async fn assemble_join_service(
    member_store: InMemoryMemberStore,
    event_store: Arc<InMemoryEventStore>,
    room_store: InMemoryRoomStore,
    event_admission_gate: Arc<dyn crate::module_service::EventAdmissionGate>,
) -> MembershipService {
    let event_reader: Arc<dyn EventReader> = event_store.clone();
    let event_writer: Arc<dyn EventWriter> = event_store.clone();
    let member_storage: Arc<dyn MemberStoreApi> = Arc::new(member_store);
    let room_storage: Arc<dyn RoomStoreApi> = Arc::new(room_store);

    let fake_user_store = FakeUserStore::new();
    // Seed @bob as a user so active_user_exists returns true.
    fake_user_store
        .seed_user(synapse_storage::User {
            user_id: USER_ID.to_string(),
            username: "bob".to_string(),
            password_hash: None,
            is_admin: false,
            is_guest: false,
            is_shadow_banned: false,
            is_deactivated: false,
            created_ts: 0,
            updated_ts: None,
            displayname: None,
            avatar_url: None,
            email: None,
            phone: None,
            generation: None,
            consent_version: None,
            appservice_id: None,
            user_type: None,
            invalid_update_at: None,
            migration_state: None,
            password_changed_ts: None,
            failed_login_attempts: 0,
            locked_until: None,
        })
        .await;
    let user_storage: Arc<dyn UserStore> = Arc::new(fake_user_store);
    let room_summary_service = Arc::new(RoomSummaryService::new(
        Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader.clone(),
        Some(member_storage.clone()),
    ));

    MembershipService::new(MembershipServiceConfig {
        member_storage,
        room_storage,
        event_reader,
        event_writer,
        user_storage,
        room_auth: Arc::new(FakeRoomAuth::new()),
        server_name: "localhost".to_string(),
        federation_client: None,
        key_rotation_manager: None,
        event_broadcaster: None,
        room_summary_service,
        cache: Arc::new(CacheManager::new(&CacheConfig::default())),
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        key_rotation_storage: None,
        app_service_manager: None,
        db_pool: None,
        device_list_storage: None,
        policy_service: None,
        invite_policy_gate: Arc::new(crate::test_mocks::FakeInvitePolicyGate::new()),
        event_admission_gate,
    })
}

/// Verify restricted-join auth resolution: a room with
/// `m.room.join_rules: {"join_rule": "restricted"}` and no `allow` space the
/// user has joined rejects the join (MSC3083 fail-closed) with M_FORBIDDEN.
#[tokio::test]
async fn restricted_join_without_invite_fails_closed() {
    // User @bob is NOT seeded as a member (from == None).
    let svc = build_join_service("restricted", None, permissive_gate()).await;

    let err = svc.join_room(ROOM_ID, USER_ID).await.unwrap_err();
    assert_eq!(err, ApiError::forbidden("You are not invited to this room"));
}

/// Preserve the invariant that an invited user can still join a restricted room.
/// The Invite arm of `is_legal` always returns Ok (regardless of
/// join_rule), so an explicit invite bypasses the restricted fail-close.
#[tokio::test]
async fn restricted_join_with_invite_succeeds() {
    // Pre-seed @bob with an "invite" membership state.
    let svc = build_join_service("restricted", Some("invite"), permissive_gate()).await;

    let result = svc.join_room(ROOM_ID, USER_ID).await;
    assert!(result.is_ok(), "join with invite should succeed under restricted join_rule");
}

#[path = "actions_restricted_tests.rs"]
mod restricted;

/// Sanity check: public rooms accept joins without an invite.
#[tokio::test]
async fn public_join_without_invite_succeeds() {
    let svc = build_join_service("public", None, permissive_gate()).await;

    let result = svc.join_room(ROOM_ID, USER_ID).await;
    assert!(result.is_ok(), "join should succeed under public join_rule");
}

/// B-3: a user refused by the room/global blocklists must not join, even
/// into a public room, and must not leave a membership row behind.
#[tokio::test]
async fn blocked_user_cannot_join_public_room() {
    let mut svc = build_join_service("public", None, permissive_gate()).await;
    svc.invite_policy_gate = Arc::new(crate::test_mocks::FakeInvitePolicyGate::denying());

    let err = svc.join_room(ROOM_ID, USER_ID).await.unwrap_err();
    assert_eq!(err, ApiError::forbidden(format!("{USER_ID} is not allowed to join")));

    let member = svc.member_storage.get_room_member(ROOM_ID, USER_ID).await.unwrap();
    assert!(member.is_none(), "a blocked join must not claim membership");
}

// ── D-1: third-party event admission on membership events ──

/// A registered rule that refuses must refuse the join *and* leave no
/// membership residue behind. The gate runs before `add_member`, so a 403
/// here cannot produce a "member with no join event" split.
#[tokio::test]
async fn refused_join_returns_403_and_claims_no_membership() {
    let gate: Arc<dyn crate::module_service::EventAdmissionGate> =
        Arc::new(crate::test_mocks::FakeEventAdmissionGate::denying("joins are closed"));
    let svc = build_join_service("public", None, gate).await;

    let err = svc.join_room(ROOM_ID, USER_ID).await.unwrap_err();
    assert_eq!(err, ApiError::forbidden("joins are closed"));

    let member = svc.member_storage.get_room_member(ROOM_ID, USER_ID).await.unwrap();
    assert!(member.is_none(), "a refused join must not claim membership");
}

/// An admitted-but-rewritten join content must reach the persisted event:
/// this is what proves `allow_modification = true` on the local join path.
#[tokio::test]
async fn rewritten_join_content_is_persisted() {
    let gate: Arc<dyn crate::module_service::EventAdmissionGate> =
        Arc::new(crate::test_mocks::FakeEventAdmissionGate::rewriting(
            serde_json::json!({ "membership": "join", "displayname": "renamed" }),
        ));
    let svc = build_join_service("public", None, gate).await;

    svc.join_room(ROOM_ID, USER_ID).await.unwrap();

    let events = svc.event_reader.get_state_events(ROOM_ID).await.unwrap();
    let member_event = events
        .iter()
        .find(|e| e.event_type.as_deref() == Some("m.room.member") && e.state_key.as_deref() == Some(USER_ID))
        .expect("the join event must be persisted");
    assert_eq!(member_event.content.get("displayname").and_then(|v| v.as_str()), Some("renamed"));
}

/// A denial verdict from an *unregistered* rule must be ignored: the gate is
/// only consulted when `has_event_rules()` is true. This is the double that
/// proves the fast path is real.
#[tokio::test]
async fn unregistered_rule_cannot_refuse_a_join() {
    let gate: Arc<dyn crate::module_service::EventAdmissionGate> =
        Arc::new(crate::test_mocks::FakeEventAdmissionGate::unregistered_denial("should be ignored"));
    let svc = build_join_service("public", None, gate).await;

    let result = svc.join_room(ROOM_ID, USER_ID).await;
    assert!(result.is_ok(), "an unregistered rule must not affect the write path: {result:?}");
}

// ── G-21: locality comes from room ownership, not the id spelling ──

/// A room v12 / MSC4291 room id: `!` + 43 URL-safe base64 characters and
/// **no `:server`**. Any code that parses the id for a server finds nothing
/// in it, which is exactly why locality must come from the room's records.
const DOMAINLESS_ROOM_ID: &str = "!AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
/// The creator of a room hosted by another homeserver.
const REMOTE_CREATOR: &str = "@alice:remote.example";

/// Build a service whose only record of `room_id` is its `m.room.create`
/// state event, sent by `creator`, with `@bob:localhost` joined.
/// Locality can therefore only be decided from that create event.
async fn build_locality_service(room_id: &str, creator: &str) -> MembershipService {
    let member_store = InMemoryMemberStore::new();
    member_store.add_member(room_id, USER_ID, "join", None).await.unwrap();

    let event_store = Arc::new(InMemoryEventStore::new());
    event_store
        .create_event(synapse_storage::CreateEventParams {
            event_id: format!("$create{room_id}"),
            room_id: room_id.to_string(),
            user_id: creator.to_string(),
            event_type: "m.room.create".to_string(),
            content: serde_json::json!({ "room_version": "12" }),
            state_key: Some(String::new()),
            origin_server_ts: 1,
            redacts: None,
        })
        .await
        .unwrap();

    let room_store = InMemoryRoomStore::new();

    let event_reader: Arc<dyn EventReader> = event_store.clone();
    let event_writer: Arc<dyn EventWriter> = event_store.clone();
    let member_storage: Arc<dyn MemberStoreApi> = Arc::new(member_store);
    let room_storage: Arc<dyn RoomStoreApi> = Arc::new(room_store);
    let user_storage: Arc<dyn UserStore> = Arc::new(FakeUserStore::new());
    let room_summary_service = Arc::new(RoomSummaryService::new(
        Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader.clone(),
        Some(member_storage.clone()),
    ));

    MembershipService::new(MembershipServiceConfig {
        member_storage,
        room_storage,
        event_reader,
        event_writer,
        user_storage,
        room_auth: Arc::new(FakeRoomAuth::new()),
        server_name: "localhost".to_string(),
        federation_client: None,
        key_rotation_manager: None,
        event_broadcaster: None,
        room_summary_service,
        cache: Arc::new(CacheManager::new(&CacheConfig::default())),
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        key_rotation_storage: None,
        app_service_manager: None,
        db_pool: None,
        device_list_storage: None,
        policy_service: None,
        invite_policy_gate: Arc::new(crate::test_mocks::FakeInvitePolicyGate::new()),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    })
}

/// A domainless room whose create event originated on another homeserver is
/// **remote**, so leaving it must go through federation. Parsing the id
/// (`server_name_from_id` -> `None` -> `is_remote_room` false) called it
/// local and ran the local write path instead.
#[tokio::test]
async fn domainless_remote_room_leave_room_routes_to_federation() {
    let svc = build_locality_service(DOMAINLESS_ROOM_ID, REMOTE_CREATOR).await;

    // No federation client is configured in this fixture, so the remote
    // path must fail rather than silently perform a *local* leave.
    let err = svc.leave_room(DOMAINLESS_ROOM_ID, USER_ID).await.unwrap_err();
    assert_eq!(
        err.kind,
        synapse_common::ApiErrorKind::Internal,
        "the leave must be routed to federation (no client configured), got: {err:?}"
    );
    assert!(err.message.contains("Federation client not configured"), "must fail on the federation path, got: {err:?}");

    // The local membership is untouched — proof the local write path was
    // not taken.
    assert_eq!(
        svc.member_storage.get_membership_state(DOMAINLESS_ROOM_ID, USER_ID).await.unwrap(),
        Some("join".to_string()),
        "a remote room's local membership record must not be rewritten locally"
    );
}

/// MSC4267 `leave_and_forget` is local-only and must refuse a remote room.
/// Id-parsing locality made the domainless remote room look local, so the
/// refusal never fired and the local leave+forget ran instead.
#[tokio::test]
async fn leave_and_forget_refuses_domainless_remote_room() {
    let svc = build_locality_service(DOMAINLESS_ROOM_ID, REMOTE_CREATOR).await;

    let err = svc.leave_and_forget(DOMAINLESS_ROOM_ID, USER_ID).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest, "unexpected error: {err:?}");
    assert!(err.message.contains("only valid for local rooms"), "unexpected error: {err:?}");
    assert_eq!(
        svc.member_storage.get_membership_state(DOMAINLESS_ROOM_ID, USER_ID).await.unwrap(),
        Some("join".to_string()),
        "the refusal must not touch local membership"
    );
}

/// Positive control: a domainless room whose create event originated here is
/// still local and still takes the local leave path.
#[tokio::test]
async fn domainless_local_room_stays_local() {
    let svc = build_locality_service(DOMAINLESS_ROOM_ID, "@alice:localhost").await;

    svc.leave_room(DOMAINLESS_ROOM_ID, USER_ID).await.unwrap();

    assert_ne!(
        svc.member_storage.get_membership_state(DOMAINLESS_ROOM_ID, USER_ID).await.unwrap(),
        Some("join".to_string()),
        "a locally hosted room must still be left on the local path"
    );
}

/// The locality decision itself: a remote room's resident servers are the
/// room's origin server (from the create event) and every server with a
/// joined member — the id supplies neither.
#[tokio::test]
async fn room_locality_lists_the_remote_residents() {
    // A second server's member joined the room, so the room has two
    // residents: the creator's server and `other.example`.
    let member_store = InMemoryMemberStore::new();
    member_store.add_member(DOMAINLESS_ROOM_ID, USER_ID, "join", None).await.unwrap();
    member_store.add_member(DOMAINLESS_ROOM_ID, "@carol:other.example", "join", None).await.unwrap();

    let event_store = Arc::new(InMemoryEventStore::new());
    event_store
        .create_event(synapse_storage::CreateEventParams {
            event_id: format!("$create{DOMAINLESS_ROOM_ID}"),
            room_id: DOMAINLESS_ROOM_ID.to_string(),
            user_id: REMOTE_CREATOR.to_string(),
            event_type: "m.room.create".to_string(),
            content: serde_json::json!({ "room_version": "12" }),
            state_key: Some(String::new()),
            origin_server_ts: 1,
            redacts: None,
        })
        .await
        .unwrap();

    let event_reader: Arc<dyn EventReader> = event_store.clone();
    let event_writer: Arc<dyn EventWriter> = event_store.clone();
    let member_storage: Arc<dyn MemberStoreApi> = Arc::new(member_store);
    let user_storage: Arc<dyn UserStore> = Arc::new(FakeUserStore::new());
    let room_summary_service = Arc::new(RoomSummaryService::new(
        Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader.clone(),
        Some(member_storage.clone()),
    ));
    let svc = MembershipService::new(MembershipServiceConfig {
        member_storage,
        room_storage: Arc::new(InMemoryRoomStore::new()),
        event_reader,
        event_writer,
        user_storage,
        room_auth: Arc::new(FakeRoomAuth::new()),
        server_name: "localhost".to_string(),
        federation_client: None,
        key_rotation_manager: None,
        event_broadcaster: None,
        room_summary_service,
        cache: Arc::new(CacheManager::new(&CacheConfig::default())),
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        key_rotation_storage: None,
        app_service_manager: None,
        db_pool: None,
        device_list_storage: None,
        policy_service: None,
        invite_policy_gate: Arc::new(crate::test_mocks::FakeInvitePolicyGate::new()),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    });

    assert_eq!(
        svc.room_locality(DOMAINLESS_ROOM_ID).await.unwrap(),
        RoomLocality::Remote { destinations: vec!["remote.example".to_string(), "other.example".to_string()] },
        "origin server first, then the other joined residents"
    );
}

/// Fail-closed: a domainless room with no ownership record at all is not
/// proven local, so it is remote — with no destination to contact, and the
/// caller refuses rather than taking the local path.
#[tokio::test]
async fn unknown_domainless_room_fails_closed_to_remote() {
    // The seeded room is DOMAINLESS_ROOM_ID; query a different one.
    let svc = build_locality_service(DOMAINLESS_ROOM_ID, REMOTE_CREATOR).await;
    let unknown = "!BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

    assert_eq!(svc.room_locality(unknown).await.unwrap(), RoomLocality::Remote { destinations: vec![] });

    let err = svc.leave_and_forget(unknown, USER_ID).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest);
    assert!(err.message.contains("only valid for local rooms"), "unexpected error: {err:?}");
}

// ── I-01: `room_summary_members` projection follows membership ──

fn summary_member_request(
    room_id: &str,
    user_id: &str,
    membership: &str,
) -> synapse_storage::room_summary::CreateSummaryMemberRequest {
    synapse_storage::room_summary::CreateSummaryMemberRequest {
        room_id: room_id.to_string(),
        user_id: user_id.to_string(),
        display_name: None,
        avatar_url: None,
        membership: membership.to_string(),
        is_hero: None,
        last_active_ts: None,
    }
}

/// A join must write (and, coming from an invite, upgrade) the
/// `room_summary_members` projection; otherwise `/summaries` and I-05's
/// `INNER JOIN` would never see the room.
#[tokio::test]
async fn join_upserts_room_summary_projection_from_invite() {
    let svc = build_join_service("restricted", Some("invite"), permissive_gate()).await;
    // Mirror production: the invite already produced a projection row.
    svc.room_summary_service.add_member(summary_member_request(ROOM_ID, USER_ID, "invite")).await.unwrap();

    svc.join_room(ROOM_ID, USER_ID).await.unwrap();

    let members = svc.room_summary_service.get_members(ROOM_ID).await.unwrap();
    let bob = members.iter().find(|m| m.user_id == USER_ID).expect("join must keep a projection row");
    assert_eq!(bob.membership, "join", "invite → join must upgrade the projection, not leave it stale");
}

/// A leave must delete the projection row, or the room stays visible in
/// `/summaries` after the user has left it.
#[tokio::test]
async fn leave_removes_room_summary_projection() {
    let svc = build_service(Arc::new(InMemoryKeyRotationStorage::new())).await;
    svc.room_summary_service.add_member(summary_member_request(ROOM_ID, USER_ID, "join")).await.unwrap();

    svc.leave_room(ROOM_ID, USER_ID).await.unwrap();

    let members = svc.room_summary_service.get_members(ROOM_ID).await.unwrap();
    assert!(
        members.iter().all(|m| m.user_id != USER_ID),
        "the departed user must disappear from the summary projection, got: {members:?}"
    );
}

#[path = "actions_tests_more.rs"]
mod more;
