// reason: `tests` 模块：夹具与断言失败应当直接 panic，不是生产错误路径
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use serde_json::json;
use std::sync::Arc;
use synapse_storage::test_mocks::{
    InMemoryAccountDataStore, InMemoryFilterStore, InMemoryOpenIdTokenStore, InMemoryRoomAccountDataStore,
};
use synapse_storage::{
    account_data::AccountDataStoreApi, filter::FilterStoreApi, openid_token::OpenIdTokenStoreApi,
    room_account_data::RoomAccountDataStoreApi,
};

fn make_service() -> AccountDataService {
    let cache = Arc::new(CacheManager::new(&synapse_cache::CacheConfig::default()));
    let account_data: Arc<dyn AccountDataStoreApi> = Arc::new(InMemoryAccountDataStore::new());
    let room_account_data: Arc<dyn RoomAccountDataStoreApi> = Arc::new(InMemoryRoomAccountDataStore::new());
    let filter: Arc<dyn FilterStoreApi> = Arc::new(InMemoryFilterStore::new());
    let openid_token: Arc<dyn OpenIdTokenStoreApi> = Arc::new(InMemoryOpenIdTokenStore::new());
    AccountDataService::new(cache, account_data, room_account_data, filter, openid_token)
}

// ── Purely-functional validation tests (existing) ──

#[test]
fn test_validate_account_data_ok() {
    let body = json!({"key": "value"});
    assert!(validate_account_data_payload("test.type", &body).is_ok());
}

#[test]
fn test_validate_account_data_empty_body() {
    let body = json!({});
    assert!(validate_account_data_payload("empty.type", &body).is_ok());
}

#[test]
fn test_validate_account_data_type_too_long() {
    let body = json!({"key": "value"});
    let long_type = "a".repeat(129);
    let result = validate_account_data_payload(&long_type, &body);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest);
    assert_eq!(err.code, synapse_common::MatrixErrorCode::InvalidParam);
    assert!(err.to_string().contains("too long"));
}

#[test]
fn test_validate_account_data_type_at_limit() {
    let body = json!({"key": "value"});
    let max_type = "a".repeat(128);
    assert!(validate_account_data_payload(&max_type, &body).is_ok());
}

#[test]
fn test_validate_account_data_type_empty() {
    let body = json!({"key": "value"});
    let result = validate_account_data_payload("", &body);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest);
    assert_eq!(err.code, synapse_common::MatrixErrorCode::InvalidParam);
}

#[test]
fn test_validate_account_data_type_rejects_path_traversal_and_illegal_chars() {
    let body = json!({"key": "value"});
    for bad_type in [
        ".",
        "..",
        "../admin",
        "a/b",
        "a\\b",
        "m.room..key",
        "m.room key",
        "m.room\tkey",
        "m.room\u{0}key",
        "m.röom",
        "m.room?key",
        "m.room#key",
    ] {
        let result = validate_account_data_payload(bad_type, &body);
        assert!(result.is_err(), "data_type {bad_type:?} must be rejected");
        let err = result.unwrap_err();
        assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest, "data_type {bad_type:?}");
        assert_eq!(err.code, synapse_common::MatrixErrorCode::InvalidParam, "data_type {bad_type:?}");
    }
}

#[test]
fn test_validate_account_data_type_accepts_standard_types() {
    let body = json!({"key": "value"});
    for good_type in ["m.direct", "m.secret_storage.key.kPzV_1-abc", "com.example.missing", "im.vector.settings"] {
        assert!(validate_account_data_payload(good_type, &body).is_ok(), "data_type {good_type:?}");
    }
}

#[test]
fn test_validate_account_data_body_too_large() {
    let large_value = "x".repeat(65537);
    let body = json!({"key": large_value});
    let result = validate_account_data_payload("test.type", &body);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert_eq!(err.kind, synapse_common::ApiErrorKind::PayloadTooLarge);
    assert_eq!(err.code, synapse_common::MatrixErrorCode::TooLarge);
    assert!(err.to_string().contains("too large"));
}

#[test]
fn test_validate_account_data_body_at_limit() {
    let value = "x".repeat(65500);
    let body = json!({"key": value});
    assert!(validate_account_data_payload("test.type", &body).is_ok());
}

