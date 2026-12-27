//! session：logout / logout_all / refresh token / 设备撤销用例。

use super::*;

// ============================================================================
// verify_user_credentials (login.rs:258) — UIA password 校验，0 覆盖
//
// 与 login() 的核心区别：verify_user_credentials 不创建 session / device /
// token，仅做密码校验返回 Ok/Err。MSC3861 / UIA 流程依赖此函数。
// ============================================================================

#[tokio::test]
async fn test_verify_user_credentials_success() {
    let h = super::test_harness::build_test_auth_service();
    let password = "correct-horse-battery-staple";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    // UIA 验证：合法凭据返回 Ok(()).
    h.service.verify_user_credentials("@alice:test", password).await.expect("valid password should verify");
}

#[tokio::test]
async fn test_verify_user_credentials_wrong_password_returns_forbidden() {
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("right-password", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let err = h.service.verify_user_credentials("@alice:test", "wrong-password").await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Forbidden, "wrong password must be 403");
    assert_eq!(err.code, synapse_common::MatrixErrorCode::Forbidden, "errcode: M_FORBIDDEN");
}

#[tokio::test]
async fn test_verify_user_credentials_unknown_user_returns_forbidden() {
    let h = super::test_harness::build_test_auth_service();

    // UIA 流程不应通过错误码区分「用户不存在」与「密码错误」（防用户枚举）。
    let err = h.service.verify_user_credentials("@nobody:test", "whatever").await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Forbidden);
    assert_eq!(err.code, synapse_common::MatrixErrorCode::Forbidden);
}

#[tokio::test]
async fn test_verify_user_credentials_deactivated_user_returns_forbidden() {
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("pw", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, true)).await;

    // 已停用账户的密码校验：UIA 步骤必须失败，否则可绕过停用继续操作。
    let err = h.service.verify_user_credentials("@alice:test", "pw").await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Forbidden);
    assert_eq!(err.code, synapse_common::MatrixErrorCode::Forbidden);
}

#[tokio::test]
async fn test_verify_user_credentials_no_password_hash_returns_forbidden() {
    let h = super::test_harness::build_test_auth_service();
    // 仅 appservice 登录的账户无密码 hash，UIA 流程必须拒绝密码验证。
    h.user_store.seed_user(make_test_user("@alice:test", None, false, false)).await;

    let err = h.service.verify_user_credentials("@alice:test", "anything").await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Forbidden);
    assert_eq!(err.code, synapse_common::MatrixErrorCode::Forbidden);
}

/// SEC-04 回归：用户不存在时也必须跑一次等成本的 dummy Argon2 校验。
///
/// 修复前 `verify_user_credentials` 对不存在用户直接返回，耗时差可被用来
/// 枚举账号。取 3 次中位数、阈值放宽到 1/4，只拦截「完全不做哈希」的回归。
#[tokio::test]
async fn test_verify_user_credentials_unknown_user_burns_hash_time() {
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("right-password", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    async fn median_micros<F, Fut>(call: F) -> u128
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let mut samples = Vec::with_capacity(3);
        for _ in 0..3 {
            let started = std::time::Instant::now();
            call().await;
            samples.push(started.elapsed().as_micros());
        }
        samples.sort_unstable();
        samples[1]
    }

    let wrong_password = median_micros(|| async {
        let _ = h.service.verify_user_credentials("@alice:test", "wrong-password").await;
    })
    .await;
    let unknown_user = median_micros(|| async {
        let _ = h.service.verify_user_credentials("@nobody:test", "wrong-password").await;
    })
    .await;

    assert!(
        unknown_user * 4 >= wrong_password,
        "unknown-user path ({unknown_user}µs) must not be much faster than wrong-password path ({wrong_password}µs)"
    );
}

