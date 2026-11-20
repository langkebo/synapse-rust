//! W5 分片写路径 / 缓存失效不变量用例。

use super::*;

// ── W5 回归（B2/B3）：同 shard 追加不得覆盖已有好友，且版本必须递增 ──
//
// 背景：`read_friend_shard_for_update` 曾在目标 shard 存在但不含该 friend 时
// 返回空快照，写入侧整条覆盖 → 同首字母好友只剩最后一个（B2）；version 也随之
// 恒为 2，列表缓存 fingerprint 不变 → 最长 300s 读不到新好友（B3）。
#[tokio::test]
#[serial]
async fn same_shard_friend_add_merges_and_bumps_version() {
    let Some(container) = setup_test_container().await else {
        return;
    };

    let suffix = unique_suffix();
    let owner_user_id = register_test_user(&container, &format!("friendsvc_b2_{suffix}"), "B2 Owner").await;
    let service = &container.extensions.friend_room_service;
    let room_id = service.create_friend_list_room(&owner_user_id).await.expect("create friend list room");

    // 两个 friend 的 localpart 首字母相同 → 落到同一个 shard（A）。
    let first = format!("@alice_{suffix}:example.com");
    let second = format!("@anna_{suffix}:example.com");
    assert_eq!(shard_for_user_id(&first), shard_for_user_id(&second), "test requires same shard");

    service.update_friend_list(&owner_user_id, &room_id, &first, "add", None).await.expect("add first friend");
    // 先读一次：填充 sort cache，确保后续断言能暴露缓存未失效（B3）。
    let request = FriendListRequest { limit: 50, offset: Some(0), from: None, sort_by: "alphabet".to_string() };
    let after_first = service.get_friends_page(&owner_user_id, request.clone()).await.expect("page after first");
    assert_eq!(after_first.total, 1);

    service.update_friend_list(&owner_user_id, &room_id, &second, "add", None).await.expect("add second friend");
    let after_second = service.get_friends_page(&owner_user_id, request).await.expect("page after second");

    let mut ids: Vec<&str> = after_second.items.iter().map(|entry| entry.user_id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![first.as_str(), second.as_str()], "同 shard 新增不得覆盖已有好友（B2）");
    assert!(!after_second.cached, "写后读必须重算列表，不能命中旧排序缓存（B3）");
    assert!(
        after_second.version > after_first.version,
        "shard version 必须递增以驱动缓存指纹失效（B3）：{} -> {}",
        after_first.version,
        after_second.version
    );
}

// ── W5 review (Blocker 1): 非 max shard 更新后排序缓存必须失效 ──
//
// 构造两个 shard：A 版本 100（全局 max），B 版本 1。B 中好友 displayname
// 更新后 B 版本 1→2，但全局 max 仍为 100。修复前指纹用全局 max → 不变 →
// 缓存命中旧值；修复后指纹用每 shard 版本 → B:1→B:2 → 缓存失效。
#[tokio::test]
async fn w5_non_max_shard_update_invalidates_sort_cache() {
    let Some(container) = setup_test_container().await else {
        return;
    };
    let suffix = unique_suffix();
    let owner = register_test_user(&container, &format!("w5cache_{suffix}"), "Owner").await;
    let room = container.extensions.friend_room_service.create_friend_list_room(&owner).await.expect("create room");

    let a_friend = format!("@a0_{suffix}:example.com");
    let b_friend = format!("@b0_{suffix}:example.com");

    // shard A：高版本（全局 max），含 A 好友
    container
            .extensions
            .friend_room_service
            .send_state_event(
                &room,
                &owner,
                "m.friends.list",
                "A",
                json!({
                    "friends": [{"user_id": a_friend, "displayname": "A-Friend", "status": "normal", "dm_room_active": false, "dm_room_state": "none"}],
                    "version": 100,
                }),
            )
            .await
            .expect("inject shard A");
    // shard B：低版本，含 B 好友（displayname 初始 "old"）
    container
            .extensions
            .friend_room_service
            .send_state_event(
                &room,
                &owner,
                "m.friends.list",
                "B",
                json!({
                    "friends": [{"user_id": b_friend, "displayname": "old", "status": "normal", "dm_room_active": false, "dm_room_state": "none"}],
                    "version": 1,
                }),
            )
            .await
            .expect("inject shard B");

    let request = FriendListRequest { limit: 50, offset: Some(0), from: None, sort_by: "alphabet".to_string() };

    // 第一次：cold，填充 sort_cache
    let _ =
        container.extensions.friend_room_service.get_friends_page(&owner, request.clone()).await.expect("first page");

    // 更新 B 中好友 displayname → "new"（B 版本 1→2，全局 max 仍是 100）
    container
        .extensions
        .friend_room_service
        .update_friend_displayname(&owner, &b_friend, "new")
        .await
        .expect("update B displayname");

    // 第二次：必须反映新 displayname（证明缓存已失效）
    let page =
        container.extensions.friend_room_service.get_friends_page(&owner, request.clone()).await.expect("second page");

    let b_entry = page.items.iter().find(|e| e.user_id == b_friend).expect("B friend present in page");
    assert_eq!(
        b_entry.display_name.as_deref(),
        Some("new"),
        "非 max shard 更新后排序缓存必须失效，否则返回陈旧 displayname"
    );
}

