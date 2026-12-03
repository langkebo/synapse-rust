//! `service.rs` 的单元测试（2026-11-21 外置：`check_file_size_ratchet.py` 冻结了父文件上限）。
//!
//! 仍是 `service` 的子模块，`use super::*` 语义不变。

use super::*;
use crate::room::join_rules::extract_allowed_join_rooms;

// ── user_server_name ───────────────────────────────────────────

#[test]
fn user_server_name_from_user_id() {
    assert_eq!(MembershipService::user_server_name("@user:myserver.com"), Some("myserver.com"));
}

/// A room v12 / MSC4291 id is `!` + 43 URL-safe base64 characters and has
/// no `:server` at all, so no string parse can name a server for it. That is
/// exactly why locality must come from the room's ownership records (G-21).
#[test]
fn domainless_room_id_has_no_parseable_server() {
    assert_eq!(MembershipService::user_server_name("!AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"), None);
}

#[test]
fn user_server_name_no_colon() {
    assert_eq!(MembershipService::user_server_name("justastring"), None);
}

#[test]
fn user_server_name_empty() {
    assert_eq!(MembershipService::user_server_name(""), None);
}

#[test]
fn user_server_name_multiple_colons() {
    // rsplit_once picks the last colon
    assert_eq!(MembershipService::user_server_name("@user:sub:server.com"), Some("server.com"));
}

#[test]
fn user_server_name_trailing_colon() {
    assert_eq!(MembershipService::user_server_name("text:"), Some(""));
}

#[test]
fn user_server_name_leading_colon() {
    assert_eq!(MembershipService::user_server_name(":text"), Some("text"));
}

// ── is_remote_user_id ──────────────────────────────────────────

#[test]
fn is_remote_user_id_true_for_other_server() {
    assert!(MembershipService::is_remote_user_id("@user:other.com", "myserver.com"));
}

#[test]
fn is_remote_user_id_false_for_local_server() {
    assert!(!MembershipService::is_remote_user_id("@user:myserver.com", "myserver.com"));
}

#[test]
fn is_remote_user_id_false_when_no_server_name() {
    assert!(!MembershipService::is_remote_user_id("no_colon", "myserver.com"));
}

#[test]
fn is_remote_user_id_false_for_empty_id() {
    assert!(!MembershipService::is_remote_user_id("", "myserver.com"));
}

// ── extract_allowed_join_rooms / is_valid_matrix_id (MSC3083) ───────

#[test]
fn extract_allow_missing_or_not_array_is_empty() {
    // No `allow` key at all.
    assert!(extract_allowed_join_rooms(&json!({"join_rule": "restricted"})).is_empty());
    // `allow` present but not an array (malformed → fail-closed).
    assert!(extract_allowed_join_rooms(&json!({"allow": "not-an-array"})).is_empty());
    // `allow` null.
    assert!(extract_allowed_join_rooms(&json!({"allow": null})).is_empty());
    // Non-restricted rule with empty array.
    assert!(extract_allowed_join_rooms(&json!({"allow": []})).is_empty());
}

#[test]
fn extract_allow_single_membership_entry() {
    let rooms = extract_allowed_join_rooms(&json!({
        "join_rule": "restricted",
        "allow": [
            {"room_id": "!space:example.com", "type": "m.room_membership"}
        ]
    }));
    assert_eq!(rooms, vec!["!space:example.com".to_string()]);
}

#[test]
fn extract_allow_defaults_type_to_membership() {
    // `type` is omitted → per MSC3083 it defaults to m.room_membership, so
    // the room must still be accepted.
    let rooms = extract_allowed_join_rooms(&json!({
        "allow": [{"room_id": "!space:example.com"}]
    }));
    assert_eq!(rooms, vec!["!space:example.com".to_string()]);
}

#[test]
fn extract_allow_ignores_non_membership_types() {
    // Only a role-based rule (no room_id) and an unknown type are dropped;
    // the single valid membership entry survives.
    let rooms = extract_allowed_join_rooms(&json!({
        "allow": [
            {"type": "m.room_membership", "room_id": "!keep:example.com"},
            {"type": "org.example.custom"},
            {"type": "m.room_role", "role": "bot"}
        ]
    }));
    assert_eq!(rooms, vec!["!keep:example.com".to_string()]);
}

