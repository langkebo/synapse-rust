use super::*;

// ── 1. add_member ─────────────────────────────────────────────

#[tokio::test]
async fn test_add_member_all_membership_types() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_test_types_{suffix}:localhost");
    let room_id = format!("!room_test_types_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    // Join
    let m = storage.add_member(&room_id, &user_id, "join", Some("TN"), None, None, None).await.unwrap();
    assert_eq!(m.membership, "join");
    assert_eq!(m.display_name.as_deref(), Some("TN"));
    assert!(m.joined_ts.is_some());

    // Invite (upsert)
    let m = storage.add_member(&room_id, &user_id, "invite", None, None, None, None).await.unwrap();
    assert_eq!(m.membership, "invite");

    // Ban (upsert)
    let m = storage.add_member(&room_id, &user_id, "ban", None, None, None, None).await.unwrap();
    assert_eq!(m.membership, "ban");

    // Leave (upsert)
    let m = storage.add_member(&room_id, &user_id, "leave", None, None, None, None).await.unwrap();
    assert_eq!(m.membership, "leave");

    cleanup_membership_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_add_member_with_sender() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_sender_{suffix}:localhost");
    let sender = format!("@mem_inviter_{suffix}:localhost");
    let room_id = format!("!room_sender_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    ensure_test_user(&pool, &sender).await;

    let m = storage.add_member(&room_id, &user_id, "invite", None, None, Some(&sender), None).await.unwrap();
    assert_eq!(m.sender.as_deref(), Some(sender.as_str()));

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 2. get_member ─────────────────────────────────────────────

#[tokio::test]
async fn test_get_member_found_and_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_found_{suffix}:localhost");
    let room_id = format!("!room_found_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    storage.add_member(&room_id, &user_id, "join", None, None, None, None).await.unwrap();

    // Found
    let result = storage.get_member(&room_id, &user_id).await.unwrap();
    assert!(result.is_some());
    assert_eq!(result.unwrap().membership, "join");

    // Not found — non-existent user
    let result = storage.get_member(&room_id, "@nonexistent:localhost").await.unwrap();
    assert!(result.is_none());

    // Not found — non-existent room
    let result = storage.get_member("!nonexistent:localhost", &user_id).await.unwrap();
    assert!(result.is_none());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 3. get_room_members ───────────────────────────────────────

#[tokio::test]
async fn test_get_room_members_filtered_by_type() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@mem_filter_a_{suffix}:localhost");
    let user_b = format!("@mem_filter_b_{suffix}:localhost");
    let room_id = format!("!room_filter_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    storage.add_member(&room_id, &user_a, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_id, &user_b, "invite", None, None, None, None).await.unwrap();

    let joins = storage.get_room_members(&room_id, "join").await.unwrap();
    assert_eq!(joins.len(), 1);
    assert_eq!(joins[0].user_id, user_a);

    let invites = storage.get_room_members(&room_id, "invite").await.unwrap();
    assert_eq!(invites.len(), 1);
    assert_eq!(invites[0].user_id, user_b);

    let leaves = storage.get_room_members(&room_id, "leave").await.unwrap();
    assert!(leaves.is_empty());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 4. has_any_non_banned_member_from_server ──────────────────

#[tokio::test]
async fn test_has_any_non_banned_member_from_server_true() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_srv_true_{suffix}:localhost");
    let room_id = format!("!room_srv_true_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    storage.add_member(&room_id, &user_id, "join", None, None, None, None).await.unwrap();

    let has = storage.has_any_non_banned_member_from_server(&room_id, "localhost").await.unwrap();
    assert!(has);

    cleanup_membership_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_has_any_non_banned_member_from_server_false() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_srv_false_{suffix}:localhost");
    let room_id = format!("!room_srv_false_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    storage.add_member(&room_id, &user_id, "ban", None, None, None, None).await.unwrap();

    let has = storage.has_any_non_banned_member_from_server(&room_id, "localhost").await.unwrap();
    assert!(!has);

    // Also false for a server with no members at all
    let has_other = storage.has_any_non_banned_member_from_server(&room_id, "otherhost").await.unwrap();
    assert!(!has_other);

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 5. get_room_member_count ───────────────────────────────────

#[tokio::test]
async fn test_get_room_member_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@mem_count_a_{suffix}:localhost");
    let user_b = format!("@mem_count_b_{suffix}:localhost");
    let room_id = format!("!room_count_{suffix}:localhost");
    let empty_room = format!("!room_count_empty_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_room(&pool, &empty_room).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    // Empty room
    let count = storage.get_room_member_count(&empty_room).await.unwrap();
    assert_eq!(count, 0);

    // With join members
    storage.add_member(&room_id, &user_a, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_id, &user_b, "join", None, None, None, None).await.unwrap();
    let count = storage.get_room_member_count(&room_id).await.unwrap();
    assert_eq!(count, 2);

    // Leave member should not count
    storage.add_member(&room_id, &user_b, "leave", None, None, None, None).await.unwrap();
    let count = storage.get_room_member_count(&room_id).await.unwrap();
    assert_eq!(count, 1);

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 6. get_room_members_paginated ──────────────────────────────

#[tokio::test]
async fn test_get_room_members_paginated() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_0 = format!("@mem_page_0_{suffix}:localhost");
    let user_1 = format!("@mem_page_1_{suffix}:localhost");
    let user_2 = format!("@mem_page_2_{suffix}:localhost");
    let room_id = format!("!room_page_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_0).await;
    ensure_test_user(&pool, &user_1).await;
    ensure_test_user(&pool, &user_2).await;

    storage.add_member(&room_id, &user_0, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_id, &user_1, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_id, &user_2, "join", None, None, None, None).await.unwrap();

    // No cursor, limit=2 — first page
    let page = storage.get_room_members_paginated(&room_id, "join", 2, None).await.unwrap();
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].user_id, user_0);
    assert_eq!(page[1].user_id, user_1);

    // Cursor from user_0, limit=2 — second page
    let page = storage.get_room_members_paginated(&room_id, "join", 2, Some(&user_0)).await.unwrap();
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].user_id, user_1);
    assert_eq!(page[1].user_id, user_2);

    // Cursor from user_1, limit=5 — remaining
    let page = storage.get_room_members_paginated(&room_id, "join", 5, Some(&user_1)).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].user_id, user_2);

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 6b. get_room_members_paginated_with_profiles ──────────────

/// MSC4502 的 profile 分页（游标 + profile 透传）—— **此前零 storage 级覆盖**：
/// 只有 `synapse-services` 服务层的 `get_room_members_paginated_*` 用例覆盖它，而那层注入的是
/// `test_mocks::InMemoryMemberStore`，**从不执行这里的 SQL**。
///
/// 为什么必须用真 baseline 往返：方法内部按 `membership` / `not_membership` / 游标
/// 三个可选谓词拼 `WHERE`，每条又有 `ASC`/`DESC` 与 `>`/`<` 两种方向
/// ⇒ **多种 SQL 文本**；`$n` 占位符与 `bind(...)` 的顺序只在运行期对齐，编译期看不见
/// ⇒ "拼出来的 SQL 在当前 schema 上真的能跑、参数没串位"只能靠这里钉住
/// （列名漂移在运行期是 42703，正是 D14-2 想提前到测试期的那类失败）。
///
/// 本用例逐条走完 8 种过滤/游标形态 + `membership_type = None`（不过滤状态，I-13），
/// 并顺带钉住 `LEFT JOIN users` 的 profile 透传
/// （有 profile ⇒ `Some`，无 profile ⇒ `None`，后者是 D-20 型的可空性方向）。
#[tokio::test]
async fn test_get_room_members_paginated_with_profiles_covers_every_query_shape() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!room_mem_prof_{suffix}:localhost");
    // 4 个 join + 1 个 invite：invite 用来验证 `not_membership` 过滤真的生效
    // （若过滤失效，分支 3/4 会多出一条 membership='invite' 的行，断言立刻红）。
    let joins: Vec<String> = (0..4).map(|i| format!("@mem_prof_{i}_{suffix}:localhost")).collect();
    let invited = format!("@mem_prof_inv_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    for u in joins.iter().chain(std::iter::once(&invited)) {
        ensure_test_user(&pool, u).await;
    }
    // profile 只给 joins[1]：其余兄弟保持无 profile ⇒ LEFT JOIN 的 NULL 分支也被走到
    sqlx::query("UPDATE users SET displayname = $1, avatar_url = $2 WHERE user_id = $3")
        .bind("Alice")
        .bind("mxc://localhost/alice")
        .bind(&joins[1])
        .execute(&*pool)
        .await
        .expect("seed profile");
    for u in &joins {
        storage.add_member(&room_id, u, "join", None, None, None, None).await.unwrap();
    }
    storage.add_member(&room_id, &invited, "invite", None, None, None, None).await.unwrap();

    // 该元组类型就是本方法的返回元素（方法签名里也这么写），局部别名只为避开
    // clippy::type_complexity（本仓 clippy 以 `-D warnings` 阻断）。
    type MemberWithProfile = (RoomMember, Option<String>, Option<String>);
    let ids = |rows: &[MemberWithProfile]| -> Vec<String> { rows.iter().map(|(m, _, _)| m.user_id.clone()).collect() };

    // ① 无 not_membership、无游标（ORDER BY rm.user_id ASC）
    let page = storage
        .get_room_members_paginated_with_profiles(&room_id, Some("join"), None, 10, None, None)
        .await
        .expect("branch 1 (no filter, no cursor)");
    assert_eq!(ids(&page), joins, "① ASC 全量");
    // profile 透传：只有 joins[1] 有，其余是 None（LEFT JOIN 的 NULL 分支）
    assert_eq!(page[1].1.as_deref(), Some("Alice"), "① profile.displayname 必须透传");
    assert_eq!(page[1].2.as_deref(), Some("mxc://localhost/alice"), "① profile.avatar_url 必须透传");
    assert_eq!(page[0].1, None, "① 无 profile 的用户必须是 None（LEFT JOIN 未命中）");
    assert_eq!(page[0].2, None, "① 无 avatar 的用户必须是 None");

    // ② 无 not_membership、有游标（`rm.user_id > $3`）
    let page = storage
        .get_room_members_paginated_with_profiles(&room_id, Some("join"), None, 10, Some(&joins[0]), None)
        .await
        .expect("branch 2 (no filter, cursor)");
    assert_eq!(ids(&page), joins[1..].to_vec(), "② 游标之后的行");

    // ③ 有 not_membership、无游标（invite 必须被排除）
    let page = storage
        .get_room_members_paginated_with_profiles(&room_id, Some("join"), Some("invite"), 10, None, None)
        .await
        .expect("branch 3 (filter, no cursor)");
    assert_eq!(ids(&page), joins, "③ not_membership='invite' 必须过滤掉 invite 行");

    // ④ 有 not_membership、有游标
    let page = storage
        .get_room_members_paginated_with_profiles(&room_id, Some("join"), Some("invite"), 10, Some(&joins[1]), None)
        .await
        .expect("branch 4 (filter, cursor)");
    assert_eq!(ids(&page), joins[2..].to_vec(), "④ 过滤 + 游标");

    // ⑤–⑧ 反向（dir=Some("b") ⇒ ORDER BY … DESC + `rm.user_id < $n`）
    let page = storage
        .get_room_members_paginated_with_profiles(&room_id, Some("join"), None, 10, None, Some("b"))
        .await
        .expect("branch 5 (no filter, no cursor, backward)");
    let mut desc = joins.clone();
    desc.reverse();
    assert_eq!(ids(&page), desc, "⑤ DESC 全量");

    let page = storage
        .get_room_members_paginated_with_profiles(&room_id, Some("join"), None, 10, Some(&joins[2]), Some("b"))
        .await
        .expect("branch 6 (no filter, cursor, backward)");
    assert_eq!(ids(&page), vec![joins[1].clone(), joins[0].clone()], "⑥ DESC 游标之前");

    let page = storage
        .get_room_members_paginated_with_profiles(&room_id, Some("join"), Some("invite"), 10, None, Some("b"))
        .await
        .expect("branch 7 (filter, no cursor, backward)");
    assert_eq!(ids(&page), desc, "⑦ DESC + 过滤");

    let page = storage
        .get_room_members_paginated_with_profiles(
            &room_id,
            Some("join"),
            Some("invite"),
            10,
            Some(&joins[2]),
            Some("b"),
        )
        .await
        .expect("branch 8 (filter, cursor, backward)");
    assert_eq!(ids(&page), vec![joins[1].clone(), joins[0].clone()], "⑧ DESC + 过滤 + 游标");

    // 游标语义的另一半：`from_user_id` 只按 `>`/`<` 比较，不包含游标自身
    let page = storage
        .get_room_members_paginated_with_profiles(&room_id, Some("join"), None, 1, None, None)
        .await
        .expect("limit 生效");
    assert_eq!(ids(&page), vec![joins[0].clone()], "limit 必须生效");

    // ⑨ `membership_type = None` ⇒ 不过滤状态，invite 行也必须出现（I-13：
    // `GET /rooms/{roomId}/members` 不带 `membership` 参数时的语义）。
    let page = storage
        .get_room_members_paginated_with_profiles(&room_id, None, None, 10, None, None)
        .await
        .expect("no membership filter ⇒ every state");
    let mut all = joins.clone();
    all.push(invited.clone());
    all.sort();
    let mut actual = ids(&page);
    actual.sort();
    assert_eq!(actual, all, "⑨ 无 membership 过滤必须返回全部状态（含 invite）");

    cleanup_membership_data(&pool, &suffix).await;
}

/// BE-03: `/rooms/{roomId}/members` must ship a **non-null** `event_id`.
///
/// `room_memberships.event_id` is never written by design (decision §4.1 — the
/// `events` row owns event identity), so the query resolves the id at read time
/// from the latest non-redacted `m.room.member` event. This pins all three legs
/// of that fallback: it happens at all, it picks the newest event, and it skips
/// redacted ones (a redacted membership event renders as `leave` client-side,
/// contradicting the projection's `join`).
#[tokio::test]
async fn test_get_room_members_paginated_with_profiles_resolves_event_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!room_mem_evid_{suffix}:localhost");
    let user_id = format!("@mem_evid_{suffix}:localhost");
    let no_event_user = format!("@mem_evid_none_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    ensure_test_user(&pool, &no_event_user).await;
    storage.add_member(&room_id, &user_id, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_id, &no_event_user, "join", None, None, None, None).await.unwrap();

    // `user_id`: an old join, a newer **redacted** leave, a newest join.
    // `no_event_user`: no `m.room.member` row at all ⇒ must stay NULL.
    let seeded = [
        ("$old:localhost", 1_000i64, false),
        ("$redacted:localhost", 2_000, true),
        ("$newest:localhost", 3_000, false),
    ];
    for (event_id, ts, is_redacted) in seeded {
        sqlx::query(
            "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, state_key, is_redacted, depth) \
             VALUES ($1, $2, $3, 'm.room.member', '{}'::jsonb, $4, $5, $6, 1)",
        )
        .bind(event_id)
        .bind(&room_id)
        .bind(&user_id)
        .bind(ts)
        .bind(&user_id)
        .bind(is_redacted)
        .execute(&*pool)
        .await
        .expect("seed m.room.member event");
    }

    let page = storage
        .get_room_members_paginated_with_profiles(&room_id, Some("join"), None, 10, None, None)
        .await
        .expect("paginated members must resolve event_id");

    let event_id_of = |user: &str| -> Option<String> {
        page.iter().find(|(m, _, _)| m.user_id == user).and_then(|(m, _, _)| m.event_id.clone())
    };
    assert_eq!(
        event_id_of(&user_id).as_deref(),
        Some("$newest:localhost"),
        "必须解析到最新的**非 redacted** m.room.member 事件"
    );
    assert_eq!(event_id_of(&no_event_user), None, "没有任何 m.room.member 事件时必须保持 NULL，不得伪造");

    cleanup_membership_data(&pool, &suffix).await;
}
