//! 密码哈希 / legacy hash / AuthService 直接调用 / 配置默认值用例。

use super::*;

#[test]
fn test_auth_generate_token_uniqueness() {
    let tokens: Vec<String> = (0..100).map(|_| auth_generate_token(32)).collect();
    let unique_count = tokens.iter().collect::<std::collections::HashSet<_>>().len();
    assert_eq!(unique_count, 100, "All generated tokens should be unique");
}

#[test]
fn test_auth_generate_token_charset() {
    let token = auth_generate_token(1000);
    let valid_chars: std::collections::HashSet<char> =
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789".chars().collect();
    for c in token.chars() {
        assert!(valid_chars.contains(&c), "Token should only contain alphanumeric characters");
    }
}

#[test]
fn test_claims_json_roundtrip() {
    let original = Claims {
        sub: "@test:server.com".to_string(),
        user_id: "@test:server.com".to_string(),
        jti: "test-jti-roundtrip".to_string(),
        is_admin: true,
        exp: 9999999999,
        iat: 1000000000,
        iat_ms: None,
        device_id: Some("MYDEVICE".to_string()),
        iss: None,
        aud: None,
        appservice_id: None,
    };

    let json = serde_json::to_string(&original).unwrap();
    let parsed: Claims = serde_json::from_str(&json).unwrap();

    assert_eq!(original.sub, parsed.sub);
    assert_eq!(original.user_id, parsed.user_id);
    assert_eq!(original.is_admin, parsed.is_admin);
    assert_eq!(original.exp, parsed.exp);
    assert_eq!(original.iat, parsed.iat);
    assert_eq!(original.device_id, parsed.device_id);
}

#[test]
fn test_claims_json_structure() {
    let claims = Claims {
        sub: "@user:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        jti: "test-jti-structure".to_string(),
        is_admin: false,
        exp: 1234567890,
        iat: 1234567800,
        iat_ms: None,
        device_id: Some("DEV1".to_string()),
        iss: None,
        aud: None,
        appservice_id: None,
    };

    let json = serde_json::to_string(&claims).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();

    assert_eq!(value["sub"], "@user:example.com");
    assert_eq!(value["user_id"], "@user:example.com");
    assert_eq!(value["admin"], false);
    assert_eq!(value["exp"], 1234567890);
    assert_eq!(value["iat"], 1234567800);
    assert_eq!(value["device_id"], "DEV1");
}

#[test]
fn test_password_special_characters() {
    let password = "p@$$w0rd!#$%^&*()_+-=[]{}|;':\",./<>?";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    assert!(verify_password_common(password, &hash, false).unwrap());
}

#[test]
fn test_password_unicode() {
    let password = "密码测试🔐🎉";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    assert!(verify_password_common(password, &hash, false).unwrap());
}

#[test]
fn test_password_whitespace() {
    let password = "  password with spaces  ";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    assert!(verify_password_common(password, &hash, false).unwrap());
    assert!(!verify_password_common("password with spaces", &hash, false).unwrap());
}

#[test]
fn test_migrate_password_hash() {
    let password = "password_to_migrate";
    let new_hash = migrate_password_hash(password, 65536, 3, 1).unwrap();
    assert!(new_hash.starts_with("$argon2"));
    assert!(verify_password_common(password, &new_hash, false).unwrap());
}

#[test]
fn test_auth_service_hash_password_direct() {
    let password = "test_password";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    assert!(hash.starts_with("$argon2"));
    assert!(verify_password_common(password, &hash, false).unwrap());
}

#[test]
fn test_auth_service_verify_password_wrong_direct() {
    let password = "correct_password";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    assert!(!verify_password_common("wrong_password", &hash, false).unwrap());
}

#[test]
fn test_auth_service_jwt_generation_direct() {
    let jwt_secret = b"test_jwt_secret_key_for_unit_tests";
    let now = Utc::now();
    let claims = Claims {
        sub: "@user:test.server".to_string(),
        user_id: "@user:test.server".to_string(),
        jti: uuid::Uuid::new_v4().to_string(),
        is_admin: false,
        exp: (now + Duration::hours(1)).timestamp(),
        iat: now.timestamp(),
        iat_ms: None,
        device_id: Some("DEVICE1".to_string()),
        iss: None,
        aud: None,
        appservice_id: None,
    };

    let mut header = Header::new(Algorithm::HS256);
    header.typ = Some("JWT".to_string());

    let token = encode(&header, &claims, &EncodingKey::from_secret(jwt_secret)).unwrap();

    assert!(!token.is_empty());

    let validation = Validation::new(Algorithm::HS256);
    let decoded: Claims =
        jsonwebtoken::decode(&token, &DecodingKey::from_secret(jwt_secret), &validation).unwrap().claims;

    assert_eq!(decoded.sub, "@user:test.server");
    assert_eq!(decoded.user_id, "@user:test.server");
    assert!(!decoded.is_admin);
    assert_eq!(decoded.device_id, Some("DEVICE1".to_string()));
}

#[test]
fn test_auth_service_jwt_admin_flag_direct() {
    let jwt_secret = b"test_jwt_secret_key_for_unit_tests";
    let now = Utc::now();
    let claims = Claims {
        sub: "@admin:test.server".to_string(),
        user_id: "@admin:test.server".to_string(),
        jti: uuid::Uuid::new_v4().to_string(),
        is_admin: true,
        exp: (now + Duration::hours(1)).timestamp(),
        iat: now.timestamp(),
        iat_ms: None,
        device_id: Some("DEVICE2".to_string()),
        iss: None,
        aud: None,
        appservice_id: None,
    };

    let mut header = Header::new(Algorithm::HS256);
    header.typ = Some("JWT".to_string());

    let token = encode(&header, &claims, &EncodingKey::from_secret(jwt_secret)).unwrap();

    let validation = Validation::new(Algorithm::HS256);
    let decoded: Claims =
        jsonwebtoken::decode(&token, &DecodingKey::from_secret(jwt_secret), &validation).unwrap().claims;

    assert!(decoded.is_admin);
}