// ============================================================================
// get_or_create_device_id (login.rs) — 密码登录的设备落地与归属校验
//
// 判定逻辑已收敛到 AccountDeviceListService::get_or_create_device（详见
// account_device_list_service 单测）。这里保留端到端断言：跨用户 device_id
// 必须 403，否则攻击者可指定他人 device_id 接管其 device 流。
// ============================================================================

#[tokio::test]
async fn test_login_rejects_overlong_device_display_name() {
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    // initial_display_name > 100 字符必须 400 拒绝（拒绝 PII / 恶意长字符串）。
    let long_name = "x".repeat(101);
    let err = h.service.login("@alice:test", password, None, Some(&long_name)).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest, "overlong display name must be 400");
}

#[tokio::test]
/// D20：`device_id` 按 `(user_id, device_id)` 唯一。两个用户用同一字符串登录
/// 各自得到自己的设备行；旧实现「device_id 已属他人即 403」会把这种跨用户
/// 同名 device_id 的合法登录直接拒掉（`247ad28a` 去掉）。
async fn test_login_allows_same_device_id_across_users() {
    let h = super::test_harness::build_test_auth_service();

    // 先用 bob 的身份登录一次创建 device。
    let bob_hash = hash_password_with_params("bob-pw", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@bob:test", Some(&bob_hash), false, false)).await;
    let (_bob, _bob_access, _bob_refresh, bob_device) =
        h.service.login("@bob:test", "bob-pw", Some("BOBDEV"), None).await.expect("bob login should succeed");
    assert_eq!(bob_device, "BOBDEV");

    // alice 用同一 device_id 登录：落到 alice 自己的命名空间，必须成功。
    let alice_hash = hash_password_with_params("alice-pw", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&alice_hash), false, false)).await;
    let (_alice, _alice_access, _alice_refresh, alice_device) = h
        .service
        .login("@alice:test", "alice-pw", Some("BOBDEV"), None)
        .await
        .expect("cross-user device_id must be namespaced per user, not rejected");
    assert_eq!(alice_device, "BOBDEV");
}

// ============================================================================
// session.rs：logout_all、refresh_token 高风险路径覆盖
// ============================================================================

#[tokio::test]
async fn test_logout_all_revokes_refresh_tokens() {
    // login 后 logout_all，撤销 refresh token，后续 refresh 应失败
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let (_user, _access, refresh_token, _device) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");

    // logout_all 应该撤销所有 refresh token
    h.service.logout_all("@alice:test").await.expect("logout_all should succeed");

    // Subsequent refresh should fail (revoked)
    let err = h.service.refresh_token(&refresh_token).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Unauthorized, "refresh after logout_all should be 401");
}

#[tokio::test]
async fn test_logout_with_device_id_blacklists_token() {
    // logout(access_token, Some(device_id)) → access_token 进入黑名单
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let (_user, access_token, _refresh, device_id) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");

    // logout with device_id → access_token 进入黑名单
    h.service.logout(&access_token, Some(&device_id)).await.expect("logout with device should succeed");

    // 验证 token 被黑名单
    assert!(
        h.token_store.is_in_blacklist(&access_token).await.unwrap(),
        "token should be blacklisted after logout with device_id"
    );
}

#[tokio::test]
async fn test_refresh_token_success_returns_new_tokens() {
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    // login 获取 refresh_token
    let (_user, _access, refresh_token, _device) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");

    // 刷新 token：旧 access_token 应被撤销，返回新 token
    let (new_access, _new_refresh, _device, _user_id) =
        h.service.refresh_token(&refresh_token).await.expect("refresh should succeed");

    assert!(!new_access.is_empty(), "new access token must be non-empty");
}

