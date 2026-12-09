use super::*;

/// A room whose state has ever been resolved reads its current state from the
/// **resolved-state record** (`state_groups` + `state_group_state`), not from
/// the event log's `origin_server_ts` derivation.
///
/// This is the read half of F-1's wiring: the record is written when a room's
/// branches conflict, and from then on it — not the timestamp — names the
/// winner for each `(event_type, state_key)`.
///
/// A room with no record fails both current-state reads closed (A1); the explicit
/// derivation is still reachable for the write path's seeding, and it is what
/// names the *wrong* winner (the sender's clock).
#[tokio::test]
async fn test_current_state_prefers_the_resolved_state_record() {
    use crate::state_groups::StateGroupStorage;

    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let groups = StateGroupStorage::new(&pool);
    let room_id = format!("!resolved_state_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@resolver:example.com";
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let now = current_timestamp_millis();
    let suffix = uuid::Uuid::new_v4();
    let id = |name: &str| format!("${name}_{suffix}:example.com");
    let by_timestamp = id("by_timestamp");
    let by_resolution = id("by_resolution");
    let topic_only = id("topic_only");

    let params = |event_id: &str, event_type: &str, state_key: &str, ts: i64, body: &str| CreateEventParams {
        event_id: event_id.to_string(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: event_type.to_string(),
        content: serde_json::json!({ "topic": body }),
        state_key: Some(state_key.to_string()),
        origin_server_ts: ts,
        redacts: None,
    };

    // Two candidates for the same key. The event log's derivation prefers the
    // larger `origin_server_ts`; the resolved record will name the other one.
    storage
        .create_event_with_graph(params(&by_timestamp, "m.room.topic", "", now + 10, "by-timestamp"), &[], &[], 1, None)
        .await
        .expect("timestamp winner");
    storage
        .create_event_with_graph(
            params(&by_resolution, "m.room.topic", "", now + 5, "by-resolution"),
            &[],
            &[],
            1,
            None,
        )
        .await
        .expect("resolution winner");
    // A key the resolved record does **not** cover, to pin that the record is
    // the whole current state rather than an overlay on the log derivation.
    storage
        .create_event_with_graph(params(&topic_only, "m.room.name", "", now + 1, "log-only"), &[], &[], 1, None)
        .await
        .expect("log-only key");

    // A1：没有记录 ⇒ 两条"当前状态"读路径都 fail-closed。
    let error = storage
        .get_state_event(&room_id, "m.room.topic", "")
        .await
        .expect_err("a room with no record must not answer a current-state read");
    assert!(matches!(error, sqlx::Error::Protocol(_)), "{error:?}");
    assert!(error.to_string().contains("no state group record"), "{error}");
    let error = storage
        .get_state_events(&room_id)
        .await
        .expect_err("a room with no record must not answer a current-state read");
    assert!(matches!(error, sqlx::Error::Protocol(_)), "{error:?}");

    let by_log = storage.derive_state_from_event_log(&room_id).await.expect("explicit derivation");
    assert_eq!(by_log.len(), 2, "{by_log:?}");
    assert!(
        by_log.iter().any(|event| event.event_id == by_timestamp),
        "the explicit derivation is timestamp-ordered: {by_log:?}"
    );

    // Resolve: the record names `by_resolution` — the *older* event.
    let group_id = groups
        .create_state_group(&room_id, &by_resolution, &format!("resolved_{suffix}"), now)
        .await
        .expect("create_state_group");
    groups.set_state_entry(group_id, "m.room.topic", "", &by_resolution).await.expect("set_state_entry");

    let resolved = storage
        .get_state_event(&room_id, "m.room.topic", "")
        .await
        .expect("get_state_event")
        .expect("the record names a topic event");
    assert_eq!(
        resolved.event_id, by_resolution,
        "the resolved record must override the timestamp derivation, even for the older event"
    );

    let all = storage.get_state_events(&room_id).await.expect("get_state_events");
    assert_eq!(all.len(), 1, "the record is the whole current state: {all:?}");
    assert_eq!(all[0].event_id, by_resolution);

    // The log-only key is intentionally absent: the record, not the log, is the
    // room's current state once resolution has run.
    groups
        .set_state_entries(
            group_id,
            &[
                crate::state_groups::StateGroupStateEntry {
                    event_type: "m.room.topic".to_string(),
                    state_key: String::new(),
                    event_id: by_resolution.clone(),
                },
                crate::state_groups::StateGroupStateEntry {
                    event_type: "m.room.name".to_string(),
                    state_key: String::new(),
                    event_id: topic_only.clone(),
                },
            ],
        )
        .await
        .expect("set_state_entries");
    let all = storage.get_state_events(&room_id).await.expect("get_state_events");
    assert_eq!(all.len(), 2);
    assert!(all.iter().any(|event| event.event_id == topic_only), "record entries are served: {all:?}");

    // The type-scoped read serves the record too: it is the room's current state
    // for every key the record covers, not only for the whole-state projection.
    let topics = storage.get_state_events_by_type(&room_id, "m.room.topic").await.expect("by type");
    assert_eq!(
        topics.iter().map(|event| event.event_id.as_str()).collect::<Vec<_>>(),
        vec![by_resolution.as_str()],
        "a type-scoped read must not fall back to the losing branch"
    );
}

// =============================================================================
// C56-0: D-98（highlight 用 LIKE 匹配 user_id ⇒ `_` 通配符虚高）
// =============================================================================

/// D-98 RED→GREEN：`highlight_count` 原先用 `ev.content::text LIKE '%<user_id>%'` 判定
/// "内容提到我"。`LIKE` 的 `_` 是**单字符通配符**、`%` 是**任意串长通配符**，而 Matrix
/// localpart 允许 `_` ⇒ **只在 `_` 位置差一个字符的别人的 user_id 也会被判成"提到我"**
/// （highlight 虚高；`%` 更会让模式退化成"匹配一切"）。
///
/// 本用例用"只差一个字符"的诱饵内容钉住这一点：修复（改 `strpos(...)` 字面量包含判定）前
/// `highlight_count` 会是 3 而不是 2。
#[tokio::test]
async fn test_unread_highlight_counts_match_user_id_literally() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!hl_{suffix}:example.com");
    let reader = format!("@hl_r_{suffix}:example.com");
    let sender = format!("@hl_s_{suffix}:example.com");
    let absent_marker = format!("$hl_absent_{suffix}:example.com");
    let base_ts = current_timestamp_millis();

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &reader).await;
    join_room(&pool, &room_id, &reader).await;
    ensure_test_user(&pool, &sender).await;

    // 读标记指向**不存在**的事件：`last_read_ts` 落到 read_markers.origin_server_ts（0），
    // 窗口覆盖全部四条消息（与 soft-fail 用例同一手法，保证断言有区分度）。
    sqlx::query(
        r"
        INSERT INTO read_markers (room_id, user_id, event_id, marker_type, created_ts, updated_ts, origin_server_ts)
        VALUES ($1, $2, $3, 'm.read', $4, $4, 0)
        ON CONFLICT (room_id, user_id, marker_type) DO NOTHING
        ",
    )
    .bind(&room_id)
    .bind(&reader)
    .bind(&absent_marker)
    .bind(base_ts)
    .execute(&*pool)
    .await
    .expect("insert read marker");

    // 1) 真正提到 reader
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &format!("$hl1_{suffix}:example.com"),
        &sender,
        serde_json::json!({ "body": format!("hi {reader} ping") }),
        base_ts + 1,
        930_001,
        false,
    )
    .await;
    // 2) 诱饵：把 reader 里第一个 `_` 换成 `Q` —— 只差一个字符，LIKE 下 `_` 通配会误判
    let decoy = reader.replacen('_', "Q", 1);
    assert_ne!(decoy, reader);
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &format!("$hl2_{suffix}:example.com"),
        &sender,
        serde_json::json!({ "body": format!("hi {decoy} ping") }),
        base_ts + 2,
        930_002,
        false,
    )
    .await;
    // 3) `@room` 提及（有意保留的宽匹配）
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &format!("$hl3_{suffix}:example.com"),
        &sender,
        serde_json::json!({ "body": "attention @room please" }),
        base_ts + 3,
        930_003,
        false,
    )
    .await;
    // 4) 无提及
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &format!("$hl4_{suffix}:example.com"),
        &sender,
        serde_json::json!({ "body": "nothing to see" }),
        base_ts + 4,
        930_004,
        false,
    )
    .await;

    let counts = storage.get_unread_counts(&room_id, &reader, 0).await.expect("get_unread_counts should succeed");
    assert_eq!(counts.room_id, room_id, "room_id 由参数回填");
    assert_eq!(counts.notification_count, 4, "四条来自他人的未读消息都算 notification");
    assert_eq!(
        counts.highlight_count, 2,
        "只有真提到 reader 的那条与 @room 那条算 highlight；`_` 位置差一个字符的诱饵不算（D-98）"
    );

    let batch = storage
        .get_unread_counts_batch(&[(room_id.clone(), 0)], &reader)
        .await
        .expect("get_unread_counts_batch should succeed");
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].room_id, room_id);
    assert_eq!(batch[0].notification_count, 4, "批量变体与单房间变体口径必须一致");
    assert_eq!(batch[0].highlight_count, 2, "批量变体同样不得被 `_` 通配符污染（D-98）");
}