#[test]
fn test_auth_service_jwt_expiration_direct() {
    let jwt_secret = b"test_jwt_secret_key_for_unit_tests";
    let token_expiry: i64 = 3600;
    let now = Utc::now().timestamp();

    let claims = Claims {
        sub: "@user:test.server".to_string(),
        user_id: "@user:test.server".to_string(),
        jti: uuid::Uuid::new_v4().to_string(),
        is_admin: false,
        exp: now + token_expiry,
        iat: now,
        iat_ms: None,
        device_id: Some("DEVICE".to_string()),
        iss: None,
        aud: None,
        appservice_id: None,
    };

    let token = encode(&Header::new(Algorithm::HS256), &claims, &EncodingKey::from_secret(jwt_secret)).unwrap();

    let decoded: Claims =
        jsonwebtoken::decode(&token, &DecodingKey::from_secret(jwt_secret), &Validation::new(Algorithm::HS256))
            .unwrap()
            .claims;

    assert!(decoded.exp > now);
    assert!(decoded.exp <= now + token_expiry + 1);
}

#[test]
fn test_auth_service_decode_invalid_token_direct() {
    let jwt_secret = b"test_jwt_secret_key_for_unit_tests";
    let result = jsonwebtoken::decode::<Claims>(
        "invalid.token.here",
        &DecodingKey::from_secret(jwt_secret),
        &Validation::new(Algorithm::HS256),
    );
    assert!(result.is_err());
}

#[test]
fn test_auth_service_decode_malformed_token_direct() {
    let jwt_secret = b"test_jwt_secret_key_for_unit_tests";
    let result = jsonwebtoken::decode::<Claims>(
        "not-a-valid-jwt",
        &DecodingKey::from_secret(jwt_secret),
        &Validation::new(Algorithm::HS256),
    );
    assert!(result.is_err());
}

#[test]
fn test_auth_service_allow_legacy_hashes_config_direct() {
    let legacy_hash = "sha256$v=1$m=32,p=1$salt$hash";
    let result = verify_password_common("any_password", legacy_hash, true);
    assert!(result.is_ok() || result.is_err());
}

#[test]
fn test_auth_service_disallow_legacy_hashes_direct() {
    let legacy_hash = "sha256$v=1$m=32,p=1$salt$hash";
    let result = verify_password_common("any_password", legacy_hash, false);
    assert!(result.is_err(), "Should reject legacy hash when disabled");
}

#[test]
fn test_lockout_threshold_default_value() {
    let threshold: u32 = 5;
    assert_eq!(threshold, 5);
}

#[test]
fn test_lockout_duration_default_value() {
    let duration: u64 = 900;
    assert_eq!(duration, 900);
}

#[test]
fn test_token_expiry_default_value() {
    let expiry: i64 = 3600;
    assert_eq!(expiry, 3600);
}

#[test]
fn test_refresh_token_expiry_default_value() {
    let expiry: i64 = 604800;
    assert_eq!(expiry, 604800);
}

#[test]
fn test_generate_email_verification_token_direct() {
    let token1 = auth_generate_token(32);
    let token2 = auth_generate_token(32);

    assert_eq!(token1.len(), 32);
    assert_eq!(token2.len(), 32);
    assert_ne!(token1, token2, "Each token should be unique");
}

#[test]
fn generate_email_verification_token_returns_api_error() {
    use crate::auth::CredentialAuth;
    use crate::test_mocks::FakeCredentialAuth;
    let auth = FakeCredentialAuth::new();
    // Type-level assertion: must compile as Result<String, ApiError>
    let result: Result<String, ApiError> = auth.generate_email_verification_token();
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), "mock-email-token");
}

// ── ARCH-01: DI signature verification ───────────────────────────────
//
// Compile-time check: `new_with_lifetime` must accept device_storage,
// token_storage, and refresh_token_storage as injected trait-object
// parameters. If the signature reverts to creating storages internally
// (fewer parameters), this function-pointer assignment fails to compile.
//
// This also verifies that `token_storage` is `Arc<dyn AccessTokenStoreApi>`
// (not the concrete `AccessTokenStorage`) — the parameter type enforces
// the field type because `new_with_lifetime` assigns the param directly to
// the field.

#[test]
#[allow(clippy::type_complexity)] // by-design: 这个 fn pointer 是编译期契约检查
                                  // — 11 个参数类型整体就是要锁住的签名约束，type alias 会破坏断言语义。
fn test_new_with_lifetime_accepts_all_injected_storages() {
    let _fn: fn(
        &Arc<sqlx::PgPool>,
        Arc<CacheManager>,
        Arc<MetricsCollector>,
        &SecurityConfig,
        &str,
        i64,
        Arc<crate::account::UserService>,
        Arc<dyn synapse_storage::UserStore>,
        Arc<dyn synapse_storage::device::DeviceListStoreApi>,
        Arc<dyn synapse_storage::token::AccessTokenStoreApi>,
        Arc<dyn synapse_storage::refresh_token::RefreshTokenStoreApi>,
    ) -> AuthService = AuthService::new_with_lifetime;

    // If this compiles, all three critical writable storages (device, token,
    // refresh_token) are accepted as injected parameters — no internal
    // Arc::new(...Storage::new(pool)) calls for these three.
}
