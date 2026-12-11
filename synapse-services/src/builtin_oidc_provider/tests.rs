//! 内置 OIDC Provider 的单元测试。
//!
//! 2026-12-11（CQ-04）：从 `builtin_oidc_provider.rs` 拆出，行为不变。

use super::*;
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::pkcs8::EncodePrivateKey;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use synapse_common::BuiltinOidcConfig;
use synapse_common::BuiltinOidcUser;
use uuid::Uuid;

fn test_config() -> Arc<BuiltinOidcConfig> {
    Arc::new(BuiltinOidcConfig {
        enabled: true,
        issuer: "https://synapse.test".to_string(),
        client_id: "test-client".to_string(),
        allow_redirect_uris: vec!["https://app.test/callback".to_string()],
        allow_client_ids: vec!["test-client".to_string()],
        client_secrets: std::collections::HashMap::new(),
        users: vec![BuiltinOidcUser {
            id: "@testuser:synapse.test".to_string(),
            username: "testuser".to_string(),
            password: Some("password123".to_string()),
            password_hash: None,
            email: "test@example.com".to_string(),
            displayname: Some("Test User".to_string()),
        }],
        allow_plaintext_passwords: true,
        signing_key_path: None,
        signing_key_ec_path: None,
    })
}

fn create_provider() -> BuiltinOidcProvider {
    BuiltinOidcProvider::new(test_config()).expect("Failed to create provider")
}

fn create_provider_with_secret() -> BuiltinOidcProvider {
    let mut config = (*test_config()).clone();
    config.client_secrets.insert("test-client".to_string(), "s3cret".to_string());
    BuiltinOidcProvider::new(Arc::new(config)).expect("Failed to create provider")
}

#[test]
fn test_hash_token_deterministic() {
    let token1 = "access_token_value";
    let token2 = "access_token_value";
    let hash1 = BuiltinOidcProvider::compute_at_hash(token1);
    let hash2 = BuiltinOidcProvider::compute_at_hash(token2);
    assert_eq!(hash1, hash2);

    // Different tokens should produce different hashes
    let token3 = "different_token";
    let hash3 = BuiltinOidcProvider::compute_at_hash(token3);
    assert_ne!(hash1, hash3);
}

#[test]
fn test_compute_at_hash_length() {
    let hash = BuiltinOidcProvider::compute_at_hash("test_token");
    // SHA256 left-128-bit base64url: 16 bytes = 22 base64url chars (no padding)
    assert_eq!(hash.len(), 22);
}

#[test]
fn test_get_discovery_document() {
    let provider = create_provider();
    let doc = provider.get_discovery_document();

    assert_eq!(doc.issuer, "https://synapse.test");
    assert!(doc.authorization_endpoint.contains("/oidc/authorize"));
    assert!(doc.token_endpoint.contains("/oidc/token"));
    assert!(doc.userinfo_endpoint.contains("/oidc/userinfo"));
    assert!(doc.jwks_uri.contains("/.well-known/jwks.json"));
    assert!(doc.response_types_supported.contains(&"code".to_string()));
    assert!(doc.id_token_signing_alg_values_supported.contains(&"RS256".to_string()));
    assert!(doc.id_token_signing_alg_values_supported.contains(&"ES256".to_string()));
    assert!(doc.code_challenge_methods_supported.contains(&"S256".to_string()));
}

#[test]
fn test_get_jwks() {
    let provider = create_provider();
    let jwks = provider.get_jwks().expect("ES256 key derivation failed");

    // Dual key JWKS: RSA RS256 + EC P-256 ES256 (RFC 7518 §3.4).
    assert_eq!(jwks.keys.len(), 2);

    let rsa_jwk = &jwks.keys[0];
    assert_eq!(rsa_jwk.kty, "RSA");
    assert_eq!(rsa_jwk.use_, "sig");
    assert_eq!(rsa_jwk.alg, "RS256");
    assert!(!rsa_jwk.kid.is_empty());
    let rsa_n = rsa_jwk.n.as_ref().expect("RSA jwk must have n");
    let rsa_e = rsa_jwk.e.as_ref().expect("RSA jwk must have e");
    assert!(!rsa_n.is_empty(), "RSA n must be present");
    assert!(!rsa_e.is_empty(), "RSA e must be present");
    assert!(rsa_jwk.crv.is_none(), "RSA jwk must not have EC crv");
    assert!(rsa_jwk.x.is_none(), "RSA jwk must not have EC x");
    assert!(rsa_jwk.y.is_none(), "RSA jwk must not have EC y");

    let ec_jwk = &jwks.keys[1];
    assert_eq!(ec_jwk.kty, "EC");
    assert_eq!(ec_jwk.use_, "sig");
    assert_eq!(ec_jwk.alg, "ES256");
    assert!(!ec_jwk.kid.is_empty());
    assert_ne!(rsa_jwk.kid, ec_jwk.kid, "RSA and EC kids must differ");
    let crv = ec_jwk.crv.as_ref().expect("EC jwk must have crv");
    let x = ec_jwk.x.as_ref().expect("EC jwk must have x");
    let y = ec_jwk.y.as_ref().expect("EC jwk must have y");
    assert_eq!(crv, "P-256");
    // P-256 affine coordinates are 32 bytes each = 43 base64url chars (no padding).
    assert_eq!(x.len(), 43, "P-256 x must be 32 bytes base64url-encoded");
    assert_eq!(y.len(), 43, "P-256 y must be 32 bytes base64url-encoded");
    assert!(ec_jwk.n.is_none(), "EC jwk must not have RSA n");
    assert!(ec_jwk.e.is_none(), "EC jwk must not have RSA e");
}