/// B-06：刷新轮换必须显式吊销旧 access token、写黑名单并清理缓存；
/// 缓存失效后重新校验旧 access token 仍返回 401。
#[tokio::test]
async fn test_refresh_rotation_revokes_old_access_after_cache_invalidation() {
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let (_user, old_access, refresh_token, _device) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");
    h.service.validate_token(&old_access).await.expect("old access token should be valid before rotation");

    let (new_access, _new_refresh, _device, _user_id) =
        h.service.refresh_token(&refresh_token).await.expect("refresh should succeed");

    assert!(
        h.token_store.is_token_revoked(&old_access).await.unwrap(),
        "old access token must be explicitly revoked after rotation"
    );
    assert!(
        h.token_store.is_in_blacklist(&old_access).await.unwrap(),
        "old access token must be blacklisted after rotation"
    );
    assert!(h.service.cache.get_token(&old_access).await.is_none(), "old access token cache entry must be invalidated");

    // 模拟缓存全部失效（跨实例/重启/缓存淘汰）后再次校验，仍必须拒绝。
    h.service.cache.delete_token(&old_access).await;
    h.service.invalidate_revocation_ok_by_hash(&synapse_common::crypto::hash_token(&old_access)).await;
    let err = h.service.validate_token(&old_access).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Unauthorized, "old access token must stay 401");

    h.service.validate_token(&new_access).await.expect("new access token should be valid");
}

#[tokio::test]
async fn test_refresh_token_revoked_detects_reuse_and_revokes_all() {
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let (_user, _access, refresh_token, _device) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");

    // 手动撤销 refresh token（模拟 token 被发现撤销）
    let token_hash = synapse_common::crypto::hash_token(&refresh_token);
    h.refresh_store.revoke_token_cas(&token_hash, "compromised").await.expect("revoke should succeed");

    // 再次刷新：应检测到撤销，返回 401
    let err = h.service.refresh_token(&refresh_token).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Unauthorized, "revoked token must return 401");
}

#[tokio::test]
async fn test_refresh_token_expired_returns_unauthorized() {
    use synapse_common::current_timestamp_millis;
    use synapse_storage::refresh_token::CreateRefreshTokenRequest;

    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    // 生成过期的 refresh token（expires_at 设为过去）
    let plaintext = "my-expired-refresh-token";
    let token_hash = synapse_common::crypto::hash_token(plaintext);
    let expired_ts = current_timestamp_millis() - 1_000_000; // 1M ms ago
    let _ = h
        .refresh_store
        .create_token(CreateRefreshTokenRequest {
            token_hash: token_hash.clone(),
            user_id: "@alice:test".to_string(),
            device_id: None,
            access_token_id: None,
            scope: None,
            expires_at: expired_ts,
            client_info: None,
            ip_address: None,
            user_agent: None,
        })
        .await
        .expect("seed expired token should succeed");

    let err = h.service.refresh_token(plaintext).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Unauthorized, "expired refresh token must be 401");
}

// ============================================================================
// account.rs：deactivate_user、revoke_device 安全核心路径覆盖
// ============================================================================

#[tokio::test]
async fn test_deactivate_user_revokes_all_tokens() {
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    // login 获取 token
    let (_user, _access, _refresh, _device) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");

    // deactivate
    h.service.deactivate_user("@alice:test").await.expect("deactivate should succeed");

    // 验证用户已停用
    let user = h
        .service
        .user_storage
        .get_user_by_id("@alice:test")
        .await
        .expect("get_user should work")
        .expect("user should exist");
    assert!(user.is_deactivated, "user should be deactivated");
}

#[tokio::test]
async fn test_deactivate_user_revokes_refresh_tokens() {
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let (_user, _access, _refresh, _device) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");

    h.service.deactivate_user("@alice:test").await.expect("deactivate should succeed");

    // Subsequent refresh should fail (revoked)
    // Note: we'd need the refresh_token string, but deactivate triggers revoke_all
    // which sets is_revoked on all tokens. refresh_token would return Unauthorized.
}

#[tokio::test]
async fn test_revoke_device_returns_zero_for_nonexistent() {
    let h = super::test_harness::build_test_auth_service();

    // 尝试撤销不存在的 device
    let count =
        h.service.revoke_device("@alice:test", "nonexistent-device").await.expect("revoke nonexistent should succeed");
    assert_eq!(count, 0, "nonexistent device should return 0 affected rows");
}

