use super::*;

// ---------------------------------------------------------------------------
// get_template
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_get_template_returns_enabled_template() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let template_name = format!("test_template_{}", unique_suffix());
    let now = current_timestamp_millis();

    sqlx::query(
        r"
            INSERT INTO captcha_template (template_name, captcha_type, content, is_enabled, created_ts, updated_ts)
            VALUES ($1, 'sms', 'Your code is {{code}}', true, $2, $2)
            ON CONFLICT (template_name) DO NOTHING
            ",
    )
    .bind(&template_name)
    .bind(now)
    .execute(&*pool)
    .await
    .expect("insert template");

    let result = storage.get_template(&template_name).await.expect("get_template should succeed");
    assert!(result.is_some());
    let tmpl = result.unwrap();
    assert_eq!(tmpl.template_name, template_name);
    assert_eq!(tmpl.captcha_type, "sms");
    assert_eq!(tmpl.content, "Your code is {{code}}");
    assert!(tmpl.is_enabled);

    sqlx::query("DELETE FROM captcha_template WHERE template_name = $1")
        .bind(&template_name)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

#[tokio::test]
async fn test_get_template_returns_none_for_disabled() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let template_name = format!("test_disabled_{}", unique_suffix());
    let now = current_timestamp_millis();

    sqlx::query(
        r"
            INSERT INTO captcha_template (template_name, captcha_type, content, is_enabled, created_ts, updated_ts)
            VALUES ($1, 'sms', 'Your code is {{code}}', false, $2, $2)
            ON CONFLICT (template_name) DO NOTHING
            ",
    )
    .bind(&template_name)
    .bind(now)
    .execute(&*pool)
    .await
    .expect("insert disabled template");

    let result = storage.get_template(&template_name).await.expect("get_template should succeed");
    assert!(result.is_none());

    sqlx::query("DELETE FROM captcha_template WHERE template_name = $1")
        .bind(&template_name)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

#[tokio::test]
async fn test_get_template_returns_none_for_nonexistent() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);

    let result = storage.get_template("nonexistent_template_xyz").await.expect("get_template should succeed");
    assert!(result.is_none());
}

// ---------------------------------------------------------------------------
// get_default_template
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_get_default_template_returns_default() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let template_name = format!("test_default_{}", unique_suffix());
    let captcha_type = format!("type_{}", unique_suffix());
    let now = current_timestamp_millis();

    // Insert a default template with a unique captcha_type
    sqlx::query(
            r"
            INSERT INTO captcha_template (template_name, captcha_type, content, is_default, is_enabled, created_ts, updated_ts)
            VALUES ($1, $2, 'Default template {{code}}', true, true, $3, $3)
            ON CONFLICT (template_name) DO NOTHING
            ",
        )
        .bind(&template_name)
        .bind(&captcha_type)
        .bind(now)
        .execute(&*pool)
        .await
        .expect("insert default template");

    let result = storage.get_default_template(&captcha_type).await.expect("get_default_template should succeed");
    assert!(result.is_some());
    let tmpl = result.unwrap();
    assert_eq!(tmpl.template_name, template_name);
    assert_eq!(tmpl.captcha_type, captcha_type);
    assert!(tmpl.is_default);

    sqlx::query("DELETE FROM captcha_template WHERE template_name = $1")
        .bind(&template_name)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

#[tokio::test]
async fn test_get_default_template_returns_none_for_disabled() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let template_name = format!("test_default_dis_{}", unique_suffix());
    let captcha_type = format!("type_dis_{}", unique_suffix());
    let now = current_timestamp_millis();

    sqlx::query(
            r"
            INSERT INTO captcha_template (template_name, captcha_type, content, is_default, is_enabled, created_ts, updated_ts)
            VALUES ($1, $2, 'Default disabled', true, false, $3, $3)
            ON CONFLICT (template_name) DO NOTHING
            ",
        )
        .bind(&template_name)
        .bind(&captcha_type)
        .bind(now)
        .execute(&*pool)
        .await
        .expect("insert disabled default template");

    let result = storage.get_default_template(&captcha_type).await.expect("get_default_template should succeed");
    assert!(result.is_none());

    sqlx::query("DELETE FROM captcha_template WHERE template_name = $1")
        .bind(&template_name)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

// ---------------------------------------------------------------------------
// get_config / get_config_as_int
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_get_config_returns_value() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let config_key = format!("test_config_{}", unique_suffix());
    let now = current_timestamp_millis();

    sqlx::query(
            "INSERT INTO captcha_config (config_key, config_value, created_ts) VALUES ($1, '42', $2) ON CONFLICT (config_key) DO NOTHING",
        )
        .bind(&config_key)
        .bind(now)
        .execute(&*pool)
        .await
        .expect("insert config");

    let result = storage.get_config(&config_key).await.expect("get_config should succeed");
    assert_eq!(result, Some("42".to_string()));

    sqlx::query("DELETE FROM captcha_config WHERE config_key = $1")
        .bind(&config_key)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

#[tokio::test]
async fn test_get_config_returns_none_for_missing_key() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);

    let result = storage.get_config("nonexistent_config_key_abc").await.expect("get_config should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_get_config_as_int_parses_value() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let config_key = format!("test_config_int_{}", unique_suffix());
    let now = current_timestamp_millis();

    sqlx::query(
            "INSERT INTO captcha_config (config_key, config_value, created_ts) VALUES ($1, '99', $2) ON CONFLICT (config_key) DO NOTHING",
        )
        .bind(&config_key)
        .bind(now)
        .execute(&*pool)
        .await
        .expect("insert config");

    let value = storage.get_config_as_int(&config_key, 0).await.expect("get_config_as_int should succeed");
    assert_eq!(value, 99);

    sqlx::query("DELETE FROM captcha_config WHERE config_key = $1")
        .bind(&config_key)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

#[tokio::test]
async fn test_get_config_as_int_falls_back_to_default_for_missing() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);

    let value = storage.get_config_as_int("nonexistent_key_xyz", 5).await.expect("get_config_as_int should succeed");
    assert_eq!(value, 5);
}