/// C57-0 补覆盖：`find_related_events`（MSC3912 关系反查 + `origin_server_ts`/
/// `stream_ordering` 决胜排序 + `LIMIT`）与 `find_cascade_targets`（BFS 根节点保留、
/// 深度受限）。此前这两个方法**没有任何 storage 级用例** —— 只有 admin 路由级
/// `api_msc3912_redaction_cascade_tests.rs` 间接覆盖 `find_related_events_single_layer`。
#[tokio::test]
async fn test_find_related_events_and_cascade_targets() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!casc_{suffix}:example.com");
    let sender = format!("@casc_{suffix}:example.com");
    let root = format!("$casc_root_{suffix}:example.com");
    let reply = format!("$casc_reply_{suffix}:example.com");
    let reaction = format!("$casc_react_{suffix}:example.com");
    let unrelated = format!("$casc_unrel_{suffix}:example.com");
    let base = 1_000_000_i64;

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &sender).await;

    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &root,
        &sender,
        serde_json::json!({ "body": "root" }),
        base,
        950_001,
        false,
    )
    .await;
    // reply 走 `m.in_reply_to`，ts 最晚
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &reply,
        &sender,
        serde_json::json!({ "m.in_reply_to": { "event_id": root } }),
        base + 2,
        950_004,
        false,
    )
    .await;
    // reaction 走 `m.relates_to`，ts 最早但 stream_ordering 居中 ⇒ 必须按 ts 排在前面
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &reaction,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.annotation" } }),
        base - 5,
        950_002,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &unrelated,
        &sender,
        serde_json::json!({ "body": "unrelated" }),
        base + 1,
        950_003,
        false,
    )
    .await;

    let related = storage.find_related_events(&room_id, &root, 100).await.expect("find_related_events");
    assert_eq!(related, vec![reaction.clone(), reply.clone()], "两条关系事件按 origin_server_ts ASC 排序");

    let limited = storage.find_related_events(&room_id, &root, 1).await.expect("find_related_events with LIMIT");
    assert_eq!(limited, vec![reaction.clone()], "LIMIT $2 取 ts 最早的一条");

    let none = storage.find_related_events(&room_id, &unrelated, 100).await.expect("find_related_events for unrelated");
    assert!(none.is_empty(), "无关事件不得被反查命中");

    // 根事件必须留在 cascade 目标里（防回归：曾因预置 visited 让根被静默丢弃）
    let targets = storage.find_cascade_targets(&room_id, &root, 2).await.expect("find_cascade_targets");
    assert!(targets.contains(&root), "根事件必须在 cascade 目标里: {targets:?}");
    assert!(targets.contains(&reply) && targets.contains(&reaction), "关系事件必须在目标里: {targets:?}");
    assert!(!targets.contains(&unrelated), "无关事件不得进目标: {targets:?}");

    let depth1 = storage.find_cascade_targets(&room_id, &root, 1).await.expect("find_cascade_targets depth 1");
    assert_eq!(depth1, vec![root.clone()], "max_depth=1 时只有根节点");
}

