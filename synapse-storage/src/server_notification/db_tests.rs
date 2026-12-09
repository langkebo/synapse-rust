//! DB 集成测试（直连 TEST_DATABASE_URL 的 public schema，uuid 后缀 + 用例后清理）。
//! server_notifications 表无 FK 到 users；user_notification_status 有 FK 到
//! users(user_id) 与 server_notifications(id)（ON DELETE CASCADE），故 mark_* 类
//! 测试需先 ensure_test_user。

// reason: `db_tests` 模块：夹具与断言失败应当直接 panic，不是生产错误路径
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use std::sync::Arc;

/// 每个测试一个从迁移 baseline 克隆出来的独立 schema（返回 guard 与 pool）。
///
/// 2026-09-21：原先用 `connect_shared_test_pool()`（共享 `public`）。共享池的两个问题：
/// 测试结果取决于环境里 `public` 的残渣（本地 `public` 落后于迁移 baseline 时会直接
/// 42P01），且并行测试互相影响。按铁律 7 消除状态共享：per-test schema 由模板克隆，
/// 表一定存在、行数从 0 开始。
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<sqlx::PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

fn make_suffix() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn make_request(title: &str) -> CreateNotificationRequest {
    CreateNotificationRequest {
        title: title.to_string(),
        content: "Content".to_string(),
        notification_type: Some("info".to_string()),
        priority: Some(1),
        target_audience: Some("all".to_string()),
        target_user_ids: None,
        starts_at: None,
        expires_at: None,
        is_dismissable: Some(true),
        action_url: None,
        action_text: None,
        created_by: Some("@admin:test".to_string()),
    }
}

async fn ensure_test_user(pool: &sqlx::PgPool, user_id: &str) {
    let username = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or("testuser");
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, EXTRACT(EPOCH FROM NOW()) * 1000) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(username)
    .execute(pool)
    .await
    .expect("test fixture: insert must succeed — a swallowed error here surfaces later as an unrelated failure");
}

#[tokio::test]
async fn create_notification_then_get() {
    let (_isolated, pool) = test_pool().await;
    let storage = ServerNotificationStorage::new(&pool);
    let suffix = make_suffix();
    let title = format!("notif_{suffix}");

    let created = storage.create_notification(make_request(&title)).await.unwrap();
    assert_eq!(created.title, title);
    assert_eq!(created.notification_type, "info");
    assert_eq!(created.priority, 1);

    let fetched = storage.get_notification(created.id).await.unwrap().unwrap();
    assert_eq!(fetched.id, created.id);
    assert_eq!(fetched.content, "Content");

    let _ = sqlx::query("DELETE FROM server_notifications WHERE id = $1").bind(created.id).execute(pool.as_ref()).await;
}

#[tokio::test]
async fn get_notification_none_for_missing() {
    let (_isolated, pool) = test_pool().await;
    let storage = ServerNotificationStorage::new(&pool);
    assert!(storage.get_notification(i64::MAX).await.unwrap().is_none());
}

#[tokio::test]
async fn list_active_notifications_filters_expired() {
    let (_isolated, pool) = test_pool().await;
    let storage = ServerNotificationStorage::new(&pool);
    let suffix = make_suffix();

    // 一条未过期（expires_at 未来）→ 应出现；一条已过期（expires_at 过去）→ 应排除。
    let active = CreateNotificationRequest {
        title: format!("active_{suffix}"),
        expires_at: Some(synapse_common::current_timestamp_millis() + 3_600_000),
        ..make_request(&format!("active_{suffix}"))
    };
    let high = CreateNotificationRequest {
        title: format!("high_{suffix}"),
        priority: Some(10),
        expires_at: Some(synapse_common::current_timestamp_millis() + 3_600_000),
        ..make_request(&format!("high_{suffix}"))
    };
    let expired = CreateNotificationRequest {
        title: format!("expired_{suffix}"),
        expires_at: Some(1),
        ..make_request(&format!("expired_{suffix}"))
    };
    let a = storage.create_notification(active).await.unwrap();
    let h = storage.create_notification(high).await.unwrap();
    let e = storage.create_notification(expired).await.unwrap();

    let active_list = storage.list_active_notifications(100).await.unwrap();
    let titles: Vec<&str> = active_list.iter().map(|n| n.title.as_str()).collect();
    assert!(titles.contains(&a.title.as_str()));
    assert!(!titles.contains(&e.title.as_str()));

    // BE-24: limit 在 SQL 层生效，且按 priority DESC 取最高优先级的通知。
    let capped = storage.list_active_notifications(1).await.unwrap();
    assert_eq!(capped.len(), 1);
    assert_eq!(capped[0].id, h.id);

    let _ = sqlx::query("DELETE FROM server_notifications WHERE id = ANY($1)")
        .bind(&[a.id, h.id, e.id][..])
        .execute(pool.as_ref())
        .await;
}

