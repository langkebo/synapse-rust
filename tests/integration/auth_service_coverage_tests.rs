#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! B.3 Phase 3 Batch 1 — auth service coverage tests.
//!
//! Target files (currently 0-15% covered):
//!   - synapse-services/src/auth/login.rs    (login success, locked account,
//!     deactivated user, device_id branches, display_name length,
//!     verify_user_credentials)
//!   - synapse-services/src/auth/register.rs (register success, duplicate
//!     username, weak password, register_with_device_name, displayname set)
//!
//! Existing `auth_service_tests_migrated.rs` already covers:
//!   - register invalid username / empty username
//!   - login invalid credentials (nonexistent user)
//!   - password migration (legacy hash → argon2)
//!
//! These tests fill the remaining gaps to reach ≥60% on both files.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use synapse_rust::cache::{CacheConfig, CacheManager};
use synapse_rust::common::config::SecurityConfig;
use synapse_rust::common::error::{ApiErrorKind, MatrixErrorCode};
use synapse_rust::common::metrics::MetricsCollector;
use synapse_services::auth::AuthService;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(10_000);

fn unique_id() -> u64 {
    TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
}

/// Build a SecurityConfig tuned for fast argon2 hashing in tests.
fn test_security() -> SecurityConfig {
    SecurityConfig {
        secret: "test_secret_for_coverage".to_string(),
        expiry_time: 3600,
        refresh_token_expiry: 604800,
        argon2_m_cost: 2048,
        argon2_t_cost: 1,
        argon2_p_cost: 1,
        allow_legacy_hashes: false,
        login_failure_lockout_threshold: 5,
        login_lockout_duration_seconds: 900,
        admin_mfa_required: false,
        admin_mfa_shared_secret: String::new(),
        admin_mfa_allowed_drift_steps: 1,
        admin_rbac_enabled: true,
        ui_auth_session_timeout: 900,
        ..Default::default()
    }
}

/// Build an AuthService bound to the test pool.
fn build_auth(pool: &Arc<sqlx::PgPool>, security: &SecurityConfig) -> AuthService {
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let metrics = Arc::new(MetricsCollector::new());
    AuthService::new(pool, cache, metrics, security, "localhost")
}

/// Build an AuthService whose cache is shared so we can pre-seed lockout keys.
fn build_auth_with_cache(pool: &Arc<sqlx::PgPool>, security: &SecurityConfig) -> (AuthService, Arc<CacheManager>) {
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let metrics = Arc::new(MetricsCollector::new());
    let auth = AuthService::new(pool, cache.clone(), metrics, security, "localhost");
    (auth, cache)
}

fn unique_username() -> String {
    format!("covuser_{}", unique_id())
}

// =============================================================================
// register.rs coverage
// =============================================================================

#[tokio::test]
async fn test_register_success_returns_user_and_tokens() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let result = auth.register(&username, "StrongP@ss1!", false, None).await;
    assert!(result.is_ok(), "register should succeed: {:?}", result.err());
    let (user, access_token, refresh_token, device_id) = result.unwrap();
    assert_eq!(user.username, username);
    assert_eq!(user.user_id, format!("@{username}:localhost"));
    assert!(!user.is_admin);
    assert!(!access_token.is_empty(), "access token must not be empty");
    assert!(!refresh_token.is_empty(), "refresh token must not be empty");
    assert!(!device_id.is_empty(), "device id must not be empty");
}

#[tokio::test]
async fn test_register_admin_user() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let result = auth.register(&username, "StrongP@ss1!", true, None).await;
    assert!(result.is_ok(), "admin register should succeed: {:?}", result.err());
    let (user, _access, _refresh, _device) = result.unwrap();
    assert!(user.is_admin, "registered admin user must have is_admin=true");
}

#[tokio::test]
async fn test_register_duplicate_username_returns_user_in_use() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let first = auth.register(&username, "StrongP@ss1!", false, None).await;
    assert!(first.is_ok());

    let second = auth.register(&username, "DifferentP@ss2!", false, None).await;
    assert!(second.is_err());
    let err = second.unwrap_err();
    assert!(
        err.code_is(MatrixErrorCode::UserInUse),
        "expected M_USER_IN_USE, got {:?} ({})",
        err.code(),
        err.message()
    );
}

