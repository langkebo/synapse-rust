use super::*;

/// Verify `count_events_before` returns the number of remote events that
/// would be purged, and that `delete_remote_events_before` with `dry_run=true`
/// returns the same count without deleting anything.
#[tokio::test]
async fn test_count_events_before_and_dry_run() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!dryrun_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@dryrunner:example.com";
    let remote_event_id = format!("$remote_dry_{}:remote.example.com", uuid::Uuid::new_v4());

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let past_ts = current_timestamp_millis() - 60_000;
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, user_id, event_type, content, state_key, origin_server_ts, is_redacted, origin)
           VALUES ($1, $2, $3, $3, 'm.room.message', $4, NULL, $5, false, 'remote.example.com')"#,
    )
    .bind(&remote_event_id)
    .bind(&room_id)
    .bind(user_id)
    .bind(serde_json::json!({"body": "remote"}))
    .bind(past_ts)
    .execute(&*pool)
    .await
    .expect("remote event insert should succeed");

    let purge_cutoff = current_timestamp_millis() + 1_000;

    // count_events_before should report exactly 1 deletable remote event
    let count = storage.count_events_before(&room_id, purge_cutoff).await.expect("count_events_before should succeed");
    assert_eq!(count, 1, "count_events_before should report 1 remote event");

    // dry_run=true should return the same count but NOT delete
    let dry_count = storage
        .delete_remote_events_before(&room_id, purge_cutoff, true)
        .await
        .expect("dry-run delete_remote_events_before should succeed");
    assert_eq!(dry_count, 1, "dry-run should report 1 deletable event");

    // Event must still exist after dry-run
    let still_exists = storage.get_event(&remote_event_id).await.expect("get_event should succeed");
    assert!(still_exists.is_some(), "dry-run must not delete the event");

    // Now actually delete with dry_run=false
    let deleted = storage
        .delete_remote_events_before(&room_id, purge_cutoff, false)
        .await
        .expect("delete_remote_events_before should succeed");
    assert_eq!(deleted, 1, "actual delete should remove 1 event");

    let gone = storage.get_event(&remote_event_id).await.expect("get_event should succeed");
    assert!(gone.is_none(), "event should be deleted after non-dry-run purge");

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_get_room_create_event_none_for_non_existent() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let result =
        storage.get_room_create_event("!nonexistent:example.com").await.expect("get_room_create_event should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_get_events_batch_empty_input() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let results = storage.get_events_batch(&[]).await.expect("get_events_batch should succeed");
    assert!(results.is_empty());
}