#[test]
fn extract_allow_dedupes_and_sorts() {
    // Duplicates collapse; the output is sorted for deterministic
    // fingerprinting upstream.
    let rooms = extract_allowed_join_rooms(&json!({
        "allow": [
            {"room_id": "!zz:example.com", "type": "m.room_membership"},
            {"room_id": "!aa:example.com", "type": "m.room_membership"},
            {"room_id": "!zz:example.com", "type": "m.room_membership"}
        ]
    }));
    assert_eq!(rooms, vec!["!aa:example.com".to_string(), "!zz:example.com".to_string()]);
}

#[test]
fn extract_allow_drops_malformed_room_ids_fail_closed() {
    // Each malformed entry is silently dropped; only the valid one remains.
    let rooms = extract_allowed_join_rooms(&json!({
        "allow": [
            {"room_id": "no-sigil:example.com", "type": "m.room_membership"},
            {"room_id": "!nohost", "type": "m.room_membership"},
            {"room_id": "!empty:@", "type": "m.room_membership"},
            {"room_id": "", "type": "m.room_membership"},
            {"type": "m.room_membership"},
            {"room_id": "!good:example.com", "type": "m.room_membership"}
        ]
    }));
    assert_eq!(rooms, vec!["!good:example.com".to_string()]);
}

/// V-7a: a room v12 (MSC4291) room ID is `!` + 43 URL-safe base64 characters
/// with **no** `:server` part. Every room this server creates uses that form,
/// so a parser that insists on a colon drops every entry — `allowed_room_ids`
/// is then always empty and the restricted-join gate can never authorise.
#[test]
fn extract_allow_accepts_domainless_room_v12_ids() {
    let space = format!("!{}", "aZ0-_".repeat(8) + "aZ0"); // 43 base64 chars
    let rooms = extract_allowed_join_rooms(&json!({
        "join_rule": "restricted",
        "allow": [{"type": "m.room_membership", "room_id": space}]
    }));
    assert_eq!(rooms, vec![space]);
}

/// The legacy `!opaque:server` form stays accepted, and the grammar is the
/// canonical one in both directions: upstream's `DomainSpecificString`
/// regex rejects a second `:`, so a port-bearing string is malformed here too.
#[test]
fn extract_allow_follows_the_canonical_room_id_grammar() {
    let accepted = extract_allowed_join_rooms(&json!({
        "allow": [{"type": "m.room_membership", "room_id": "!room:example.com"}]
    }));
    assert_eq!(accepted, vec!["!room:example.com".to_string()]);

    let rejected = extract_allowed_join_rooms(&json!({
        "allow": [{"type": "m.room_membership", "room_id": "!room:example.com:8448"}]
    }));
    assert!(rejected.is_empty(), "a second colon is not part of either room-ID form");
}

// ── authorize_inbound_member_transition (federation S5 gap 2) ──────

use std::sync::Arc as StdArc;
use synapse_cache::{CacheConfig, CacheManager};
use synapse_storage::event::{EventReader, EventWriter};
use synapse_storage::test_mocks::room_summary::InMemoryRoomSummaryStore;
use synapse_storage::test_mocks::{FakeUserStore, InMemoryEventStore, InMemoryMemberStore, InMemoryRoomStore};
use synapse_storage::{MemberStoreApi, RoomStoreApi, UserStore};

use crate::room::summary::RoomSummaryService;
use crate::test_mocks::FakeRoomAuth;

const ROOM: &str = "!fed:localhost";

/// Build a [`MembershipService`] over in-memory stores, seeding a public
/// room and any given `(user, membership)` members.
async fn inbound_service(members: &[(&str, &str)]) -> MembershipService {
    let member_store = InMemoryMemberStore::new();
    for (user, membership) in members {
        member_store.add_member(ROOM, user, membership, None).await.unwrap();
    }

    let room_store = InMemoryRoomStore::new();
    room_store.create_room(ROOM, "@creator:localhost", "public", "10", true).await.unwrap();

    let event_store = StdArc::new(InMemoryEventStore::new());
    let event_reader: StdArc<dyn EventReader> = event_store.clone();
    let event_writer: StdArc<dyn EventWriter> = event_store;
    let member_storage: StdArc<dyn MemberStoreApi> = StdArc::new(member_store);
    let room_storage: StdArc<dyn RoomStoreApi> = StdArc::new(room_store);
    let user_storage: StdArc<dyn UserStore> = StdArc::new(FakeUserStore::new());

    let room_summary_service = StdArc::new(RoomSummaryService::new(
        StdArc::new(InMemoryRoomSummaryStore::new()),
        event_reader.clone(),
        Some(member_storage.clone()),
    ));

    MembershipService::new(MembershipServiceConfig {
        member_storage,
        room_storage,
        event_reader,
        event_writer,
        user_storage,
        room_auth: StdArc::new(FakeRoomAuth::new()),
        server_name: "localhost".to_string(),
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
    })
}

