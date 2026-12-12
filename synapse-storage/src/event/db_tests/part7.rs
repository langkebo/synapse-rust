use super::*;

/// MSC4222 / 上游 Synapse #20081：增量 `/sync` 的 `state_after` 不得丢掉
/// **离开者本人**的 `m.room.member` leave 事件 —— 边界情形是离开者为该房
/// **最后一个本地用户**（上游 2026-10 的修复正是针对它）。
///
/// 本仓这条链路结构上更安全：`get_state_events_since_batch` 是 `{col} > since`
/// **无上界**、且**不按当前成员过滤**的查询（见 `event/state.rs`），所以只要离开
/// 事件的 `stream_ordering > since`，它就必然进入 `state_after`。本用例把这个
/// 不变量钉住：将来若有人给该查询加上"只看仍是成员的 state_key"之类的过滤、
/// 或补上时间上界，这里会红。
#[tokio::test]
async fn state_events_since_batch_keeps_the_last_local_users_leave() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!lastlocal_{}:example.com", uuid::Uuid::new_v4());
    let alice = "@lastlocal:example.com";

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, alice).await;

    let member_event = |event_id: String, membership: &str, ts: i64| CreateEventParams {
        event_id,
        room_id: room_id.clone(),
        user_id: alice.to_string(),
        event_type: "m.room.member".to_string(),
        content: serde_json::json!({ "membership": membership }),
        state_key: Some(alice.to_string()),
        origin_server_ts: ts,
        redacts: None,
    };

    let base = current_timestamp_millis();
    let join_id = format!("$join_{}:example.com", uuid::Uuid::new_v4());
    storage
        .create_event_with_graph(member_event(join_id.clone(), "join", base), &[], &[], 1, None)
        .await
        .expect("insert join");

    // 增量游标取"join 之后、leave 之前"的 stream_ordering。
    let since: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(stream_ordering), 0) FROM events WHERE room_id = $1")
        .bind(&room_id)
        .fetch_one(&*pool)
        .await
        .expect("read max stream_ordering");

    let leave_id = format!("$leave_{}:example.com", uuid::Uuid::new_v4());
    storage
        .create_event_with_graph(member_event(leave_id.clone(), "leave", base + 1), &[], &[], 2, None)
        .await
        .expect("insert leave");

    let by_room = storage
        .get_state_events_since_batch(std::slice::from_ref(&room_id), SinceFilter::StreamOrdering(since))
        .await
        .expect("state events since batch");

    let events = by_room.get(&room_id).expect("room should be present in the batch");
    let alice_member = events
        .iter()
        .find(|event| event.state_key.as_deref() == Some(alice))
        .expect("最后一个本地用户的 m.room.member 必须出现在 state_after 的取数结果里");

    assert_eq!(
        alice_member.content.get("membership").and_then(serde_json::Value::as_str),
        Some("leave"),
        "DISTINCT ON 必须取该 state_key 的最新一条（leave），实际：{}",
        alice_member.content
    );
    assert_eq!(alice_member.event_id, leave_id);
    assert!(
        events.iter().all(|event| event.event_id != join_id),
        "`since` 之前的 join 不得出现 —— 证明下界生效，结果是 state_after 而非全量状态"
    );

    let _ = storage.delete_room_events(&room_id).await;
}

// --- §11.10：unread 以"当前是成员"为前提 ---

/// A non-member has **no** unread, however readable the room's history is.
///
/// Upstream derives unread from push actions, and
/// `BulkPushRuleEvaluator.action_for_pushing_events` only iterates
/// `get_local_users_in_room` (release-v1.161, `bulk_push_rule_evaluator.py:189`)
/// ⇒ someone who never joined has no push actions ⇒ `notification_count == 0`.
///
/// This was reachable, not theoretical: `GET /rooms/{roomId}/unread_count` gates
/// on `ensure_room_view_access` (visibility, **not** membership), so in a
/// `world_readable` room a stranger passed the gate and — with `last_read_ts = 0`
/// because a non-member has no read marker — was told the room's entire non-state
/// history was their unread count.
///
/// Both directions are asserted so the guard cannot be satisfied by "return 0
/// always": joining must make the very same events countable, and leaving must
/// stop it again.
#[tokio::test]
async fn test_unread_counts_require_current_membership() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!unread_member_{suffix}:example.com");
    let reader = format!("@unread_member_r_{suffix}:example.com");
    let sender = format!("@unread_member_s_{suffix}:example.com");
    let base = 1_700_000_000_000i64;

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &reader).await;
    ensure_test_user(&pool, &sender).await;
    for index in 0..3i64 {
        insert_remote_event(
            &pool,
            &format!("$unread_member_e{index}_{suffix}:remote.example.com"),
            &room_id,
            &sender,
            base + index * 1000,
            "remote",
        )
        .await;
    }

    // --- 非成员：历史可读，但一条都不算"未读" ---
    let before = storage.get_unread_counts(&room_id, &reader, 0).await.expect("unread counts");
    assert_eq!(before.notification_count, 0, "非成员不得有未读（上游：不为其生成推送动作）");
    let batch_before =
        storage.get_unread_counts_batch(&[(room_id.clone(), 0)], &reader).await.expect("batch unread counts");
    assert_eq!(batch_before[0].notification_count, 0, "批量变体必须应用同一条规则");

    // --- 加入之后：同样这三条开始计入（证明闸门是"成员"，不是"恒为 0"）---
    join_room(&pool, &room_id, &reader).await;
    let after = storage.get_unread_counts(&room_id, &reader, 0).await.expect("unread counts");
    assert_eq!(after.notification_count, 3, "加入后同一批事件才是未读");

    // --- 离开之后：不再累积 ---
    sqlx::query("UPDATE room_memberships SET membership = 'leave' WHERE room_id = $1 AND user_id = $2")
        .bind(&room_id)
        .bind(&reader)
        .execute(&*pool)
        .await
        .expect("mark reader as left");
    let left = storage.get_unread_counts(&room_id, &reader, 0).await.expect("unread counts");
    assert_eq!(left.notification_count, 0, "已离开者不再是成员 ⇒ 不得有未读");
}

