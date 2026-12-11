use super::*;

// ---------------------------------------------------------------------------
// verify_captcha
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_verify_captcha_correct_code_returns_true() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_verify_ok_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let captcha = storage.create_captcha(make_request(&target, "correct")).await.expect("create");

    let result = storage.verify_captcha(&captcha.captcha_id, "correct").await.expect("verify should succeed");
    assert!(result);

    // Verify status changed to verified
    let updated = storage.get_captcha(&captcha.captcha_id).await.expect("get after verify");
    assert!(updated.is_some());
    let updated = updated.unwrap();
    assert_eq!(updated.status, "verified");
    assert!(updated.verified_ts.is_some());
    assert!(updated.used_ts.is_some());

    cleanup(&pool, &sql_target).await;
}

#[tokio::test]
async fn test_verify_captcha_wrong_code_returns_false() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_verify_wrong_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let captcha = storage.create_captcha(make_request(&target, "realcode")).await.expect("create");

    let result = storage.verify_captcha(&captcha.captcha_id, "wrong").await.expect("verify should succeed");
    assert!(!result);

    // Status still pending, attempt_count incremented
    let updated = storage.get_captcha(&captcha.captcha_id).await.expect("get after verify");
    assert!(updated.is_some());
    let updated = updated.unwrap();
    assert_eq!(updated.status, "pending");
    assert_eq!(updated.attempt_count, 1);

    cleanup(&pool, &sql_target).await;
}

#[tokio::test]
async fn test_verify_captcha_not_found_returns_error() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);

    let result = storage.verify_captcha("nonexistent-id", "anycode").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_verify_captcha_expired_returns_false() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_verify_expired_{}@example.com", unique_suffix());
    let sql_target = target.clone();
    let now = current_timestamp_millis();
    let captcha_id = Uuid::new_v4().to_string();

    // Direct INSERT with an already-expired captcha (status=pending, expires_at in the past)
    sqlx::query(
            r"
            INSERT INTO registration_captcha (
                captcha_id, captcha_type, target, code, created_ts, expires_at,
                ip_address, user_agent, max_attempts, metadata
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            ",
        )
        .bind(&captcha_id)
        .bind("sms")
        .bind(&target)
        .bind("expcode")
        .bind(now - 60000)
        .bind(now - 1000) // expired 1 second ago
        .bind(Option::<String>::None)
        .bind(Option::<String>::None)
        .bind(3i32)
        .bind(serde_json::json!({}))
        .execute(&*pool)
        .await
        .expect("insert expired captcha");

    let result = storage.verify_captcha(&captcha_id, "expcode").await.expect("verify should succeed");
    assert!(!result);

    // Status should have been set to 'expired'
    let updated = storage.get_captcha(&captcha_id).await.expect("get after verify");
    assert!(updated.is_some());
    assert_eq!(updated.unwrap().status, "expired");

    cleanup(&pool, &sql_target).await;
}

#[tokio::test]
async fn test_verify_captcha_exhausted_attempts_returns_false() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_verify_exhausted_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    // max_attempts = 1 so that one wrong attempt exhausts it
    let req = CreateCaptchaRequest {
        captcha_type: "sms".to_string(),
        target: target.clone(),
        code: "realcode".to_string(),
        expires_in_seconds: 3600,
        ip_address: None,
        user_agent: None,
        max_attempts: 1,
        metadata: None,
    };
    let captcha = storage.create_captcha(req).await.expect("create");

    // First wrong attempt: attempt_count 0 -> 1, wrong code returns false
    let r1 = storage.verify_captcha(&captcha.captcha_id, "wrong1").await.expect("first verify");
    assert!(!r1);

    // Second attempt: attempt_count is now 1 which >= max_attempts (1), so exhausted
    let r2 = storage.verify_captcha(&captcha.captcha_id, "realcode").await.expect("second verify");
    assert!(!r2);

    // Status should be 'exhausted'
    let updated = storage.get_captcha(&captcha.captcha_id).await.expect("get after exhaust");
    assert!(updated.is_some());
    assert_eq!(updated.unwrap().status, "exhausted");

    cleanup(&pool, &sql_target).await;
}

/// 并发错误尝试不得突破 `max_attempts`：占用次数的自增必须与状态/过期/次数
/// 条件在同一条 UPDATE 里求值，否则每个请求都读到旧计数后再各自 +1。
#[tokio::test]
async fn test_verify_captcha_concurrent_attempts_stop_at_max_attempts() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_verify_race_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let req = CreateCaptchaRequest {
        captcha_type: "sms".to_string(),
        target: target.clone(),
        code: "realcode".to_string(),
        expires_in_seconds: 3600,
        ip_address: None,
        user_agent: None,
        max_attempts: 3,
        metadata: None,
    };
    let captcha = storage.create_captcha(req).await.expect("create");

    let mut tasks = Vec::new();
    for _ in 0..5 {
        let storage = storage.clone();
        let captcha_id = captcha.captcha_id.clone();
        tasks.push(tokio::spawn(async move { storage.verify_captcha(&captcha_id, "wrong").await }));
    }
    for task in tasks {
        assert!(!task.await.expect("task must not panic").expect("verify should succeed"));
    }

    let updated = storage.get_captcha(&captcha.captcha_id).await.expect("get after race").unwrap();
    assert_eq!(updated.attempt_count, 3, "attempt_count must stop at max_attempts");
    assert_eq!(updated.status, "exhausted");

    cleanup(&pool, &sql_target).await;
}

// ---------------------------------------------------------------------------
// invalidate_captcha
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_invalidate_captcha_sets_status_used() {
    let (_iso, pool) = test_pool().await;
    let storage = CaptchaStorage::new(&pool);
    let target = format!("test_invalidate_{}@example.com", unique_suffix());
    let sql_target = target.clone();

    let captcha = storage.create_captcha(make_request(&target, "invcode")).await.expect("create");

    storage.invalidate_captcha(&captcha.captcha_id).await.expect("invalidate should succeed");

    let updated = storage.get_captcha(&captcha.captcha_id).await.expect("get after invalidate");
    assert!(updated.is_some());
    let updated = updated.unwrap();
    assert_eq!(updated.status, "used");
    assert!(updated.used_ts.is_some());

    cleanup(&pool, &sql_target).await;
}