#[tokio::test]
async fn inbound_clean_join_is_allowed() {
    let svc = inbound_service(&[]).await;
    let r = svc.authorize_inbound_member_transition(ROOM, "@bob:remote", "@bob:remote", Membership::Join).await;
    assert!(r.is_ok(), "clean join should be allowed: {r:?}");
}

#[tokio::test]
async fn inbound_banned_user_rejoin_is_rejected() {
    let svc = inbound_service(&[("@bob:remote", "ban")]).await;
    let r = svc.authorize_inbound_member_transition(ROOM, "@bob:remote", "@bob:remote", Membership::Join).await;
    assert!(r.is_err(), "banned user re-join must be rejected");
}

#[tokio::test]
async fn inbound_invite_of_banned_user_is_rejected() {
    let svc = inbound_service(&[("@bob:remote", "ban")]).await;
    let r = svc.authorize_inbound_member_transition(ROOM, "@admin:remote", "@bob:remote", Membership::Invite).await;
    assert!(r.is_err(), "inviting a banned user must be rejected");
}

#[tokio::test]
async fn inbound_self_ban_is_rejected() {
    let svc = inbound_service(&[("@bob:remote", "join")]).await;
    let r = svc.authorize_inbound_member_transition(ROOM, "@bob:remote", "@bob:remote", Membership::Ban).await;
    assert!(r.is_err(), "self-ban must be rejected");
}

#[tokio::test]
async fn inbound_leave_is_always_accepted() {
    let svc = inbound_service(&[]).await;
    // Even for a user with no local membership record, leave is idempotent.
    let r = svc.authorize_inbound_member_transition(ROOM, "@ghost:remote", "@ghost:remote", Membership::Leave).await;
    assert!(r.is_ok(), "leave should be accepted idempotently: {r:?}");
}

#[tokio::test]
async fn inbound_invite_denied_by_policy_gate_is_rejected() {
    let mut svc = inbound_service(&[]).await;
    svc.invite_policy_gate = StdArc::new(crate::test_mocks::FakeInvitePolicyGate::denying());
    let r = svc.authorize_inbound_member_transition(ROOM, "@admin:remote", "@bob:remote", Membership::Invite).await;
    assert!(r.is_err(), "an invite refused by the policy gate must be rejected, got: {r:?}");
}

/// B-3: an inbound join is an admission decision too. A user refused by the
/// room/global blocklists must not gain membership through federation.
#[tokio::test]
async fn inbound_join_denied_by_policy_gate_is_rejected() {
    let mut svc = inbound_service(&[]).await;
    svc.invite_policy_gate = StdArc::new(crate::test_mocks::FakeInvitePolicyGate::denying());
    let r = svc.authorize_inbound_member_transition(ROOM, "@bob:remote", "@bob:remote", Membership::Join).await;
    assert!(r.is_err(), "a join refused by the admission gate must be rejected, got: {r:?}");
}

/// A permitted join is still accepted — the gate is consulted, not a blanket
/// denial.
#[tokio::test]
async fn inbound_join_allowed_by_policy_gate_is_accepted() {
    let svc = inbound_service(&[]).await;
    let r = svc.authorize_inbound_member_transition(ROOM, "@bob:remote", "@bob:remote", Membership::Join).await;
    assert!(r.is_ok(), "a permitted join must be accepted, got: {r:?}");
}

// ── MSC2666: Mutual Rooms (get_mutual_rooms_between) ─────────

