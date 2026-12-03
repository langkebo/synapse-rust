//! ApiError 构造器 / 上下文 / 数据库与缓存错误用例。

use super::*;

// -----------------------------------------------------------------------
// ApiError construction and Display
// -----------------------------------------------------------------------

#[test]
fn test_api_error_bad_request_construction() {
    let err = ApiError::bad_request("invalid input");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::BadJson);
    assert_eq!(err.message, "invalid input");
    assert!(err.cause.is_none());
}

#[test]
fn test_api_error_unauthorized_construction() {
    let err = ApiError::unauthorized("bad token");
    assert_eq!(err.kind, ApiErrorKind::Unauthorized);
    assert_eq!(err.code, MatrixErrorCode::Unauthorized);
    assert_eq!(err.message, "bad token");
}

#[test]
fn test_api_error_forbidden_construction() {
    let err = ApiError::forbidden("no access");
    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.code, MatrixErrorCode::Forbidden);
}

#[test]
fn test_api_error_not_found_construction() {
    let err = ApiError::not_found("missing resource");
    assert_eq!(err.kind, ApiErrorKind::NotFound);
    assert_eq!(err.code, MatrixErrorCode::NotFound);
}

#[test]
fn test_api_error_internal_construction() {
    let err = ApiError::internal("bug");
    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.code, MatrixErrorCode::Unknown);
}

#[test]
fn test_api_error_not_implemented_construction() {
    let err = ApiError::not_implemented("not done yet");
    // Normalized to 404: Matrix has no 501 errcode, so unimplemented
    // endpoints are presented as M_UNRECOGNIZED/404.
    assert_eq!(err.kind, ApiErrorKind::NotFound);
    assert_eq!(err.code, MatrixErrorCode::Unimplemented);
    assert!(err.is_not_implemented());
}

// MSC4186: M_UNKNOWN_POS constructor for expired/invalid sliding-sync pos.
#[test]
fn test_api_error_unknown_pos_construction() {
    let err = ApiError::unknown_pos("Invalid or expired position token");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::UnknownPos);
    assert_eq!(err.code.as_str(), "M_UNKNOWN_POS");
    assert_eq!(err.code.http_status(), StatusCode::BAD_REQUEST);
    assert_eq!(err.message, "Invalid or expired position token");
}

// P-048 / B2: M_BAD_PAGINATION constructor for unparseable `since` tokens
// on /sync. Per Matrix spec, the HTTP status must be 400 (Bad Request),
// NOT 401 M_UNKNOWN_TOKEN — the access token is valid; only the
// pagination cursor is bad.
#[test]
fn test_api_error_bad_pagination_construction() {
    let err = ApiError::bad_pagination("Invalid since token");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::BadPagination);
    assert_eq!(err.code.as_str(), "M_BAD_PAGINATION");
    assert_eq!(err.code.http_status(), StatusCode::BAD_REQUEST);
    assert_eq!(err.message, "Invalid since token");
}

#[test]
fn test_matrix_error_code_bad_pagination_round_trip() {
    let json = serde_json::to_string(&MatrixErrorCode::BadPagination).unwrap();
    assert_eq!(json, "\"M_BAD_PAGINATION\"");
    let decoded: MatrixErrorCode = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, MatrixErrorCode::BadPagination);
}

#[test]
fn test_matrix_error_code_unknown_pos_round_trip() {
    let json = serde_json::to_string(&MatrixErrorCode::UnknownPos).unwrap();
    assert_eq!(json, "\"M_UNKNOWN_POS\"");
    let decoded: MatrixErrorCode = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, MatrixErrorCode::UnknownPos);
}

