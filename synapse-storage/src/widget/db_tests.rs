//! widget 存储层 DB 测试：共享夹具在本模块，用例按能力域拆子模块。

use super::*;

mod lifecycle;
mod permissions;
mod sessions;

async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

async fn ensure_test_user(pool: &PgPool, user_id: &str) {
    let now = current_timestamp_millis();
    let username = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or("testuser");
    sqlx::query(
        r#"INSERT INTO users (user_id, username, created_ts)
           VALUES ($1, $2, $3)
           ON CONFLICT (user_id) DO NOTHING"#,
    )
    .bind(user_id)
    .bind(username)
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test user");
}

async fn ensure_test_room(pool: &PgPool, room_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query(
        r#"INSERT INTO rooms (room_id, created_ts)
           VALUES ($1, $2)
           ON CONFLICT (room_id) DO NOTHING"#,
    )
    .bind(room_id)
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test room");
}

/// Create a throwaway room scoped to `tag` and return its id. Widgets are
/// room-scoped, so every fixture that creates one needs a real room row.
async fn ensure_widget_room(pool: &PgPool, tag: &str) -> String {
    let room_id = format!("!wroom_{tag}:test.com");
    ensure_test_room(pool, &room_id).await;
    room_id
}

/// Hard-delete a widget and everything that cascades from it
/// (widget_permissions, widget_sessions). Idempotent.
async fn cleanup_widget(pool: &PgPool, widget_id: &str) {
    sqlx::query("DELETE FROM widgets WHERE widget_id = $1")
        .bind(widget_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

/// Hard-delete a specific session. Idempotent.
async fn cleanup_session(pool: &PgPool, session_id: &str) {
    sqlx::query("DELETE FROM widget_sessions WHERE session_id = $1")
        .bind(session_id)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}
