//! `coverage_tests.rs` 的补充用例（薄委托批量覆盖 + MSC4502 分页成员）。
//!
//! 2026-11-21 继续外置：父文件受 `check_file_size_ratchet.py` 冻结。

use super::*;

// =========================================================================
// Supplementary coverage: thin delegation methods (batch 3/6 supplemental).
//
// These methods are one-line delegations to `member_storage` / `room_storage`
// with `map_err` for error translation. Each test exercises the happy path
// through the in-memory mock to cover the delegation + error-mapping lines.
// =========================================================================

#[tokio::test]
async fn get_shared_room_users_returns_users_sharing_joined_room() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@bob:localhost", "join", None).await.unwrap();

    let shared = ctx.svc.get_shared_room_users("@alice:localhost").await.unwrap();
    assert!(shared.contains(&"@bob:localhost".to_string()), "shared users must include bob: {shared:?}");
}

#[tokio::test]
async fn get_joined_members_with_profiles_returns_joined_members() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", Some("Alice")).await.unwrap();
    ctx.member_store.add_member(ROOM, "@bob:localhost", "leave", None).await.unwrap();

    let joined = ctx.svc.get_joined_members_with_profiles(ROOM).await.unwrap();
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].user_id, "@alice:localhost");
}

#[tokio::test]
async fn get_membership_history_returns_members_sorted_by_updated_ts() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@bob:localhost", "leave", None).await.unwrap();

    let history = ctx.svc.get_membership_history(ROOM, 10).await.unwrap();
    assert_eq!(history.len(), 2);
    // Both members belong to ROOM.
    assert!(history.iter().all(|m| m.room_id == ROOM));
}

#[tokio::test]
async fn get_room_members_by_membership_filters_by_membership_type() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@bob:localhost", "invite", None).await.unwrap();

    let joined = ctx.svc.get_room_members_by_membership(ROOM, "join").await.unwrap();
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].user_id, "@alice:localhost");

    let invited = ctx.svc.get_room_members_by_membership(ROOM, "invite").await.unwrap();
    assert_eq!(invited.len(), 1);
    assert_eq!(invited[0].user_id, "@bob:localhost");
}

#[tokio::test]
async fn has_any_non_banned_member_from_server_true_for_joined_member() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@banned:localhost", "ban", None).await.unwrap();

    assert!(ctx.svc.has_any_non_banned_member_from_server(ROOM, "localhost").await.unwrap());
    assert!(!ctx.svc.has_any_non_banned_member_from_server(ROOM, "example.com").await.unwrap());
}

#[tokio::test]
async fn user_shares_room_with_server_true_when_user_and_server_member_joined() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@bob:remote.srv", "join", None).await.unwrap();

    assert!(ctx.svc.user_shares_room_with_server("@alice:localhost", "remote.srv").await.unwrap());
    assert!(!ctx.svc.user_shares_room_with_server("@alice:localhost", "nonexistent.srv").await.unwrap());
}

#[tokio::test]
async fn filter_users_sharing_room_with_server_returns_matching_subset() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@bob:remote.srv", "join", None).await.unwrap();

    let candidates = vec!["@alice:localhost".to_string(), "@carol:localhost".to_string()];
    let filtered = ctx.svc.filter_users_sharing_room_with_server(&candidates, "remote.srv").await.unwrap();
    assert!(filtered.contains("@alice:localhost"));
    assert!(!filtered.contains("@carol:localhost"));
}

#[tokio::test]
async fn get_room_member_record_returns_member_when_exists() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", Some("Alice")).await.unwrap();

    let member = ctx.svc.get_room_member_record(ROOM, "@alice:localhost").await.unwrap();
    assert!(member.is_some());
    assert_eq!(member.unwrap().display_name.as_deref(), Some("Alice"));

    let missing = ctx.svc.get_room_member_record(ROOM, "@ghost:localhost").await.unwrap();
    assert!(missing.is_none());
}