#[tokio::test]
async fn test_get_forward_extremities_in_room_tracks_the_dag_not_the_clock() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!extremities_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@grapher:example.com";

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = |event_id: &str, ts: i64| CreateEventParams {
        event_id: event_id.to_string(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": event_id}),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    };
    let now = current_timestamp_millis();

    // The events table enforces `ck_events_event_id_format`, so use realistic ids.
    let id = |name: &str| format!("${name}_{}:example.com", uuid::Uuid::new_v4());
    let root = id("root");
    let a = id("a");
    let b = id("b");
    let merge = id("merge");

    // A root, then two concurrent children of the root: both children are tips.
    storage.create_event_with_graph(params(&root, now), &[], &[], 1, None).await.expect("root");
    storage.create_event_with_graph(params(&a, now + 1), std::slice::from_ref(&root), &[], 2, None).await.expect("a");
    // `b` is newer by timestamp but must not be treated as the only tip.
    storage.create_event_with_graph(params(&b, now + 2), std::slice::from_ref(&root), &[], 2, None).await.expect("b");

    let mut tips = storage.get_forward_extremities_in_room(&room_id, 10).await.expect("extremities");
    tips.sort();
    let mut expected = vec![a.clone(), b.clone()];
    expected.sort();
    assert_eq!(tips, expected, "the root is an ancestor, not a tip");

    // A merge child referencing both branches leaves exactly one tip.
    storage
        .create_event_with_graph(params(&merge, now + 3), &[a.clone(), b.clone()], &[], 3, None)
        .await
        .expect("merge");
    let tips = storage.get_forward_extremities_in_room(&room_id, 10).await.expect("extremities");
    assert_eq!(tips, vec![merge.clone()]);

    // A timestamp-ordered query returns the newest events, which after the merge
    // included the non-tip `b`; pin the difference so the two reads cannot be
    // conflated again.
    let by_clock = storage.get_latest_event_ids_in_room(&room_id, 2).await.expect("latest");
    assert_eq!(by_clock.first(), Some(&merge));
    assert_ne!(by_clock.len(), 1, "the clock-ordered query is not an extremity query");
    assert!(by_clock.contains(&b), "the timestamp read includes the stale branch tip `b`");
}

/// An inbound PDU's `(hashes, signatures)` must survive the exact sequence the
/// `/send` and backfill paths now perform: extract with the shared predicate,
/// persist, then read back for a later projection.
#[tokio::test]
async fn inbound_pdu_signature_material_round_trips() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!inbound_sig_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@remote:example.com";
    let event_id = format!("$inbound_{}:example.com", uuid::Uuid::new_v4());

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    storage
        .create_event_with_graph(
            CreateEventParams {
                event_id: event_id.clone(),
                room_id: room_id.clone(),
                user_id: user_id.to_string(),
                event_type: "m.room.name".to_string(),
                content: serde_json::json!({"name": "inbound"}),
                state_key: Some(String::new()),
                origin_server_ts: current_timestamp_millis(),
                redacts: None,
            },
            &[],
            &[],
            1,
            None,
        )
        .await
        .expect("persist the inbound event");

    // What the handler receives from the origin.
    let signatures = serde_json::json!({"remote.example.com": {"ed25519:1": "c2ln"}});
    let hashes = serde_json::json!({"sha256": "aGFzaA"});
    let received_pdu = serde_json::json!({"hashes": hashes, "signatures": signatures});

    let (extracted_hashes, extracted_signatures) =
        synapse_common::event_utils::signature_material(received_pdu.get("hashes"), received_pdu.get("signatures"))
            .expect("a properly signed PDU must yield usable material");

    storage
        .update_event_signatures_and_hashes(&event_id, &extracted_signatures, &extracted_hashes)
        .await
        .expect("persist the origin material");

    // The projection path reads the pair back off the row.
    let stored = storage
        .get_state_events_by_type(&room_id, "m.room.name")
        .await
        .expect("read back")
        .into_iter()
        .next()
        .expect("the event row must exist");
    assert_eq!(stored.hashes, Some(hashes), "the origin's hashes must round-trip");
    assert_eq!(stored.signatures, Some(signatures), "the origin's signatures must round-trip");
    assert!(
        synapse_common::event_utils::signature_material(stored.hashes.as_ref(), stored.signatures.as_ref()).is_some(),
        "the stored pair must be usable by the projector"
    );
}

