//! Tests for the in-memory member store (extracted from `member.rs` for the file-size ratchet).

use super::InMemoryMemberStore;
use crate::membership::api::MemberStoreApi;

#[tokio::test]
async fn get_room_members_by_user_ids_returns_only_matching_members() {
    let store = InMemoryMemberStore::new();
    store.add_member("!room:test", "@alice:test", "leave", None).await.unwrap();
    store.add_member("!room:test", "@bob:test", "join", None).await.unwrap();

    let user_ids = vec!["@alice:test".to_string(), "@bob:test".to_string(), "@missing:test".to_string()];
    let members = store.get_room_members_by_user_ids("!room:test", &user_ids).await.unwrap();

    assert_eq!(members.len(), 2, "missing user should not appear in result");
    assert_eq!(members.get("@alice:test").unwrap().membership, "leave");
    assert_eq!(members.get("@bob:test").unwrap().membership, "join");
    assert!(!members.contains_key("@missing:test"));
}

// ── MSC2666: get_mutual_rooms_between ─────────────────────────────

#[tokio::test]
async fn mutual_rooms_returns_only_common_joined_rooms() {
    let store = InMemoryMemberStore::new();
    // alice joined r1, r2, r3; bob joined r2, r3, r4.
    for room in ["!r1:t", "!r2:t", "!r3:t"] {
        store.add_member(room, "@alice:t", "join", None).await.unwrap();
    }
    for room in ["!r2:t", "!r3:t", "!r4:t"] {
        store.add_member(room, "@bob:t", "join", None).await.unwrap();
    }

    let (rooms, token) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 100, None).await.unwrap();
    assert_eq!(rooms, vec!["!r2:t".to_string(), "!r3:t".to_string()]);
    assert!(token.is_none(), "no pagination token when not truncated");
}

#[tokio::test]
async fn mutual_rooms_excludes_non_join_membership() {
    let store = InMemoryMemberStore::new();
    store.add_member("!r1:t", "@alice:t", "join", None).await.unwrap();
    // bob invited but not joined r1
    store.add_member("!r1:t", "@bob:t", "invite", None).await.unwrap();
    store.add_member("!r2:t", "@alice:t", "join", None).await.unwrap();
    store.add_member("!r2:t", "@bob:t", "join", None).await.unwrap();

    let (rooms, _) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 100, None).await.unwrap();
    assert_eq!(rooms, vec!["!r2:t".to_string()], "invite-only room must be excluded");
}

#[tokio::test]
async fn mutual_rooms_empty_when_no_common() {
    let store = InMemoryMemberStore::new();
    store.add_member("!r1:t", "@alice:t", "join", None).await.unwrap();
    store.add_member("!r2:t", "@bob:t", "join", None).await.unwrap();

    let (rooms, token) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 100, None).await.unwrap();
    assert!(rooms.is_empty());
    assert!(token.is_none());
}

#[tokio::test]
async fn mutual_rooms_pagination_truncates_and_emits_token() {
    let store = InMemoryMemberStore::new();
    for room in ["!r1:t", "!r2:t", "!r3:t", "!r4:t"] {
        store.add_member(room, "@alice:t", "join", None).await.unwrap();
        store.add_member(room, "@bob:t", "join", None).await.unwrap();
    }

    // limit=2 → returns first two + token pointing to last returned
    let (page1, token1) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 2, None).await.unwrap();
    assert_eq!(page1, vec!["!r1:t".to_string(), "!r2:t".to_string()]);
    assert_eq!(token1.as_deref(), Some("!r2:t"), "token is the last room of the page");

    // second page: after !r2:t
    let (page2, token2) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 2, token1.as_deref()).await.unwrap();
    assert_eq!(page2, vec!["!r3:t".to_string(), "!r4:t".to_string()]);
    assert!(token2.is_none(), "last page has no further token");
}

#[tokio::test]
async fn mutual_rooms_after_filter_is_strictly_greater() {
    let store = InMemoryMemberStore::new();
    for room in ["!r1:t", "!r2:t", "!r3:t"] {
        store.add_member(room, "@alice:t", "join", None).await.unwrap();
        store.add_member(room, "@bob:t", "join", None).await.unwrap();
    }
    let (rooms, _) = store.get_mutual_rooms_between("@alice:t", "@bob:t", 100, Some("!r1:t")).await.unwrap();
    assert_eq!(rooms, vec!["!r2:t".to_string(), "!r3:t".to_string()], "after cursor must exclude !r1:t itself");
}

/// The mock must not silently accept a nonsensical limit.
///
/// Regression guard for the divergence documented in
/// `docs/audit/P5_engineering_2026-09-11.md` §3.3: this mock used to do
/// `truncate(limit as usize)`, so `limit = -1` became `usize::MAX` and the
/// mock returned **every** member while the real PostgreSQL implementation
/// raised "LIMIT must not be negative" (surfacing as HTTP 500). A mock that
/// behaves *better* than production hides the defect instead of exposing it.
#[tokio::test]
async fn paginated_mock_clamps_non_positive_and_huge_limits() {
    let store = InMemoryMemberStore::new();
    for uid in ["@a:t", "@b:t", "@c:t"] {
        store.add_member("!r:t", uid, "join", None).await.unwrap();
    }

    // Negative must clamp to the floor (1), NOT degenerate into "return all".
    let page = store.get_room_members_paginated("!r:t", "join", -1, None).await.unwrap();
    assert_eq!(page.len(), 1, "negative limit must clamp to 1, not return every member");

    // Zero must clamp to the floor too.
    let page = store.get_room_members_paginated("!r:t", "join", 0, None).await.unwrap();
    assert_eq!(page.len(), 1, "zero limit must clamp to 1");

    // Oversized must clamp to the ceiling (1000) — here simply bounded by rows.
    let page = store.get_room_members_paginated("!r:t", "join", i64::MAX, None).await.unwrap();
    assert_eq!(page.len(), 3, "huge limit must not overflow; returns all available rows");
}
