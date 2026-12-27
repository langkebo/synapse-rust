//! claims / JWT / token 生成与哈希的纯函数用例。

use super::*;

#[test]
fn test_claims_struct() {
    let claims = Claims {
        sub: "@test:example.com".to_string(),
        user_id: "@test:example.com".to_string(),
        jti: "test-jti-uuid".to_string(),
        is_admin: false,
        exp: 1234567890,
        iat: 1234567889,
        iat_ms: None,
        device_id: Some("DEVICE123".to_string()),
        iss: None,
        aud: None,
        appservice_id: None,
    };
    assert_eq!(claims.sub, "@test:example.com");
    assert_eq!(claims.user_id, "@test:example.com");
    assert!(!claims.is_admin);
    assert!(claims.exp > claims.iat);
}

#[test]
fn test_claims_with_admin() {
    let claims = Claims {
        sub: "@admin:example.com".to_string(),
        user_id: "@admin:example.com".to_string(),
        jti: "test-jti-admin".to_string(),
        is_admin: true,
        exp: 1234567890,
        iat: 1234567890,
        iat_ms: None,
        device_id: None,
        iss: None,
        aud: None,
        appservice_id: None,
    };
    assert!(claims.is_admin);
    assert!(claims.device_id.is_none());
}

#[test]
fn test_generate_token_length() {
    for len in [8, 16, 32, 64] {
        let token = auth_generate_token(len);
        assert_eq!(token.len(), len);
    }
}

#[test]
fn test_generate_token_chars() {
    let token = auth_generate_token(100);
    for c in token.chars() {
        assert!(c.is_ascii_alphanumeric());
    }
}

#[test]
fn test_claims_serialization() {
    let claims = Claims {
        sub: "@test:example.com".to_string(),
        user_id: "@test:example.com".to_string(),
        jti: "test-jti-serialization".to_string(),
        is_admin: false,
        exp: 1234567890,
        iat: 1234567890,
        iat_ms: None,
        device_id: Some("DEVICE123".to_string()),
        iss: None,
        aud: None,
        appservice_id: None,
    };
    let json = serde_json::to_string(&claims).unwrap();
    let deserialized: Claims = serde_json::from_str(&json).unwrap();
    assert_eq!(claims.sub, deserialized.sub);
    assert_eq!(claims.user_id, deserialized.user_id);
    assert_eq!(claims.is_admin, deserialized.is_admin);
}

#[test]
fn test_hash_token_consistency() {
    let token = "test_refresh_token_12345";
    let hash1 = synapse_common::crypto::hash_token(token);
    let hash2 = synapse_common::crypto::hash_token(token);
    assert_eq!(hash1, hash2, "Same token should produce same hash");
    assert!(!hash1.is_empty(), "Hash should not be empty");
}

#[test]
fn test_hash_token_different_tokens() {
    let token1 = "token_one";
    let token2 = "token_two";
    let hash1 = synapse_common::crypto::hash_token(token1);
    let hash2 = synapse_common::crypto::hash_token(token2);
    assert_ne!(hash1, hash2, "Different tokens should produce different hashes");
}

#[test]
fn test_hash_token_empty_string() {
    let hash = synapse_common::crypto::hash_token("");
    assert!(!hash.is_empty(), "Empty token should still produce a hash");
}

#[test]
fn test_hash_token_format() {
    let token = "test_token";
    let hash = synapse_common::crypto::hash_token(token);
    assert_eq!(hash.len(), 43, "SHA256 base64 encoded hash should be 43 chars");
}

#[test]
fn test_password_hash_and_verify() {
    let password = "secure_password_123";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    assert!(hash.starts_with("$argon2"));
    assert!(verify_password_common(password, &hash, false).unwrap());
    assert!(!verify_password_common("wrong_password", &hash, false).unwrap());
}

#[test]
fn test_password_hash_uniqueness() {
    let password = "same_password";
    let hash1 = hash_password_with_params(password, 65536, 3, 1).unwrap();
    let hash2 = hash_password_with_params(password, 65536, 3, 1).unwrap();
    assert_ne!(hash1, hash2, "Same password should produce different hashes due to salt");
}

#[test]
fn test_password_verify_wrong_password() {
    let password = "correct_password";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    assert!(!verify_password_common("incorrect_password", &hash, false).unwrap());
}

#[test]
fn test_password_empty_password() {
    let password = "";
    let hash = hash_password_with_params(password, 65536, 3, 1).unwrap();
    assert!(hash.starts_with("$argon2"));
    assert!(verify_password_common("", &hash, false).unwrap());
}

#[test]
fn test_password_long_password() {
    let password = "a".repeat(1000);
    let hash = hash_password_with_params(&password, 65536, 3, 1).unwrap();
    assert!(verify_password_common(&password, &hash, false).unwrap());
}

#[test]
fn test_is_legacy_hash_argon2() {
    let argon2_hash = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdA$hash";
    assert!(!is_legacy_hash(argon2_hash));
}

#[test]
fn test_is_legacy_hash_sha256() {
    let legacy_hash = "sha256$v=1$m=32,p=1$salt$hash";
    assert!(is_legacy_hash(legacy_hash));
}

#[test]
fn test_is_legacy_hash_bcrypt() {
    let bcrypt_hash = "$2b$12$abcdefghijklmnopqrstuv";
    assert!(is_legacy_hash(bcrypt_hash));
}