/// C57-0 补覆盖（续）：`find_related_events_single_layer` 的三条过滤规则
/// —— `rel_type` 白名单、`"*"` 通配只匹配 `m.relates_to`（MSC3912）、
/// 已撤回事件与跨房事件必须排除。此前该方法只有 admin 路由级间接覆盖，
/// storage 层没有用例。
#[tokio::test]
async fn test_find_related_events_single_layer_filters_by_rel_type_wildcard_and_redaction() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!casc1_{suffix}:example.com");
    let other_room = format!("!casc1_other_{suffix}:example.com");
    let sender = format!("@casc1_{suffix}:example.com");
    let root = format!("$casc1_root_{suffix}:example.com");
    let annotation = format!("$casc1_annot_{suffix}:example.com");
    let replace = format!("$casc1_replace_{suffix}:example.com");
    let no_rel_type = format!("$casc1_norelt_{suffix}:example.com");
    let legacy_reply = format!("$casc1_legacy_{suffix}:example.com");
    let redacted_related = format!("$casc1_redacted_{suffix}:example.com");
    let foreign_related = format!("$casc1_foreign_{suffix}:example.com");
    let base = 1_100_000_i64;

    ensure_test_room(&pool, &room_id).await;
    ensure_test_room(&pool, &other_room).await;
    ensure_test_user(&pool, &sender).await;

    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &root,
        &sender,
        serde_json::json!({ "body": "root" }),
        base,
        960_001,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &annotation,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.annotation" } }),
        base + 1,
        960_002,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &replace,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.replace" } }),
        base + 2,
        960_003,
        false,
    )
    .await;
    // 有 `m.relates_to` 但没有 `rel_type`：通配必须命中，白名单必须跳过
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &no_rel_type,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root } }),
        base + 3,
        960_004,
        false,
    )
    .await;
    // 传统 `m.in_reply_to`：MSC3912 的通配**只**认 `m.relates_to`，这条不得出现
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &legacy_reply,
        &sender,
        serde_json::json!({ "m.in_reply_to": { "event_id": root } }),
        base + 4,
        960_005,
        false,
    )
    .await;
    // 已撤回的关系事件：不得进任何一档结果
    sqlx::query(
        r"
        INSERT INTO events (event_id, room_id, sender, user_id, event_type, content,
                            origin_server_ts, stream_ordering, is_redacted, soft_failed)
        VALUES ($1, $2, $3, $3, 'm.room.message', $4, $5, $6, true, false)
        ",
    )
    .bind(&redacted_related)
    .bind(&room_id)
    .bind(&sender)
    .bind(serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.annotation" } }))
    .bind(base + 5)
    .bind(960_006_i64)
    .execute(&*pool)
    .await
    .expect("insert already-redacted relation fixture");
    // 指向同一个 event_id 但落在别的房间：不得被拖进本房的级联
    insert_soft_fail_event_row(
        &pool,
        &other_room,
        &foreign_related,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.annotation" } }),
        base + 6,
        960_007,
        false,
    )
    .await;

    let annotations = storage
        .find_related_events_single_layer(&room_id, &root, &["m.annotation".to_string()])
        .await
        .expect("single layer by rel_type");
    assert_eq!(annotations, vec![annotation.clone()], "白名单必须滤掉 m.replace 与无 rel_type 的关系");

    let two_types = storage
        .find_related_events_single_layer(&room_id, &root, &["m.replace".to_string(), "m.annotation".to_string()])
        .await
        .expect("single layer by two rel_types");
    assert_eq!(two_types, vec![annotation.clone(), replace.clone()], "多条 rel_type 按 origin_server_ts ASC 排序");

    let wildcard = storage
        .find_related_events_single_layer(&room_id, &root, &["*".to_string()])
        .await
        .expect("single layer wildcard");
    assert_eq!(
        wildcard,
        vec![annotation.clone(), replace.clone(), no_rel_type.clone()],
        "通配只认 m.relates_to（含无 rel_type 者），且排除已撤回、跨房与传统 m.in_reply_to"
    );

    let legacy_only = storage
        .find_related_events_single_layer(&room_id, &root, &["m.in_reply_to".to_string()])
        .await
        .expect("single layer by legacy rel_type");
    assert!(legacy_only.is_empty(), "传统回复没有 m.relates_to，显式按 m.in_reply_to 过滤应得空集");

    let unmatched = storage
        .find_related_events_single_layer(&room_id, &root, &["m.thread".to_string()])
        .await
        .expect("single layer unmatched rel_type");
    assert!(unmatched.is_empty(), "无匹配 rel_type 时必须为空");
}

