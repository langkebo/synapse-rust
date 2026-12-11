use super::*;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use uuid::Uuid;

/// Each test gets a fresh isolated schema (v11 baseline), so parallel
/// tests can't pollute each other. This is required because
/// `test_verify_captcha_expired_returns_false` inserts an *expired pending*
/// row, while `cleanup_expired_captchas` deletes *all* expired pending rows
/// in its schema — running both against the shared `public` schema makes
/// either test racy (the cleanup can delete the other test's row).
///
/// Returns the `IsolatedTestPool` *and* the pool so callers can hold the
/// guard alive for the whole test — dropping it early spawns a background
/// `DROP SCHEMA` that can race with in-flight queries.
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

fn unique_suffix() -> String {
    Uuid::new_v4().to_string()
}

/// 删除本测试写入的 captcha 行；夹具失败必须让用例失败，而不是以无关错误冒出来。
async fn cleanup(pool: &PgPool, target: &str) {
    sqlx::query("DELETE FROM registration_captcha WHERE target = $1")
        .bind(target)
        .execute(pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

fn make_request(target: &str, code: &str) -> CreateCaptchaRequest {
    CreateCaptchaRequest {
        captcha_type: "sms".to_string(),
        target: target.to_string(),
        code: code.to_string(),
        expires_in_seconds: 3600,
        ip_address: Some("127.0.0.1".to_string()),
        user_agent: Some("test-agent/1.0".to_string()),
        max_attempts: 3,
        metadata: Some(serde_json::json!({"source": "db_test"})),
    }
}

// ---------------------------------------------------------------------------
// create_captcha
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_create_captcha_returns_valid_record() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_create_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let req = make_request(&target, "123456");
    let captcha = storage.create_captcha(req).await.expect("create should succeed");

    assert!(!captcha.captcha_id.is_empty());
    assert_eq!(captcha.captcha_type, "sms");
    assert_eq!(captcha.target, target);
    assert_ne!(captcha.code, "123456", "code must not be stored in plaintext");
    assert!(synapse_common::crypto::verify_token_hash("123456", &captcha.code));
    assert_eq!(captcha.status, "pending");
    assert!(captcha.created_ts > 0);
    assert!(captcha.expires_at > captcha.created_ts);
    assert_eq!(captcha.attempt_count, 0);
    assert_eq!(captcha.max_attempts, 3);
    assert_eq!(captcha.ip_address.as_deref(), Some("127.0.0.1"));
    assert_eq!(captcha.user_agent.as_deref(), Some("test-agent/1.0"));

    // Cleanup
    cleanup(&pool, &sql_target).await;
}

#[tokio::test]
async fn test_create_captcha_with_minimal_fields() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_minimal_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let req = CreateCaptchaRequest {
        captcha_type: "email".to_string(),
        target: target.clone(),
        code: "mincode".to_string(),
        expires_in_seconds: 600,
        ip_address: None,
        user_agent: None,
        max_attempts: 5,
        metadata: None,
    };
    let captcha = storage.create_captcha(req).await.expect("create should succeed");

    assert_eq!(captcha.captcha_type, "email");
    assert_eq!(captcha.target, target);
    assert!(captcha.ip_address.is_none());
    assert!(captcha.user_agent.is_none());
    assert_eq!(captcha.max_attempts, 5);
    assert_eq!(captcha.metadata, serde_json::json!({}));

    cleanup(&pool, &sql_target).await;
}

// ---------------------------------------------------------------------------
// get_captcha
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_get_captcha_finds_created() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_get_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let created = storage.create_captcha(make_request(&target, "abcd")).await.expect("create");

    let found = storage.get_captcha(&created.captcha_id).await.expect("get should succeed");
    assert!(found.is_some());
    let found = found.unwrap();
    assert_eq!(found.captcha_id, created.captcha_id);
    assert_ne!(found.code, "abcd", "code must not be stored in plaintext");
    assert!(synapse_common::crypto::verify_token_hash("abcd", &found.code));

    cleanup(&pool, &sql_target).await;
}

#[tokio::test]
async fn test_get_captcha_returns_none_for_nonexistent() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);

    let result = storage.get_captcha("nonexistent-captcha-id").await.expect("get should succeed");
    assert!(result.is_none());
}

// ---------------------------------------------------------------------------
// get_latest_captcha
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_get_latest_captcha_returns_pending() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_latest_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    // Create two captchas; get_latest should return the most recent pending one
    let _a = storage.create_captcha(make_request(&target, "aaaaa")).await.expect("create a");
    let b = storage.create_captcha(make_request(&target, "bbbbb")).await.expect("create b");

    let latest = storage.get_latest_captcha(&target, "sms").await.expect("get_latest should succeed");
    assert!(latest.is_some());
    let latest = latest.unwrap();
    assert_eq!(latest.captcha_id, b.captcha_id);
    assert!(synapse_common::crypto::verify_token_hash("bbbbb", &latest.code));
    assert_eq!(latest.status, "pending");

    cleanup(&pool, &sql_target).await;
}

#[tokio::test]
async fn test_get_latest_captcha_skips_used_captcha() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_latest_used_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let first = storage.create_captcha(make_request(&target, "first1")).await.expect("create first");
    // Invalidate the first captcha so it is no longer pending
    storage.invalidate_captcha(&first.captcha_id).await.expect("invalidate");

    let second = storage.create_captcha(make_request(&target, "second")).await.expect("create second");

    let latest = storage.get_latest_captcha(&target, "sms").await.expect("get_latest should succeed");
    assert!(latest.is_some());
    let latest = latest.unwrap();
    // Should return the second (still pending), not the first (used)
    assert_eq!(latest.captcha_id, second.captcha_id);
    assert!(synapse_common::crypto::verify_token_hash("second", &latest.code));

    cleanup(&pool, &sql_target).await;
}

#[tokio::test]
async fn test_get_latest_captcha_returns_none_for_no_match() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_latest_none_{}@example.com", unique_suffix());

    // No captcha for this target/type
    let result = storage.get_latest_captcha(&target, "sms").await.expect("get_latest should succeed");
    assert!(result.is_none());
}

mod send_log;
mod template_config;
mod verify;
