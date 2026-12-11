//! `threepid` 模块的纯数据结构单元测试（不依赖数据库）。

use super::*;

#[test]
fn test_create_threepid_request() {
    let request = CreateThreepidRequest {
        user_id: "@test:example.com".to_string(),
        medium: "email".to_string(),
        address: "test@example.com".to_string(),
        verification_token: Some("token123".to_string()),
        verification_expires_at: Some(1234567890000),
    };
    assert_eq!(request.medium, "email");
    assert_eq!(request.address, "test@example.com");
}

#[test]
fn test_user_threepid_struct() {
    let threepid = UserThreepid {
        id: 1,
        user_id: "@test:example.com".to_string(),
        medium: "email".to_string(),
        address: "test@example.com".to_string(),
        validated_at: Some(1234567890000),
        added_ts: 1234567800000,
        is_verified: true,
        verification_token: None,
        verification_expires_at: None,
    };
    assert_eq!(threepid.id, 1);
    assert!(threepid.is_verified);
}