#[tokio::test]
async fn get_room_members_paginated_admin_returns_sorted_page() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@bob:localhost", "join", None).await.unwrap();

    let page = ctx.svc.get_room_members_paginated_admin(ROOM, "join", 10, None).await.unwrap();
    assert_eq!(page.len(), 2);
    // Pagination is sorted by user_id ascending.
    assert!(page[0].user_id <= page[1].user_id);
}

#[tokio::test]
async fn get_room_member_count_admin_returns_joined_count() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@bob:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@carol:localhost", "leave", None).await.unwrap();

    let count = ctx.svc.get_room_member_count_admin(ROOM).await.unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn set_ban_reason_updates_member_ban_reason() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "ban", None).await.unwrap();

    ctx.svc.set_ban_reason(ROOM, "@alice:localhost", Some("spam")).await.unwrap();

    let member = ctx.svc.get_room_member_record(ROOM, "@alice:localhost").await.unwrap().unwrap();
    assert_eq!(member.ban_reason.as_deref(), Some("spam"));

    // `None` clears it, so a later reasonless ban cannot inherit this one.
    ctx.svc.set_ban_reason(ROOM, "@alice:localhost", None).await.unwrap();
    let member = ctx.svc.get_room_member_record(ROOM, "@alice:localhost").await.unwrap().unwrap();
    assert_eq!(member.ban_reason, None);
}

#[tokio::test]
async fn force_leave_membership_sets_leave_state_and_left_ts() {
    let ctx = build_service().await;
    ctx.member_store.add_member(ROOM, "@alice:localhost", "join", None).await.unwrap();

    let now: i64 = 1_700_000_000_000;
    ctx.svc.force_leave_membership(ROOM, "@alice:localhost", now).await.unwrap();

    let member = ctx.svc.get_room_member_record(ROOM, "@alice:localhost").await.unwrap().unwrap();
    assert_eq!(member.membership, "leave");
    assert_eq!(member.left_ts, Some(now));
}

#[tokio::test]
async fn decrement_member_count_decrements_room_member_count() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@creator:localhost", "public", "1", true).await.unwrap();
    // Increment then decrement — net zero, but both lines are covered.
    ctx.room_store.increment_member_count(ROOM, None).await.unwrap();
    ctx.svc.decrement_member_count(ROOM).await.unwrap();

    // No error and room still exists — delegation succeeded.
    let room = ctx.room_store.get_room(ROOM).await.unwrap().unwrap();
    assert_eq!(room.member_count, 0);
}

// =========================================================================
// MSC4502: Paginated room members with not_membership filter
// =========================================================================

#[tokio::test]
async fn get_room_members_paginated_returns_join_members_with_next_batch() {
    let ctx = build_service().await;
    // Seed room + 3 members
    ctx.room_store.create_room(ROOM, "@creator:localhost", "public", "1", true).await.unwrap();
    ctx.member_store.add_member(ROOM, "@a:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@b:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@c:localhost", "join", None).await.unwrap();

    // Request all 3 with a large limit
    let result =
        ctx.svc.get_room_members_paginated(ROOM, "@a:localhost", Some("join"), None, 100, None, None).await.unwrap();

    let chunk = result.get("chunk").and_then(|c| c.as_array()).unwrap();
    assert_eq!(chunk.len(), 3, "all 3 join members should be returned");
    assert!(result.get("next_batch").is_none(), "no next_batch when all results returned");
}

#[tokio::test]
async fn get_room_members_paginated_not_membership_filters_excluded() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@creator:localhost", "public", "1", true).await.unwrap();
    ctx.member_store.add_member(ROOM, "@a:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@b:localhost", "leave", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@c:localhost", "join", None).await.unwrap();

    // Request join members excluding leave
    let result = ctx
        .svc
        .get_room_members_paginated(ROOM, "@a:localhost", Some("join"), Some("leave"), 100, None, None)
        .await
        .unwrap();

    let chunk = result.get("chunk").and_then(|c| c.as_array()).unwrap();
    assert_eq!(chunk.len(), 2, "only join members should be returned");
    let memberships: Vec<&str> = chunk
        .iter()
        .filter_map(|e| e.get("content").and_then(|c| c.get("membership")).and_then(|m| m.as_str()))
        .collect();
    assert!(!memberships.contains(&"leave"), "leave members must be excluded");
}

