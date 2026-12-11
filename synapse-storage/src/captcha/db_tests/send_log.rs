use super::*;

// ---------------------------------------------------------------------------
// create_send_log
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_create_send_log_returns_valid_record() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_sendlog_{}@example.com", unique_suffix());
    let sql_target = target.clone();
    let captcha_id = Uuid::new_v4().to_string();

    let req = CreateSendLogRequest {
        captcha_id: Some(captcha_id.clone()),
        captcha_type: "sms".to_string(),
        target: target.clone(),
        ip_address: Some("10.0.0.1".to_string()),
        user_agent: Some("log-agent/2.0".to_string()),
        is_success: true,
        error_message: None,
        provider: Some("aws-sns".to_string()),
        provider_response: Some("{\"messageId\":\"abc\"}".to_string()),
    };
    let log = storage.create_send_log(req).await.expect("create_send_log should succeed");

    assert!(log.id > 0);
    assert_eq!(log.captcha_id.as_deref(), Some(captcha_id.as_str()));
    assert_eq!(log.captcha_type, "sms");
    assert_eq!(log.target, target);
    assert!(log.sent_ts > 0);
    assert_eq!(log.ip_address.as_deref(), Some("10.0.0.1"));
    assert_eq!(log.user_agent.as_deref(), Some("log-agent/2.0"));
    assert_eq!(log.is_success, Some(true));
    assert!(log.error_message.is_none());
    assert_eq!(log.provider.as_deref(), Some("aws-sns"));

    sqlx::query("DELETE FROM captcha_send_log WHERE target = $1")
        .bind(&sql_target)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

#[tokio::test]
async fn test_create_send_log_with_failure() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_sendlog_fail_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let req = CreateSendLogRequest {
        captcha_id: None,
        captcha_type: "email".to_string(),
        target: target.clone(),
        ip_address: None,
        user_agent: None,
        is_success: false,
        error_message: Some("SMTP connection refused".to_string()),
        provider: None,
        provider_response: None,
    };
    let log = storage.create_send_log(req).await.expect("create_send_log should succeed");

    assert_eq!(log.is_success, Some(false));
    assert_eq!(log.error_message.as_deref(), Some("SMTP connection refused"));
    assert!(log.captcha_id.is_none());

    sqlx::query("DELETE FROM captcha_send_log WHERE target = $1")
        .bind(&sql_target)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

// ---------------------------------------------------------------------------
// check_rate_limit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_check_rate_limit_within_limit_returns_true() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_ratelimit_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    // Create one send log
    let _log = storage
        .create_send_log(CreateSendLogRequest {
            captcha_id: None,
            captcha_type: "sms".to_string(),
            target: target.clone(),
            ip_address: None,
            user_agent: None,
            is_success: true,
            error_message: None,
            provider: None,
            provider_response: None,
        })
        .await
        .expect("create send log");

    // 1 log < max_per_hour=2 -> allowed
    let within = storage.check_rate_limit(&target, "sms", 2).await.expect("check rate limit");
    assert!(within);

    sqlx::query("DELETE FROM captcha_send_log WHERE target = $1")
        .bind(&sql_target)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

#[tokio::test]
async fn test_check_rate_limit_exceeded_returns_false() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_ratelimit_ex_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    // Create one send log
    let _log = storage
        .create_send_log(CreateSendLogRequest {
            captcha_id: None,
            captcha_type: "sms".to_string(),
            target: target.clone(),
            ip_address: None,
            user_agent: None,
            is_success: true,
            error_message: None,
            provider: None,
            provider_response: None,
        })
        .await
        .expect("create send log");

    // 1 log >= max_per_hour=1 -> blocked
    let within = storage.check_rate_limit(&target, "sms", 1).await.expect("check rate limit");
    assert!(!within);

    sqlx::query("DELETE FROM captcha_send_log WHERE target = $1")
        .bind(&sql_target)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

#[tokio::test]
async fn test_check_rate_limit_no_logs_returns_true() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_ratelimit_none_{}@example.com", unique_suffix());

    // No send logs at all -> always allowed
    let within = storage.check_rate_limit(&target, "sms", 1).await.expect("check rate limit");
    assert!(within);
}

// ---------------------------------------------------------------------------
// check_ip_rate_limit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_check_ip_rate_limit_within_limit_returns_true() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_iprl_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let _log = storage
        .create_send_log(CreateSendLogRequest {
            captcha_id: None,
            captcha_type: "sms".to_string(),
            target: target.clone(),
            ip_address: Some("192.168.50.1".to_string()),
            user_agent: None,
            is_success: true,
            error_message: None,
            provider: None,
            provider_response: None,
        })
        .await
        .expect("create send log");

    // 1 log for IP < max_per_hour=2 -> allowed
    let within = storage.check_ip_rate_limit("192.168.50.1", 2).await.expect("check IP rate limit");
    assert!(within);

    sqlx::query("DELETE FROM captcha_send_log WHERE target = $1")
        .bind(&sql_target)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}

#[tokio::test]
async fn test_check_ip_rate_limit_exceeded_returns_false() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_iprl_ex_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let _log = storage
        .create_send_log(CreateSendLogRequest {
            captcha_id: None,
            captcha_type: "sms".to_string(),
            target: target.clone(),
            ip_address: Some("10.10.10.10".to_string()),
            user_agent: None,
            is_success: true,
            error_message: None,
            provider: None,
            provider_response: None,
        })
        .await
        .expect("create send log");

    // 1 log for IP >= max_per_hour=1 -> blocked
    let within = storage.check_ip_rate_limit("10.10.10.10", 1).await.expect("check IP rate limit");
    assert!(!within);

    sqlx::query("DELETE FROM captcha_send_log WHERE target = $1")
        .bind(&sql_target)
        .execute(&*pool)
        .await
        .expect("test fixture: delete must succeed — a swallowed error here surfaces later as an unrelated failure");
}