#[tokio::test]
async fn test_authorize_creates_session() {
    let provider = create_provider();
    let request = AuthorizeRequest {
        client_id: "test-client".to_string(),
        redirect_uri: "https://app.test/callback".to_string(),
        scope: "openid profile".to_string(),
        state: "state123".to_string(),
        nonce: Some("nonce456".to_string()),
        code_verifier: None,
        username: "testuser".to_string(),
        password: "password123".to_string(),
    };

    let code = provider.authorize(request).await.unwrap();
    assert!(!code.is_empty());

    // Verify session was stored
    let sessions = provider.auth_sessions.read().await;
    assert!(sessions.contains_key(&code));
    let session = &sessions[&code];
    assert_eq!(session.client_id, "test-client");
    assert_eq!(session.redirect_uri, "https://app.test/callback");
    assert_eq!(session.scope, "openid profile");
    assert_eq!(session.state, "state123");
    assert_eq!(session.user_id, "@testuser:synapse.test");
}

#[tokio::test]
async fn test_authorize_invalid_user() {
    let provider = create_provider();
    let request = AuthorizeRequest {
        client_id: "test-client".to_string(),
        redirect_uri: "https://app.test/callback".to_string(),
        scope: "openid".to_string(),
        state: "state".to_string(),
        nonce: None,
        code_verifier: None,
        username: "nonexistent".to_string(),
        password: "wrong".to_string(),
    };

    let result = provider.authorize(request).await;
    assert!(result.is_err());
}

// SEC-03: 默认（未显式开启 allow_plaintext_passwords）时，即使明文密码
// 正确也必须拒绝认证。
#[tokio::test]
async fn sec03_plaintext_password_rejected_by_default() {
    let mut config = (*test_config()).clone();
    config.allow_plaintext_passwords = false;
    let provider = BuiltinOidcProvider::new(Arc::new(config)).expect("Failed to create provider");
    let request = AuthorizeRequest {
        client_id: "test-client".to_string(),
        redirect_uri: "https://app.test/callback".to_string(),
        scope: "openid".to_string(),
        state: "state".to_string(),
        nonce: None,
        code_verifier: None,
        username: "testuser".to_string(),
        password: "password123".to_string(),
    };

    let result = provider.authorize(request).await;
    assert!(result.is_err(), "plaintext password must be rejected when allow_plaintext_passwords=false");
}

// SEC-03: 显式开启后明文密码可用（开发/测试逃生门）
#[tokio::test]
async fn sec03_plaintext_password_allowed_when_explicitly_enabled() {
    let provider = create_provider(); // test_config 显式 allow_plaintext_passwords: true
    let request = AuthorizeRequest {
        client_id: "test-client".to_string(),
        redirect_uri: "https://app.test/callback".to_string(),
        scope: "openid".to_string(),
        state: "state".to_string(),
        nonce: None,
        code_verifier: None,
        username: "testuser".to_string(),
        password: "password123".to_string(),
    };

    assert!(provider.authorize(request).await.is_ok());
}