#[tokio::test]
async fn test_set_account_data_rejects_invalid_type_and_oversized_payload() {
    let service = make_service();
    let invalid = service.set_account_data("@alice:localhost", "../escape", &json!({})).await.unwrap_err();
    assert_eq!(invalid.code, synapse_common::MatrixErrorCode::InvalidParam);
    assert!(service.get_account_data("@alice:localhost", "../escape").await.unwrap().is_none());

    let oversized_body = json!({"key": "x".repeat(65537)});
    let too_large = service.set_account_data("@alice:localhost", "m.direct", &oversized_body).await.unwrap_err();
    assert_eq!(too_large.kind, synapse_common::ApiErrorKind::PayloadTooLarge);
    assert_eq!(too_large.code, synapse_common::MatrixErrorCode::TooLarge);
    assert!(service.get_account_data("@alice:localhost", "m.direct").await.unwrap().is_none());

    let room_invalid =
        service.set_room_account_data("@alice:localhost", "!room:localhost", "a/b", &json!({})).await.unwrap_err();
    assert_eq!(room_invalid.code, synapse_common::MatrixErrorCode::InvalidParam);
}

// ---------- m.invite_permission_config validation tests (MSC4155) ----------

#[test]
fn test_validate_invite_permission_config_valid() {
    let body = json!({
        "default_action": "block",
        "user_exceptions": ["@friend:example.org"],
        "server_exceptions": ["example.org"]
    });
    assert!(validate_account_data_payload("m.invite_permission_config", &body).is_ok());
}

#[test]
fn test_validate_invite_permission_config_empty_object() {
    assert!(validate_account_data_payload("m.invite_permission_config", &json!({})).is_ok());
}

#[test]
fn test_validate_invite_permission_config_rejects_bad_default_action() {
    let body = json!({"default_action": "maybe"});
    let result = validate_account_data_payload("m.invite_permission_config", &body);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("'default_action' must be either"));
}

#[test]
fn test_validate_invite_permission_config_rejects_non_object() {
    let result = validate_account_data_payload("m.invite_permission_config", &json!(["nope"]));
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("must be a JSON object"));
}

// ── MSC4133 extended-profile document shape (B9) ──
//
// The read path parses this document as an object; a scalar/array written
// through the generic account-data route used to turn every later read into
// a 500.  The write must be rejected with a 400 instead.

#[test]
fn test_validate_extended_profile_accepts_object() {
    let body = json!({"com.example.field": {"value": "x"}});
    assert!(validate_account_data_payload(EXTENDED_PROFILE_DATA_TYPE, &body).is_ok());
}

#[test]
fn test_validate_extended_profile_accepts_empty_object() {
    assert!(validate_account_data_payload(EXTENDED_PROFILE_DATA_TYPE, &json!({})).is_ok());
}

#[test]
fn test_validate_extended_profile_rejects_non_object() {
    for body in [json!("blue"), json!(["nope"]), json!(7), json!(null)] {
        let result = validate_account_data_payload(EXTENDED_PROFILE_DATA_TYPE, &body);
        assert!(result.is_err(), "non-object {body} must be rejected");
        let err = result.unwrap_err();
        assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest);
        assert!(err.message.contains("must be a JSON object"), "unexpected message: {}", err.message);
    }
}

#[test]
fn test_validate_invite_permission_config_rejects_non_string_exception() {
    let body = json!({"default_action": "block", "user_exceptions": ["@ok:x.org", 7]});
    let result = validate_account_data_payload("m.invite_permission_config", &body);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("'user_exceptions' must be an array of strings"));
}

#[test]
fn test_validate_invite_permission_config_rejects_non_array_exceptions() {
    let body = json!({"default_action": "block", "server_exceptions": "example.org"});
    let result = validate_account_data_payload("m.invite_permission_config", &body);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("'server_exceptions' must be an array of strings"));
}

// ---------- m.ignored_user_list validation tests ----------
#[test]
fn test_validate_ignored_user_list_valid() {
    let body = json!({
        "ignored_users": {
            "@alice:example.com": {},
            "@bob:example.org": {}
        }
    });
    assert!(validate_account_data_payload("m.ignored_user_list", &body).is_ok());
}

#[test]
fn test_validate_ignored_user_list_empty() {
    let body = json!({"ignored_users": {}});
    assert!(validate_account_data_payload("m.ignored_user_list", &body).is_ok());
}

#[test]
fn test_validate_ignored_user_list_not_object() {
    let body = json!(["not", "an", "object"]);
    let result = validate_account_data_payload("m.ignored_user_list", &body);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("must be a JSON object"));
}