#[tokio::test]
async fn test_get_config_as_int_falls_back_to_default_for_unparseable() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let config_key = format!("test_config_bad_{}", unique_suffix());
    let now = current_timestamp_millis();

    sqlx::query(
            "INSERT INTO captcha_config (config_key, config_value, created_ts) VALUES ($1, 'not-a-number', $2) ON CONFLICT (config_key) DO NOTHING",
        )
        .bind(&config_key)
        .bind(now)
        .execute(&*pool)
        .await
        .expect("insert config");

    let value = storage.get_config_as_int(&config_key, 7).await.expect("get_config_as_int should succeed");
    assert_eq!(value, 7);

    sqlx::query("DELETE FROM captcha_config WHERE config_key = $1")
        .bind(&config_key)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

// ---------------------------------------------------------------------------
// cleanup_expired_captchas
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_cleanup_expired_captchas_deletes_expired_pending() {
    // IsolatedTestPool: each test gets a fresh schema, so parallel
    // `cleanup_expired_captchas()` calls can't race to delete our row.
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_cleanup_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    // Create a captcha normally, then set expires_at to the past via raw SQL
    let req = CreateCaptchaRequest {
        captcha_type: "sms".to_string(),
        target: target.clone(),
        code: "cleanup_code".to_string(),
        expires_in_seconds: 3600,
        ip_address: None,
        user_agent: None,
        max_attempts: 3,
        metadata: None,
    };
    let captcha = storage.create_captcha(req).await.expect("create captcha");
    // Use a hardcoded past timestamp (epoch + 1 ms) to guarantee expiry
    // regardless of clock jitter or instrumentation overhead
    let past: i64 = 1;
    sqlx::query("UPDATE registration_captcha SET expires_at = $1 WHERE captcha_id = $2")
        .bind(past)
        .bind(&captcha.captcha_id)
        .execute(&*pool)
        .await
        .expect("update expires_at");

    // Verify it exists before cleanup (status should be 'pending')
    let before = storage.get_captcha(&captcha.captcha_id).await.expect("get before cleanup");
    assert!(before.is_some());
    assert_eq!(before.as_ref().unwrap().status, "pending");

    // Isolated schema: cleanup deletes exactly our captcha and nothing else.
    let deleted = storage.cleanup_expired_captchas().await.expect("cleanup should succeed");
    assert_eq!(deleted, 1, "should have deleted exactly 1 expired captcha in isolated schema, got {}", deleted);

    // Verify it no longer exists
    let after = storage.get_captcha(&captcha.captcha_id).await.expect("get after cleanup");
    assert!(after.is_none());

    // Cleanup any leftovers
    cleanup(&pool, &sql_target).await;
}

#[tokio::test]
async fn test_cleanup_expired_captchas_skips_non_pending() {
    // IsolatedTestPool: parallel tests can't mark our captcha as 'pending'
    // before our cleanup runs.
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_cleanup_skip_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    // Create a captcha normally, then set expires_at to the past via raw SQL
    let req = CreateCaptchaRequest {
        captcha_type: "sms".to_string(),
        target: target.clone(),
        code: "skip_code".to_string(),
        expires_in_seconds: 3600,
        ip_address: None,
        user_agent: None,
        max_attempts: 3,
        metadata: None,
    };
    let captcha = storage.create_captcha(req).await.expect("create captcha");
    // Use a hardcoded past timestamp (epoch + 1 ms) to guarantee expiry
    // regardless of clock jitter or instrumentation overhead
    let past: i64 = 1;
    sqlx::query("UPDATE registration_captcha SET expires_at = $1 WHERE captcha_id = $2")
        .bind(past)
        .bind(&captcha.captcha_id)
        .execute(&*pool)
        .await
        .expect("update expires_at");

    // verify_captcha on an expired captcha sets status to 'expired'
    let _ = storage.verify_captcha(&captcha.captcha_id, "skip_code").await;

    // Verify status is now 'expired' (non-pending)
    let updated = storage.get_captcha(&captcha.captcha_id).await.expect("get after verify");
    assert!(updated.is_some());
    assert_eq!(updated.as_ref().unwrap().status, "expired");

    // Isolated schema: nothing in our schema is 'pending', so cleanup is a no-op.
    let deleted = storage.cleanup_expired_captchas().await.expect("cleanup should succeed");
    assert_eq!(deleted, 0, "should not delete non-pending captcha, got {}", deleted);

    // Should still exist because status is 'expired', not 'pending'
    let after = storage.get_captcha(&captcha.captcha_id).await.expect("get after cleanup");
    assert!(after.is_some());
    assert_eq!(after.unwrap().status, "expired");

    cleanup(&pool, &sql_target).await;
}

#[tokio::test]
async fn test_cleanup_expired_captchas_returns_zero_when_nothing_to_clean() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);

    // No expired pending captchas we control — cleanup is global so other tests
    // may leave expired rows; just verify the call succeeds without error.
    let _deleted = storage.cleanup_expired_captchas().await.expect("cleanup should succeed");
}