#[test]
fn test_claims_expiration_validation() {
    let now = Utc::now().timestamp();
    let valid_claims = Claims {
        sub: "@test:example.com".to_string(),
        user_id: "@test:example.com".to_string(),
        jti: "test-jti-valid".to_string(),
        is_admin: false,
        exp: now + 3600,
        iat: now,
        iat_ms: None,
        device_id: None,
        iss: None,
        aud: None,
        appservice_id: None,
    };
    assert!(valid_claims.exp > now);

    let expired_claims = Claims {
        sub: "@test:example.com".to_string(),
        user_id: "@test:example.com".to_string(),
        jti: "test-jti-expired".to_string(),
        is_admin: false,
        exp: now - 3600,
        iat: now - 7200,
        iat_ms: None,
        device_id: None,
        iss: None,
        aud: None,
        appservice_id: None,
    };
    assert!(expired_claims.exp < now);
}

#[test]
fn test_claims_device_id_optional() {
    let claims_with_device = Claims {
        sub: "@test:example.com".to_string(),
        user_id: "@test:example.com".to_string(),
        jti: "test-jti-with-device".to_string(),
        is_admin: false,
        exp: 1234567890,
        iat: 1234567890,
        iat_ms: None,
        device_id: Some("DEVICE123".to_string()),
        iss: None,
        aud: None,
        appservice_id: None,
    };
    assert!(claims_with_device.device_id.is_some());

    let claims_without_device = Claims {
        sub: "@test:example.com".to_string(),
        user_id: "@test:example.com".to_string(),
        jti: "test-jti-no-device".to_string(),
        is_admin: false,
        exp: 1234567890,
        iat: 1234567890,
        iat_ms: None,
        device_id: None,
        iss: None,
        aud: None,
        appservice_id: None,
    };
    assert!(claims_without_device.device_id.is_none());
}

#[test]
fn test_jwt_encode_decode() {
    let jwt_secret = b"test_secret_key_for_jwt_encoding";
    let now = Utc::now();
    let claims = Claims {
        sub: "@user:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        jti: uuid::Uuid::new_v4().to_string(),
        is_admin: true,
        exp: (now + Duration::hours(1)).timestamp(),
        iat: now.timestamp(),
        iat_ms: None,
        device_id: Some("DEVICE456".to_string()),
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

    assert_eq!(decoded.sub, claims.sub);
    assert_eq!(decoded.user_id, claims.user_id);
    assert_eq!(decoded.is_admin, claims.is_admin);
    assert_eq!(decoded.device_id, claims.device_id);
}

#[test]
fn test_jwt_decode_wrong_secret() {
    let jwt_secret = b"correct_secret";
    let wrong_secret = b"wrong_secret";
    let now = Utc::now();
    let claims = Claims {
        sub: "@user:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        jti: uuid::Uuid::new_v4().to_string(),
        is_admin: false,
        exp: (now + Duration::hours(1)).timestamp(),
        iat: now.timestamp(),
        iat_ms: None,
        device_id: None,
        iss: None,
        aud: None,
        appservice_id: None,
    };

    let mut header = Header::new(Algorithm::HS256);
    header.typ = Some("JWT".to_string());

    let token = encode(&header, &claims, &EncodingKey::from_secret(jwt_secret)).unwrap();

    let validation = Validation::new(Algorithm::HS256);
    let result = jsonwebtoken::decode::<Claims>(&token, &DecodingKey::from_secret(wrong_secret), &validation);

    assert!(result.is_err(), "Decoding with wrong secret should fail");
}

#[test]
fn test_jwt_expired_token() {
    let jwt_secret = b"test_secret";
    let now = Utc::now();
    let claims = Claims {
        sub: "@user:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        jti: uuid::Uuid::new_v4().to_string(),
        is_admin: false,
        exp: (now - Duration::hours(1)).timestamp(),
        iat: (now - Duration::hours(2)).timestamp(),
        iat_ms: None,
        device_id: None,
        iss: None,
        aud: None,
        appservice_id: None,
    };

    let mut header = Header::new(Algorithm::HS256);
    header.typ = Some("JWT".to_string());

    let token = encode(&header, &claims, &EncodingKey::from_secret(jwt_secret)).unwrap();

    let validation = Validation::new(Algorithm::HS256);
    let result = jsonwebtoken::decode::<Claims>(&token, &DecodingKey::from_secret(jwt_secret), &validation);

    assert!(result.is_err(), "Expired token should fail validation");
}

#[test]
fn test_jwt_tampered_token() {
    let jwt_secret = b"test_secret";
    let now = Utc::now();
    let claims = Claims {
        sub: "@user:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        jti: uuid::Uuid::new_v4().to_string(),
        is_admin: false,
        exp: (now + Duration::hours(1)).timestamp(),
        iat: now.timestamp(),
        iat_ms: None,
        device_id: None,
        iss: None,
        aud: None,
        appservice_id: None,
    };

    let mut header = Header::new(Algorithm::HS256);
    header.typ = Some("JWT".to_string());

    let token = encode(&header, &claims, &EncodingKey::from_secret(jwt_secret)).unwrap();

    let mut tampered = token.chars().collect::<Vec<char>>();
    if let Some(last) = tampered.last_mut() {
        *last = if *last == 'A' { 'B' } else { 'A' };
    }
    let tampered_token: String = tampered.into_iter().collect();

    let validation = Validation::new(Algorithm::HS256);
    let result = jsonwebtoken::decode::<Claims>(&tampered_token, &DecodingKey::from_secret(jwt_secret), &validation);

    assert!(result.is_err(), "Tampered token should fail validation");
}
