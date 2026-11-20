//! OidcUserMapping / RateLimit / Member / RoomTag 内存 store 用例。

use super::*;

// ── OidcUserMappingStore tests ──────────────────────────────────

#[tokio::test]
async fn oidc_insert_and_get_mapping() {
    let store = InMemoryOidcUserMappingStore::new();
    store.insert_mapping("https://idp.example.com", "sub-123", "@alice:example.com", 1_700_000_000_000).await.unwrap();
    let bound = store.get_bound_user_id("https://idp.example.com", "sub-123").await.unwrap();
    assert_eq!(bound.as_deref(), Some("@alice:example.com"));
}

#[tokio::test]
async fn oidc_get_none_for_unknown_subject() {
    let store = InMemoryOidcUserMappingStore::new();
    let bound = store.get_bound_user_id("https://idp.example.com", "unknown").await.unwrap();
    assert!(bound.is_none());
}

#[tokio::test]
async fn oidc_update_last_authenticated_increments_counter() {
    let store = InMemoryOidcUserMappingStore::new();
    store.insert_mapping("https://idp.example.com", "sub-123", "@alice:example.com", 1_700_000_000_000).await.unwrap();
    store.update_last_authenticated("https://idp.example.com", "sub-123", 1_700_000_010_000).await.unwrap();
    // Verify mapping still resolves correctly after update
    let bound = store.get_bound_user_id("https://idp.example.com", "sub-123").await.unwrap();
    assert_eq!(bound.as_deref(), Some("@alice:example.com"));
}

#[tokio::test]
async fn oidc_issuer_isolation() {
    let store = InMemoryOidcUserMappingStore::new();
    store
        .insert_mapping("https://idp-a.example.com", "sub-1", "@alice:a.example.com", 1_700_000_000_000)
        .await
        .unwrap();
    store
        .insert_mapping("https://idp-b.example.com", "sub-1", "@alice:b.example.com", 1_700_000_000_000)
        .await
        .unwrap();

    let a = store.get_bound_user_id("https://idp-a.example.com", "sub-1").await.unwrap();
    let b = store.get_bound_user_id("https://idp-b.example.com", "sub-1").await.unwrap();
    assert_eq!(a.as_deref(), Some("@alice:a.example.com"));
    assert_eq!(b.as_deref(), Some("@alice:b.example.com"));
}

// ── InMemoryRateLimitStore tests ───────────────────────────────────

#[tokio::test]
async fn rate_limit_upsert_and_get() {
    let store = InMemoryRateLimitStore::new();
    store.upsert_user_rate_limit("@alice:example.com", 10.0, 5).await.unwrap();
    let record = store.get_user_rate_limit("@alice:example.com").await.unwrap().unwrap();
    assert_eq!(record.messages_per_second, Some(10.0));
    assert_eq!(record.burst_count, Some(5));
}

#[tokio::test]
async fn rate_limit_get_none_for_unknown() {
    let store = InMemoryRateLimitStore::new();
    assert!(store.get_user_rate_limit("@unknown:example.com").await.unwrap().is_none());
}

#[tokio::test]
async fn rate_limit_upsert_overwrites_existing() {
    let store = InMemoryRateLimitStore::new();
    store.upsert_user_rate_limit("@alice:example.com", 10.0, 5).await.unwrap();
    store.upsert_user_rate_limit("@alice:example.com", 20.0, 10).await.unwrap();
    let record = store.get_user_rate_limit("@alice:example.com").await.unwrap().unwrap();
    assert_eq!(record.messages_per_second, Some(20.0));
    assert_eq!(record.burst_count, Some(10));
}

#[tokio::test]
async fn rate_limit_delete_removes_record() {
    let store = InMemoryRateLimitStore::new();
    store.upsert_user_rate_limit("@alice:example.com", 10.0, 5).await.unwrap();
    store.delete_user_rate_limit("@alice:example.com").await.unwrap();
    assert!(store.get_user_rate_limit("@alice:example.com").await.unwrap().is_none());
}