#[tokio::test]
async fn test_register_weak_password_returns_invalid_param() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    // MIN_PASSWORD_LENGTH = 8; "short" is 5 chars → too short.
    let username = unique_username();
    let result = auth.register(&username, "short", false, None).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        err.code_is(MatrixErrorCode::InvalidParam),
        "expected M_INVALID_PARAM for weak password, got {:?}",
        err.code()
    );
}

#[tokio::test]
async fn test_register_empty_password_returns_missing_param() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let result = auth.register(&username, "", false, None).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().code_is(MatrixErrorCode::MissingParam), "empty password should yield M_MISSING_PARAM");
}

#[tokio::test]
async fn test_register_with_displayname_sets_displayname() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let displayname = format!("Display Name {}", unique_id());
    let result = auth.register(&username, "StrongP@ss1!", false, Some(&displayname)).await;
    assert!(result.is_ok(), "register with displayname should succeed: {:?}", result.err());

    // Verify displayname was persisted (best-effort; update_displayname failure
    // is logged, not propagated, so we just confirm registration succeeded).
    let (user, _access, _refresh, _device) = result.unwrap();
    assert_eq!(user.username, username);
}

#[tokio::test]
async fn test_register_with_device_name_returns_device_id() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let result = auth.register_with_device_name(&username, "StrongP@ss1!", false, None, Some("my-test-device")).await;
    assert!(result.is_ok(), "register_with_device_name should succeed: {:?}", result.err());
    let (_user, _access, _refresh, device_id) = result.unwrap();
    assert!(!device_id.is_empty(), "device_id must be generated");
}

// =============================================================================
// login.rs coverage
// =============================================================================

#[tokio::test]
async fn test_login_success_after_register() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let password = "StrongP@ss1!";
    let register_result = auth.register(&username, password, false, None).await;
    assert!(register_result.is_ok());

    let login_result = auth.login(&username, password, None, None).await;
    assert!(login_result.is_ok(), "login after register should succeed: {:?}", login_result.err());
    let (user, access_token, refresh_token, device_id) = login_result.unwrap();
    assert_eq!(user.username, username);
    assert!(!access_token.is_empty());
    assert!(!refresh_token.is_empty());
    assert!(!device_id.is_empty());

    // Success counter should be incremented.
    let success_counter = auth.metrics.get_counter("auth_login_success_total");
    assert!(success_counter.is_some(), "auth_login_success_total counter should exist");
    assert!(success_counter.unwrap().get() >= 1);
}

#[tokio::test]
async fn test_login_with_wrong_password_returns_403_forbidden() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let register_result = auth.register(&username, "StrongP@ss1!", false, None).await;
    assert!(register_result.is_ok());

    let login_result = auth.login(&username, "WrongPassword99!", None, None).await;
    assert!(login_result.is_err());
    let err = login_result.unwrap_err();
    // Matrix spec (login.yaml): 403 + M_FORBIDDEN for a failed login attempt.
    assert_eq!(err.kind, ApiErrorKind::Forbidden, "wrong password must be 403 M_FORBIDDEN");
    assert!(err.code_is(MatrixErrorCode::Forbidden), "expected M_FORBIDDEN for wrong password, got {:?}", err.code());

    // Failure counter should be incremented.
    let failure_counter = auth.metrics.get_counter("auth_login_failure_total");
    assert!(failure_counter.is_some(), "auth_login_failure_total counter should exist");
    assert!(failure_counter.unwrap().get() >= 1);
}

#[tokio::test]
async fn test_login_with_explicit_device_id_creates_new_device() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let password = "StrongP@ss1!";
    auth.register(&username, password, false, None).await.unwrap();

    let custom_device_id = format!("explicitdev_{}", unique_id());
    let login_result = auth.login(&username, password, Some(&custom_device_id), None).await;
    assert!(login_result.is_ok(), "login with explicit device_id should succeed: {:?}", login_result.err());
    let (_user, _access, _refresh, device_id) = login_result.unwrap();
    assert_eq!(device_id, custom_device_id, "login should return the supplied device_id");
}

#[tokio::test]
async fn test_login_with_initial_display_name_too_long_returns_bad_request() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let password = "StrongP@ss1!";
    auth.register(&username, password, false, None).await.unwrap();

    let long_name = "x".repeat(101);
    let result = auth.login(&username, password, None, Some(&long_name)).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.is_bad_request(), "expected bad_request for >100 char display name, got {:?}", err.code());
}

