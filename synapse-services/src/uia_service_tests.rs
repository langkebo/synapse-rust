use super::*;
use synapse_cache::CacheConfig;

#[test]
fn test_get_default_flows_is_password_only() {
    let flows = UiaService::get_default_flows();
    assert_eq!(flows.len(), 1);
    assert_eq!(flows[0].stages, vec!["m.login.password".to_string()]);
}

#[test]
fn test_get_password_change_flows_offers_password_and_email() {
    let flows = UiaService::get_password_change_flows();
    assert!(flows.iter().any(|f| f.stages == vec!["m.login.password".to_string()]));
    assert!(flows.iter().any(|f| f.stages == vec!["m.login.email.identity".to_string()]));
}

#[test]
fn test_get_delete_device_flows() {
    let flows = UiaService::get_delete_device_flows();
    assert!(flows.iter().any(|f| f.stages.contains(&"m.login.password".to_string())));
}

#[test]
fn test_get_deactivate_account_flows() {
    let flows = UiaService::get_deactivate_account_flows();
    assert!(flows.iter().any(|f| f.stages.contains(&"m.login.password".to_string())));
}

#[test]
fn test_get_add_threepid_flows() {
    let flows = UiaService::get_add_threepid_flows();
    assert!(flows.iter().any(|f| f.stages.contains(&"m.login.password".to_string())));
    assert!(!flows.iter().any(|f| f.stages.contains(&"m.login.email.identity".to_string())));
}

/// 除改密外，任何 flow 集合都不得通告 threepid stage：这些入口没有 `sid`
/// 归属校验，通告等于让任意 access token 免口令通过 UIA。
/// 改密是唯一例外 —— `change_password_uia` 会用 `claim_used_token` 校验
/// `sid` 并要求 `client_secret` 匹配，见 [`UiaService::get_password_change_flows`]。
#[test]
fn uia_flows_never_offer_unverifiable_threepid_stages() {
    let password_only_flows = [
        UiaService::get_default_flows(),
        UiaService::get_delete_device_flows(),
        UiaService::get_deactivate_account_flows(),
        UiaService::get_login_token_flows(),
        UiaService::get_add_threepid_flows(),
        UiaService::get_cross_signing_flows(),
    ];
    for flows in password_only_flows {
        for stage in flows.iter().flat_map(|flow| flow.stages.iter()) {
            assert_eq!(stage, "m.login.password", "unverifiable UIA stage advertised: {stage}");
        }
    }

    let password_change_stages: Vec<String> =
        UiaService::get_password_change_flows().iter().flat_map(|flow| flow.stages.iter().cloned()).collect();
    assert!(password_change_stages.contains(&"m.login.email.identity".to_string()));
    assert!(!password_change_stages.contains(&"m.login.token".to_string()));
}

#[test]
fn test_is_session_complete_single_stage_completed() {
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let service = UiaService::new(cache, 3600);

    let session = UiaSession {
        session_id: "test_session".to_string(),
        user_id: "@user:server".to_string(),
        completed: vec!["m.login.password".to_string()],
        created_ts: 0,
        flows: vec![UiaFlow { stages: vec!["m.login.password".to_string()] }],
    };

    assert!(service.is_session_complete(&session));
}

#[test]
fn test_is_session_complete_multi_stage_partial() {
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let service = UiaService::new(cache, 3600);

    let session = UiaSession {
        session_id: "test_session".to_string(),
        user_id: "@user:server".to_string(),
        completed: vec!["m.login.password".to_string()],
        created_ts: 0,
        flows: vec![UiaFlow { stages: vec!["m.login.password".to_string(), "m.login.email.identity".to_string()] }],
    };

    assert!(!service.is_session_complete(&session));
}

#[test]
fn test_is_session_complete_multi_stage_all() {
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let service = UiaService::new(cache, 3600);

    let session = UiaSession {
        session_id: "test_session".to_string(),
        user_id: "@user:server".to_string(),
        completed: vec!["m.login.password".to_string(), "m.login.email.identity".to_string()],
        created_ts: 0,
        flows: vec![UiaFlow { stages: vec!["m.login.password".to_string(), "m.login.email.identity".to_string()] }],
    };

    assert!(service.is_session_complete(&session));
}

#[test]
fn test_is_session_complete_alternative_flow() {
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let service = UiaService::new(cache, 3600);

    // Two alternative flows: password OR email identity
    let session = UiaSession {
        session_id: "test_session".to_string(),
        user_id: "@user:server".to_string(),
        completed: vec!["m.login.email.identity".to_string()],
        created_ts: 0,
        flows: vec![
            UiaFlow { stages: vec!["m.login.password".to_string()] },
            UiaFlow { stages: vec!["m.login.email.identity".to_string()] },
        ],
    };

    assert!(service.is_session_complete(&session));
}

#[test]
fn test_is_session_complete_nothing_completed() {
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let service = UiaService::new(cache, 3600);

    let session = UiaSession {
        session_id: "test_session".to_string(),
        user_id: "@user:server".to_string(),
        completed: vec![],
        created_ts: 0,
        flows: vec![UiaFlow { stages: vec!["m.login.password".to_string()] }],
    };

    assert!(!service.is_session_complete(&session));
}

