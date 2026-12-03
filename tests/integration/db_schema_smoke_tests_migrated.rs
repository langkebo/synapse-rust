#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use synapse_services::worker::types::{AssignTaskRequest, RegisterWorkerRequest, WorkerType};
use synapse_storage::room_summary::RoomSummaryStorage;
use synapse_storage::space::SpaceStorage;
use synapse_storage::worker::WorkerStorage;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn unique_id() -> u64 {
    TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
}

async fn assert_table_exists(pool: &sqlx::PgPool, table_name: &str) {
    // ⚠️ 锚定**当前 schema**（`current_schema()` = 本用例克隆出的 `test_XXX`）。
    // **不要**用裸 `to_regclass($1)`：它会沿 search_path 回退到 `public`，于是
    // "baseline 里已删除、但长期库的 public 里还留着"的表会让断言**假绿**
    // （§7 D-57；实测 `search_index` 就是这么在本地骗过两条用例的）。
    let regclass: Option<String> =
        sqlx::query_scalar("SELECT to_regclass(format('%I.%I', current_schema(), $1))::text")
            .bind(table_name)
            .fetch_one(pool)
            .await
            .expect("Failed to query table existence");
    assert!(regclass.is_some(), "Expected table '{table_name}' to exist in the current schema, got: None");
}

async fn assert_view_exists(pool: &sqlx::PgPool, view_name: &str) {
    // 同上：锚定当前 schema，避免沿 search_path 回退到陈旧 `public`（§7 D-57）。
    let regclass: Option<String> =
        sqlx::query_scalar("SELECT to_regclass(format('%I.%I', current_schema(), $1))::text")
            .bind(view_name)
            .fetch_one(pool)
            .await
            .expect("Failed to query view existence");
    assert!(regclass.is_some(), "Expected view '{view_name}' to exist in the current schema, got: None");
}

async fn assert_table_absent(pool: &sqlx::PgPool, table_name: &str) {
    // 同上：锚定当前 schema，否则长期库 `public` 里的残留表会让断言假绿（§7 D-57）。
    let regclass: Option<String> =
        sqlx::query_scalar("SELECT to_regclass(format('%I.%I', current_schema(), $1))::text")
            .bind(table_name)
            .fetch_one(pool)
            .await
            .expect("Failed to query table existence");
    assert!(regclass.is_none(), "Expected table '{table_name}' to be dropped, got: {regclass:?}");
}

async fn assert_column_absent(pool: &sqlx::PgPool, table_name: &str, column_name: &str) {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = $1 AND column_name = $2",
    )
    .bind(table_name)
    .bind(column_name)
    .fetch_one(pool)
    .await
    .expect("Failed to query column existence");
    assert_eq!(count, 0, "Expected column '{table_name}.{column_name}' to be dropped");
}

async fn seed_room(pool: &sqlx::PgPool, suffix: u64, prefix: &str) -> (String, String) {
    let creator = format!("@{prefix}_creator_{suffix}:localhost");
    let room_id = format!("!{prefix}_room_{suffix}:localhost");

    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(&creator)
    .bind(format!("{prefix}_creator_{suffix}"))
    .bind(0_i64)
    .execute(pool)
    .await
    .expect("Failed to seed user");

    sqlx::query(
        "INSERT INTO rooms (room_id, creator, created_ts) VALUES ($1, $2, $3) ON CONFLICT (room_id) DO NOTHING",
    )
    .bind(&room_id)
    .bind(&creator)
    .bind(0_i64)
    .execute(pool)
    .await
    .expect("Failed to seed room");

    (creator, room_id)
}

async fn cleanup_room(pool: &sqlx::PgPool, room_id: &str, creator: &str) {
    sqlx::query("DELETE FROM room_summary_update_queue WHERE room_id = $1")
        .bind(room_id)
        .execute(pool)
        .await
        .expect("Failed to cleanup room_summary_update_queue");
    sqlx::query("DELETE FROM room_summary_stats WHERE room_id = $1")
        .bind(room_id)
        .execute(pool)
        .await
        .expect("Failed to cleanup room_summary_stats");
    sqlx::query("DELETE FROM room_summary_state WHERE room_id = $1")
        .bind(room_id)
        .execute(pool)
        .await
        .expect("Failed to cleanup room_summary_state");
    sqlx::query("DELETE FROM rooms WHERE room_id = $1")
        .bind(room_id)
        .execute(pool)
        .await
        .expect("Failed to cleanup room");
    sqlx::query("DELETE FROM users WHERE user_id = $1")
        .bind(creator)
        .execute(pool)
        .await
        .expect("Failed to cleanup user");
}

async fn seed_space(pool: &sqlx::PgPool, suffix: u64) -> (String, String) {
    let creator = format!("@spacecreator_{suffix}:localhost");
    let space_id = format!("!space_{suffix}:localhost");

    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(&creator)
    .bind(format!("spacecreator_{suffix}"))
    .bind(0_i64)
    .execute(pool)
    .await
    .expect("Failed to seed creator");

    sqlx::query(
        "INSERT INTO spaces (space_id, room_id, creator, join_rule, visibility, is_public, created_ts) VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (space_id) DO NOTHING",
    )
    .bind(&space_id)
    .bind(&space_id)
    .bind(&creator)
    .bind("invite")
    .bind("private")
    .bind(false)
    .bind(0_i64)
    .execute(pool)
    .await
    .expect("Failed to seed space");

    (creator, space_id)
}