#[tokio::test]
async fn test_authorize_invalid_client_id() {
    let provider = create_provider();
    let request = AuthorizeRequest {
        client_id: "bad-client".to_string(),
        redirect_uri: "https://app.test/callback".to_string(),
        scope: "openid".to_string(),
        state: "state".to_string(),
        nonce: None,
        code_verifier: None,
        username: "testuser".to_string(),
        password: "password123".to_string(),
    };

    let result = provider.authorize(request).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_handle_authorization_code_grant_consumes_code() {
    let provider = create_provider();

    // First authorize
    let request = AuthorizeRequest {
        client_id: "test-client".to_string(),
        redirect_uri: "https://app.test/callback".to_string(),
        scope: "openid".to_string(),
        state: "state".to_string(),
        nonce: None,
        code_verifier: None,
        username: "testuser".to_string(),
        password: "password123".to_string(),
    };
    let code = provider.authorize(request).await.unwrap();

    // Exchange code for token
    let token_request = OidcTokenRequest {
        grant_type: "authorization_code".to_string(),
        code: Some(code.clone()),
        redirect_uri: Some("https://app.test/callback".to_string()),
        client_id: Some("test-client".to_string()),
        code_verifier: None,
        refresh_token: None,
        scope: None,
        client_secret: None,
    };

    let result = provider.token(token_request).await;
    assert!(result.is_ok());
    let token_response = result.unwrap();
    assert_eq!(token_response.token_type, "Bearer");
    assert!(!token_response.access_token.is_empty());
    assert!(!token_response.id_token.is_empty());
    assert!(token_response.refresh_token.is_some());

    // Code should be consumed — second attempt should fail
    let token_request2 = OidcTokenRequest {
        grant_type: "authorization_code".to_string(),
        code: Some(code),
        redirect_uri: Some("https://app.test/callback".to_string()),
        client_id: Some("test-client".to_string()),
        code_verifier: None,
        refresh_token: None,
        scope: None,
        client_secret: None,
    };
    let result2 = provider.token(token_request2).await;
    assert!(result2.is_err());
}

#[tokio::test]
async fn test_confidential_client_secret_required() {
    let provider = create_provider_with_secret();
    let request = AuthorizeRequest {
        client_id: "test-client".to_string(),
        redirect_uri: "https://app.test/callback".to_string(),
        scope: "openid".to_string(),
        state: "state".to_string(),
        nonce: None,
        code_verifier: None,
        username: "testuser".to_string(),
        password: "password123".to_string(),
    };
    let code = provider.authorize(request).await.unwrap();

    let make_request = |secret: Option<&str>| OidcTokenRequest {
        grant_type: "authorization_code".to_string(),
        code: Some(code.clone()),
        redirect_uri: Some("https://app.test/callback".to_string()),
        client_id: Some("test-client".to_string()),
        code_verifier: None,
        refresh_token: None,
        scope: None,
        client_secret: secret.map(str::to_string),
    };

    // Missing / wrong secret → rejected, and the code must not be consumed.
    assert!(provider.token(make_request(None)).await.is_err());
    assert!(provider.token(make_request(Some("wrong"))).await.is_err());

    let tokens = provider.token(make_request(Some("s3cret"))).await.expect("matching secret must succeed");
    let refresh_token = tokens.refresh_token.expect("refresh token issued");

    // RFC 6749 §6: refresh also requires client authentication.
    let refresh_without = OidcTokenRequest {
        grant_type: "refresh_token".to_string(),
        code: None,
        redirect_uri: None,
        client_id: None,
        code_verifier: None,
        refresh_token: Some(refresh_token.clone()),
        scope: None,
        client_secret: None,
    };
    assert!(provider.token(refresh_without).await.is_err());

    let refresh_with = OidcTokenRequest {
        grant_type: "refresh_token".to_string(),
        code: None,
        redirect_uri: None,
        client_id: None,
        code_verifier: None,
        refresh_token: Some(refresh_token),
        scope: None,
        client_secret: Some("s3cret".to_string()),
    };
    assert!(provider.token(refresh_with).await.is_ok());
}

#[tokio::test]
async fn test_handle_refresh_token_grant() {
    let provider = create_provider();

    // Authorize and get initial tokens
    let request = AuthorizeRequest {
        client_id: "test-client".to_string(),
        redirect_uri: "https://app.test/callback".to_string(),
        scope: "openid".to_string(),
        state: "state".to_string(),
        nonce: None,
        code_verifier: None,
        username: "testuser".to_string(),
        password: "password123".to_string(),
    };
    let code = provider.authorize(request).await.unwrap();

    let token_request = OidcTokenRequest {
        grant_type: "authorization_code".to_string(),
        code: Some(code),
        redirect_uri: Some("https://app.test/callback".to_string()),
        client_id: Some("test-client".to_string()),
        code_verifier: None,
        refresh_token: None,
        scope: None,
        client_secret: None,
    };
    let initial = provider.token(token_request).await.unwrap();
    let refresh_token = initial.refresh_token.unwrap();

    // Use refresh token
    let refresh_request = OidcTokenRequest {
        grant_type: "refresh_token".to_string(),
        code: None,
        redirect_uri: None,
        client_id: None,
        code_verifier: None,
        refresh_token: Some(refresh_token),
        scope: None,
        client_secret: None,
    };
    let refreshed = provider.token(refresh_request).await.unwrap();
    assert!(!refreshed.access_token.is_empty());
    assert!(!refreshed.id_token.is_empty());
    assert_eq!(refreshed.token_type, "Bearer");
}

#[tokio::test]
async fn test_logout_revokes_user_sessions() {
    let provider = create_provider();

    // Create a session
    let request = AuthorizeRequest {
        client_id: "test-client".to_string(),
        redirect_uri: "https://app.test/callback".to_string(),
        scope: "openid".to_string(),
        state: "state".to_string(),
        nonce: None,
        code_verifier: None,
        username: "testuser".to_string(),
        password: "password123".to_string(),
    };
    let code = provider.authorize(request).await.unwrap();

    // Exchange for tokens to get a refresh token
    let token_request = OidcTokenRequest {
        grant_type: "authorization_code".to_string(),
        code: Some(code),
        redirect_uri: Some("https://app.test/callback".to_string()),
        client_id: Some("test-client".to_string()),
        code_verifier: None,
        refresh_token: None,
        scope: None,
        client_secret: None,
    };
    let tokens = provider.token(token_request).await.unwrap();
    let refresh_token = tokens.refresh_token.unwrap();

    // Logout
    provider.logout(Some(&refresh_token)).await.unwrap();

    // Refresh token should be gone
    let refresh_map = provider.refresh_tokens.read().await;
    assert!(!refresh_map.contains_key(&refresh_token));
}

/// ES256 sign+verify round-trip: explicitly produce an ES256-signed JWT
/// using the provider's EC private key, then verify_access_token must accept it.
#[test]
fn test_issue_and_verify_es256_access_token() {
    use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};

    let provider = create_provider();
    // Encode a JWT manually using the provider's EC private key (via PEM form).
    let ec_pem = provider.ec_signing_key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).expect("EC PEM serialize");
    let ec_encoding = EncodingKey::from_ec_pem(ec_pem.as_bytes()).expect("EC encoding key");

    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs() as i64;
    let claims = AccessTokenClaims {
        iss: provider.config.issuer.clone(),
        sub: "@alice:synapse.test".to_string(),
        aud: vec![provider.config.issuer.clone()],
        exp: now + OIDC_TOKEN_EXPIRY_SECS,
        iat: now,
        jti: Uuid::new_v4().to_string(),
        scope: "openid".to_string(),
    };

    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(provider.ec_key_id.clone());
    let token = encode(&header, &claims, &ec_encoding).expect("ES256 encode");

    let parsed = provider.verify_access_token(&token).expect("ES256 verify must accept");
    assert_eq!(parsed.sub, "@alice:synapse.test");
    assert_eq!(parsed.scope, "openid");
}

