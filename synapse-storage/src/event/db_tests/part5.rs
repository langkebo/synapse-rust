use super::*;

/// B11：`/search` 在客户端未显式传 `filter.types` 时，默认必须覆盖房间名与主题，
/// 而不是硬编码只搜 `m.room.message`（上游 v1.161 #20119 的同类修复）。
#[tokio::test]
async fn test_search_joined_room_events_default_types_include_name_and_topic() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!nametopic_{}:example.com", uuid::Uuid::new_v4());
    let user_id = format!("@nametopic_{}:example.com", uuid::Uuid::new_v4());
    let needle = format!("ztopic{}", uuid::Uuid::new_v4().simple());

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    for (event_type, content) in [
        ("m.room.name", serde_json::json!({ "name": needle.clone() })),
        ("m.room.topic", serde_json::json!({ "topic": needle.clone() })),
    ] {
        let params = CreateEventParams {
            event_id: format!("$nametopic_{}:example.com", uuid::Uuid::new_v4().simple()),
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            event_type: event_type.to_string(),
            content,
            state_key: Some(String::new()),
            origin_server_ts: current_timestamp_millis(),
            redacts: None,
        };
        storage.create_event(params, None).await.expect("insert name/topic event");
    }

    let pattern = format!("%{}%", needle.to_lowercase());
    let results = storage
        .search_joined_room_events(std::slice::from_ref(&room_id), &pattern, None, None, None, None, None, 10)
        .await
        .expect("search_joined_room_events should succeed");
    assert_eq!(results.len(), 2, "默认搜索必须同时覆盖 m.room.name 与 m.room.topic，实际 {} 条", results.len());

    let _ = storage.delete_room_events(&room_id).await;
}

// ─────────────────────────────────────────────────────────────────────────
// soft_failed 消费者读路径回归（v1.4 P0-3）
// ─────────────────────────────────────────────────────────────────────────
//
// `mark_event_soft_failed` 只负责"写"标记（`UPDATE events SET soft_failed = TRUE`），
// 败方事件行**仍然留在 events 表里**；因此每一条面向客户端的读取路径都必须
// 主动带上 `soft_failed = FALSE`。任何漏网的读取方法都会让客户端看到重复事件，
// 并使 Phase 2 B9 的"标记失败即 soft-fail 已提交事件"补偿形同虚设。
//
// 本用例是**行为回归**（不是 SQL 文本断言）：写入一条 winner（FALSE）与一条
// loser（TRUE），逐一调用客户端可见的读取方法，断言 loser 的 event_id 从不出现。
//
// Red→Green：修复前 `get_room_events_paginated_cursor` 的带游标分支、
// `get_room_events_after_stream_ordering`、`get_room_events_batch_inner`
//（即 `/sync`）、`has_room_events_since`、`find_event_*_by_timestamp`、
// 四个 `search_*`、`get_unread_counts*`
// 都会把 loser 返回给调用方。