/// D-92：`get_forward_extremities_count` 必须与 `get_forward_extremities_in_room` **同一定义**
/// （`events.prev_events` 上的 DAG 叶节点），而不是"状态事件数"。
///
/// 旧实现读 `content->>'prev_event_id'` —— 那是旧 JSONB 内容约定，现代写入路径
/// （`create_event_with_graph` / `create_event_with_pdu`）把父事件写进 `events.prev_events`，
/// 于是该子查询恒为空集、`NOT IN (空)` 恒真，再加上额外的 `state_key IS NOT NULL`，它实际数的是**状态事件**。
/// 旧用例只断言 `count >= 0`（恒真，永远不会红）。这里用**消息**事件（`state_key` 为 NULL）
/// 构造线性 DAG 与分叉，让"叶节点计数"与"状态事件计数"给出不同答案。
#[tokio::test]
async fn test_get_forward_extremities_count_counts_dag_tips() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!extremity_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;

    // 空房间 ⇒ 0（旧用例唯一能证明的事，保留）。
    assert_eq!(storage.get_forward_extremities_count(&room_id).await.unwrap(), 0);

    // e1 ← e2 ← e3（边方向：event_id 依赖 prev_event_id）⇒ 唯一叶节点 e3。
    for (i, opaque) in ["$extremity_1", "$extremity_2", "$extremity_3"].iter().enumerate() {
        let event_id = format!("{opaque}:example.com");
        let prev_events = if i > 0 { Some(serde_json::json!([format!("$extremity_{i}:example.com")])) } else { None };
        sqlx::query(
            "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, prev_events) \
             VALUES ($1, $2, '@test:example.com', 'm.room.message', '{}'::jsonb, $3, $4)",
        )
        .bind(&event_id)
        .bind(&room_id)
        .bind(1000 + i as i64)
        .bind(&prev_events)
        .execute(&*pool)
        .await
        .expect("insert event");
    }
    assert_eq!(storage.get_forward_extremities_count(&room_id).await.unwrap(), 1);
    assert_eq!(storage.get_forward_extremities_in_room(&room_id, 10).await.unwrap().len() as i64, 1);

    // 从 e2 再分叉一条 e4 ⇒ 两个叶节点；count 必须与列表长度一致。
    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, prev_events) \
         VALUES ('$extremity_4:example.com', $1, '@test:example.com', 'm.room.message', '{}'::jsonb, 2000, $2)",
    )
    .bind(&room_id)
    .bind(serde_json::json!(["$extremity_2:example.com"]))
    .execute(&*pool)
    .await
    .expect("insert forked event");
    assert_eq!(storage.get_forward_extremities_count(&room_id).await.unwrap(), 2);
    assert_eq!(storage.get_forward_extremities_in_room(&room_id, 10).await.unwrap().len() as i64, 2);
}

/// `get_event_graph_fields` 此前**零覆盖**（`event/db_tests.rs` 里连名字都没出现过），
/// 而它是 PDU 构建读 `depth` / `prev_events` / `auth_events` 的唯一入口 —— 三列都可空，
/// 正是宏转换最容易搞错可空性的形状。
#[tokio::test]
async fn test_get_event_graph_fields_round_trip() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!graphfields_{}:example.com", uuid::Uuid::new_v4());
    ensure_test_room(&pool, &room_id).await;

    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, depth, prev_events, auth_events) \
         VALUES ('$graphfields_1:example.com', $1, '@test:example.com', 'm.room.message', '{}'::jsonb, 100, 7, $2, $3)",
    )
    .bind(&room_id)
    .bind(serde_json::json!(["$prev:example.com"]))
    .bind(serde_json::json!(["$auth:example.com"]))
    .execute(&*pool)
    .await
    .expect("insert event with graph fields");

    let fields = storage.get_event_graph_fields("$graphfields_1:example.com").await.unwrap().expect("graph fields");
    assert_eq!(fields.depth, Some(7));
    assert_eq!(fields.prev_events, Some(serde_json::json!(["$prev:example.com"])));
    assert_eq!(fields.auth_events, Some(serde_json::json!(["$auth:example.com"])));

    // 走 plain 写入路径（无图元数据）的事件：三列都是 None，而不是"没有这个事件"。
    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts) \
         VALUES ('$graphfields_2:example.com', $1, '@test:example.com', 'm.room.message', '{}'::jsonb, 200)",
    )
    .bind(&room_id)
    .execute(&*pool)
    .await
    .expect("insert bare event");
    let bare = storage.get_event_graph_fields("$graphfields_2:example.com").await.unwrap().expect("row");
    assert_eq!((bare.depth, bare.prev_events, bare.auth_events), (None, None, None));

    // 缺事件 ⇒ None（不是报错）。
    assert!(storage.get_event_graph_fields("$graphfields_absent:example.com").await.unwrap().is_none());
}

// --- create_event_with_graph / signatures_and_hashes ---

