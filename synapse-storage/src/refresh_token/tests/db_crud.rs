use super::*;

#[tokio::test]
async fn test_db_create_token_success() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;
    let request = make_create_request(suffix, &user_id, future_ts);

    let token = storage.create_token(request).await.expect("Failed to create token");

    assert!(token.id > 0);
    assert_eq!(token.token_hash, format!("hash_{suffix}"));
    assert_eq!(token.user_id, user_id);
    assert_eq!(token.device_id, Some(format!("device_{suffix}")));
    assert_eq!(token.scope, Some("openid".to_string()));
    assert!(!token.is_revoked);
    assert_eq!(token.use_count, 0);
    assert!(token.created_ts > 0);
    assert_eq!(token.expires_at, Some(future_ts));
}

#[tokio::test]
async fn test_db_get_token_found_and_missing() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;
    let request = make_create_request(suffix, &user_id, future_ts);

    let created = storage.create_token(request).await.expect("Failed to create token");

    let found = storage.get_token(&format!("hash_{suffix}")).await.expect("Failed to get token");
    assert!(found.is_some());
    let found = found.unwrap();
    assert_eq!(found.id, created.id);
    assert_eq!(found.token_hash, created.token_hash);

    let missing = storage.get_token("nonexistent_hash").await.expect("Failed to query missing token");
    assert!(missing.is_none());
}

#[tokio::test]
async fn test_db_get_token_by_id_found_and_missing() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;
    let request = make_create_request(suffix, &user_id, future_ts);

    let created = storage.create_token(request).await.expect("Failed to create token");

    let found = storage.get_token_by_id(created.id).await.expect("Failed to get token by id");
    assert!(found.is_some());
    assert_eq!(found.unwrap().token_hash, format!("hash_{suffix}"));

    let missing = storage.get_token_by_id(999_999).await.expect("Failed to query missing token");
    assert!(missing.is_none());
}

#[tokio::test]
async fn test_db_get_user_tokens_multiple() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;

    for i in 0..3u64 {
        let mut req = make_create_request(suffix * 10 + i, &user_id, future_ts);
        req.token_hash = format!("hash_{suffix}_{i}");
        storage.create_token(req).await.expect("Failed to create token");
    }

    let tokens = storage.get_user_tokens(&user_id).await.expect("Failed to get user tokens");
    assert_eq!(tokens.len(), 3);
    // ORDER BY created_ts DESC — all created within the same millisecond typically,
    // so just verify we got all three.
    for t in &tokens {
        assert_eq!(t.user_id, user_id);
    }
}

#[tokio::test]
async fn test_db_get_user_tokens_empty() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let tokens = storage.get_user_tokens("@nobody:localhost").await.expect("Failed to get user tokens");
    assert!(tokens.is_empty());
}

#[tokio::test]
async fn test_db_get_active_tokens_filters() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let now = current_timestamp_millis();
    let future_ts = now + 3_600_000;
    let past_ts = now - 3_600_000;

    // Active token (not revoked, future expiry)
    let mut req_active = make_create_request(suffix, &user_id, future_ts);
    req_active.token_hash = format!("active_{suffix}");
    storage.create_token(req_active).await.expect("Failed to create active token");

    // Revoked token
    let mut req_revoked = make_create_request(suffix + 1, &user_id, future_ts);
    req_revoked.token_hash = format!("revoked_{suffix}");
    let revoked_token = storage.create_token(req_revoked).await.expect("Failed to create revoked token");
    storage.revoke_token(&revoked_token.token_hash, "logout").await.expect("Failed to revoke");

    // Expired token
    let mut req_expired = make_create_request(suffix + 2, &user_id, past_ts);
    req_expired.token_hash = format!("expired_{suffix}");
    storage.create_token(req_expired).await.expect("Failed to create expired token");

    let active = storage.get_active_tokens(&user_id).await.expect("Failed to get active tokens");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].token_hash, format!("active_{suffix}"));
}

#[tokio::test]
async fn test_db_revoke_token() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;
    let request = make_create_request(suffix, &user_id, future_ts);

    let token = storage.create_token(request).await.expect("Failed to create token");
    assert!(!token.is_revoked);

    storage.revoke_token(&token.token_hash, "user_logout").await.expect("Failed to revoke token");

    let after = storage.get_token(&token.token_hash).await.expect("Failed to get token").unwrap();
    assert!(after.is_revoked);
    assert_eq!(after.revoked_reason.as_deref(), Some("user_logout"));
}

#[tokio::test]
async fn test_db_revoke_token_cas() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;
    let request = make_create_request(suffix, &user_id, future_ts);

    let token = storage.create_token(request).await.expect("Failed to create token");

    // First CAS revoke on active token should succeed
    let first = storage.revoke_token_cas(&token.token_hash, "revoke_1").await.expect("Failed CAS revoke");
    assert!(first);

    // Second CAS revoke on already-revoked token should fail
    let second = storage.revoke_token_cas(&token.token_hash, "revoke_2").await.expect("Failed CAS revoke");
    assert!(!second);

    // CAS revoke on non-existent token should fail
    let missing = storage.revoke_token_cas("nonexistent", "revoke_3").await.expect("Failed CAS revoke");
    assert!(!missing);
}

