//! login / account / register / guest / verify_user_credentials 用例。

use super::*;

// ============================================================================
// login.rs 测试（P0 安全关键路径，此前 0 覆盖）
// ============================================================================

#[tokio::test]
async fn test_login_success_returns_tokens() {
    let h = super::test_harness::build_test_auth_service();
    let password = "correct-horse-battery-staple";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let (user, access_token, refresh_token, device_id) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");

    assert_eq!(user.user_id, "@alice:test");
    assert!(!access_token.is_empty(), "access token must be non-empty");
    assert!(!refresh_token.is_empty(), "refresh token must be non-empty");
    assert!(!device_id.is_empty(), "device id must be generated when not provided");
}

#[tokio::test]
async fn test_login_wrong_password_returns_403_forbidden() {
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("right-password", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let err = h.service.login("@alice:test", "wrong-password", None, None).await.unwrap_err();
    // Matrix spec (login.yaml): a failed login attempt is 403 + M_FORBIDDEN.
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Forbidden, "wrong password must be 403 M_FORBIDDEN");
    assert_eq!(err.code, synapse_common::MatrixErrorCode::Forbidden);
}

#[tokio::test]
async fn test_login_unknown_user_returns_403_forbidden() {
    let h = super::test_harness::build_test_auth_service();

    // 不存在的用户也要走 dummy hash 校验，返回 403（防用户枚举）。
    let err = h.service.login("@nobody:test", "whatever", None, None).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Forbidden);
}

#[tokio::test]
async fn test_login_deactivated_user_returns_403_forbidden() {
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("pw", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, true)).await;

    let err = h.service.login("@alice:test", "pw", None, None).await.unwrap_err();
    // deactivated user is indistinguishable from bad credentials (403).
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Forbidden, "deactivated user must not log in");
    assert_eq!(err.code, synapse_common::MatrixErrorCode::Forbidden);
}

#[tokio::test]
async fn test_login_no_password_user_returns_403_forbidden() {
    let h = super::test_harness::build_test_auth_service();
    // 无密码 hash 的用户（如仅 appservice 登录），密码登录必须被拒。
    h.user_store.seed_user(make_test_user("@alice:test", None, false, false)).await;

    let err = h.service.login("@alice:test", "anything", None, None).await.unwrap_err();
    // 与错误密码一致，返回 403 + M_FORBIDDEN（防用户枚举）。
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Forbidden);
    assert_eq!(err.code, synapse_common::MatrixErrorCode::Forbidden);
}