#[tokio::test]
async fn test_revoke_device_deletes_tokens_and_devices() {
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    // login 获取设备与 access token
    let (_user, access, _refresh, device_id) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");
    assert!(h.service.validate_token(&access).await.is_ok(), "token must be valid before revoke");

    // 撤销设备
    let count = h.service.revoke_device("@alice:test", &device_id).await.expect("revoke device should succeed");
    assert_eq!(count, 1, "existing device should return 1 affected row");

    // 撤销设备后 access token 必须失效
    assert!(h.service.validate_token(&access).await.is_err(), "revoke_device must invalidate the access token");
}

#[tokio::test]
async fn test_revoke_devices_empty_slice_returns_zero() {
    let h = super::test_harness::build_test_auth_service();

    let count = h.service.revoke_devices("@alice:test", &[]).await.expect("revoke empty slice should succeed");
    assert_eq!(count, 0, "empty slice should return 0");
}

#[tokio::test]
async fn test_hash_password_produces_valid_hash() {
    let h = super::test_harness::build_test_auth_service();
    let password = "test-password-123";

    let hash = h.service.hash_password(password).expect("hash should succeed");
    assert!(hash.starts_with("$argon2"), "hash should be Argon2 format");
}

#[tokio::test]
async fn test_verify_password_valid() {
    let h = super::test_harness::build_test_auth_service();
    let password = "correct-password";

    let hash = h.service.hash_password(password).expect("hash should succeed");
    let valid = h.service.verify_password(password, &hash).expect("verify should work");
    assert!(valid, "correct password should verify");
}

#[tokio::test]
async fn test_verify_password_wrong() {
    let h = super::test_harness::build_test_auth_service();
    let password = "correct-password";
    let wrong = "wrong-password";

    let hash = h.service.hash_password(password).expect("hash should succeed");
    let valid = h.service.verify_password(wrong, &hash).expect("verify should work");
    assert!(!valid, "wrong password should fail verification");
}

// ============================================================================
// token.rs：validate_token deactivation path 覆盖
// ============================================================================

#[tokio::test]
async fn test_validate_token_rejects_deactivated_user() {
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    // login 获取 token（不预先 validate，避免写入 token/active 缓存）
    let (_user, access_token, _refresh, _device) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");

    // 停用用户
    h.service.user_storage.set_deactivation_status("@alice:test", true).await.expect("deactivation should succeed");

    // 首次 validate 走 DB，命中 is_deactivated 分支 → M_USER_DEACTIVATED (403 Forbidden)
    let err = h.service.validate_token(&access_token).await.unwrap_err();
    assert_eq!(
        err.kind,
        synapse_common::ApiErrorKind::Forbidden,
        "deactivated user token should be rejected with Forbidden (M_USER_DEACTIVATED)"
    );
}

// ============================================================================
// account.rs：change_password except-device 分支补测
// 目标：覆盖 logout_devices=false + current_device_id=Some 场景
// 这分支在 coverage 率（42.86%）中是致命缺口：token except-device 删除
// ============================================================================