// 审查 #7：M_REQUEST_TIMEOUT 按 Matrix 规范应返回 504（Gateway Timeout），
// 而非 408（Request Timeout，客户端语义）。
#[test]
fn test_request_timeout_maps_to_gateway_timeout_504() {
    let err = ApiError::request_timeout("timed out");
    assert_eq!(err.kind, ApiErrorKind::Timeout);
    assert_eq!(err.code.as_str(), "M_REQUEST_TIMEOUT");
    assert_eq!(err.code.http_status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(err.kind.default_http_status(), StatusCode::GATEWAY_TIMEOUT);
}

#[test]
fn test_api_error_conflict_construction() {
    let err = ApiError::conflict("duplicate");
    assert_eq!(err.kind, ApiErrorKind::Conflict);
    // Generic 409 has no catch-all Matrix errcode → M_UNKNOWN (not M_USER_IN_USE).
    assert_eq!(err.code, MatrixErrorCode::Unknown);
}

#[test]
fn test_api_error_conflict_with_construction() {
    let err = ApiError::conflict_with(MatrixErrorCode::RoomInUse, "room in use");
    assert_eq!(err.kind, ApiErrorKind::Conflict);
    assert_eq!(err.code, MatrixErrorCode::RoomInUse);
    assert_eq!(err.message, "room in use");
}

#[test]
fn test_api_error_rate_limited_construction() {
    let err = ApiError::rate_limited("too fast");
    assert_eq!(err.kind, ApiErrorKind::RateLimited);
    assert_eq!(err.code, MatrixErrorCode::LimitExceeded);
    assert_eq!(err.message, "too fast");
    // Empty messages fall back to the generic text.
    assert_eq!(ApiError::rate_limited("").message, "Rate limited");
}

#[test]
fn test_api_error_rate_limited_with_retry_construction() {
    let err = ApiError::rate_limited_with_retry(3000);
    assert_eq!(err.kind, ApiErrorKind::RateLimited);
    assert_eq!(err.code, MatrixErrorCode::LimitExceeded);
    assert_eq!(err.message, "Rate limited");
    assert!(err.cause.is_some());
}

#[test]
fn test_api_error_missing_token() {
    let err = ApiError::missing_token("Missing access token");
    assert_eq!(err.kind, ApiErrorKind::Unauthorized);
    assert_eq!(err.code, MatrixErrorCode::MissingToken);
    assert_eq!(err.message, "Missing access token");
}

#[test]
fn test_api_error_not_json() {
    let err = ApiError::not_json("not json data");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::NotJson);
    assert_eq!(err.message, "not json data");
}

#[test]
fn test_api_error_gone_construction() {
    let err = ApiError::gone("resource deleted");
    assert_eq!(err.kind, ApiErrorKind::Gone);
    assert_eq!(err.code, MatrixErrorCode::NotFound);
}

#[test]
fn test_api_error_authentication() {
    let err = ApiError::authentication("bad credentials");
    assert_eq!(err.kind, ApiErrorKind::Unauthorized);
    assert_eq!(err.code, MatrixErrorCode::UnknownToken);
}

#[test]
fn test_api_error_validation() {
    let err = ApiError::validation("invalid field");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::InvalidParam);
}

#[test]
fn test_api_error_database() {
    let err = ApiError::database("db connection failed");
    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.code, MatrixErrorCode::Unknown);
}

#[test]
fn test_api_error_database_with_context_omits_inner_error() {
    // 阶段 0 目标（方案 D1-A）：message 携带操作上下文但不泄漏底层 sqlx 错误细节。
    let err = ApiError::database_with_context("create_megolm_session", &"connection refused");
    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.code, MatrixErrorCode::Unknown);
    assert_eq!(err.message, "Database error: create_megolm_session");
    assert!(!err.message.contains("connection refused"), "底层错误不应进入 message");
}