#[tokio::test]
async fn test_soft_failed_events_hidden_from_all_consumer_read_paths() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!softfail_{suffix}:example.com");
    let sender_id = format!("@softfail_sender_{suffix}:example.com");
    let reader_id = format!("@softfail_reader_{suffix}:example.com");
    let winner_id = format!("$softfail_win_{suffix}:example.com");
    let loser_id = format!("$softfail_lose_{suffix}:example.com");
    let needle = format!("softfailneedle{}", suffix.to_lowercase());
    let base_ts = current_timestamp_millis();
    // winner 在 (ts, stream) 上都早于 loser，两个游标分支都能命中 loser。
    let winner_stream = 900_001_i64;
    let loser_stream = 900_002_i64;

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &sender_id).await;
    ensure_test_user(&pool, &reader_id).await;
    join_room(&pool, &room_id, &reader_id).await;

    // `get_unread_counts*` 需要 `read_markers` 的 LEFT JOIN 有一行可连接，
    // 否则 last_read CTE 为空、计数恒为 0，断言将失去区分度。
    //
    // `event_id` 故意指向一个不存在的 id：`last_read_ts` 取
    // `COALESCE(MAX(e.origin_server_ts), MAX(rm.origin_server_ts), 0)`，
    // 若指向 winner 就会把水位线抬到 winner 的 ts，窗口里只剩 loser，
    // 计数在过滤前后都可能是 0（断言失去区分度）。指向不存在的 id 才能让
    // 水位线落到 `rm` 的 0，两个事件都在窗口内。
    let marker_event_id = format!("$softfail_marker_absent_{suffix}:example.com");
    sqlx::query(
        r"
        INSERT INTO read_markers (room_id, user_id, event_id, marker_type, created_ts, updated_ts, origin_server_ts)
        VALUES ($1, $2, $3, 'm.read', $4, $4, 0)
        ON CONFLICT (room_id, user_id, marker_type) DO NOTHING
        ",
    )
    .bind(&room_id)
    .bind(&reader_id)
    .bind(&marker_event_id)
    .bind(base_ts)
    .execute(&*pool)
    .await
    .expect("insert read marker");

    // `search_postgres_messages` 通过 room_memberships 过滤"已加入的房间"。
    sqlx::query(
        r"
        INSERT INTO room_memberships (room_id, user_id, membership, updated_ts)
        VALUES ($1, $2, 'join', $3)
        ON CONFLICT (room_id, user_id) DO NOTHING
        ",
    )
    .bind(&room_id)
    .bind(&reader_id)
    .bind(base_ts)
    .execute(&*pool)
    .await
    .expect("insert reader membership");

    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &winner_id,
        &sender_id,
        serde_json::json!({ "body": format!("{needle} winner"), "msgtype": "m.text" }),
        base_ts,
        winner_stream,
        false,
    )
    .await;
    insert_soft_fail_event_row(
        &pool,
        &room_id,
        &loser_id,
        &sender_id,
        serde_json::json!({ "body": format!("{needle} loser"), "msgtype": "m.text" }),
        base_ts + 1,
        loser_stream,
        true,
    )
    .await;

    // 前置断言：loser 确实存在于表中（soft-fail 不是物理删除），
    // 否则后面的"读不到"可能是删除而不是过滤造成的假绿。
    let loser_row: (bool,) = sqlx::query_as("SELECT soft_failed FROM events WHERE event_id = $1")
        .bind(&loser_id)
        .fetch_one(&*pool)
        .await
        .expect("loser row must still exist");
    assert!(loser_row.0, "precondition: loser row must exist with soft_failed = TRUE");

    let assert_hidden = |label: &str, ids: Vec<String>| {
        assert!(
            !ids.iter().any(|id| id == &loser_id),
            "{label}: soft-failed loser must not be returned to clients (got {ids:?})"
        );
        assert!(
            ids.iter().any(|id| id == &winner_id),
            "{label}: the non-soft-failed winner must still be returned (got {ids:?})"
        );
    };

    // 1) /messages 时间线：无游标 + 两个复合游标分支。
    let page_back =
        storage.get_room_events_paginated(&room_id, None, 10, "b").await.expect("get_room_events_paginated");
    assert_hidden("get_room_events_paginated(b, none)", page_back.iter().map(|e| e.event_id.clone()).collect());

    let cursor_back = storage
        .get_room_events_paginated_cursor(&room_id, Some((base_ts + 5, Some(loser_stream + 1))), 10, "b")
        .await
        .expect("get_room_events_paginated_cursor(b, cursor)");
    assert_hidden(
        "get_room_events_paginated_cursor(b, cursor)",
        cursor_back.iter().map(|e| e.event_id.clone()).collect(),
    );

    let cursor_fwd = storage
        .get_room_events_paginated_cursor(&room_id, Some((base_ts - 5, Some(winner_stream - 1))), 10, "f")
        .await
        .expect("get_room_events_paginated_cursor(f, cursor)");
    assert_hidden(
        "get_room_events_paginated_cursor(f, cursor)",
        cursor_fwd.iter().map(|e| e.event_id.clone()).collect(),
    );

    // 2) /context 前后窗口。
    let ctx_before =
        storage.get_events_before_context(&room_id, base_ts + 5, 10).await.expect("get_events_before_context");
    let ids: Vec<String> = ctx_before.iter().filter_map(|v| v.get("event_id")?.as_str().map(str::to_string)).collect();
    assert_hidden("get_events_before_context", ids);

    let ctx_after =
        storage.get_events_after_context(&room_id, base_ts - 5, 10).await.expect("get_events_after_context");
    let ids: Vec<String> = ctx_after.iter().filter_map(|v| v.get("event_id")?.as_str().map(str::to_string)).collect();
    assert_hidden("get_events_after_context", ids);

    // 3) sliding sync 增量时间线。
    let after = storage
        .get_room_events_after_stream_ordering(&room_id, winner_stream, 10)
        .await
        .expect("get_room_events_after_stream_ordering");
    let ids: Vec<String> = after.iter().map(|e| e.event_id.clone()).collect();
    assert!(
        !ids.iter().any(|id| id == &loser_id),
        "get_room_events_after_stream_ordering: loser must be hidden (got {ids:?})"
    );

    // 4) /sync 房间时间线（两种 since 维度）与"是否有新事件"判定。
    for (label, since) in [
        ("batch_since(stream)", SinceFilter::StreamOrdering(winner_stream - 1)),
        ("batch_since(ts)", SinceFilter::OriginServerTs(base_ts - 1)),
    ] {
        let batch = storage
            .get_room_events_batch_since(std::slice::from_ref(&room_id), since, 10)
            .await
            .expect("get_room_events_batch_since");
        let ids: Vec<String> =
            batch.get(&room_id).map(|events| events.iter().map(|e| e.event_id.clone()).collect()).unwrap_or_default();
        assert_hidden(label, ids);
    }

    // winner 之后的唯一事件是 loser ⇒ 过滤后必须报告"没有新事件"。
    let has_after_winner = storage
        .has_room_events_since(std::slice::from_ref(&room_id), winner_stream)
        .await
        .expect("has_room_events_since");
    assert!(!has_after_winner, "has_room_events_since: a soft-failed-only tail must not mark the room as updated");

    // 5) MSC3030 timestamp_to_event。
    let (ts_event_id, _) = storage
        .find_event_id_by_timestamp(&room_id, base_ts + 1, false)
        .await
        .expect("find_event_id_by_timestamp")
        .expect("an event must be found");
    assert_eq!(
        ts_event_id, winner_id,
        "find_event_id_by_timestamp: must skip the soft-failed newer event and return the winner"
    );
    let ts_event = storage
        .find_event_by_timestamp(&room_id, base_ts + 1)
        .await
        .expect("find_event_by_timestamp")
        .expect("an event must be found");
    let body = ts_event.get("body").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    assert!(
        body.contains("winner"),
        "find_event_by_timestamp: must resolve to the winner, not the soft-failed loser (body={body:?})"
    );

    // 6) 搜索：四种生产搜索路径。
    let like_pattern = format!("%{needle}%");
    let joined = storage
        .search_joined_room_events(std::slice::from_ref(&room_id), &like_pattern, None, None, None, None, None, 10)
        .await
        .expect("search_joined_room_events");
    assert_hidden("search_joined_room_events", joined.iter().map(|row| row.0.clone()).collect());

    let admin = storage
        .search_room_messages_admin(&room_id, &like_pattern, 10, None, None)
        .await
        .expect("search_room_messages_admin");
    let ids: Vec<String> = admin.iter().filter_map(|v| v.get("event_id")?.as_str().map(str::to_string)).collect();
    assert_hidden("search_room_messages_admin", ids);

    let room_fts =
        storage.search_room_postgres_messages(&room_id, &needle, 10).await.expect("search_room_postgres_messages");
    assert_hidden("search_room_postgres_messages", room_fts.iter().map(|e| e.event_id.clone()).collect());

    let user_fts = storage
        .search_postgres_messages(&reader_id, &needle, None, None, None, 10)
        .await
        .expect("search_postgres_messages");
    assert_hidden("search_postgres_messages", user_fts.iter().map(|row| row.0.clone()).collect());

    // 7) 未读计数与消息计数。
    let unread = storage.get_unread_counts(&room_id, &reader_id, 0).await.expect("get_unread_counts");
    assert_eq!(
        unread.notification_count, 1,
        "get_unread_counts: the soft-failed loser must not inflate the notification count"
    );

    let unread_batch =
        storage.get_unread_counts_batch(&[(room_id.clone(), 0)], &reader_id).await.expect("get_unread_counts_batch");
    let batch_row = unread_batch.first().expect("one unread row per requested room");
    assert_eq!(
        batch_row.notification_count, 1,
        "get_unread_counts_batch: the soft-failed loser must not inflate the notification count"
    );
}

