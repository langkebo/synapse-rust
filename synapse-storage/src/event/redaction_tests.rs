//! 撤回级联关系失效（S1）的 DB 往返测试。
//!
//! 单独成文件而不并进 `db_tests.rs`：后者已触及文件尺寸棘轮上限（CQ-04），
//! 新增用例必须落在不受该上限约束的独立模块里。

use super::db_tests::{ensure_test_room, ensure_test_user, test_pool, test_server_name};
use super::*;
use synapse_common::current_timestamp_millis;

#[tokio::test]
async fn test_redact_event_cascades_to_relations() {
    let (_isolated, pool) = test_pool().await;
    let storage = EventStorage::new(&pool, test_server_name());
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!redact_rel_{suffix}:example.com");
    let event_id = format!("$redact_target_{suffix}:example.com");
    let other_event_id = format!("$redact_other_{suffix}:example.com");
    let reaction_id = format!("$reaction_{suffix}:example.com");
    let other_reaction_id = format!("$other_reaction_{suffix}:example.com");
    let user_id = "@redactor:example.com";

    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, user_id).await;

    for (id, body) in [(event_id.as_str(), "target"), (other_event_id.as_str(), "other")] {
        storage
            .create_event(
                CreateEventParams {
                    event_id: id.to_string(),
                    room_id: room_id.clone(),
                    user_id: user_id.to_string(),
                    event_type: "m.room.message".to_string(),
                    content: serde_json::json!({ "body": body }),
                    state_key: None,
                    origin_server_ts: current_timestamp_millis(),
                    redacts: None,
                },
                None,
            )
            .await
            .unwrap();
    }

    // 两条关系：一条指向待撤回事件，一条指向无关事件（对照组）。
    for (relation_event_id, target) in
        [(reaction_id.as_str(), event_id.as_str()), (other_reaction_id.as_str(), other_event_id.as_str())]
    {
        sqlx::query(
            "INSERT INTO event_relations \
             (room_id, event_id, relates_to_event_id, relation_type, sender, origin_server_ts, content, created_ts) \
             VALUES ($1, $2, $3, 'm.annotation', $4, $5, '{\"key\":\"👍\"}', $5)",
        )
        .bind(&room_id)
        .bind(relation_event_id)
        .bind(target)
        .bind(user_id)
        .bind(current_timestamp_millis())
        .execute(&*pool)
        .await
        .expect("insert relation");
    }

    storage.redact_event_content(&event_id, &room_id, None).await.expect("redact_event_content should succeed");

    // S1：指向被撤回事件的关系必须同事务失效且清空内容。
    let (redacted, content): (bool, serde_json::Value) =
        sqlx::query_as("SELECT is_redacted, content FROM event_relations WHERE room_id = $1 AND event_id = $2")
            .bind(&room_id)
            .bind(&reaction_id)
            .fetch_one(&*pool)
            .await
            .expect("relation row should still exist");
    assert!(redacted, "指向被撤回事件的关系必须被级联标记为已撤回");
    assert_eq!(content, serde_json::json!({}), "级联撤回必须清空关系内容");

    // 对照组：指向其他事件的关系不受影响。
    let (other_redacted,): (bool,) =
        sqlx::query_as("SELECT is_redacted FROM event_relations WHERE room_id = $1 AND event_id = $2")
            .bind(&room_id)
            .bind(&other_reaction_id)
            .fetch_one(&*pool)
            .await
            .expect("other relation row should still exist");
    assert!(!other_redacted, "无关事件的关系不得被误撤回");

    let _ = sqlx::query("DELETE FROM event_relations WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    let _ = storage.delete_room_events(&room_id).await;
}