#[test]
fn test_build_uia_response() {
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let service = UiaService::new(cache, 3600);

    let session = UiaSession {
        session_id: "sid123".to_string(),
        user_id: "@user:server".to_string(),
        completed: vec!["m.login.password".to_string()],
        created_ts: 0,
        flows: vec![
            UiaFlow { stages: vec!["m.login.password".to_string()] },
            UiaFlow { stages: vec!["m.login.email.identity".to_string()] },
        ],
    };

    let response = service.build_uia_challenge(&session);

    assert!(response.get("errcode").is_none());
    assert!(response.get("error").is_none());
    assert_eq!(response["session"], "sid123");
    assert!(response["flows"].is_array());
    assert_eq!(response["flows"].as_array().unwrap().len(), 2);
    assert!(response["completed"].is_array());
    assert_eq!(response["completed"].as_array().unwrap().len(), 1);

    let error = service.build_uia_response(&session, "M_FORBIDDEN", "Invalid password");
    assert_eq!(error["errcode"], "M_FORBIDDEN");
    assert_eq!(error["error"], "Invalid password");
    assert_eq!(error["session"], "sid123");
}

#[test]
fn test_uia_session_serialization() {
    let session = UiaSession {
        session_id: "sid123".to_string(),
        user_id: "@user:server".to_string(),
        completed: vec!["m.login.password".to_string()],
        created_ts: 1700000000000,
        flows: vec![UiaFlow { stages: vec!["m.login.password".to_string()] }],
    };

    let json = serde_json::to_string(&session).unwrap();
    assert!(json.contains("sid123"));
    assert!(json.contains("m.login.password"));

    let deserialized: UiaSession = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.session_id, "sid123");
    assert_eq!(deserialized.completed, vec!["m.login.password"]);
}

#[test]
fn test_uia_auth_result_serialization() {
    let result = UiaAuthResult {
        session: Some("sid123".to_string()),
        completed: vec!["m.login.password".to_string()],
        flows: vec![UiaFlow { stages: vec!["m.login.password".to_string()] }],
        params: json!({}),
    };

    let json = serde_json::to_string(&result).unwrap();
    assert!(json.contains("session"));
    assert!(json.contains("completed"));
}

#[test]
fn password_lockout_policy_mirrors_security_config() {
    let mut security = synapse_common::config::Config::default().security;
    security.login_lockout_enabled = true;
    security.login_failure_lockout_threshold = 7;
    security.login_lockout_duration_seconds = 120;

    let policy = PasswordLockoutPolicy::from_security(&security);
    assert!(policy.enabled);
    assert_eq!(policy.threshold, 7);
    assert_eq!(policy.window_secs, 120);
}

#[tokio::test]
async fn uia_password_stage_is_locked_out_after_threshold() {
    use crate::auth::CredentialAuth;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let service = UiaService::new(cache, 3600).with_password_lockout(PasswordLockoutPolicy {
        enabled: true,
        threshold: 2,
        window_secs: 60,
    });
    let credential_auth: Arc<dyn CredentialAuth> = Arc::new(crate::test_mocks::FakeCredentialAuth::new());
    let auth = json!({
        "type": "m.login.password",
        "password": "wrong-password",
        "user_id": "@alice:example.org",
    });

    // 前两次失败：正常的 403，并计数。
    for _ in 0..2 {
        let err = service
            .verify_password_stage(&auth, "@alice:example.org", &credential_auth)
            .await
            .expect_err("wrong password must fail");
        assert_ne!(err.kind, synapse_common::error::ApiErrorKind::RateLimited);
    }

    // 达到阈值后不得再触碰哈希校验，直接 429。
    let err = service
        .verify_password_stage(&auth, "@alice:example.org", &credential_auth)
        .await
        .expect_err("locked out account must be rejected");
    assert_eq!(err.kind, synapse_common::error::ApiErrorKind::RateLimited);
}

/// Redis 已启用但运行中出错时，密码阶段的锁定判定必须 fail-closed：
/// 返回 503，而不是把后端错误当成「没有失败记录」后继续验口令 ——
/// 那正是持令牌攻击者的在线猜密码窗口。
#[tokio::test]
async fn uia_password_stage_fails_closed_when_redis_errors() {
    use crate::auth::CredentialAuth;
    use deadpool_redis::{Config as RedisPoolConfig, Runtime as RedisRuntime};

    const BROKEN_URL: &str = "redis://127.0.0.1:1";
    let pool = RedisPoolConfig::from_url(BROKEN_URL)
        .create_pool(Some(RedisRuntime::Tokio1))
        .expect("failed to build Redis pool for broken-backend test");
    let cache = Arc::new(CacheManager::with_redis_pool_and_url(pool, &CacheConfig::default(), BROKEN_URL));
    let service = UiaService::new(cache, 3600).with_password_lockout(PasswordLockoutPolicy {
        enabled: true,
        threshold: 2,
        window_secs: 60,
    });
    let credential_auth: Arc<dyn CredentialAuth> = Arc::new(crate::test_mocks::FakeCredentialAuth::new());
    let auth = json!({
        "type": "m.login.password",
        "password": "wrong-password",
        "user_id": "@alice:example.org",
    });

    let err = service
        .verify_password_stage(&auth, "@alice:example.org", &credential_auth)
        .await
        .expect_err("a Redis outage must not let the password stage through");
    assert_eq!(err.kind, synapse_common::error::ApiErrorKind::ServiceUnavailable);
}