/// ES256 discovery advertises both algorithms and JWKS exposes both keys.
#[test]
fn test_discovery_and_jwks_advertise_both_rs256_and_es256() {
    let provider = create_provider();

    // Discovery document advertises both
    let discovery = provider.get_discovery_document();
    assert!(discovery.id_token_signing_alg_values_supported.contains(&"RS256".to_string()));
    assert!(discovery.id_token_signing_alg_values_supported.contains(&"ES256".to_string()));

    // JWKS contains both keys with distinct kids
    let jwks = provider.get_jwks().expect("JWKS");
    assert_eq!(jwks.keys.len(), 2);
    let rsa_jwk = jwks.keys.iter().find(|k| k.alg == "RS256").expect("RS256 in JWKS");
    let ec_jwk = jwks.keys.iter().find(|k| k.alg == "ES256").expect("ES256 in JWKS");
    assert_eq!(rsa_jwk.kty, "RSA");
    assert_eq!(ec_jwk.kty, "EC");
    assert_ne!(rsa_jwk.kid, ec_jwk.kid);
}

/// EC key PEM persistence round-trip: serialize, parse via load_or_generate_ec_key path,
/// and verify the resulting x coordinate matches.
#[test]
fn test_ec_key_pem_persistence_round_trip() {
    use p256::pkcs8::DecodePrivateKey;

    let provider = create_provider();
    let pem = provider.ec_signing_key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).expect("EC PEM serialize");

    let reloaded = SecretKey::from_pkcs8_pem(&pem).expect("EC PEM reload");
    let original_pub = provider.ec_signing_key.public_key();
    let reloaded_pub = reloaded.public_key();
    assert_eq!(
        original_pub.to_sec1_point(false).x().map(|a| a.as_slice()),
        reloaded_pub.to_sec1_point(false).x().map(|a| a.as_slice()),
        "EC x must round-trip"
    );
}