/// Build a [`MembershipService`] seeding members across arbitrary rooms.
/// Each entry is `(room_id, user_id, membership)`; rooms are created on
/// first reference.
async fn mutual_service(members: &[(&str, &str, &str)]) -> MembershipService {
    let member_store = InMemoryMemberStore::new();
    let room_store = InMemoryRoomStore::new();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (room, user, membership) in members {
        if seen.insert(*room) {
            room_store.create_room(room, "@creator:localhost", "public", "10", true).await.unwrap();
        }
        member_store.add_member(room, user, membership, None).await.unwrap();
    }

    let event_store = StdArc::new(InMemoryEventStore::new());
    let event_reader: StdArc<dyn EventReader> = event_store.clone();
    let event_writer: StdArc<dyn EventWriter> = event_store;
    let member_storage: StdArc<dyn MemberStoreApi> = StdArc::new(member_store);
    let room_storage: StdArc<dyn RoomStoreApi> = StdArc::new(room_store);
    let user_storage: StdArc<dyn UserStore> = StdArc::new(FakeUserStore::new());
    let room_summary_service = StdArc::new(RoomSummaryService::new(
        StdArc::new(InMemoryRoomSummaryStore::new()),
        event_reader.clone(),
        Some(member_storage.clone()),
    ));

    MembershipService::new(MembershipServiceConfig {
        member_storage,
        room_storage,
        event_reader,
        event_writer,
        user_storage,
        room_auth: StdArc::new(FakeRoomAuth::new()),
        server_name: "localhost".to_string(),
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
    })
}

#[tokio::test]
async fn mutual_rooms_returns_common_joined_rooms() {
    let svc = mutual_service(&[
        ("!a:localhost", "@alice:localhost", "join"),
        ("!a:localhost", "@bob:localhost", "join"),
        ("!b:localhost", "@alice:localhost", "join"),
        ("!b:localhost", "@bob:localhost", "join"),
        ("!c:localhost", "@alice:localhost", "join"),
        // bob not in !c → not mutual
    ])
    .await;
    let result = svc.get_mutual_rooms_between("@alice:localhost", "@bob:localhost", 100, None).await.unwrap();
    let joined: Vec<&str> = result["joined"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(joined, vec!["!a:localhost", "!b:localhost"], "only !a and !b are mutual, sorted");
    assert!(result.get("next_batch_token").is_none(), "no token when under limit");
}

#[tokio::test]
async fn mutual_rooms_self_query_returns_forbidden() {
    let svc = mutual_service(&[("!a:localhost", "@alice:localhost", "join")]).await;
    let r = svc.get_mutual_rooms_between("@alice:localhost", "@alice:localhost", 100, None).await;
    let api_err: synapse_common::ApiError = r.unwrap_err().into();
    assert_eq!(api_err.code, synapse_common::MatrixErrorCode::Forbidden);
}

#[tokio::test]
async fn mutual_rooms_empty_when_no_common() {
    let svc =
        mutual_service(&[("!a:localhost", "@alice:localhost", "join"), ("!b:localhost", "@bob:localhost", "join")])
            .await;
    let result = svc.get_mutual_rooms_between("@alice:localhost", "@bob:localhost", 100, None).await.unwrap();
    assert!(result["joined"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn mutual_rooms_excludes_non_join_membership() {
    // bob is only invited to !a (not joined) → !a not mutual
    let svc =
        mutual_service(&[("!a:localhost", "@alice:localhost", "join"), ("!a:localhost", "@bob:localhost", "invite")])
            .await;
    let result = svc.get_mutual_rooms_between("@alice:localhost", "@bob:localhost", 100, None).await.unwrap();
    assert!(result["joined"].as_array().unwrap().is_empty(), "invite-only room must be excluded");
}

#[tokio::test]
async fn mutual_rooms_pagination_emits_next_batch_token() {
    let svc = mutual_service(&[
        ("!a:localhost", "@alice:localhost", "join"),
        ("!a:localhost", "@bob:localhost", "join"),
        ("!b:localhost", "@alice:localhost", "join"),
        ("!b:localhost", "@bob:localhost", "join"),
        ("!c:localhost", "@alice:localhost", "join"),
        ("!c:localhost", "@bob:localhost", "join"),
    ])
    .await;
    // limit=2 → first page + token
    let page1 = svc.get_mutual_rooms_between("@alice:localhost", "@bob:localhost", 2, None).await.unwrap();
    assert_eq!(page1["joined"].as_array().unwrap().len(), 2);
    let token = page1["next_batch_token"].as_str().unwrap().to_string();
    assert_eq!(token, "!b:localhost", "token is last room of first page");

    // second page using token
    let page2 = svc.get_mutual_rooms_between("@alice:localhost", "@bob:localhost", 2, Some(&token)).await.unwrap();
    let joined2: Vec<&str> = page2["joined"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(joined2, vec!["!c:localhost"]);
    assert!(page2.get("next_batch_token").is_none(), "last page has no token");
}
