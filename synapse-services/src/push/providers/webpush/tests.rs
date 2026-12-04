use super::*;

const TEST_EC_PRIVATE_KEY: &str = "-----BEGIN PRIVATE KEY-----\n\
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg/GwGC9O9l7Sbthjv\n\
v8PGbBpPXRyuIyQoooKWcdokN62hRANCAASrFgTXKOydK6UzmGQ/iGevi9IZWynS\n\
+cK8VH35KLhR93tYV48MUdE2UOl6yw7TLogf3lqlu+HohfI+xhYOfC6i\n\
-----END PRIVATE KEY-----\n";

fn test_payload() -> NotificationPayload {
    NotificationPayload {
        title: "Test".to_string(),
        body: "Body".to_string(),
        icon: None,
        badge: None,
        sound: None,
        tag: None,
        data: serde_json::json!({}),
        event_id: None,
        room_id: None,
        room_name: None,
        sender: None,
        counts: None,
    }
}

fn decrypt_for_test(
    ua_private: agreement::EphemeralPrivateKey,
    ua_public: &[u8],
    auth_secret: &[u8],
    body: &[u8],
) -> Vec<u8> {
    assert_eq!(u32::from_be_bytes(body[16..20].try_into().expect("rs")), RECORD_SIZE);
    let idlen = body[20] as usize;
    let as_public = &body[21..21 + idlen];
    let ciphertext = &body[21 + idlen..];

    let ecdh_secret = agreement::agree_ephemeral(
        ua_private,
        &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, as_public),
        |secret| secret.to_vec(),
    )
    .expect("ECDH should succeed");

    let mut key_info = Vec::with_capacity(14 + ua_public.len() + as_public.len());
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public);
    let mut ikm = [0u8; 32];
    hkdf::Salt::new(hkdf::HKDF_SHA256, auth_secret)
        .extract(&ecdh_secret)
        .expand(&[key_info.as_slice()], OutputLen(ikm.len()))
        .and_then(|okm| okm.fill(&mut ikm))
        .expect("IKM");

    let salt = &body[0..16];
    let mut cek = [0u8; 16];
    WebPushProvider::hkdf_fill(&ikm, salt, &[b"Content-Encoding: aes128gcm\0".as_slice()], &mut cek).expect("cek");
    let mut nonce = [0u8; 12];
    WebPushProvider::hkdf_fill(&ikm, salt, &[b"Content-Encoding: nonce\0".as_slice()], &mut nonce).expect("nonce");

    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &cek).expect("aes key"));
    let mut buffer = ciphertext.to_vec();
    let plain =
        key.open_in_place(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::empty(), &mut buffer).expect("decrypt");
    assert_eq!(*plain.last().expect("padding delimiter"), 0x02);
    plain[..plain.len() - 1].to_vec()
}

#[test]
fn test_webpush_provider_config_default() {
    let config = WebPushProviderConfig::default();
    assert!(config.vapid_public_key.is_empty());
    assert!(config.vapid_private_key.is_empty());
    assert_eq!(config.subject, "mailto:admin@example.com");
}

#[test]
fn test_webpush_provider_creation() {
    let provider = WebPushProvider::with_vapid_keys("public_key".to_string(), "private_key".to_string());
    assert!(provider.is_enabled());
    assert_eq!(provider.name(), "webpush");
}

#[test]
fn test_webpush_provider_disabled() {
    let config = WebPushProviderConfig::default();
    let provider = WebPushProvider::new(config);
    assert!(!provider.is_enabled());
}

#[test]
fn test_parse_subscription() {
    let provider = WebPushProvider::with_vapid_keys("public_key".to_string(), "private_key".to_string());

    let subscription_json = r#"{
            "endpoint": "https://push.example.com/abc123",
            "keys": {
                "p256dh": "test_p256dh",
                "auth": "test_auth"
            }
        }"#;

    let subscription = provider.parse_subscription(subscription_json).unwrap();
    assert_eq!(subscription.endpoint, "https://push.example.com/abc123");
    assert_eq!(subscription.keys.p256dh, "test_p256dh");
}

#[test]
fn test_parse_subscription_rejects_unsafe_endpoints() {
    let provider = WebPushProvider::with_vapid_keys("public_key".to_string(), "private_key".to_string());

    for endpoint in ["http://push.example.com/x", "https://127.0.0.1/x", "https://localhost/x"] {
        let json = format!(r#"{{"endpoint":"{endpoint}","keys":{{"p256dh":"x","auth":"y"}}}}"#);
        assert!(provider.parse_subscription(&json).is_err(), "endpoint should be rejected: {endpoint}");
    }
}

#[test]
fn test_generate_vapid_jwt_signs_real_token() {
    let provider = WebPushProvider::new(WebPushProviderConfig {
        vapid_public_key: "test_public_key".to_string(),
        vapid_private_key: TEST_EC_PRIVATE_KEY.to_string(),
        subject: "mailto:test@example.com".to_string(),
        ..Default::default()
    });

    let jwt = provider.generate_vapid_jwt("https://push.example.com/abc123").expect("vapid jwt should be signed");
    let segments: Vec<&str> = jwt.split('.').collect();

    assert_eq!(segments.len(), 3);
    assert!(segments.iter().all(|segment| !segment.is_empty()));
    assert!(!jwt.contains("placeholder"));
}

#[test]
fn test_encrypt_payload_is_rfc8291_and_never_plaintext() {
    let rng = SystemRandom::new();
    let ua_private = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).expect("ua key");
    let ua_public = ua_private.compute_public_key().expect("ua public").as_ref().to_vec();
    let auth_secret = [7u8; 16];

    let provider = WebPushProvider::with_vapid_keys("pk".to_string(), "sk".to_string());
    let subscription = WebPushSubscription {
        endpoint: "https://push.example.com/abc123".to_string(),
        keys: WebPushKeys { p256dh: URL_SAFE_NO_PAD.encode(&ua_public), auth: URL_SAFE_NO_PAD.encode(auth_secret) },
    };

    let payload = br#"{"title":"secret room","body":"hello"}"#;
    let encrypted = provider.encrypt_payload(payload, &subscription).expect("encrypt");

    // The severe bug this guards against: the payload must not be present
    // verbatim in the request body.
    assert!(
        !encrypted.body.windows(payload.len()).any(|window| window == payload),
        "plaintext must never appear in the WebPush body"
    );

    let decrypted = decrypt_for_test(ua_private, &ua_public, &auth_secret, &encrypted.body);
    assert_eq!(decrypted, payload);
}

#[tokio::test]
async fn test_send_rejects_unsafe_endpoint() {
    let provider = WebPushProvider::with_vapid_keys("public_key".to_string(), "private_key".to_string());
    let token = r#"{
            "endpoint": "http://169.254.169.254/latest/meta-data/",
            "keys": {"p256dh": "x", "auth": "y"}
        }"#;

    let result = provider.send(token, &test_payload()).await;
    assert!(!result.is_success);
}

#[tokio::test]
async fn test_send_when_disabled() {
    let config = WebPushProviderConfig::default();
    let provider = WebPushProvider::new(config);

    let result = provider.send("token", &test_payload()).await;
    assert!(result.is_success);
}