#[tokio::test]
async fn test_login_service_does_not_lock_account() {
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("right", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    // 服务层不承担失败计数/锁定：连续错误密码后，正确密码仍必须登录成功。
    // 锁定唯一实现在 synapse-web/src/utils/login_lockout.rs（HTTP 入口），
    // 因此这里刻意不期望 429。
    for _ in 0..5 {
        let _ = h.service.login("@alice:test", "wrong", None, None).await;
    }

    let result = h.service.login("@alice:test", "right", None, None).await;
    assert!(
        result.is_ok(),
        "AuthService::login must not lock accounts (lockout lives in the web layer): {:?}",
        result.err()
    );
}

// ============================================================================
// account.rs 测试（P0 安全关键路径，此前 0 覆盖）
// ============================================================================

#[tokio::test]
async fn test_change_password_success() {
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("old-password", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    h.service
        .change_password("@alice:test", Some("old-password"), "NewStrongPassword123!", None, true)
        .await
        .expect("change_password with correct current password should succeed");
}

#[tokio::test]
async fn test_change_password_wrong_current_password_returns_forbidden() {
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("old-password", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let err = h
        .service
        .change_password("@alice:test", Some("wrong-password"), "NewStrongPassword123!", None, true)
        .await
        .unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Forbidden);
}

#[tokio::test]
async fn test_change_password_weak_new_password_returns_bad_request() {
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("old-password", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    // 弱密码（不满足默认密码策略）应被 400 拒绝。
    let err = h.service.change_password("@alice:test", Some("old-password"), "short", None, true).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest);
}

#[tokio::test]
async fn test_deactivate_user_success() {
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("pw", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    h.service.deactivate_user("@alice:test").await.expect("deactivate_user should succeed");
}

#[tokio::test]
async fn test_hash_password_produces_argon2() {
    let h = super::test_harness::build_test_auth_service();
    let hash = h.service.hash_password("some-password").unwrap();
    assert!(hash.starts_with("$argon2"), "hash should be argon2, got: {hash}");
}

#[tokio::test]
async fn test_generate_email_verification_token_length() {
    let h = super::test_harness::build_test_auth_service();
    let token = h.service.generate_email_verification_token().unwrap();
    assert_eq!(token.len(), 32, "email verification token should be 32 chars");
}

// ============================================================================
// session.rs 测试（P0 安全关键路径，此前 0 覆盖）
// ============================================================================

#[tokio::test]
async fn test_logout_blacklists_and_deletes_token() {
    let h = super::test_harness::build_test_auth_service();
    let access_token = "some-access-token-to-logout";

    h.service.logout(access_token, None).await.expect("logout should succeed");
    // logout 后 token 应进入黑名单。
    assert!(h.token_store.is_in_blacklist(access_token).await.unwrap());
}

#[tokio::test]
async fn test_logout_all_succeeds() {
    let h = super::test_harness::build_test_auth_service();
    h.service.logout_all("@alice:test").await.expect("logout_all should succeed");
}

#[tokio::test]
async fn test_refresh_token_invalid_returns_unauthorized() {
    let h = super::test_harness::build_test_auth_service();
    let err = h.service.refresh_token("invalid-refresh-token").await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Unauthorized, "invalid refresh token must be 401");
}

// ============================================================================
// register.rs 测试（P0 安全关键路径，此前 0 覆盖）
// ============================================================================

#[tokio::test]
async fn test_register_success_returns_tokens() {
    let h = super::test_harness::build_test_auth_service();

    let (user, access_token, refresh_token, device_id) =
        h.service.register("bob", "StrongPass123!", false, None).await.expect("register should succeed");

    assert_eq!(user.user_id, "@bob:test.server");
    assert!(!access_token.is_empty());
    assert!(!refresh_token.is_empty());
    assert!(!device_id.is_empty());
}

#[tokio::test]
async fn test_register_success_with_displayname() {
    // W5: register 时带 displayname，后续 login 取不到（create_user 返回快照），
    // 但 update_displayname 调用成功。这里验证路径不 panic。
    let h = super::test_harness::build_test_auth_service();

    let result = h.service.register("charlie", "StrongPass123!", false, Some("Charlie Brown")).await;

    assert!(result.is_ok(), "register with displayname should not panic");
}

#[tokio::test]
async fn test_register_with_device_name_returns_tokens() {
    // W5: register_with_device_name 成功路径 — device_id 由 mock 随机生成
    let h = super::test_harness::build_test_auth_service();

    let (user, access_token, refresh_token, device_id) = h
        .service
        .register_with_device_name("david", "StrongPass123!", false, None, Some("MyPhone"))
        .await
        .expect("register_with_device_name should succeed");

    assert_eq!(user.user_id, "@david:test.server");
    // mock 随机生成 device_id，不保证等于 initial_device_display_name
    assert!(!device_id.is_empty(), "device_id should be non-empty");
    assert!(!access_token.is_empty());
    assert!(!refresh_token.is_empty());
}

#[tokio::test]
async fn test_register_admin_user() {
    // W5: admin=true 时返回的 user 应标记为 admin
    let h = super::test_harness::build_test_auth_service();

    let (user, _access_token, _refresh_token, _device_id) =
        h.service.register("admin_user", "StrongPass123!", true, None).await.expect("admin register should succeed");

    assert!(user.is_admin, "admin user should have is_admin=true");
}

#[tokio::test]
async fn test_register_empty_username_returns_missing_param() {
    let h = super::test_harness::build_test_auth_service();
    let err = h.service.register("", "StrongPass123!", false, None).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest);
}

#[tokio::test]
async fn test_register_invalid_username_returns_bad_request() {
    let h = super::test_harness::build_test_auth_service();
    let err = h.service.register("bad user!", "StrongPass123!", false, None).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest);
}

#[tokio::test]
async fn test_register_weak_password_returns_bad_request() {
    let h = super::test_harness::build_test_auth_service();
    let err = h.service.register("bob", "short", false, None).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest);
}

#[tokio::test]
async fn test_register_duplicate_username_returns_user_in_use() {
    let h = super::test_harness::build_test_auth_service();
    // FakeUserStore 预置了 @alice:example.com，注册同名用户应返回 M_USER_IN_USE。
    let err = h.service.register("alice", "StrongPass123!", false, None).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest);
    assert_eq!(err.code, synapse_common::MatrixErrorCode::UserInUse);
}

// ============================================================================
// mod.rs 辅助函数 / guest 账户测试
// ============================================================================

#[test]
fn test_auth_generate_token_length_and_charset() {
    const CHARSET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let token = super::auth_generate_token(32);
    assert_eq!(token.len(), 32);
    assert!(token.bytes().all(|b| CHARSET.contains(&b)), "token must only contain base62 chars");
}

#[tokio::test]
async fn test_register_guest_account_success() {
    let h = super::test_harness::build_test_auth_service();

    let (user, device_id, access_token) =
        h.service.register_guest_account(None, None).await.expect("guest register should succeed");

    assert!(user.user_id.starts_with("@guest_"));
    assert!(device_id.starts_with("guest_device_"));
    assert!(!access_token.is_empty());
}

#[tokio::test]
async fn test_register_guest_account_honours_requested_device() {
    let h = super::test_harness::build_test_auth_service();

    let (user, device_id, _) = h
        .service
        .register_guest_account(Some("CLIENTDEVICE"), Some("Guest Phone"))
        .await
        .expect("guest register with caller device should succeed");

    assert_eq!(device_id, "CLIENTDEVICE", "D-10: body `device_id` must be used as-is");
    assert!(user.user_id.starts_with("@guest_"));
}