// ---------------------------------------------------------------------------
// C38-0：C38 转换前补齐"零覆盖"路径
//
// 背景：`event/basic.rs` / `event/redaction.rs` / `event/batch.rs` 三个文件本身没有测试，
// 它们的 DB 往返集中在本文件里。C38 要转换的 25 处里，有 6 个方法在本文件中**零引用**
// （`find_event_ids_for_redaction` 的 4 个时间窗分支 + `get_max_stream_ordering` /
// `get_max_origin_server_ts_for_room` / `check_room_has_encryption` /
// `get_pending_room_events` / `count_room_events_by_status`）—— 直接转换会重演 D-15.6
// （宏只证明"能 describe"，证不了"行为没变"）。本段先把这 6 条路径补齐。
// ---------------------------------------------------------------------------

/// `find_event_ids_for_redaction` 的**四个时间窗分支**各走一遍：排除 `m.room.create`
/// （否则撤销房间创建事件会毁掉房间）与已撤销事件；`before`/`after` 半开区间按
/// `origin_server_ts` 过滤；`limit` 生效；结果按 ts 升序。
#[tokio::test]
async fn test_find_event_ids_for_redaction_covers_all_time_window_branches() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!c380_redact_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;

    seed_event_row(&pool, &room_id, "$c380_create:example.com", "m.room.create", 500, Some(""), false, None, Some(1))
        .await;
    seed_event_row(&pool, &room_id, "$c380_ev1000:example.com", "m.room.message", 1000, None, false, None, Some(2))
        .await;
    seed_event_row(&pool, &room_id, "$c380_ev2000:example.com", "m.room.message", 2000, None, false, None, Some(3))
        .await;
    // 已撤销：任何分支都不得返回。
    seed_event_row(
        &pool,
        &room_id,
        "$c380_ev2500_redacted:example.com",
        "m.room.message",
        2500,
        None,
        true,
        None,
        Some(4),
    )
    .await;
    seed_event_row(&pool, &room_id, "$c380_ev3000:example.com", "m.room.message", 3000, None, false, None, Some(5))
        .await;

    let all = storage.find_event_ids_for_redaction(&room_id, None, None, 10).await.expect("(None, None) branch");
    assert_eq!(
        all,
        vec!["$c380_ev1000:example.com", "$c380_ev2000:example.com", "$c380_ev3000:example.com"],
        "排除 create 与已撤销，按 ts 升序"
    );

    let before_only =
        storage.find_event_ids_for_redaction(&room_id, Some(3000), None, 10).await.expect("(Some, None) branch");
    assert_eq!(before_only, vec!["$c380_ev1000:example.com", "$c380_ev2000:example.com"], "before 是严格小于");

    let after_only =
        storage.find_event_ids_for_redaction(&room_id, None, Some(1000), 10).await.expect("(None, Some) branch");
    assert_eq!(after_only, vec!["$c380_ev2000:example.com", "$c380_ev3000:example.com"], "after 是严格大于");

    let both =
        storage.find_event_ids_for_redaction(&room_id, Some(3000), Some(1000), 10).await.expect("(Some, Some) branch");
    assert_eq!(both, vec!["$c380_ev2000:example.com"], "双端都夹紧");

    let limited = storage.find_event_ids_for_redaction(&room_id, None, None, 2).await.expect("limit branch");
    assert_eq!(limited.len(), 2, "limit 必须生效");
}