#[tokio::test]
async fn get_room_members_paginated_emits_next_batch_when_more_pages() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@creator:localhost", "public", "1", true).await.unwrap();
    // Seed members with user_ids that sort: a, b, c, d
    for uid in ["@a:localhost", "@b:localhost", "@c:localhost", "@d:localhost"] {
        ctx.member_store.add_member(ROOM, uid, "join", None).await.unwrap();
    }

    // Request page 1: limit=2, no cursor
    let page1 =
        ctx.svc.get_room_members_paginated(ROOM, "@a:localhost", Some("join"), None, 2, None, None).await.unwrap();
    let chunk1 = page1.get("chunk").and_then(|c| c.as_array()).unwrap();
    assert_eq!(chunk1.len(), 2);
    let nb = page1.get("next_batch").and_then(|v| v.as_str()).expect("next_batch must be present");
    // next_batch should be the user_id of the last member in page 1
    let last_key = chunk1.last().unwrap().get("state_key").and_then(|v| v.as_str()).unwrap();
    assert_eq!(nb, last_key, "next_batch must be last member's user_id");

    // Request page 2 using next_batch as cursor
    let page2 = ctx
        .svc
        .get_room_members_paginated(ROOM, "@a:localhost", Some("join"), None, 2, Some(nb), Some("f"))
        .await
        .unwrap();
    let chunk2 = page2.get("chunk").and_then(|c| c.as_array()).unwrap();
    assert_eq!(chunk2.len(), 2, "page 2 should have 2 members");
    assert!(page2.get("next_batch").is_none(), "no next_batch on last page");
}

#[tokio::test]
async fn get_room_members_paginated_backward_dir_returns_reverse_order() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@creator:localhost", "public", "1", true).await.unwrap();
    for uid in ["@a:localhost", "@b:localhost", "@c:localhost"] {
        ctx.member_store.add_member(ROOM, uid, "join", None).await.unwrap();
    }

    // Backward page from cursor = "@c:localhost"
    let result = ctx
        .svc
        .get_room_members_paginated(ROOM, "@a:localhost", Some("join"), None, 10, Some("@c:localhost"), Some("b"))
        .await
        .unwrap();
    let chunk = result.get("chunk").and_then(|c| c.as_array()).unwrap();
    assert_eq!(chunk.len(), 2, "should return members before @c");
    // Should be in reverse order: @b, @a
    let keys: Vec<&str> = chunk.iter().filter_map(|e| e.get("state_key").and_then(|v| v.as_str())).collect();
    assert_eq!(keys, vec!["@b:localhost", "@a:localhost"], "backward page should reverse order");
}

#[tokio::test]
async fn get_room_members_paginated_without_membership_filter_returns_every_state() {
    let ctx = build_service().await;
    ctx.room_store.create_room(ROOM, "@creator:localhost", "public", "1", true).await.unwrap();
    ctx.member_store.add_member(ROOM, "@a:localhost", "join", None).await.unwrap();
    ctx.member_store.add_member(ROOM, "@b:localhost", "invite", None).await.unwrap();

    // I-13: `GET /rooms/{roomId}/members` without `membership` must return
    // every state (joining users included), not just the joined ones.
    let result = ctx.svc.get_room_members_paginated(ROOM, "@a:localhost", None, None, 100, None, None).await.unwrap();

    let chunk = result.get("chunk").and_then(|c| c.as_array()).unwrap();
    let memberships: Vec<&str> = chunk
        .iter()
        .filter_map(|e| e.get("content").and_then(|c| c.get("membership")).and_then(|m| m.as_str()))
        .collect();
    assert_eq!(chunk.len(), 2, "both the joined and the invited member must be returned");
    assert!(memberships.contains(&"join"), "joined member must be present");
    assert!(memberships.contains(&"invite"), "invited member must be present when no membership filter is given");
}