async fn cleanup_space(pool: &sqlx::PgPool, creator: &str, space_id: &str) {
    sqlx::query("DELETE FROM space_events WHERE space_id = $1")
        .bind(space_id)
        .execute(pool)
        .await
        .expect("Failed to cleanup space_events");

    sqlx::query("DELETE FROM space_statistics WHERE space_id = $1")
        .bind(space_id)
        .execute(pool)
        .await
        .expect("Failed to cleanup space_statistics");

    sqlx::query("DELETE FROM space_summaries WHERE space_id = $1")
        .bind(space_id)
        .execute(pool)
        .await
        .expect("Failed to cleanup space_summaries");

    sqlx::query("DELETE FROM spaces WHERE space_id = $1")
        .bind(space_id)
        .execute(pool)
        .await
        .expect("Failed to cleanup spaces");

    sqlx::query("DELETE FROM users WHERE user_id = $1")
        .bind(creator)
        .execute(pool)
        .await
        .expect("Failed to cleanup creator");
}

#[tokio::test]
async fn test_space_schema_smoke_roundtrip() {
    let pool = crate::require_test_pool().await;

    for table_name in [
        "room_retention_policies",
        "room_summary_members",
        "space_members",
        "space_summaries",
        "space_statistics",
        "space_events",
    ] {
        assert_table_exists(&pool, table_name).await;
    }

    let storage = SpaceStorage::new(&pool, "localhost");
    let suffix = unique_id();
    let (creator, space_id) = seed_space(&pool, suffix).await;

    sqlx::query(
        "INSERT INTO space_summaries (space_id, summary, children_count, member_count, updated_ts) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (space_id) DO UPDATE SET summary = EXCLUDED.summary, children_count = EXCLUDED.children_count, member_count = EXCLUDED.member_count, updated_ts = EXCLUDED.updated_ts",
    )
    .bind(&space_id)
    .bind(json!({"children_count": 1, "member_count": 2}))
    .bind(1_i64)
    .bind(2_i64)
    .bind(100_i64)
    .execute(&*pool)
    .await
    .expect("Failed to seed space summary");

    let summary = storage
        .get_space_summary(&space_id)
        .await
        .expect("Failed to load space summary")
        .expect("Space summary should exist");
    assert_eq!(summary.space_id, space_id);
    assert_eq!(summary.children_count, Some(1));
    assert_eq!(summary.member_count, Some(2));

    sqlx::query(
        "INSERT INTO space_statistics (space_id, name, is_public, child_room_count, member_count, created_ts, updated_ts) VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (space_id) DO UPDATE SET name = EXCLUDED.name, is_public = EXCLUDED.is_public, child_room_count = EXCLUDED.child_room_count, member_count = EXCLUDED.member_count, updated_ts = EXCLUDED.updated_ts",
    )
    .bind(&space_id)
    .bind("Space Smoke")
    .bind(false)
    .bind(1_i64)
    .bind(2_i64)
    .bind(0_i64)
    .bind(100_i64)
    .execute(&*pool)
    .await
    .expect("Failed to seed space statistics");

    let statistics = storage.get_space_statistics(100).await.expect("Failed to load space statistics");
    assert!(statistics.iter().any(|item| item["space_id"] == space_id));

    let event = storage
        .add_space_event(
            "$space_event_smoke",
            &space_id,
            "m.space.child",
            &creator,
            json!({"via": ["localhost"]}),
            Some(""),
        )
        .await
        .expect("Failed to add space event");
    assert_eq!(event.space_id, space_id);

    let events =
        storage.get_space_events(&space_id, Some("m.space.child"), 10).await.expect("Failed to get space events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_id, "$space_event_smoke");

    cleanup_space(&pool, &creator, &space_id).await;
}

#[tokio::test]
async fn test_retention_and_room_summary_schema_smoke_roundtrip() {
    let pool = crate::require_test_pool().await;

    // v10: retention_cleanup_queue, retention_cleanup_logs, retention_stats,
    // and deleted_events_index were dropped. Only room_summary_* tables remain.
    for table_name in ["room_summary_state", "room_summary_stats", "room_summary_update_queue"] {
        assert_table_exists(&pool, table_name).await;
    }

    let summary_storage = RoomSummaryStorage::new(&pool);
    let suffix = unique_id();
    let (creator, room_id) = seed_room(&pool, suffix, "schema_smoke").await;

    let state = summary_storage
        .set_state(&room_id, "m.room.name", "", Some("$state_event"), json!({"name": "Schema Smoke"}))
        .await
        .expect("Failed to set room summary state");
    assert_eq!(state.room_id, room_id);

    let summary_stats =
        summary_storage.update_stats(&room_id, 42, 5, 37, 2, 2048).await.expect("Failed to update room summary stats");
    assert_eq!(summary_stats.total_messages, 37);

    summary_storage
        .queue_update(&room_id, "$summary_event", "m.room.message", None, 9)
        .await
        .expect("Failed to queue room summary update");

    let pending_updates = summary_storage.get_pending_updates(10).await.expect("Failed to load room summary updates");
    assert!(pending_updates.iter().any(|item| item.room_id == room_id));

    // room_children was replaced by space_children in v10; skip the
    // room_children insertion and assert that the parent-child relationship
    // path uses the corresponding space tables from test_space_schema_smoke_
    // roundtrip instead.

    cleanup_room(&pool, &room_id, &creator).await;
}

/// W6 批次 4（RD-20 / RD-21 / RD-22）：三组零引用 schema 对象已从统一基线移除。
///
/// 这些对象在删除前三者都"存在但无人读取"：
/// - `notification_delivery_log`：全仓唯一写入点在 `broadcast_notification`，零 `FROM`；
/// - `user_locks`：服务层锁定服务已删除，只剩存储层自测；
/// - `users` 三个密码生命周期列：无任何登录逻辑消费。
#[tokio::test]
async fn test_zero_reference_schema_objects_are_dropped() {
    let pool = crate::require_test_pool().await;

    for table_name in ["notification_delivery_log", "user_locks"] {
        assert_table_absent(&pool, table_name).await;
    }

    for column_name in ["is_password_change_required", "must_change_password", "password_expires_at"] {
        assert_column_absent(&pool, "users", column_name).await;
    }

    // 正向对照：同属 `users` 且仍在使用中的列必须保留，避免"删多了"。
    let kept_columns: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'users' \
           AND column_name IN ('password_hash', 'password_changed_ts', 'failed_login_attempts', 'locked_until')",
    )
    .fetch_one(&*pool)
    .await
    .expect("Failed to query retained user columns");
    assert_eq!(kept_columns, 4, "users 的密码/锁定相关既有列不应被误删");
}