/// The masked-message contract must NOT cost us the diagnostic.
///
/// Masking is about what the *client* sees; `cause` is `#[serde(skip)]`, so it
/// never reaches the response body and can safely carry the real error for
/// logs and for `std::error::Error::source()`.
///
/// It used to be dropped entirely: the constructors only handed `err` to
/// `tracing::error!`. In a test binary there is normally no tracing subscriber,
/// so the real database error vanished with no way to recover it — this is how
/// `sync_service::tests::incremental_room_sync_returns_state_delta_not_empty`
/// came to report the unactionable
/// `Internal error: Failed to get room account data, cause: None`.
#[test]
fn context_constructors_preserve_the_inner_error_as_cause() {
    use std::error::Error as _;
    #[derive(Debug)]
    struct Boom;
    impl std::fmt::Display for Boom {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "relation \"room_account_data\" does not exist")
        }
    }
    impl std::error::Error for Boom {}

    let err = ApiError::internal_with_cause("Failed to get room account data", Boom);
    assert_eq!(err.message, "Internal error: Failed to get room account data");
    assert!(!err.message.contains("does not exist"), "inner detail must stay out of message");

    let cause = err.source().expect("cause must be preserved for diagnostics");
    assert!(
        cause.to_string().contains("does not exist"),
        "the real error must be recoverable via Error::source(); got: {cause}"
    );

    // Same for the database flavour.
    let err = ApiError::database_with_cause("create_megolm_session", Boom);
    assert_eq!(err.message, "Database error: create_megolm_session");
    assert!(err.source().is_some(), "database flavour must preserve the cause too");
}

#[test]
fn test_api_error_internal_with_context_omits_inner_error() {
    let err = ApiError::internal_with_context("key_rotation", &"boom");
    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.code, MatrixErrorCode::Unknown);
    assert_eq!(err.message, "Internal error: key_rotation");
    assert!(!err.message.contains("boom"), "底层错误不应进入 message");
}

/// N3: the whole point of `cause` is that it is `#[serde(skip)]` — the raw
/// underlying error may be logged and recovered via `Error::source()`, but it
/// must never appear in the message or in the serialised response body.
#[test]
fn internal_with_cause_never_serialises_the_cause() {
    #[derive(Debug)]
    struct Boom;
    impl std::fmt::Display for Boom {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "relation \"room_account_data\" does not exist")
        }
    }
    impl std::error::Error for Boom {}

    let err = ApiError::internal_with_cause("Failed to get room account data", Boom);
    assert_eq!(err.message, "Internal error: Failed to get room account data");
    assert!(!err.message.contains("does not exist"), "cause must stay out of message");

    let json = serde_json::to_string(&err).expect("ApiError must serialise");
    assert!(!json.contains("does not exist"), "cause must never reach the response body; got: {json}");
    assert!(
        json.contains("Failed to get room account data"),
        "the operation context should remain visible for the client; got: {json}"
    );
}

#[test]
fn test_map_database_macro_expands() {
    use std::error::Error as _;
    // Uses a real `std::error::Error`, which is what production call sites pass
    // (`sqlx::Error` etc.). The macro now **preserves** that error as the cause,
    // so a bare `&str` payload would no longer typecheck — that is intended:
    // masking the message must not discard the diagnostic.
    #[derive(Debug)]
    struct Db(String);
    impl std::fmt::Display for Db {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.0)
        }
    }
    impl std::error::Error for Db {}

    // arm 3：闭包形式，供 `.map_err(map_database!("..."))` 使用。
    let f = crate::map_database!("create_session");
    let err = f(Db("connection refused".into()));
    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.message, "Database error: create_session");
    assert!(!err.message.contains("connection refused"), "detail must stay out of message");
    assert!(err.source().is_some(), "but the detail must survive in the cause");

    // arm 1：`result + literal` 形式。
    let r: Result<(), Db> = Err(Db("boom".into()));
    let mapped = crate::map_database!(r, "load_sessions");
    assert_eq!(mapped.unwrap_err().message, "Database error: load_sessions");
}

#[test]
fn test_api_error_cache() {
    let err = ApiError::cache("redis down");
    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.message, "Cache error: redis down");
}