/// C57-0 补覆盖（续）：`cascade_redact_event` —— BFS 目标真的被逐条撤回、
/// 返回计数与目标数一致、`max_depth=0` 时不碰任何行（含根）。
#[tokio::test]
async fn test_cascade_redact_event_redacts_targets_and_respects_max_depth() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!cascrx_{suffix}:example.com");
    let sender = format!("@cascrx_{suffix}:example.com");
    let root = format!("$cascrx_root_{suffix}:example.com");
    let reply = format!("$cascrx_reply_{suffix}:example.com");
    let reaction = format!("$cascrx_react_{suffix}:example.com");
    let unrelated = format!("$cascrx_unrel_{suffix}:example.com");
    let base = 1_200_000_i64;

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &sender).await;

    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &root,
        &sender,
        serde_json::json!({ "body": "root" }),
        base,
        970_001,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &reply,
        &sender,
        serde_json::json!({ "m.in_reply_to": { "event_id": root } }),
        base + 1,
        970_002,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &reaction,
        &sender,
        serde_json::json!({ "m.relates_to": { "event_id": root, "rel_type": "m.annotation" } }),
        base + 2,
        970_003,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &unrelated,
        &sender,
        serde_json::json!({ "body": "unrelated" }),
        base + 3,
        970_004,
        false,
    )
    .await;

    async fn is_redacted(pool: &Pool<Postgres>, event_id: &str) -> bool {
        sqlx::query_scalar::<_, bool>("SELECT is_redacted FROM events WHERE event_id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await
            .expect("read is_redacted")
    }

    // max_depth=0 ⇒ 连根都不进目标，返回 0 且一行都不改
    let zero =
        storage.cascade_redact_event(&room_id, &root, None, 0).await.expect("cascade_redact_event with max_depth=0");
    assert_eq!(zero, 0, "max_depth=0 时没有目标");
    assert!(!is_redacted(&pool, &root).await, "max_depth=0 不得改任何行");

    let redacted = storage.cascade_redact_event(&room_id, &root, None, 3).await.expect("cascade_redact_event");
    assert_eq!(redacted, 3, "根 + reply + reaction 共三条");
    assert!(is_redacted(&pool, &root).await, "根必须被撤回");
    assert!(is_redacted(&pool, &reply).await, "m.in_reply_to 指向根的事件必须被撤回");
    assert!(is_redacted(&pool, &reaction).await, "m.relates_to 指向根的事件必须被撤回");
    assert!(!is_redacted(&pool, &unrelated).await, "无关事件不得被波及");

    // 再次级联：目标都已是 is_redacted 且内容被清空 ⇒ 应只剩根（幂等，不重复计数）
    let again = storage.cascade_redact_event(&room_id, &root, None, 3).await.expect("cascade_redact_event idempotent");
    assert_eq!(again, 1, "第二次只剩根自身，不得重复计已撤回的关系事件");
}