// ── W5 review (Blocker 2): v4 遗留数据（state_key=""）必须可更新 ──
//
// 将好友写入 legacy state_key=""（v4 通道），升级后不主动迁移。修复前
// update_friend_displayname 只查计算出的 shard（如 "L"）找不到 → not_found；
// 修复后 helper 回退读 "" shard 并更新写回 ""。
#[tokio::test]
async fn w5_legacy_shard_friend_can_be_updated() {
    let Some(container) = setup_test_container().await else {
        return;
    };
    let suffix = unique_suffix();
    let owner = register_test_user(&container, &format!("w5legacy_{suffix}"), "Owner").await;
    let room = container.extensions.friend_room_service.create_friend_list_room(&owner).await.expect("create room");

    let legacy_friend = format!("@legacy1_{suffix}:example.com");
    // 写入 legacy state_key=""
    container
            .extensions
            .friend_room_service
            .send_state_event(
                &room,
                &owner,
                "m.friends.list",
                "",
                json!({
                    "friends": [{"user_id": legacy_friend, "displayname": "old", "status": "normal", "dm_room_active": false, "dm_room_state": "none"}],
                    "version": 1,
                }),
            )
            .await
            .expect("inject legacy shard");

    // 更新 legacy 好友 displayname → 修复前应返回 not_found 错误
    container
        .extensions
        .friend_room_service
        .update_friend_displayname(&owner, &legacy_friend, "new")
        .await
        .expect("legacy friend update must succeed");

    // 读回验证
    let info = container
        .extensions
        .friend_room_service
        .get_friend_info(&owner, &legacy_friend)
        .await
        .expect("get_friend_info")
        .expect("friend present");
    assert_eq!(info.get("displayname").and_then(|v| v.as_str()), Some("new"), "legacy 好友更新后 displayname 应为 new");
}

// ── B1: W5 分片写路径必须真正落到目标 shard ──────────────────────
//
// 建房时就会写 `state_key=""` 空列表，因此 legacy shard 恒存在。修复前
// `read_friend_shard_for_update` 无条件回退 legacy → 所有新好友都被写回 `""`，
// 分片从未生效（线上 2187 条事件全在 `""`，单事件最多 34 个好友）。
#[tokio::test]
async fn w5_new_friend_writes_target_shard_not_legacy() {
    let Some((container, pool)) = setup_test_container_with_pool().await else {
        return;
    };
    let suffix = unique_suffix();
    let owner = register_test_user(&container, &format!("w5shard_{suffix}"), "Owner").await;
    // add_friend 会写 presence_subscriptions（FK 指向 users），好友必须是真实用户。
    let friend = register_test_user(&container, &format!("bob_{suffix}"), "Bob").await;
    let room = container.extensions.friend_room_service.create_friend_list_room(&owner).await.expect("create room");

    container.extensions.friend_room_service.add_friend(&owner, &friend).await.expect("add friend");

    let storage = synapse_storage::friend_room::FriendRoomStorage::new(pool);
    let target = shard_to_state_key(shard_for_user_id(&friend));
    assert_eq!(target, "B", "路由规则变更时需同步本断言");

    let shard = storage
        .get_friend_list_shard(&room, &target)
        .await
        .expect("read target shard")
        .expect("new friend must create its target shard");
    let has_friend = shard
        .get("friends")
        .and_then(|f| f.as_array())
        .map(|arr| arr.iter().any(|f| f.get("user_id").and_then(|u| u.as_str()) == Some(friend.as_str())))
        .unwrap_or(false);
    assert!(has_friend, "新好友必须写入目标 shard {target}，否则 W5 分片永不生效");

    let legacy = storage.get_friend_list_content(&room).await.expect("read legacy").expect("legacy marker");
    let legacy_len = legacy.get("friends").and_then(|f| f.as_array()).map(|a| a.len()).unwrap_or(0);
    assert_eq!(legacy_len, 0, "legacy \"\" shard 必须保持空，新好友不能再回退写进去");
}