#[tokio::test]
async fn test_db_revoke_token_by_id() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;
    let request = make_create_request(suffix, &user_id, future_ts);

    let token = storage.create_token(request).await.expect("Failed to create token");
    storage.revoke_token_by_id(token.id, "breach").await.expect("Failed to revoke by id");

    let after = storage.get_token_by_id(token.id).await.expect("Failed to get token").unwrap();
    assert!(after.is_revoked);
    assert_eq!(after.revoked_reason.as_deref(), Some("breach"));
}

#[tokio::test]
async fn test_db_revoke_all_user_tokens() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;

    for i in 0..3u64 {
        let mut req = make_create_request(suffix * 10 + i, &user_id, future_ts);
        req.token_hash = format!("hash_{suffix}_{i}");
        storage.create_token(req).await.expect("Failed to create token");
    }

    let count = storage.revoke_all_user_tokens(&user_id, "global_logout").await.expect("Failed to revoke all");
    assert_eq!(count, 3);

    // Second call should revoke 0 (already revoked)
    let count2 = storage.revoke_all_user_tokens(&user_id, "global_logout").await.expect("Failed to revoke all");
    assert_eq!(count2, 0);
}

#[tokio::test]
async fn test_db_revoke_all_user_tokens_except_device() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;

    // Create tokens on two different devices
    for device in ["keep_device", "revoke_device"] {
        for i in 0..2u64 {
            let mut req = make_create_request(suffix * 10 + i, &user_id, future_ts);
            req.token_hash = format!("hash_{suffix}_{device}_{i}");
            req.device_id = Some(device.to_string());
            storage.create_token(req).await.expect("Failed to create token");
        }
    }

    let count = storage
        .revoke_all_user_tokens_except_device(&user_id, "keep_device", "remote_wipe")
        .await
        .expect("Failed to revoke except device");
    assert_eq!(count, 2);

    // Verify kept device tokens are still active
    let active = storage.get_active_tokens(&user_id).await.expect("Failed to get active tokens");
    assert_eq!(active.len(), 2);
    for t in &active {
        assert_eq!(t.device_id.as_deref(), Some("keep_device"));
    }
}

#[tokio::test]
async fn test_db_revoke_device_tokens() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;

    for device in ["device_a", "device_b"] {
        let mut req = make_create_request(suffix, &user_id, future_ts);
        req.token_hash = format!("hash_{suffix}_{device}");
        req.device_id = Some(device.to_string());
        storage.create_token(req).await.expect("Failed to create token");
    }

    let count = storage
        .revoke_device_tokens(&user_id, "device_a", "single_logout")
        .await
        .expect("Failed to revoke device tokens");
    assert_eq!(count, 1);

    let active = storage.get_active_tokens(&user_id).await.expect("Failed to get active tokens");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].device_id.as_deref(), Some("device_b"));
}

#[tokio::test]
async fn test_db_update_token_usage() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;
    let request = make_create_request(suffix, &user_id, future_ts);

    let token = storage.create_token(request).await.expect("Failed to create token");
    assert_eq!(token.use_count, 0);
    assert!(token.last_used_ts.is_none());

    storage.update_token_usage(&token.token_hash, "new_access_1").await.expect("Failed to update usage");
    storage.update_token_usage(&token.token_hash, "new_access_2").await.expect("Failed to update usage");

    let after = storage.get_token(&token.token_hash).await.expect("Failed to get token").unwrap();
    assert_eq!(after.use_count, 2);
    assert!(after.last_used_ts.is_some());
    assert_eq!(after.access_token_id.as_deref(), Some("new_access_2"));
}

#[tokio::test]
async fn test_db_record_usage_and_history() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let future_ts = current_timestamp_millis() + 3_600_000;
    let request = make_create_request(suffix, &user_id, future_ts);

    let token = storage.create_token(request).await.expect("Failed to create token");

    let success_req = RecordUsageRequest::new(token.id, &user_id, "new_at_1", true)
        .old_access_token_id("old_at_1")
        .ip_address("10.0.0.1")
        .user_agent("Agent/1.0");
    storage.record_usage(&success_req).await.expect("Failed to record success usage");

    let fail_req = RecordUsageRequest::new(token.id, &user_id, "new_at_2", false).error_message("invalid_token");
    storage.record_usage(&fail_req).await.expect("Failed to record failure usage");

    let history = storage.get_usage_history(&user_id, 10).await.expect("Failed to get usage history");
    assert_eq!(history.len(), 2);
    // ORDER BY used_ts DESC — most recent first
    assert!(!history[0].is_success);
    assert_eq!(history[0].error_message.as_deref(), Some("invalid_token"));
    assert!(history[1].is_success);
}