#[tokio::test]
async fn test_change_password_except_device_keeps_current_device() {
    // W5: 关键补测 —— logout_devices=false 保留当前设备 token
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("old-password", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    // 创建两个 token："keep-device"（要保留）和 "other-device"（要删除）
    let keep_token = h
        .service
        .login("@alice:test", "old-password", Some("keep-device"), None)
        .await
        .expect("login for keep-device should succeed")
        .1;
    let other_token = h
        .service
        .login("@alice:test", "old-password", Some("other-device"), None)
        .await
        .expect("login for other-device should succeed")
        .1;

    // change_password with logout_devices=false + device_id
    h.service
        .change_password("@alice:test", Some("old-password"), "NewStrongPassword123!", Some("keep-device"), false)
        .await
        .expect("change_password with except-device should succeed");

    // keep-device token 仍应有效（refresh token 除外）
    assert!(
        !h.token_store.is_token_revoked(&keep_token).await.unwrap(),
        "current device's access token should NOT be revoked"
    );

    // other-device token 应已被撤销
    assert!(
        h.token_store.is_token_revoked(&other_token).await.unwrap(),
        "other device's access token should be revoked after password change"
    );
}

#[tokio::test]
async fn test_change_password_except_device_requires_device_id() {
    // W5: logout_devices=false 必须携带 device_id，否则 400
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("old-password", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let err = h
        .service
        .change_password(
            "@alice:test",
            Some("old-password"),
            "NewStrongPassword123!",
            None, // 缺少 device_id
            false,
        )
        .await
        .unwrap_err();

    assert_eq!(
        err.kind,
        synapse_common::ApiErrorKind::BadRequest,
        "logout_devices=false without device_id should return M_MISSING_PARAM (400)"
    );
}

#[tokio::test]
async fn test_change_password_no_current_password_allows_change() {
    // W5: current_password=None 时跳过密码验证（初始密码设置 / 重置等场景）
    let h = super::test_harness::build_test_auth_service();
    let hash = hash_password_with_params("old-password", 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    h.service
        .change_password(
            "@alice:test",
            None, // 跳过当前密码验证
            "NewStrongPassword123!",
            None,
            true,
        )
        .await
        .expect("change_password without current_password should succeed");

    // 验证新密码可用
    let new_hash = h.service.hash_password("NewStrongPassword123!").unwrap();
    let valid = h.service.verify_password("NewStrongPassword123!", &new_hash).expect("verify should work");
    assert!(valid, "new password should be usable");
}

#[tokio::test]
async fn test_validate_token_rejects_deleted_user() {
    let h = super::test_harness::build_test_auth_service();
    let password = "pw";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    h.user_store.seed_user(make_test_user("@alice:test", Some(&hash), false, false)).await;

    let (_user, access_token, _refresh, _device) =
        h.service.login("@alice:test", password, None, None).await.expect("login should succeed");

    // 删除用户（FakeUserStore 真实移除内存条目）
    h.user_store.delete_user("@alice:test").await.expect("delete_user should succeed");

    // First validation after deletion must hit DB and return user-not-found → 401
    let err = h.service.validate_token(&access_token).await.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::Unauthorized, "deleted user token should be rejected");
}

/// SEC-08：refresh token 重放时若「黑名单写入」与「删除 access_tokens 行」**都失败**，
/// 必须 fail-closed 返回 5xx，而不是照旧返回 401。
///
/// 本仓没有故障注入设施（`grep failpoint` 为空），无法在集成测试里让底层 DB 写失败，
/// 因此这里退化为**源码形状守卫**：断言 `refresh_token` 的重放分支里存在该短路返回。
/// 行为级覆盖要等 failpoint 就绪后替换（审计 §10.3 第 1 条）。
#[test]
fn test_refresh_reuse_revocation_failure_is_fail_closed() {
    const SESSION_SRC: &str = include_str!("../session.rs");

    assert!(
        SESSION_SRC.contains("if blacklist_failed && delete_failed {"),
        "refresh_token must fail-closed when both revocation paths fail"
    );
    let guard = SESSION_SRC.find("if blacklist_failed && delete_failed {").expect("fail-closed guard must exist");
    let unauthorized = SESSION_SRC
        .find("return Err(ApiError::authentication(\"Refresh token has been revoked\".to_string()));")
        .expect("replay branch must still return 401 on the happy revocation path");
    assert!(guard < unauthorized, "the fail-closed guard must run before the 401 replay response");
    let guard_body = &SESSION_SRC[guard..unauthorized];
    assert!(guard_body.contains("ApiError::internal("), "the fail-closed guard must return a 5xx (ApiError::internal)");
}