// ── B1: legacy 回退必须以「legacy 里真的含该好友」为前提 ──────────
#[tokio::test]
async fn w5_read_friend_shard_for_update_checks_legacy_membership() {
    use crate::friend_room_service::friend_list::read_friend_shard_for_update;

    let Some((container, pool)) = setup_test_container_with_pool().await else {
        return;
    };
    let suffix = unique_suffix();
    let owner = register_test_user(&container, &format!("w5route_{suffix}"), "Owner").await;
    let room = container.extensions.friend_room_service.create_friend_list_room(&owner).await.expect("create room");
    let storage = synapse_storage::friend_room::FriendRoomStorage::new(pool);

    // 1) 新好友：legacy 里没有 → 必须返回目标 shard
    let new_friend = format!("@bob_{suffix}:example.com");
    let (key, content) = read_friend_shard_for_update(&storage, &room, &new_friend).await.expect("route new friend");
    assert_eq!(key, "B", "新好友必须路由到目标 shard");
    assert_eq!(
        content.get("friends").and_then(|f| f.as_array()).map(|a| a.len()),
        Some(0),
        "目标 shard 不存在时应返回空 content，由调用方新建"
    );

    // 2) legacy 好友：legacy 里确实存在 → 就地写回 ""（保持 no-migration）
    let legacy_friend = format!("@legacy_{suffix}:example.com");
    container
        .extensions
        .friend_room_service
        .send_state_event(
            &room,
            &owner,
            "m.friends.list",
            "",
            json!({
                "friends": [{"user_id": legacy_friend, "displayname": "old", "status": "normal", "dm_room_active": false, "dm_room_state": "none"}],
                "version": 1,
            }),
        )
        .await
        .expect("inject legacy friend");
    let (key, _) = read_friend_shard_for_update(&storage, &room, &legacy_friend).await.expect("route legacy friend");
    assert_eq!(key, "", "legacy 好友必须保持就地写回 legacy shard");

    // 3) legacy 存在但里面没有该好友 → 仍必须落目标 shard，不能被宽松回退
    let another = format!("@leo_{suffix}:example.com");
    let (key, _) = read_friend_shard_for_update(&storage, &room, &another).await.expect("route other friend");
    assert_eq!(key, "L", "legacy 不含该好友时不得回退到 \"\"");
}

// ── W3 review cleanup: cached 字段在 hit / miss 时正确 ──────────
/// 第一次调用 sort_cache 为空 → `page.cached == false`；
/// 第二次调用命中缓存 → `page.cached == true`。
/// 防止后续重构把 hit 路径的 `sort_cache_hit = true` 误删回硬编码 `false`。
#[tokio::test]
async fn get_friends_page_sets_cached_flag_on_cache_hit() {
    let Some(container) = setup_test_container().await else {
        return;
    };
    let suffix = unique_suffix();
    let owner = register_test_user(&container, &format!("friendsvc_cached_{suffix}"), "CachedFlag").await;

    // 建好友房间（content 为空即可）
    let _ = container
        .extensions
        .friend_room_service
        .create_friend_list_room(&owner)
        .await
        .expect("create_friend_list_room");

    // 第一次：cold miss
    let request = FriendListRequest::default();
    let page_miss = container
        .extensions
        .friend_room_service
        .get_friends_page(&owner, request.clone())
        .await
        .expect("miss get_friends_page");
    assert!(!page_miss.cached, "first call should be cache miss, got cached={}", page_miss.cached);

    // 第二次：命中内存 sort_cache
    let page_hit =
        container.extensions.friend_room_service.get_friends_page(&owner, request).await.expect("hit get_friends_page");
    assert!(page_hit.cached, "second call should be cache hit, got cached={}", page_hit.cached);
}
