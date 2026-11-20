use super::*;
use serde_json::json;
use std::sync::Arc;

mod aggregation;
mod create_read;
mod mutations;
mod pagination;

/// 每个测试一个从迁移 baseline 克隆出来的独立 schema（返回 guard 与 pool）。
///
/// 2026-09-21：原先用共享 `public` 池。共享池的问题：测试结果取决于环境里 `public` 的
/// 状态（本地 `public` 落后于迁移 baseline 时会直接 42P01），且并行测试互相影响。
/// 按铁律 7 消除状态共享：per-test schema 由模板克隆，表一定存在、行数从 0 开始。
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<sqlx::PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

/// Ensure a room row exists so FK constraints on event_relations are satisfied.
async fn ensure_test_room(pool: &Pool<Postgres>, room_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query("INSERT INTO rooms (room_id, created_ts) VALUES ($1, $2) ON CONFLICT (room_id) DO NOTHING")
        .bind(room_id)
        .bind(now)
        .execute(pool)
        .await
        .expect("failed to create test room");
}

/// Clean up test data in event_relations and rooms for a given room_id suffix.
async fn cleanup_relations(pool: &Pool<Postgres>, suffix: &str) {
    let _ =
        sqlx::query("DELETE FROM event_relations WHERE room_id LIKE $1").bind(format!("%{suffix}")).execute(pool).await;
    let _ = sqlx::query("DELETE FROM rooms WHERE room_id LIKE $1").bind(format!("%{suffix}")).execute(pool).await;
}

fn make_params(suffix: &str) -> CreateRelationParams {
    CreateRelationParams {
        room_id: format!("!room_{suffix}:example.com"),
        event_id: format!("$event_{suffix}:localhost"),
        relates_to_event_id: format!("$related_{suffix}:localhost"),
        relation_type: "m.annotation".to_string(),
        sender: format!("@user_{suffix}:example.com"),
        origin_server_ts: current_timestamp_millis(),
        content: json!({"body": "👍"}),
    }
}