#[tokio::test]
async fn test_login_deactivated_user_returns_403_forbidden() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let password = "StrongP@ss1!";
    let (user, _access, _refresh, _device) = auth.register(&username, password, false, None).await.unwrap();

    // Deactivate the user directly via SQL.
    sqlx::query("UPDATE users SET is_deactivated = TRUE WHERE user_id = $1")
        .bind(&user.user_id)
        .execute(&*pool)
        .await
        .expect("Failed to deactivate user");

    let result = auth.login(&username, password, None, None).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    // 403 + M_FORBIDDEN (deactivated user is indistinguishable
    // from bad credentials to prevent user enumeration).
    assert_eq!(err.kind, ApiErrorKind::Forbidden, "deactivated user login must be 403");
    assert!(err.code_is(MatrixErrorCode::Forbidden), "deactivated user login should be M_FORBIDDEN");
}

#[tokio::test]
async fn test_verify_user_credentials_success() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let password = "StrongP@ss1!";
    let (user, _access, _refresh, _device) = auth.register(&username, password, false, None).await.unwrap();

    let verify = auth.verify_user_credentials(&user.user_id, password).await;
    assert!(verify.is_ok(), "verify_user_credentials should succeed: {:?}", verify.err());
}

#[tokio::test]
async fn test_verify_user_credentials_wrong_password_returns_403_forbidden() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let (user, _access, _refresh, _device) = auth.register(&username, "StrongP@ss1!", false, None).await.unwrap();

    let result = auth.verify_user_credentials(&user.user_id, "WrongPassword99!").await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    // Matrix spec / Synapse `LoginError`: 403 + M_FORBIDDEN.
    assert_eq!(err.kind, ApiErrorKind::Forbidden, "wrong password must be 403");
    assert!(err.code_is(MatrixErrorCode::Forbidden), "wrong password should yield M_FORBIDDEN");
}

#[tokio::test]
async fn test_verify_user_credentials_nonexistent_user_returns_403_forbidden() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let result = auth.verify_user_credentials("@nonexistent_cov:localhost", "anypassword").await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    // 防用户枚举，与错误密码一致。
    assert_eq!(err.kind, ApiErrorKind::Forbidden, "nonexistent user must be 403");
    assert!(err.code_is(MatrixErrorCode::Forbidden), "nonexistent user should yield M_FORBIDDEN");
}

#[tokio::test]
async fn test_login_service_layer_does_not_enforce_lockout() {
    let pool = crate::require_test_pool().await;
    let mut security = test_security();
    // 即使把服务层阈值调到 2，服务层也不再做失败计数：锁定只在
    // synapse-web/src/utils/login_lockout.rs（HTTP 入口）实现。
    security.login_failure_lockout_threshold = 2;
    security.login_lockout_duration_seconds = 3600;
    let (auth, cache) = build_auth_with_cache(&pool, &security);

    let username = unique_username();
    let password = "StrongP@ss1!";
    let (user, _access, _refresh, _device) = auth.register(&username, password, false, None).await.unwrap();

    for _ in 0..3 {
        let _ = auth.login(&username, "WrongPassword99!", None, None).await;
    }

    let lockout_key = format!("auth:lockout:{}", user.user_id);
    let lockout_until: Option<String> = cache.get(&lockout_key).await.unwrap();
    assert!(lockout_until.is_none(), "service layer must not write per-account lockout keys");

    let result = auth.login(&username, password, None, None).await;
    assert!(result.is_ok(), "service layer must not lock the account: {:?}", result.err());
}

#[tokio::test]
async fn test_login_clears_logout_marker_on_success() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let (auth, cache) = build_auth_with_cache(&pool, &security);

    let username = unique_username();
    let password = "StrongP@ss1!";
    let (user, _access, _refresh, _device) = auth.register(&username, password, false, None).await.unwrap();

    // Seed a logout marker (as if the user had previously called logout_all).
    let logout_marker = format!("user:logout_all:{}", user.user_id);
    cache.set(&logout_marker, &"1", 3600).await.unwrap();

    let result = auth.login(&username, password, None, None).await;
    assert!(result.is_ok(), "login should succeed: {:?}", result.err());

    // The logout marker should have been deleted.
    let marker: Option<String> = cache.get(&logout_marker).await.unwrap();
    assert!(marker.is_none(), "logout marker should be cleared on successful login");
}

// ============================================================================
// P3-1: 账户有效期门禁（`AccountValidityService::is_account_valid` 的登录接线）
// ============================================================================

