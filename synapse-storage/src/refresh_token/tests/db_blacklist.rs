use super::*;

#[tokio::test]
async fn test_db_add_to_blacklist_and_check() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let future_ts = current_timestamp_millis() + 3_600_000;

    storage
        .add_to_blacklist("bl_hash_1", "refresh", "@user:localhost", future_ts, Some("compromised"))
        .await
        .expect("Failed to add to blacklist");

    let is_blacklisted = storage.is_blacklisted("bl_hash_1").await.expect("Failed to check blacklist");
    assert!(is_blacklisted);

    let not_listed = storage.is_blacklisted("not_blacklisted").await.expect("Failed to check blacklist");
    assert!(!not_listed);
}

#[tokio::test]
async fn test_db_is_blacklisted_expired_entry() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let past_ts = current_timestamp_millis() - 3_600_000;

    storage
        .add_to_blacklist("expired_bl", "refresh", "@user:localhost", past_ts, Some("old"))
        .await
        .expect("Failed to add expired entry");

    let is_blacklisted = storage.is_blacklisted("expired_bl").await.expect("Failed to check blacklist");
    assert!(!is_blacklisted);
}

#[tokio::test]
async fn test_db_add_to_blacklist_idempotent() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let future_ts = current_timestamp_millis() + 3_600_000;

    storage
        .add_to_blacklist("dup_hash", "refresh", "@user:localhost", future_ts, Some("first"))
        .await
        .expect("Failed first insert");
    // ON CONFLICT DO NOTHING — second insert should not error
    storage
        .add_to_blacklist("dup_hash", "refresh", "@user:localhost", future_ts, Some("second"))
        .await
        .expect("Failed second insert");

    let is_blacklisted = storage.is_blacklisted("dup_hash").await.expect("Failed to check blacklist");
    assert!(is_blacklisted);
}

#[tokio::test]
async fn test_db_cleanup_expired_tokens() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let suffix = rt_unique_suffix();
    let user_id = format!("@user_{suffix}:localhost");
    let now = current_timestamp_millis();
    let past_ts = now - 3_600_000;
    let future_ts = now + 3_600_000;

    // Expired + not revoked → should be deleted
    let mut req_expired = make_create_request(suffix, &user_id, past_ts);
    req_expired.token_hash = format!("expired_{suffix}");
    storage.create_token(req_expired).await.expect("Failed to create expired token");

    // Expired + revoked → should NOT be deleted (query has AND is_revoked = FALSE)
    let mut req_revoked = make_create_request(suffix + 1, &user_id, past_ts);
    req_revoked.token_hash = format!("revoked_expired_{suffix}");
    let revoked_token = storage.create_token(req_revoked).await.expect("Failed to create revoked token");
    storage.revoke_token(&revoked_token.token_hash, "revoke").await.expect("Failed to revoke");

    // Active → should NOT be deleted
    let mut req_active = make_create_request(suffix + 2, &user_id, future_ts);
    req_active.token_hash = format!("active_{suffix}");
    storage.create_token(req_active).await.expect("Failed to create active token");

    let deleted = storage.cleanup_expired_tokens().await.expect("Failed to cleanup");
    assert_eq!(deleted, 1);

    let remaining = storage.get_user_tokens(&user_id).await.expect("Failed to get tokens");
    assert_eq!(remaining.len(), 2);
}

#[tokio::test]
async fn test_db_cleanup_blacklist() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let now = current_timestamp_millis();
    let past_ts = now - 3_600_000;
    let future_ts = now + 3_600_000;

    storage
        .add_to_blacklist("expired_entry", "refresh", "@u:localhost", past_ts, Some("old"))
        .await
        .expect("Failed to add expired");
    storage
        .add_to_blacklist("active_entry", "refresh", "@u:localhost", future_ts, Some("active"))
        .await
        .expect("Failed to add active");

    let deleted = storage.cleanup_blacklist().await.expect("Failed to cleanup blacklist");
    assert_eq!(deleted, 1);

    assert!(!storage.is_blacklisted("expired_entry").await.expect("Failed to check"));
    assert!(storage.is_blacklisted("active_entry").await.expect("Failed to check"));
}

