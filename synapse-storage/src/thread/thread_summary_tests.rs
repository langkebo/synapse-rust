//! `get_thread_summaries`（批量摘要）的独立测试模块。
//!
//! 2026-12-03 宏化（S2）后该方法带上 `= ANY($2)` 绑定与 7 个 `!` 断言；
//! 用例放在独立文件而不是 `db_tests.rs`，因为后者是体积棘轮的**祖父文件**，
//! 任何增长都会被 `file_size_ratchet` 拒绝（规则是拆分，不是抬基线）。

use synapse_common::current_timestamp_millis;

use super::db_tests::{cleanup_thread_data, ensure_test_room, test_pool};
use super::*;
/// `get_thread_summaries` 此前**没有任何直接用例**（只有 mock 与 service 调用）。
/// 2026-12-03 的宏化（S2）让它带上 `= ANY($2)` 绑定与 7 个 `!` 断言（COALESCE /
/// GREATEST 出来的列），所以必须有真往返：本用例逐字段对比它与单条
/// `get_thread_summary` 的结果，钉住「批量口径 == 单条口径」。
#[tokio::test]
async fn test_get_thread_summaries_batch_matches_single() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_gts_{suffix}:localhost");
    ensure_test_room(&pool, &room_id).await;

    let ts = current_timestamp_millis();
    let mut thread_ids: Vec<String> = Vec::new();
    for (i, reply_total) in [2usize, 1usize].into_iter().enumerate() {
        let thread_id = format!("thread-gts-{suffix}-{i}");
        cleanup_thread_data(&pool, &room_id, &thread_id).await;
        let root_event_id = format!("$root_gts_{suffix}_{i}:localhost");
        storage
            .create_thread_root(CreateThreadRootParams {
                room_id: room_id.clone(),
                root_event_id: root_event_id.clone(),
                sender: "@sender:localhost".to_string(),
                thread_id: Some(thread_id.clone()),
            })
            .await
            .expect("should create root");
        for r in 0..reply_total {
            storage
                .create_thread_reply(CreateThreadReplyParams {
                    room_id: room_id.clone(),
                    thread_id: thread_id.clone(),
                    event_id: format!("$reply_gts_{suffix}_{i}_{r}:localhost"),
                    root_event_id: root_event_id.clone(),
                    sender: "@replier:localhost".to_string(),
                    in_reply_to_event_id: None,
                    content: serde_json::json!({"body": "reply"}),
                    origin_server_ts: ts + (i as i64) * 10 + r as i64,
                })
                .await
                .expect("should create reply");
        }
        thread_ids.push(thread_id);
    }

    let batch = storage.get_thread_summaries(&room_id, &thread_ids).await.expect("batch summaries should succeed");
    assert_eq!(batch.len(), thread_ids.len(), "every requested thread must come back");

    for (i, thread_id) in thread_ids.iter().enumerate() {
        let single = storage
            .get_thread_summary(&room_id, thread_id)
            .await
            .expect("single summary should succeed")
            .expect("thread root must exist");
        let got = batch.iter().find(|s| &s.thread_id == thread_id).expect("batch must contain the thread");
        assert_eq!(got.id, single.id);
        assert_eq!(got.root_event_id, single.root_event_id);
        assert_eq!(got.root_sender, single.root_sender);
        assert_eq!(got.root_content, single.root_content);
        assert_eq!(got.root_origin_server_ts, single.root_origin_server_ts);
        assert_eq!(got.latest_event_id, single.latest_event_id);
        assert_eq!(got.latest_origin_server_ts, single.latest_origin_server_ts);
        assert_eq!(got.reply_count, single.reply_count, "reply_count must match the single-row query");
        assert_eq!(got.reply_count, [2, 1][i], "reply_count must equal the seeded reply total");
        assert_eq!(got.participants, single.participants);
        assert_eq!(got.is_frozen, single.is_frozen);
        assert_eq!(got.updated_ts, single.updated_ts);
    }

    for thread_id in &thread_ids {
        cleanup_thread_data(&pool, &room_id, thread_id).await;
    }
}