#[test]
fn test_validate_ignored_user_list_missing_field() {
    let body = json!({"foo": "bar"});
    let result = validate_account_data_payload("m.ignored_user_list", &body);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("must contain 'ignored_users'"));
}

#[test]
fn test_validate_ignored_user_list_users_not_object() {
    let body = json!({"ignored_users": ["@alice:example.com"]});
    let result = validate_account_data_payload("m.ignored_user_list", &body);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("'ignored_users' must be a JSON object"));
}

#[test]
fn test_validate_ignored_user_list_invalid_user_id() {
    let body = json!({"ignored_users": {"alice:example.com": {}}});
    let result = validate_account_data_payload("m.ignored_user_list", &body);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("Invalid user ID"));
}

#[test]
fn test_validate_ignored_user_list_invalid_user_id_no_server() {
    let body = json!({"ignored_users": {"@alice": {}}});
    let result = validate_account_data_payload("m.ignored_user_list", &body);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("Invalid user ID"));
}

// ========== AccountDataService mock-backed behavioural tests ==========

// ── Filter round-trip ──

#[tokio::test]
async fn create_and_get_filter_roundtrip() {
    let service = make_service();

    let content = json!({"room": {"timeline": {"limit": 50}}});
    let filter_id = service.create_filter("@alice:localhost", content.clone()).await.unwrap();
    assert!(!filter_id.is_empty(), "filter_id should not be empty");

    let retrieved = service.get_filter("@alice:localhost", &filter_id).await.unwrap();
    let saved = retrieved.expect("expected Some after create_filter");
    assert_eq!(saved, content, "round-tripped filter content must match");
}

#[tokio::test]
async fn get_filter_returns_none_for_unknown_id() {
    let service = make_service();

    let result = service.get_filter("@alice:localhost", "nonexistent-filter").await.unwrap();
    assert!(result.is_none(), "unknown filter_id should return None");
}

#[tokio::test]
async fn get_filter_scoped_to_user() {
    let service = make_service();

    let content = json!({"presence": {"types": ["m.presence"]}});
    let filter_id = service.create_filter("@alice:localhost", content).await.unwrap();

    // Different user should not see the filter
    let result = service.get_filter("@bob:localhost", &filter_id).await.unwrap();
    assert!(result.is_none(), "filter should be scoped to the creating user");
}

// ── OpenID token round-trip ──

#[tokio::test]
async fn create_and_validate_openid_token_roundtrip() {
    let service = make_service();

    let (token, expires_in) = service.create_openid_token("@alice:localhost", None, 3600).await.unwrap();
    assert!(!token.is_empty(), "token should not be empty");
    assert!(expires_in > 0, "expires_in should be positive");

    let validated = service.validate_openid_token(&token).await.unwrap();
    let token_info = validated.expect("freshly created token should validate");
    assert_eq!(token_info.user_id, "@alice:localhost");
    assert!(token_info.is_valid, "freshly created token should be valid");
}

#[tokio::test]
async fn validate_returns_none_for_unknown_token() {
    let service = make_service();

    let result = service.validate_openid_token("nonexistent-token").await.unwrap();
    assert!(result.is_none(), "unknown token should return None");
}

#[tokio::test]
async fn immediately_expired_openid_token_not_valid() {
    let service = make_service();

    // expires_in_seconds=0 means expires_at = now, which is already past/equal
    // when validate runs its own now() call.
    let (token, _) = service.create_openid_token("@alice:localhost", None, 0).await.unwrap();

    let validated = service.validate_openid_token(&token).await.unwrap();
    assert!(validated.is_none(), "token with 0-second expiry should not pass validation");
}

// ── Room account data round-trip ──

#[tokio::test]
async fn set_and_get_room_account_data_roundtrip() {
    let service = make_service();
    let room_id = "!room1:localhost";

    let payload = json!({"tags": {"m.favourite": {"order": 0.5}}});
    service.set_room_account_data("@alice:localhost", room_id, "m.tag", &payload).await.unwrap();

    let retrieved = service.get_room_account_data("@alice:localhost", room_id, "m.tag").await.unwrap();
    let saved = retrieved.expect("expected Some after set_room_account_data");
    assert_eq!(saved, payload, "round-tripped room account data content must match");
}