#[tokio::test]
async fn test_create_event_with_graph_no_prev_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!graph_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$graph_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@grapher:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "graph"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    let event = storage
        .create_event_with_graph(params, &[], &[], 1, None)
        .await
        .expect("create_event_with_graph should succeed");
    assert_eq!(event.event_id, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_create_event_with_graph_with_prev_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!graphp_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@grapherp:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    // Create a parent event first.
    let parent_id = format!("$parent_{}:example.com", uuid::Uuid::new_v4());
    let parent_params = CreateEventParams {
        event_id: parent_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "parent"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(parent_params, None).await.unwrap();

    // 第二个父事件：`prev_events` 是 JSONB 数组，必须保真保留 origin 给出的顺序
    //（联邦事件 ID 复算依赖该顺序）。
    let second_parent_id = format!("$parent2_{}:example.com", uuid::Uuid::new_v4());
    let second_parent_params = CreateEventParams {
        event_id: second_parent_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "parent2"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(second_parent_params, None).await.unwrap();

    let child_id = format!("$child_{}:example.com", uuid::Uuid::new_v4());
    let child_params = CreateEventParams {
        event_id: child_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "child"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage
        .create_event_with_graph(child_params, &[parent_id.clone(), second_parent_id.clone()], &[], 2, None)
        .await
        .expect("create_event_with_graph with prev should succeed");

    // STO-34a：父事件必须落在 `events.prev_events` 里（DAG 的唯一保真源），
    // 且数组顺序与写入顺序逐项一致。
    let prev_events: serde_json::Value = sqlx::query_scalar("SELECT prev_events FROM events WHERE event_id = $1")
        .bind(&child_id)
        .fetch_one(&*pool)
        .await
        .expect("prev_events query should succeed");
    assert_eq!(prev_events, serde_json::json!([parent_id, second_parent_id]));

    // 反向查询（生产代码判尖端/回溯时使用的表达式）：每个父事件都必须能找回该子事件。
    for parent in [&parent_id, &second_parent_id] {
        let children: Vec<String> =
            sqlx::query_scalar("SELECT event_id FROM events WHERE prev_events @> jsonb_build_array($1)")
                .bind(parent)
                .fetch_all(&*pool)
                .await
                .expect("reverse prev_events lookup should succeed");
        assert_eq!(children, vec![child_id.clone()], "reverse lookup for {parent}");
    }

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_create_event_with_graph_in_transaction() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!graphtx_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@graphtx:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let event_id = format!("$graphtx_{}:example.com", uuid::Uuid::new_v4());
    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "tx"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };

    let mut tx = pool.begin().await.expect("begin tx should succeed");
    let event = storage
        .create_event_with_graph(params, &[], &[], 1, Some(&mut tx))
        .await
        .expect("create_event_with_graph in tx should succeed");
    tx.commit().await.expect("commit should succeed");
    assert_eq!(event.event_id, event_id);

    let _ = storage.delete_room_events(&room_id).await;
}

/// U-13-R9 后续回归：`create_event_with_pdu` 必须写 `depth` / `prev_events` /
/// `auth_events`，且这些列就是 `get_forward_extremities_in_room` 判定尖端的依据。
///
/// STO-34a 之后 `event_edges` 已删除，`dag.rs` 用 `events.prev_events @> …` 判尖端。
/// 若图写入漏掉 `prev_events`，每个本地事件都会永久被当成 forward extremity：
/// `prev_events` 无限膨胀，`/get_missing_events` 也无从回溯。
///
/// 两条入口都覆盖：`tx = None`（自动提交；客户端 state 事件走这条）与
/// `tx = Some(..)`（`MessagingService::send_message` 走这条）。
///
/// 断言只走生产侧静态查询（`get_forward_extremities_in_room`），不新增
/// `#[cfg(test)]` 动态 SQL —— 测试动态棘轮不得上抬。
#[tokio::test]
async fn create_event_with_pdu_persists_prev_events_on_both_paths() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!pduedges_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@pduedges:example.com";

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let message = |event_id: &str, body: &str, ts: i64, state_key: Option<String>| CreateEventParams {
        event_id: event_id.to_string(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "body": body }),
        state_key,
        origin_server_ts: ts,
        redacts: None,
    };

    // 父事件：用既有图写路径落库（本用例只验证 pdu 路径的边）。
    let parent_id = format!("$pdu_parent_{}:example.com", uuid::Uuid::new_v4());
    storage
        .create_event_with_graph(message(&parent_id, "parent", current_timestamp_millis(), None), &[], &[], 1, None)
        .await
        .expect("parent insert");

    // 入口 1：tx = None（自动提交）。
    let auto_id = format!("$pdu_auto_{}:example.com", uuid::Uuid::new_v4());
    storage
        .create_event_with_pdu(
            message(&auto_id, "auto", current_timestamp_millis() + 1, None),
            PduGraphFields { depth: Some(2), prev_events: Some(vec![parent_id.clone()]), auth_events: Some(vec![]) },
            None,
        )
        .await
        .expect("auto-commit pdu insert");

    let extremities = storage.get_forward_extremities_in_room(&room_id, 10).await.expect("extremities readable");
    assert!(
        !extremities.contains(&parent_id),
        "tx=None 的 create_event_with_pdu 必须写 prev_events，否则父事件永远是尖端，got {extremities:?}"
    );
    assert!(extremities.contains(&auto_id), "最新事件应当是尖端，got {extremities:?}");

    // 入口 2：tx = Some(..)（send_message 的形态；边必须随调用方事务一起落库）。
    let tx_id = format!("$pdu_tx_{}:example.com", uuid::Uuid::new_v4());
    let mut tx = pool.begin().await.expect("begin tx");
    storage
        .create_event_with_pdu(
            message(&tx_id, "tx", current_timestamp_millis() + 2, None),
            PduGraphFields { depth: Some(3), prev_events: Some(vec![auto_id.clone()]), auth_events: Some(vec![]) },
            Some(&mut tx),
        )
        .await
        .expect("tx pdu insert");
    tx.commit().await.expect("commit");

    let extremities = storage.get_forward_extremities_in_room(&room_id, 10).await.expect("extremities readable");
    assert!(
        !extremities.contains(&auto_id),
        "tx=Some 的 create_event_with_pdu 必须写 prev_events，否则父事件永远是尖端，got {extremities:?}"
    );
    assert!(extremities.contains(&tx_id), "最新事件应当是唯一尖端，got {extremities:?}");

    let _ = storage.delete_room_events(&room_id).await;
}