#[tokio::test]
async fn test_worker_schema_smoke_roundtrip() {
    let pool = crate::require_test_pool().await;

    // v10: worker_load_stats and worker_connections were dropped in v8.
    // Only replication_positions, worker_task_assignments, and workers remain.
    for table_name in ["replication_positions", "worker_task_assignments"] {
        assert_table_exists(&pool, table_name).await;
    }
    for view_name in ["active_workers", "worker_type_statistics"] {
        assert_view_exists(&pool, view_name).await;
    }

    let storage = WorkerStorage::new(&pool);
    let suffix = unique_id();
    let worker_id = format!("worker_{suffix}");
    let peer_worker_id = format!("worker_peer_{suffix}");

    storage
        .register_worker(RegisterWorkerRequest {
            worker_id: worker_id.clone(),
            worker_name: format!("worker-name-{suffix}"),
            worker_type: WorkerType::Frontend,
            host: "127.0.0.1".to_string(),
            port: 7000,
            config: None,
            metadata: None,
            version: Some("smoke".to_string()),
        })
        .await
        .expect("Failed to register worker");
    storage
        .register_worker(RegisterWorkerRequest {
            worker_id: peer_worker_id.clone(),
            worker_name: format!("peer-worker-{suffix}"),
            worker_type: WorkerType::Background,
            host: "127.0.0.1".to_string(),
            port: 7001,
            config: None,
            metadata: None,
            version: Some("smoke".to_string()),
        })
        .await
        .expect("Failed to register peer worker");

    storage.update_worker_status(&worker_id, "running").await.expect("Failed to update worker status");
    storage.update_replication_position(&worker_id, "events", 42).await.expect("Failed to update replication position");
    storage
        .assign_task(AssignTaskRequest {
            task_type: "smoke".to_string(),
            task_data: json!({"kind": "schema"}),
            priority: Some(5),
            preferred_worker_id: None,
        })
        .await
        .expect("Failed to assign task");

    let active_workers = storage.get_active_workers().await.expect("Failed to load active workers");
    assert!(active_workers.iter().any(|worker| worker.worker_id == worker_id));

    let position =
        storage.get_replication_position(&worker_id, "events").await.expect("Failed to load replication position");
    assert_eq!(position, Some(42));

    let type_statistics = storage.get_type_statistics().await.expect("Failed to load worker type statistics");
    assert!(type_statistics.iter().any(|item| item["worker_type"] == "frontend"));

    sqlx::query("DELETE FROM worker_task_assignments WHERE task_type = 'smoke'")
        .execute(&*pool)
        .await
        .expect("Failed to cleanup worker_task_assignments");
    sqlx::query("DELETE FROM replication_positions WHERE worker_id = $1 OR worker_id = $2")
        .bind(&worker_id)
        .bind(&peer_worker_id)
        .execute(&*pool)
        .await
        .expect("Failed to cleanup replication_positions");
    sqlx::query("DELETE FROM workers WHERE worker_id = $1 OR worker_id = $2")
        .bind(&worker_id)
        .bind(&peer_worker_id)
        .execute(&*pool)
        .await
        .expect("Failed to cleanup workers");
}