/// `get_max_stream_ordering`：空表返回 0（`COALESCE(MAX(...), 0)`），否则取最大值。
#[tokio::test]
async fn test_get_max_stream_ordering_tracks_the_maximum() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    assert_eq!(storage.get_max_stream_ordering().await.expect("empty"), 0, "空表必须是 0");

    let room_id = format!("!c380_maxstream_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;
    seed_event_row(&pool, &room_id, "$c380_s5:example.com", "m.room.message", 1000, None, false, None, Some(5)).await;
    seed_event_row(&pool, &room_id, "$c380_s9:example.com", "m.room.message", 2000, None, false, None, Some(9)).await;

    assert_eq!(storage.get_max_stream_ordering().await.expect("max"), 9);
}

/// `get_max_origin_server_ts_for_room`：按房间隔离；未知房间返回 0。
#[tokio::test]
async fn test_get_max_origin_server_ts_for_room_is_scoped_to_the_room() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_a = format!("!c380_ts_a_{}:example.com", uuid::Uuid::new_v4());
    let room_b = format!("!c380_ts_b_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_a).await;
    ensure_test_room(&pool, &room_b).await;

    seed_event_row(&pool, &room_a, "$c380_a1:example.com", "m.room.message", 1111, None, false, None, Some(1)).await;
    seed_event_row(&pool, &room_a, "$c380_a2:example.com", "m.room.message", 2222, None, false, None, Some(2)).await;
    seed_event_row(&pool, &room_b, "$c380_b1:example.com", "m.room.message", 999, None, false, None, Some(3)).await;

    assert_eq!(storage.get_max_origin_server_ts_for_room(&room_a).await.expect("room a"), 2222);
    assert_eq!(storage.get_max_origin_server_ts_for_room(&room_b).await.expect("room b"), 999);
    assert_eq!(storage.get_max_origin_server_ts_for_room("!c380_unknown:example.com").await.expect("unknown"), 0);
}