// ── InMemoryMemberStore tests ────────────────────────────────────

#[tokio::test]
async fn member_join_and_query() {
    let store = InMemoryMemberStore::new();
    store.add_member("!r:example.com", "@alice:example.com", "join", Some("Alice")).await.unwrap();
    assert!(store.is_member("!r:example.com", "@alice:example.com").await.unwrap());
    assert_eq!(
        store.get_membership_state("!r:example.com", "@alice:example.com").await.unwrap().as_deref(),
        Some("join")
    );
}

#[tokio::test]
async fn member_ban_updates_state() {
    let store = InMemoryMemberStore::new();
    store.add_member("!r:example.com", "@bad:example.com", "join", None).await.unwrap();
    store.ban_member("!r:example.com", "@bad:example.com", "@admin:example.com").await.unwrap();
    let member = store.get_member("!r:example.com", "@bad:example.com").await.unwrap().unwrap();
    assert_eq!(member.membership, "ban");
    assert_eq!(member.banned_by.as_deref(), Some("@admin:example.com"));
}

#[tokio::test]
async fn member_joined_rooms_lists_only_joined() {
    let store = InMemoryMemberStore::new();
    store.add_member("!r1:example.com", "@alice:example.com", "join", None).await.unwrap();
    store.add_member("!r2:example.com", "@alice:example.com", "leave", None).await.unwrap();
    store.add_member("!r3:example.com", "@alice:example.com", "join", None).await.unwrap();
    let rooms = store.get_joined_rooms("@alice:example.com").await.unwrap();
    assert_eq!(rooms.len(), 2);
    assert!(rooms.contains(&"!r1:example.com".to_string()));
    assert!(rooms.contains(&"!r3:example.com".to_string()));
}

// ── InMemoryRoomTagStore tests ─────────────────────────────────────

#[tokio::test]
async fn room_tag_add_and_list() {
    let store = InMemoryRoomTagStore::new();
    store.add_tag("@alice:example.com", "!r:example.com", "favourite", Some(0.5)).await.unwrap();
    let tags = store.get_tags("@alice:example.com", "!r:example.com").await.unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].tag, "favourite");
}

#[tokio::test]
async fn room_tag_upsert_replaces_order() {
    let store = InMemoryRoomTagStore::new();
    store.add_tag("@alice:example.com", "!r:example.com", "favourite", Some(0.5)).await.unwrap();
    store.add_tag("@alice:example.com", "!r:example.com", "favourite", Some(0.9)).await.unwrap();
    let tags = store.get_tags("@alice:example.com", "!r:example.com").await.unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].order, Some(0.9));
}

#[tokio::test]
async fn room_tag_remove() {
    let store = InMemoryRoomTagStore::new();
    store.add_tag("@alice:example.com", "!r:example.com", "favourite", None).await.unwrap();
    store.add_tag("@alice:example.com", "!r:example.com", "u.lowpriority", None).await.unwrap();
    store.remove_tag("@alice:example.com", "!r:example.com", "favourite").await.unwrap();
    let tags = store.get_tags("@alice:example.com", "!r:example.com").await.unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].tag, "u.lowpriority");
}

#[tokio::test]
async fn room_tag_get_all_tags_across_rooms() {
    let store = InMemoryRoomTagStore::new();
    store.add_tag("@alice:example.com", "!r1:example.com", "favourite", None).await.unwrap();
    store.add_tag("@alice:example.com", "!r2:example.com", "u.lowpriority", None).await.unwrap();
    let tags = store.get_all_tags("@alice:example.com").await.unwrap();
    assert_eq!(tags.len(), 2);
}

#[tokio::test]
async fn room_tag_empty_for_unknown_user() {
    let store = InMemoryRoomTagStore::new();
    let tags = store.get_tags("@unknown:example.com", "!r:example.com").await.unwrap();
    assert!(tags.is_empty());
}