#[test]
fn test_oidc_discovery_document_serialization() {
    let doc = OidcDiscoveryDocument {
        issuer: "https://test".to_string(),
        authorization_endpoint: "https://test/authorize".to_string(),
        token_endpoint: "https://test/token".to_string(),
        userinfo_endpoint: "https://test/userinfo".to_string(),
        jwks_uri: "https://test/jwks".to_string(),
        registration_endpoint: None,
        revocation_endpoint: None,
        end_session_endpoint: None,
        response_types_supported: vec!["code".to_string()],
        subject_types_supported: vec!["public".to_string()],
        id_token_signing_alg_values_supported: vec!["RS256".to_string()],
        scopes_supported: vec!["openid".to_string()],
        token_endpoint_auth_methods_supported: vec!["client_secret_basic".to_string()],
        claims_supported: vec!["sub".to_string()],
        code_challenge_methods_supported: vec!["S256".to_string()],
    };

    let json = serde_json::to_string(&doc).unwrap();
    assert!(json.contains("issuer"));
    assert!(json.contains("authorization_endpoint"));
}

/// SSO-AUDIT: refresh tokens now have an `expires_at` field. A token
/// with `expires_at` in the past must be rejected outright and removed
/// from the in-memory map. The lazy cleanup in handle_refresh_token_grant
/// also evicts other expired entries on every grant.
#[tokio::test]
async fn test_refresh_token_expires_at_is_enforced() {
    let provider = create_provider();
    let now = Instant::now();
    let valid_user_id = "@testuser:synapse.test";

    // Insert a long-expired entry directly (bypassing the public API)
    // so we can exercise the expiry guard deterministically.
    let stale = RefreshToken {
        user_id: valid_user_id.to_string(),
        client_id: "test-client".to_string(),
        scope: "openid".to_string(),
        created_at: now - Duration::from_secs(1_000_000),
        expires_at: now - Duration::from_secs(60),
    };
    provider.refresh_tokens.write().await.insert("stale-token".to_string(), stale);

    // Insert a fresh entry that has not yet expired.
    let fresh = RefreshToken {
        user_id: valid_user_id.to_string(),
        client_id: "test-client".to_string(),
        scope: "openid".to_string(),
        created_at: now,
        expires_at: now + Duration::from_secs(86_400),
    };
    provider.refresh_tokens.write().await.insert("fresh-token".to_string(), fresh);

    // First refresh call evicts the stale entry via retain().
    let request = OidcTokenRequest {
        grant_type: "refresh_token".to_string(),
        code: None,
        redirect_uri: None,
        client_id: None,
        code_verifier: None,
        refresh_token: Some("fresh-token".to_string()),
        scope: None,
        client_secret: None,
    };
    let _ = provider.token(request).await.expect("fresh token must succeed");

    // Stale entry should be gone after the lazy cleanup.
    let map = provider.refresh_tokens.read().await;
    assert!(!map.contains_key("stale-token"), "stale token must be evicted by lazy cleanup");
    assert!(map.contains_key("fresh-token"), "fresh token must remain in the map");
    drop(map);

    // Direct expiry check: a refresh call with an expired token returns
    // an error AND removes it from the map.
    let stale_again = RefreshToken {
        user_id: valid_user_id.to_string(),
        client_id: "test-client".to_string(),
        scope: "openid".to_string(),
        created_at: now - Duration::from_secs(1_000_000),
        expires_at: now - Duration::from_secs(60),
    };
    provider.refresh_tokens.write().await.insert("stale-token-2".to_string(), stale_again);
    let stale_request = OidcTokenRequest {
        grant_type: "refresh_token".to_string(),
        code: None,
        redirect_uri: None,
        client_id: None,
        code_verifier: None,
        refresh_token: Some("stale-token-2".to_string()),
        scope: None,
        client_secret: None,
    };
    let result = provider.token(stale_request).await;
    assert!(result.is_err(), "stale token refresh must fail");
    let map = provider.refresh_tokens.read().await;
    assert!(!map.contains_key("stale-token-2"), "stale token must be removed on expiry check");
}