// --- FED-DAG-01: 跨房间 latest_events 必须被 DAG 遍历直接排除 ---

/// 上游 v1 `event_federation.py:2161-2218` 在取种子时就带 `AND room_id = ?`；
/// 本仓此前只在 CTE 之后的取事件查询上过滤 `room_id`，于是远端可以把别的房间的
/// `event_id` 塞进 `latest_events`，让递归 CTE 沿无关 DAG 空转（与合法候选争抢
/// 外层 `LIMIT`）。
///
/// 注意这条用例守的是**响应契约**（结果里不得出现跨房事件、混入跨房种子后结果
/// 逐元素不变），它**不能**反向证伪 CTE 的 `room_id` 谓词：尾部取事件查询本来就
/// 带 `room_id` 过滤，把 CTE 谓词删掉本用例照样绿（已实测）。CTE 层的收紧靠
/// 代码评审 + 上游对齐保证，这里钉住的是"任何一层都不得漏事件"。
#[tokio::test]
async fn test_get_missing_events_ignores_cross_room_latest_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_a = format!("!dagx_a_{}:example.com", uuid::Uuid::new_v4());
    let room_b = format!("!dagx_b_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@dagx:example.com";

    ensure_test_room(&pool, &room_a).await;
    ensure_test_room(&pool, &room_b).await;
    ensure_test_user(&pool, user_id).await;

    let mk = |eid: &str, room: &str, ts: i64| CreateEventParams {
        event_id: eid.to_string(),
        room_id: room.to_string(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "node"}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };

    // 房间 A：root_a <- middle_a <- leaf_a
    let root_a = format!("$dagx_ra_{}:example.com", uuid::Uuid::new_v4());
    let middle_a = format!("$dagx_ma_{}:example.com", uuid::Uuid::new_v4());
    let leaf_a = format!("$dagx_la_{}:example.com", uuid::Uuid::new_v4());
    storage.create_event(mk(&root_a, &room_a, 1000), None).await.unwrap();
    storage
        .create_event_with_graph(mk(&middle_a, &room_a, 2000), std::slice::from_ref(&root_a), &[], 1, None)
        .await
        .unwrap();
    storage
        .create_event_with_graph(mk(&leaf_a, &room_a, 3000), std::slice::from_ref(&middle_a), &[], 2, None)
        .await
        .unwrap();

    // 房间 B：与 A 完全无关的一条链
    let root_b = format!("$dagx_rb_{}:example.com", uuid::Uuid::new_v4());
    let leaf_b = format!("$dagx_lb_{}:example.com", uuid::Uuid::new_v4());
    storage.create_event(mk(&root_b, &room_b, 1500), None).await.unwrap();
    storage
        .create_event_with_graph(mk(&leaf_b, &room_b, 2500), std::slice::from_ref(&root_b), &[], 1, None)
        .await
        .unwrap();

    let clean = storage
        .get_missing_events_between(&room_a, std::slice::from_ref(&root_a), std::slice::from_ref(&leaf_a), 10)
        .await
        .expect("clean walk should succeed");

    // 远端在 latest_events 里混入房间 B 的事件：结果必须与只传 leaf_a 时逐元素相等。
    let polluted = storage
        .get_missing_events_between(&room_a, std::slice::from_ref(&root_a), &[leaf_a.clone(), leaf_b.clone()], 10)
        .await
        .expect("walk with cross-room seed should succeed");

    let ids = |events: &[serde_json::Value]| -> Vec<String> {
        events.iter().map(|v| v["event_id"].as_str().unwrap_or_default().to_string()).collect()
    };
    assert_eq!(ids(&clean), ids(&polluted), "跨房间种子不得改变遍历结果");
    assert_eq!(ids(&polluted), vec![middle_a.clone()], "只应回溯到房间 A 的中间事件");
    assert!(!ids(&polluted).contains(&leaf_b), "房间 B 的事件不得出现在结果里");

    let _ = storage.delete_room_events(&room_a).await;
    let _ = storage.delete_room_events(&room_b).await;
}