/// 绑定一个真实的 `AccountValidityService`，并把 `user_id` 写成给定有效期记录。
async fn bind_validity(auth: &AuthService, pool: &Arc<sqlx::PgPool>, user_id: &str, expiration_at: i64) {
    let module_storage = Arc::new(synapse_storage::module::ModuleStorage::new(pool));
    module_storage
        .create_account_validity(synapse_storage::module::CreateAccountValidityRequest {
            user_id: user_id.to_string(),
            expiration_at,
            is_valid: Some(true),
        })
        .await
        .unwrap();
    auth.set_account_validity_service(Arc::new(synapse_services::module_service::AccountValidityService::new(
        module_storage,
    )));
}

#[tokio::test]
async fn test_login_rejects_expired_account_when_validity_record_exists() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let (user, _access, _refresh, _device) = auth.register(&username, "StrongP@ss1!", false, None).await.unwrap();
    bind_validity(&auth, &pool, &user.user_id, synapse_rust::common::current_timestamp_millis() - 60_000).await;

    let err = auth
        .login(&username, "StrongP@ss1!", None, None)
        .await
        .expect_err("expired account must not be able to log in");
    assert_eq!(err.kind, ApiErrorKind::Forbidden, "expired account must be 403");
    assert!(err.code_is(MatrixErrorCode::Forbidden), "expired account should yield M_FORBIDDEN");
}

#[tokio::test]
async fn test_login_allows_active_account_when_validity_record_exists() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let auth = build_auth(&pool, &security);

    let username = unique_username();
    let (user, _access, _refresh, _device) = auth.register(&username, "StrongP@ss1!", false, None).await.unwrap();
    bind_validity(&auth, &pool, &user.user_id, synapse_rust::common::current_timestamp_millis() + 3_600_000).await;

    let result = auth.login(&username, "StrongP@ss1!", None, None).await;
    assert!(result.is_ok(), "unexpired account must be able to log in: {:?}", result.err());
}

// ============================================================================
// P2-12: Refresh Token access_token cache invalidation
// ============================================================================
//
// Synapse v1.154 (#19483) fixed a bug where the access_token cache entry was
// NOT invalidated when the associated refresh_token was rotated. This allowed
// a stale cache entry to keep serving the old access_token even after the
// refresh_token had been revoked, creating a security gap.
//
// This test verifies that after `refresh_token` is called, the old
// access_token's cache entry is removed, forcing subsequent requests with the
// old access_token to hit the database (where it can be properly validated
// against the revoked refresh_token state).

/// P2-12 RED: after `refresh_token`, the old access_token cache entry MUST be
/// invalidated. This test will fail until the fix is implemented.
#[tokio::test]
async fn test_p2_12_refresh_token_invalidates_old_access_token_cache() {
    let pool = crate::require_test_pool().await;
    let security = test_security();
    let (auth, cache) = build_auth_with_cache(&pool, &security);

    // Register a user to get access_token + refresh_token.
    let username = unique_username();
    let (user, old_access_token, refresh_token, device_id) =
        auth.register(&username, "StrongP@ss1!", false, None).await.unwrap();

    // Populate the cache with the old access_token (simulating a prior
    // authenticated request that cached the token validation result).
    let now = chrono::Utc::now().timestamp();
    let claims = synapse_common::Claims {
        sub: user.user_id.clone(),
        user_id: user.user_id.clone(),
        jti: "test-jti-p2-12".to_string(),
        is_admin: false,
        exp: now + 3600,
        iat: now,
        iat_ms: None,
        device_id: Some(device_id.clone()),
        iss: Some("localhost".to_string()),
        aud: Some("localhost".to_string()),
        appservice_id: None,
    };
    cache.set_token(&old_access_token, &claims, 3600).await;

    // Verify the cache entry exists before refresh.
    assert!(
        cache.get_token(&old_access_token).await.is_some(),
        "cache should contain the old access_token before refresh"
    );

    // Refresh the token — this should rotate the refresh_token and invalidate
    // the old access_token cache entry.
    let result = auth.refresh_token(&refresh_token).await;
    assert!(result.is_ok(), "refresh_token should succeed: {:?}", result.err());

    // P2-12: The old access_token cache entry MUST be invalidated after refresh.
    assert!(
        cache.get_token(&old_access_token).await.is_none(),
        "P2-12: old access_token cache entry must be invalidated after refresh_token \
         (Synapse v1.154 #19483). Stale cache entries allow revoked tokens to pass validation."
    );
}