/// `check_room_has_encryption`：只有**带 state_key 的** `m.room.encryption` **状态事件**
/// 才算数（同 event_type 的普通消息不算）。
#[tokio::test]
async fn test_check_room_has_encryption_requires_a_state_event() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!c380_enc_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;

    assert!(!storage.check_room_has_encryption(&room_id).await.expect("empty room"), "初始必须为 false");

    // state_key 为 NULL 的同名事件不算（这是本方法区别于"看事件类型"的关键）。
    seed_event_row(&pool, &room_id, "$c380_enc_msg:example.com", "m.room.encryption", 1000, None, false, None, Some(1))
        .await;
    assert!(
        !storage.check_room_has_encryption(&room_id).await.expect("message-shaped event"),
        "state_key IS NULL 的 m.room.encryption 不得算作已加密"
    );

    seed_event_row(
        &pool,
        &room_id,
        "$c380_enc_state:example.com",
        "m.room.encryption",
        2000,
        Some(""),
        false,
        None,
        Some(2),
    )
    .await;
    assert!(storage.check_room_has_encryption(&room_id).await.expect("state event"), "状态事件必须为 true");
}

/// `get_pending_room_events`：只取 `status = 'pending'`，按 ts 升序，`limit` 生效。
#[tokio::test]
async fn test_get_pending_room_events_filters_by_status_and_orders_by_ts() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!c380_pending_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;

    seed_event_row(
        &pool,
        &room_id,
        "$c380_p2000:example.com",
        "m.room.message",
        2000,
        None,
        false,
        Some("pending"),
        Some(3),
    )
    .await;
    seed_event_row(
        &pool,
        &room_id,
        "$c380_p1000:example.com",
        "m.room.message",
        1000,
        None,
        false,
        Some("pending"),
        Some(1),
    )
    .await;
    seed_event_row(
        &pool,
        &room_id,
        "$c380_sent:example.com",
        "m.room.message",
        500,
        None,
        false,
        Some("sent"),
        Some(2),
    )
    .await;

    let pending = storage.get_pending_room_events(&room_id, 10).await.expect("pending list");
    let ids: Vec<&str> = pending.iter().map(|e| e.event_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["$c380_p1000:example.com", "$c380_p2000:example.com"],
        "只含 pending，按 ts 升序；sent 必须被排除"
    );
    // 顺带钉住投影里的兜底表达式（`COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self')` 等）。
    assert_eq!(pending[0].status.as_deref(), Some("pending"));
    assert!(!pending[0].origin.is_empty(), "origin 兜底后不得为空");

    let limited = storage.get_pending_room_events(&room_id, 1).await.expect("limited");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].event_id, "$c380_p1000:example.com");
}

/// `count_room_events_by_status`：同时按房间与状态收敛。
#[tokio::test]
async fn test_count_room_events_by_status_scopes_room_and_status() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_a = format!("!c380_cnt_a_{}:example.com", uuid::Uuid::new_v4());
    let room_b = format!("!c380_cnt_b_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_a).await;
    ensure_test_room(&pool, &room_b).await;

    seed_event_row(
        &pool,
        &room_a,
        "$c380_a1:example.com",
        "m.room.message",
        1000,
        None,
        false,
        Some("pending"),
        Some(1),
    )
    .await;
    seed_event_row(
        &pool,
        &room_a,
        "$c380_a2:example.com",
        "m.room.message",
        2000,
        None,
        false,
        Some("pending"),
        Some(2),
    )
    .await;
    seed_event_row(
        &pool,
        &room_a,
        "$c380_a3:example.com",
        "m.room.message",
        3000,
        None,
        false,
        Some("failed"),
        Some(3),
    )
    .await;
    seed_event_row(
        &pool,
        &room_b,
        "$c380_b1:example.com",
        "m.room.message",
        1000,
        None,
        false,
        Some("pending"),
        Some(4),
    )
    .await;

    assert_eq!(storage.count_room_events_by_status(&room_a, "pending").await.expect("a/pending"), 2);
    assert_eq!(storage.count_room_events_by_status(&room_a, "failed").await.expect("a/failed"), 1);
    assert_eq!(storage.count_room_events_by_status(&room_b, "pending").await.expect("b/pending"), 1);
    assert_eq!(storage.count_room_events_by_status(&room_b, "failed").await.expect("b/failed"), 0);
}