#[tokio::test]
async fn get_room_account_data_returns_none_for_wrong_type() {
    let service = make_service();
    let room_id = "!room2:localhost";

    service.set_room_account_data("@alice:localhost", room_id, "m.tag", &json!({"key": "val"})).await.unwrap();

    let result = service.get_room_account_data("@alice:localhost", room_id, "m.other_type").await.unwrap();
    assert!(result.is_none(), "wrong data_type should return None");
}

#[tokio::test]
async fn delete_room_account_data_removes_it() {
    let service = make_service();
    let room_id = "!room3:localhost";
    let user_id = "@alice:localhost";

    service.set_room_account_data(user_id, room_id, "m.tag", &json!({"k": "v"})).await.unwrap();

    let deleted = service.delete_room_account_data(user_id, room_id, "m.tag").await.unwrap();
    assert!(deleted, "delete should return true for existing data");

    let after = service.get_room_account_data(user_id, room_id, "m.tag").await.unwrap();
    assert!(after.is_none(), "expected None after delete");
}

#[tokio::test]
async fn room_account_data_uses_millis() {
    let service = make_service();

    let before = current_timestamp_millis();
    service.set_room_account_data("@a:localhost", "!r:localhost", "m.tag", &json!({})).await.unwrap();

    let stored = service
        .get_room_account_data_with_ts("@a:localhost", "!r:localhost", "m.tag")
        .await
        .unwrap()
        .expect("expected Some after set_room_account_data");
    let ts = stored.1.expect("expected a stored timestamp");

    assert!(ts >= before, "expected a millis timestamp (>= {before}), got {ts} (seconds would be ~1000x smaller)");
}

// ── Cache invalidation tests (OPT-015-b, audit 04 §5) ──

/// Builds an [`AccountDataService`] with a shared in-memory cache and
/// in-memory fakes so we can verify cache invalidation without a database.
fn make_service_with_cache(cache: Arc<CacheManager>) -> AccountDataService {
    let account_data: Arc<dyn AccountDataStoreApi> = Arc::new(InMemoryAccountDataStore::new());
    let room_account_data: Arc<dyn RoomAccountDataStoreApi> = Arc::new(InMemoryRoomAccountDataStore::new());
    let filter: Arc<dyn FilterStoreApi> = Arc::new(InMemoryFilterStore::new());
    let openid_token: Arc<dyn OpenIdTokenStoreApi> = Arc::new(InMemoryOpenIdTokenStore::new());
    AccountDataService::new(cache, account_data, room_account_data, filter, openid_token)
}

#[tokio::test]
async fn set_account_data_invalidates_cache() {
    let cache = Arc::new(CacheManager::new(&synapse_cache::CacheConfig::default()));
    let service = make_service_with_cache(cache.clone());

    let cache_key = "account_data:@u:hs";
    let seeded = Vec::<serde_json::Value>::new();
    cache.set(cache_key, &seeded, 600).await.expect("pre-seed cache");

    // Before: cache should have the value
    let before = cache.get::<Vec<serde_json::Value>>(cache_key).await.expect("cache get");
    assert!(before.is_some(), "cache should be pre-seeded");

    // Write account data — MUST invalidate the cache
    service.set_account_data("@u:hs", "m.direct", &json!({"@bob:hs": ["!r:hs"]})).await.expect("set_account_data");

    let after = cache.get::<Vec<serde_json::Value>>(cache_key).await.expect("cache get after set");
    assert!(after.is_none(), "cache must be invalidated after set_account_data, but still has a value");
}

#[tokio::test]
async fn delete_account_data_invalidates_cache() {
    let cache = Arc::new(CacheManager::new(&synapse_cache::CacheConfig::default()));
    let service = make_service_with_cache(cache.clone());

    // Pre-seed some account data so the delete succeeds
    service.set_account_data("@u:hs", "m.direct", &json!({"@bob:hs": ["!r:hs"]})).await.expect("seed account data");

    let cache_key = "account_data:@u:hs";
    let seeded = Vec::<serde_json::Value>::new();
    cache.set(cache_key, &seeded, 600).await.expect("pre-seed cache");

    // Before: cache should have the value
    let before = cache.get::<Vec<serde_json::Value>>(cache_key).await.expect("cache get");
    assert!(before.is_some(), "cache should be pre-seeded");

    // Delete account data — MUST invalidate the cache
    service.delete_account_data("@u:hs", "m.direct").await.expect("delete_account_data");

    let after = cache.get::<Vec<serde_json::Value>>(cache_key).await.expect("cache get after delete");
    assert!(after.is_none(), "cache must be invalidated after delete_account_data, but still has a value");
}