#[tokio::test]
async fn test_db_get_user_stats() {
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

    // Active token with use_count 5
    let mut req_active = make_create_request(suffix, &user_id, future_ts);
    req_active.token_hash = format!("active_{suffix}");
    let active = storage.create_token(req_active).await.expect("Failed to create active");
    storage.update_token_usage(&active.token_hash, "at_1").await.expect("Failed to update");
    for _ in 0..4 {
        storage.update_token_usage(&active.token_hash, "at_1").await.expect("Failed to update");
    }

    // Revoked token
    let mut req_revoked = make_create_request(suffix + 1, &user_id, future_ts);
    req_revoked.token_hash = format!("revoked_{suffix}");
    let revoked = storage.create_token(req_revoked).await.expect("Failed to create revoked");
    storage.revoke_token(&revoked.token_hash, "logout").await.expect("Failed to revoke");
    storage.update_token_usage(&revoked.token_hash, "at_2").await.expect("Failed to update");
    for _ in 0..2 {
        storage.update_token_usage(&revoked.token_hash, "at_2").await.expect("Failed to update");
    }

    // Expired token
    let mut req_expired = make_create_request(suffix + 2, &user_id, past_ts);
    req_expired.token_hash = format!("expired_{suffix}");
    let expired = storage.create_token(req_expired).await.expect("Failed to create expired");
    storage.update_token_usage(&expired.token_hash, "at_3").await.expect("Failed to update");
    storage.update_token_usage(&expired.token_hash, "at_3").await.expect("Failed to update");

    let stats = storage.get_user_stats(&user_id).await.expect("Failed to get stats").expect("Stats should exist");
    assert_eq!(stats.user_id, user_id);
    assert_eq!(stats.total_tokens, 3);
    assert_eq!(stats.active_tokens, 1);
    assert_eq!(stats.revoked_tokens, 1);
    assert_eq!(stats.expired_tokens, 1);
    // update_token_usage is unconditional: 5 (active) + 3 (revoked) + 2 (expired) = 10
    assert_eq!(stats.total_uses, 10);
}

#[tokio::test]
async fn test_db_get_user_stats_no_tokens() {
    let pool = match get_rt_test_pool().await {
        Some(p) => p,
        None => return,
    };
    setup_refresh_token_db(&pool).await;

    let storage = RefreshTokenStorage::new(&pool);
    let stats = storage.get_user_stats("@nobody:localhost").await.expect("Failed to get stats");
    assert!(stats.is_none());
}

#[tokio::test]
async fn test_db_delete_token() {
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
    storage.delete_token(&token.token_hash).await.expect("Failed to delete token");

    let after = storage.get_token(&token.token_hash).await.expect("Failed to get token");
    assert!(after.is_none());

    // Deleting non-existent token should not error
    storage.delete_token("nonexistent").await.expect("Deleting nonexistent should not error");
}

#[tokio::test]
async fn test_db_delete_user_tokens() {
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

    let count = storage.delete_user_tokens(&user_id).await.expect("Failed to delete user tokens");
    assert_eq!(count, 3);

    let tokens = storage.get_user_tokens(&user_id).await.expect("Failed to get tokens");
    assert!(tokens.is_empty());
}

#[tokio::test]
async fn test_db_store_api_trait_impl() {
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

    // Test trait method get_user_tokens
    let tokens: Vec<RefreshToken> =
        RefreshTokenStoreApi::get_user_tokens(&storage, &user_id).await.expect("trait get_user_tokens failed");
    assert_eq!(tokens.len(), 1);

    // Test trait method get_token_by_id
    let found = RefreshTokenStoreApi::get_token_by_id(&storage, token.id).await.expect("trait get_token_by_id failed");
    assert!(found.is_some());

    // Test trait method delete_token
    RefreshTokenStoreApi::delete_token(&storage, &token.token_hash).await.expect("trait delete_token failed");
    let after = storage.get_token(&token.token_hash).await.expect("Failed to get token");
    assert!(after.is_none());
}