#[tokio::test]
async fn update_notification_changes_fields() {
    let (_isolated, pool) = test_pool().await;
    let storage = ServerNotificationStorage::new(&pool);
    let suffix = make_suffix();

    let created = storage.create_notification(make_request(&format!("before_{suffix}"))).await.unwrap();
    let mut update = make_request(&format!("after_{suffix}"));
    update.priority = Some(9);
    let updated = storage.update_notification(created.id, update).await.unwrap();
    assert_eq!(updated.title, format!("after_{suffix}"));
    assert_eq!(updated.priority, 9);

    let _ = sqlx::query("DELETE FROM server_notifications WHERE id = $1").bind(created.id).execute(pool.as_ref()).await;
}

#[tokio::test]
async fn delete_notification_returns_true_then_get_none() {
    let (_isolated, pool) = test_pool().await;
    let storage = ServerNotificationStorage::new(&pool);
    let suffix = make_suffix();

    let created = storage.create_notification(make_request(&format!("del_{suffix}"))).await.unwrap();
    assert!(storage.delete_notification(created.id).await.unwrap());
    assert!(storage.get_notification(created.id).await.unwrap().is_none());
    // 二次删除返回 false。
    assert!(!storage.delete_notification(created.id).await.unwrap());
}

#[tokio::test]
async fn deactivate_notification_sets_disabled() {
    let (_isolated, pool) = test_pool().await;
    let storage = ServerNotificationStorage::new(&pool);
    let suffix = make_suffix();

    let created = storage.create_notification(make_request(&format!("deact_{suffix}"))).await.unwrap();
    assert!(storage.deactivate_notification(created.id).await.unwrap());
    let fetched = storage.get_notification(created.id).await.unwrap().unwrap();
    assert!(!fetched.is_enabled);
    // 二次 deactivate 返回 false（已 disabled）。
    assert!(!storage.deactivate_notification(created.id).await.unwrap());

    let _ = sqlx::query("DELETE FROM server_notifications WHERE id = $1").bind(created.id).execute(pool.as_ref()).await;
}

#[tokio::test]
async fn create_template_then_get() {
    let (_isolated, pool) = test_pool().await;
    let storage = ServerNotificationStorage::new(&pool);
    let suffix = make_suffix();
    let name = format!("tpl_{suffix}");

    let req = CreateTemplateRequest {
        name: name.clone(),
        title_template: "Hello {{name}}".to_string(),
        content_template: "Body".to_string(),
        notification_type: Some("info".to_string()),
        variables: Some(vec!["name".to_string()]),
    };
    let created = storage.create_template(req).await.unwrap();
    assert_eq!(created.name, name);

    let fetched = storage.get_template(&name).await.unwrap().unwrap();
    assert_eq!(fetched.title_template, "Hello {{name}}");

    let _ = sqlx::query("DELETE FROM notification_templates WHERE name = $1").bind(&name).execute(pool.as_ref()).await;
}