#[tokio::test]
async fn test_update_event_signatures_and_hashes() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!sighash_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$sighash_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@sighasher:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "sign me"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let signatures = serde_json::json!({"example.com": {"ed25519:1": "abc"}});
    let hashes = serde_json::json!({"sha256": "def"});
    storage
        .update_event_signatures_and_hashes(&event_id, &signatures, &hashes)
        .await
        .expect("update_event_signatures_and_hashes should succeed");

    let _ = storage.delete_room_events(&room_id).await;
}

// --- find_missing_event_ids / get_missing_events_between ---

#[tokio::test]
async fn test_find_missing_event_ids_empty_input() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let missing =
        storage.find_missing_event_ids(&[]).await.expect("find_missing_event_ids with empty input should succeed");
    assert!(missing.is_empty());
}

#[tokio::test]
async fn test_find_missing_event_ids_partial_existing() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let room_id = format!("!miss_{}:example.com", uuid::Uuid::new_v4());
    let existing_id = format!("$exists_{}:example.com", uuid::Uuid::new_v4());
    let missing_id = format!("$nope_{}:example.com", uuid::Uuid::new_v4());
    let user_id = "@missr:example.com";

    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    let params = CreateEventParams {
        event_id: existing_id.clone(),
        room_id: room_id.clone(),
        user_id: user_id.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "exists"}),
        state_key: None,
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };
    storage.create_event(params, None).await.unwrap();

    let missing = storage
        .find_missing_event_ids(&[existing_id, missing_id.clone()])
        .await
        .expect("find_missing_event_ids should succeed");
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0], missing_id);

    let _ = storage.delete_room_events(&room_id).await;
}
