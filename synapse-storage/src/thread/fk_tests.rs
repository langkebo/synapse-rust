//! STO-16：`thread_subscriptions` 外键与索引的真实 DB 往返用例。
//!
//! 与 `db_tests.rs` 分文件是为了避开文件行数棘轮（该文件已到基线）。
//! 用例全部跑在 `IsolatedTestPool`（真 baseline 克隆）上。

use synapse_common::current_timestamp_millis;

async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, std::sync::Arc<sqlx::PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

fn sqlstate(err: &sqlx::Error) -> Option<String> {
    err.as_database_error().and_then(|db| db.code()).map(|code| code.into_owned())
}

async fn insert_user(pool: &sqlx::PgPool, user_id: &str) {
    sqlx::query("INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3)")
        .bind(user_id)
        .bind(user_id.trim_start_matches('@').split(':').next().unwrap_or("fk_user"))
        .bind(current_timestamp_millis())
        .execute(pool)
        .await
        .expect("insert user");
}

async fn insert_room(pool: &sqlx::PgPool, room_id: &str, creator: &str) {
    sqlx::query(
        "INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts) VALUES ($1, '10', false, $2, $3)",
    )
    .bind(room_id)
    .bind(creator)
    .bind(current_timestamp_millis())
    .execute(pool)
    .await
    .expect("insert room");
}

async fn insert_subscription(pool: &sqlx::PgPool, room_id: &str, thread_id: &str, user_id: &str) -> sqlx::Result<()> {
    let now = current_timestamp_millis();
    sqlx::query(
        "INSERT INTO thread_subscriptions (room_id, thread_id, user_id, subscribed_ts, updated_ts) \
         VALUES ($1, $2, $3, $4, $4)",
    )
    .bind(room_id)
    .bind(thread_id)
    .bind(user_id)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

async fn subscription_count(pool: &sqlx::PgPool, room_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM thread_subscriptions WHERE room_id = $1")
        .bind(room_id)
        .fetch_one(pool)
        .await
        .expect("count subscriptions")
}

#[tokio::test]
async fn thread_subscription_rejects_unknown_room() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@sto16_room_{suffix}:localhost");

    insert_user(&pool, &user_id).await;

    let err = insert_subscription(&pool, &format!("!sto16_missing_{suffix}:localhost"), "thread-1", &user_id)
        .await
        .expect_err("subscription to a nonexistent room must be rejected");

    assert_eq!(sqlstate(&err).as_deref(), Some("23503"), "expected foreign_key_violation, got: {err}");
}

#[tokio::test]
async fn thread_subscription_rejects_unknown_user() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4();
    let owner = format!("@sto16_owner_{suffix}:localhost");
    let room_id = format!("!sto16_user_{suffix}:localhost");

    insert_user(&pool, &owner).await;
    insert_room(&pool, &room_id, &owner).await;

    let err = insert_subscription(&pool, &room_id, "thread-1", &format!("@sto16_missing_{suffix}:localhost"))
        .await
        .expect_err("subscription by a nonexistent user must be rejected");

    assert_eq!(sqlstate(&err).as_deref(), Some("23503"), "expected foreign_key_violation, got: {err}");
}

#[tokio::test]
async fn deleting_room_cascades_thread_subscriptions() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@sto16_roomdel_{suffix}:localhost");
    let room_id = format!("!sto16_roomdel_{suffix}:localhost");

    insert_user(&pool, &user_id).await;
    insert_room(&pool, &room_id, &user_id).await;
    insert_subscription(&pool, &room_id, "thread-1", &user_id).await.expect("insert subscription");

    assert_eq!(subscription_count(&pool, &room_id).await, 1);

    sqlx::query("DELETE FROM rooms WHERE room_id = $1").bind(&room_id).execute(&*pool).await.expect("delete room");

    assert_eq!(subscription_count(&pool, &room_id).await, 0, "subscriptions must cascade with the room");
}

#[tokio::test]
async fn deleting_user_cascades_thread_subscriptions_and_index_exists() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@sto16_userdel_{suffix}:localhost");
    let room_id = format!("!sto16_userdel_{suffix}:localhost");
    let thread_id = format!("thread-sto16-{suffix}");

    insert_user(&pool, &user_id).await;
    insert_room(&pool, &room_id, &user_id).await;
    insert_subscription(&pool, &room_id, &thread_id, &user_id).await.expect("insert subscription");

    let index_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_indexes WHERE schemaname = current_schema() \
         AND tablename = 'thread_subscriptions' AND indexname = 'idx_thread_subscriptions_user'",
    )
    .fetch_one(&*pool)
    .await
    .expect("query pg_indexes");
    assert_eq!(index_count, 1, "idx_thread_subscriptions_user must exist in the current schema");

    sqlx::query("DELETE FROM users WHERE user_id = $1").bind(&user_id).execute(&*pool).await.expect("delete user");

    assert_eq!(subscription_count(&pool, &room_id).await, 0, "subscriptions must cascade with the user");
}

#[tokio::test]
async fn valid_thread_subscription_round_trips() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@sto16_ok_{suffix}:localhost");
    let room_id = format!("!sto16_ok_{suffix}:localhost");

    insert_user(&pool, &user_id).await;
    insert_room(&pool, &room_id, &user_id).await;
    insert_subscription(&pool, &room_id, "thread-1", &user_id).await.expect("valid subscription must succeed");

    assert_eq!(subscription_count(&pool, &room_id).await, 1);
}