#[tokio::test]
async fn mark_as_read_creates_status() {
    let (_isolated, pool) = test_pool().await;
    let storage = ServerNotificationStorage::new(&pool);
    let suffix = make_suffix();
    let user_id = format!("@sn_read_{suffix}:test");
    ensure_test_user(pool.as_ref(), &user_id).await;

    let created = storage.create_notification(make_request(&format!("read_{suffix}"))).await.unwrap();
    assert!(storage.mark_as_read(&user_id, created.id).await.unwrap());

    let status = storage.get_or_create_status(&user_id, created.id).await.unwrap();
    assert!(status.is_read);

    let _ = sqlx::query("DELETE FROM server_notifications WHERE id = $1").bind(created.id).execute(pool.as_ref()).await;
    let _ = sqlx::query("DELETE FROM users WHERE user_id = $1").bind(&user_id).execute(pool.as_ref()).await;
}

#[tokio::test]
async fn mark_as_read_missing_notification_returns_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = ServerNotificationStorage::new(&pool);
    let suffix = make_suffix();
    let user_id = format!("@sn_missing_{suffix}:test");
    ensure_test_user(pool.as_ref(), &user_id).await;

    let err = storage.mark_as_read(&user_id, i64::MAX).await.unwrap_err();
    assert!(matches!(err.kind, synapse_common::ApiErrorKind::NotFound));

    let _ = sqlx::query("DELETE FROM users WHERE user_id = $1").bind(&user_id).execute(pool.as_ref()).await;
}

// ── delete_room_cascade ──────────────────────────────────────────
//
// Regression context: `delete_room_cascade` chained four
// `.execute(&self.pool).await.ok()` calls, discarding every child-row deletion
// failure, and only checked the final `DELETE FROM rooms`. A failure in the
// first four (permissions, constraint, timeout) was therefore invisible AND
// left orphaned `room_memberships` / `room_summaries` / `room_summary_members`
// / `events` rows behind while the function still returned `Ok(())`.
//
// The function also ran each statement on its own, so it was not atomic.
// It now propagates errors and runs inside a transaction.

#[tokio::test]
async fn delete_room_cascade_reports_success_only_when_rows_are_gone() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!snc_{suffix}:localhost");
    let storage = ServerNotificationStorage::new(&pool);

    // Seed a room plus one child row in a cascaded table.
    sqlx::query(
        "INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts)
         VALUES ($1, '1', false, '@test:localhost', EXTRACT(EPOCH FROM NOW()) * 1000)
         ON CONFLICT (room_id) DO NOTHING",
    )
    .bind(&room_id)
    .execute(&*pool)
    .await
    .expect("seed room");

    // `room_memberships` has no `created_ts`; the join timestamp column is
    // `joined_ts` (schema checked against `public`).
    // `room_memberships` has an FK to `users`, so the member must exist first.
    let user_id = format!("@snc_{suffix}:localhost");
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts)
         VALUES ($1, $2, EXTRACT(EPOCH FROM NOW()) * 1000)
         ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(&user_id)
    .bind(format!("snc_{suffix}"))
    .execute(&*pool)
    .await
    .expect("seed user");

    sqlx::query(
        "INSERT INTO room_memberships (room_id, user_id, membership, joined_ts)
         VALUES ($1, $2, 'join', EXTRACT(EPOCH FROM NOW()) * 1000)
         ON CONFLICT DO NOTHING",
    )
    .bind(&room_id)
    .bind(&user_id)
    .execute(&*pool)
    .await
    .expect("seed room_memberships");

    storage.delete_room_cascade(&room_id).await.expect("cascade must succeed");

    // If the cascade claims success, the room AND its children must be gone.
    for (table, col) in [("rooms", "room_id"), ("room_memberships", "room_id")] {
        let remaining: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table} WHERE {col} = $1")))
                .bind(&room_id)
                .fetch_one(&*pool)
                .await
                .expect("count query");
        assert_eq!(remaining, 0, "{table} 仍残留 {remaining} 行 —— cascade 声称成功却没有删干净");
    }

    // `delete_room_cascade` is room-scoped, so clean up the seeded user here to
    // keep the shared test database free of residue.
    let _ = sqlx::query("DELETE FROM users WHERE user_id = $1").bind(&user_id).execute(&*pool).await;
}
