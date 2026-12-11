use super::*;

#[test]
fn test_registration_captcha_creation() {
    let captcha = RegistrationCaptcha {
        id: 1,
        captcha_id: "captcha123".to_string(),
        captcha_type: "image".to_string(),
        target: "registration".to_string(),
        code: "abc123".to_string(),
        created_ts: 1234567800000,
        expires_at: 1234567890000,
        used_ts: None,
        verified_ts: None,
        ip_address: Some("192.168.1.1".to_string()),
        user_agent: Some("Mozilla/5.0".to_string()),
        attempt_count: 0,
        max_attempts: 3,
        status: "active".to_string(),
        metadata: serde_json::json!({}),
    };
    assert_eq!(captcha.captcha_id, "captcha123");
    assert_eq!(captcha.status, "active");
}

#[test]
fn test_create_captcha_request() {
    let request = CreateCaptchaRequest {
        captcha_type: "image".to_string(),
        target: "registration".to_string(),
        code: "abc123".to_string(),
        expires_in_seconds: 300,
        ip_address: None,
        user_agent: None,
        max_attempts: 3,
        metadata: None,
    };
    assert_eq!(request.captcha_type, "image");
}
