//! ApiResponse / 状态码收敛 / From 转换 / sqlx 错误映射与 BE 契约用例。

use super::*;

// -----------------------------------------------------------------------
// ApiResponse::into_response 与 MatrixErrorCode::http_status 收敛一致性
// -----------------------------------------------------------------------

/// 全量 errcode 变体：ApiResponse 的 errcode→状态码必须与
/// MatrixErrorCode::http_status() 完全一致，防止第三套硬编码映射漂移。
fn all_error_codes() -> Vec<MatrixErrorCode> {
    vec![
        MatrixErrorCode::Forbidden,
        MatrixErrorCode::UnknownToken,
        MatrixErrorCode::MissingToken,
        MatrixErrorCode::BadJson,
        MatrixErrorCode::NotJson,
        MatrixErrorCode::NotFound,
        MatrixErrorCode::LimitExceeded,
        MatrixErrorCode::Unknown,
        MatrixErrorCode::Unrecognized,
        MatrixErrorCode::Unauthorized,
        MatrixErrorCode::UserDeactivated,
        MatrixErrorCode::UserInUse,
        MatrixErrorCode::InvalidUsername,
        MatrixErrorCode::RoomInUse,
        MatrixErrorCode::InvalidRoomState,
        MatrixErrorCode::ThreepidInUse,
        MatrixErrorCode::ThreepidNotFound,
        MatrixErrorCode::ThreepidAuthFailed,
        MatrixErrorCode::ThreepidDenied,
        MatrixErrorCode::ServerNotTrusted,
        MatrixErrorCode::UnsupportedRoomVersion,
        MatrixErrorCode::IncompatibleRoomVersion,
        MatrixErrorCode::BadState,
        MatrixErrorCode::GuestAccessForbidden,
        MatrixErrorCode::CaptchaNeeded,
        MatrixErrorCode::CaptchaInvalid,
        MatrixErrorCode::MissingParam,
        MatrixErrorCode::InvalidParam,
        MatrixErrorCode::TooLarge,
        MatrixErrorCode::Exclusive,
        MatrixErrorCode::ResourceLimitExceeded,
        MatrixErrorCode::CannotLeaveServerNoticeRoom,
        MatrixErrorCode::Unimplemented,
        MatrixErrorCode::RequestTimeout,
        MatrixErrorCode::UserLimitExceeded,
        MatrixErrorCode::UnknownPos,
        MatrixErrorCode::KeyTooLarge,
        MatrixErrorCode::ProfileTooLarge,
        MatrixErrorCode::BadPagination,
    ]
}

#[test]
fn test_api_response_status_covers_previously_missing_errcodes() {
    use axum::response::IntoResponse;
    // 之前 ApiResponse::into_response 的硬编码 match 缺失这些 errcode（落 500），
    // 收敛到 MatrixErrorCode::from_str + http_status() 后应正确。
    let cases: &[(&str, StatusCode)] = &[
        ("M_REQUEST_TIMEOUT", StatusCode::GATEWAY_TIMEOUT),
        ("M_UNKNOWN_POS", StatusCode::BAD_REQUEST),
        ("M_USER_LIMIT_EXCEEDED", StatusCode::TOO_MANY_REQUESTS),
        ("M_USER_DEACTIVATED", StatusCode::FORBIDDEN),
        ("M_GUEST_ACCESS_FORBIDDEN", StatusCode::FORBIDDEN),
        ("M_RESOURCE_LIMIT_EXCEEDED", StatusCode::FORBIDDEN),
        ("M_CANNOT_LEAVE_SERVER_NOTICE_ROOM", StatusCode::FORBIDDEN),
        ("M_THREEPID_AUTH_FAILED", StatusCode::FORBIDDEN),
        ("M_THREEPID_DENIED", StatusCode::FORBIDDEN),
        ("M_THREEPID_NOT_FOUND", StatusCode::BAD_REQUEST),
        ("M_EXCLUSIVE", StatusCode::CONFLICT),
        ("M_UNSUPPORTED_ROOM_VERSION", StatusCode::BAD_REQUEST),
        ("M_INCOMPATIBLE_ROOM_VERSION", StatusCode::BAD_REQUEST),
        ("M_UNRECOGNIZED", StatusCode::NOT_FOUND),
    ];
    for (errcode, expected) in cases {
        let resp = ApiResponse::<serde_json::Value>::error("x".to_string(), (*errcode).to_string());
        assert_eq!(resp.into_response().status(), *expected, "errcode={errcode}");
    }
}

#[test]
fn test_api_response_unknown_errcode_falls_back_to_internal_error() {
    use axum::response::IntoResponse;
    let resp = ApiResponse::<serde_json::Value>::error("x".to_string(), "M_NOT_A_REAL_CODE".to_string());
    assert_eq!(resp.into_response().status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[test]
fn test_api_response_status_converges_with_matrix_error_code_http_status() {
    use axum::response::IntoResponse;
    // 遍历所有唯一 errcode 字符串，ApiResponse 状态码必须等于
    // MatrixErrorCode::from_str → http_status() 单一映射源。
    // 注意 Unimplemented 与 Unrecognized 共享 "M_UNRECOGNIZED"（by-design，
    // 见 as_str），故按唯一 errcode 去重后以 from_str 结果为准。
    let mut seen = std::collections::HashSet::new();
    for code in all_error_codes() {
        let errcode = code.as_str().to_string();
        if !seen.insert(errcode.clone()) {
            continue;
        }
        let resp = ApiResponse::<serde_json::Value>::error("x".to_string(), errcode.clone());
        let status = resp.into_response().status();
        let expected =
            MatrixErrorCode::from_str(&errcode).map(|c| c.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            status, expected,
            "ApiResponse 状态码 {status} 与 from_str({errcode})→http_status {expected:?} 漂移"
        );
    }
}

/// as_str 与 from_str 互逆性：新增变体时若 from_str 漏加字符串映射，
/// 此测试会在 round-trip 处失败。Unimplemented 与 Unrecognized 共享
/// "M_UNRECOGNIZED"（by-design），单独跳过。
#[test]
fn test_matrix_error_code_as_str_round_trips_through_from_str() {
    for code in all_error_codes() {
        let s = code.as_str();
        let parsed = MatrixErrorCode::from_str(s);
        assert!(parsed.is_some(), "as_str({s}) 无法被 from_str 解析，from_str 漏了映射（{code:?}）");
        if code == MatrixErrorCode::Unimplemented {
            continue;
        }
        assert_eq!(parsed.unwrap(), code, "as_str→from_str round-trip 不对称（{code:?}）");
    }
}

// -----------------------------------------------------------------------
// MatrixErrorCode Display
// -----------------------------------------------------------------------

#[test]
fn test_matrix_error_code_display() {
    assert_eq!(format!("{}", MatrixErrorCode::Forbidden), "M_FORBIDDEN");
    assert_eq!(format!("{}", MatrixErrorCode::NotFound), "M_NOT_FOUND");
    assert_eq!(format!("{}", MatrixErrorCode::Unknown), "M_UNKNOWN");
}

// -----------------------------------------------------------------------
// ApiErrorKind
// -----------------------------------------------------------------------

#[test]
fn test_api_error_kind_default_http_status() {
    assert_eq!(ApiErrorKind::BadRequest.default_http_status(), StatusCode::BAD_REQUEST);
    assert_eq!(ApiErrorKind::Unauthorized.default_http_status(), StatusCode::UNAUTHORIZED);
    assert_eq!(ApiErrorKind::Forbidden.default_http_status(), StatusCode::FORBIDDEN);
    assert_eq!(ApiErrorKind::NotFound.default_http_status(), StatusCode::NOT_FOUND);
    assert_eq!(ApiErrorKind::Conflict.default_http_status(), StatusCode::CONFLICT);
    assert_eq!(ApiErrorKind::Gone.default_http_status(), StatusCode::GONE);
    assert_eq!(ApiErrorKind::PayloadTooLarge.default_http_status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(ApiErrorKind::RateLimited.default_http_status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(ApiErrorKind::Internal.default_http_status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(ApiErrorKind::NotImplemented.default_http_status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(ApiErrorKind::Timeout.default_http_status(), StatusCode::GATEWAY_TIMEOUT);
}

#[test]
fn test_api_error_kind_serde_roundtrip() {
    let variants = [
        ApiErrorKind::BadRequest,
        ApiErrorKind::Unauthorized,
        ApiErrorKind::Forbidden,
        ApiErrorKind::NotFound,
        ApiErrorKind::Conflict,
        ApiErrorKind::Gone,
        ApiErrorKind::PayloadTooLarge,
        ApiErrorKind::RateLimited,
        ApiErrorKind::Internal,
        ApiErrorKind::NotImplemented,
        ApiErrorKind::Timeout,
    ];
    for variant in &variants {
        let json = serde_json::to_string(variant).expect("serialize");
        let deserialized: ApiErrorKind = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(*variant, deserialized, "roundtrip failed for {variant:?}");
    }
}

// -----------------------------------------------------------------------
// Send + Sync (required by Axum)
// -----------------------------------------------------------------------

#[test]
fn test_error_types_are_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ApiError>();
    assert_send_sync::<MatrixErrorCode>();
    assert_send_sync::<ApiErrorKind>();
    assert_send_sync::<ApiResponse<String>>();
}

// -----------------------------------------------------------------------
// From impls
// -----------------------------------------------------------------------

#[test]
fn test_from_serde_json_error() {
    let serde_err = serde_json::from_str::<i32>("not a number").unwrap_err();
    let api_err: ApiError = serde_err.into();
    assert_eq!(api_err.kind, ApiErrorKind::BadRequest);
    assert_eq!(api_err.code, MatrixErrorCode::NotJson);
}

#[test]
fn test_from_parse_int_error() {
    let parse_err = "abc".parse::<i32>().unwrap_err();
    let api_err: ApiError = parse_err.into();
    assert_eq!(api_err.kind, ApiErrorKind::BadRequest);
    assert_eq!(api_err.code, MatrixErrorCode::InvalidParam);
}

#[test]
fn test_from_utf8_error() {
    let bytes = vec![0xFF, 0xFE, 0x00];
    let utf8_err = String::from_utf8(bytes).unwrap_err();
    let api_err: ApiError = utf8_err.into();
    assert_eq!(api_err.kind, ApiErrorKind::BadRequest);
    assert_eq!(api_err.code, MatrixErrorCode::InvalidParam);
    assert_eq!(api_err.message, "Invalid UTF-8 encoding");
}

// -----------------------------------------------------------------------
// ApiResponse
// -----------------------------------------------------------------------

#[test]
fn test_api_response_success() {
    let resp: ApiResponse<i32> = ApiResponse::success(42);
    assert_eq!(resp.status, "ok");
    assert_eq!(resp.data, Some(42));
    assert!(resp.error.is_none());
    assert!(resp.errcode.is_none());
    assert!(resp.retry_after_ms.is_none());
}

#[test]
fn test_api_response_error() {
    let resp: ApiResponse<()> = ApiResponse::error("bad things".into(), "M_UNKNOWN".into());
    assert_eq!(resp.status, "error");
    assert!(resp.data.is_none());
    assert_eq!(resp.error.as_deref(), Some("bad things"));
    assert_eq!(resp.errcode.as_deref(), Some("M_UNKNOWN"));
    assert!(resp.retry_after_ms.is_none());
}

#[test]
fn test_api_response_error_with_retry() {
    let resp: ApiResponse<()> = ApiResponse::error_with_retry("rate limited".into(), "M_LIMIT_EXCEEDED".into(), 5000);
    assert_eq!(resp.status, "error");
    assert!(resp.data.is_none());
    assert_eq!(resp.error.as_deref(), Some("rate limited"));
    assert_eq!(resp.errcode.as_deref(), Some("M_LIMIT_EXCEEDED"));
    assert_eq!(resp.retry_after_ms, Some(5000));
}

// -----------------------------------------------------------------------
// From<sqlx::Error> structured unique-violation classification (#19)
// -----------------------------------------------------------------------

/// A mock sqlx database error whose SQLSTATE is a unique violation (23505)
/// but whose display/debug text deliberately does NOT contain the magic
/// substrings ("duplicate key", "unique constraint", "23505", ...) the old
/// string-matching logic relied on. This proves classification is driven by
/// the structured error kind, not by text matching.
#[derive(Debug)]
struct MockUniqueViolationError;

impl std::fmt::Display for MockUniqueViolationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("boom")
    }
}

impl std::error::Error for MockUniqueViolationError {}

impl sqlx::error::DatabaseError for MockUniqueViolationError {
    fn message(&self) -> &str {
        "boom"
    }

    fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
        Some("23505".into())
    }

    fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
        self
    }

    fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
        self
    }

    fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        self
    }

    fn kind(&self) -> sqlx::error::ErrorKind {
        sqlx::error::ErrorKind::UniqueViolation
    }
}

#[test]
fn test_from_sqlx_unique_violation_is_structured_not_string_matched() {
    let err: ApiError = sqlx::Error::Database(Box::new(MockUniqueViolationError)).into();
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.message, "A duplicate entry was found");
}

#[test]
fn test_from_sqlx_row_not_found_maps_to_database_error() {
    let err: ApiError = sqlx::Error::RowNotFound.into();
    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.message, "A database error occurred");
}

/// ARCH-03「未实现语义表」的可执行版本 —— 契约文档
/// `docs/synapse-rust/ROUTE_CONTRACT.md` 的同名表就是这三行。
///
/// 三者必须**同时**不同：把 `not_supported` 改回 404、或把 `internal` 映射成 501，
/// 都会让"端点不存在 / 端点存在但不支持 / 服务器坏了"重新混成一套语义。
#[test]
fn arch03_unimplemented_semantics_table_is_pinned() {
    use axum::http::StatusCode;

    let not_provided = ApiError::not_implemented("endpoint not provided");
    // 注意 wire 值：`MatrixErrorCode::Unimplemented` 与 `Unrecognized` **共用**同一个
    // 线上字符串 `M_UNRECOGNIZED`（见 `MatrixErrorCode::as_str` 的既有用例），
    // 内部靠 `is_not_implemented()` 区分。契约只承诺 wire 值，所以这里断言 wire 值。
    assert_eq!(not_provided.code.as_str(), "M_UNRECOGNIZED", "404 配 M_UNRECOGNIZED（端点/能力整体不提供）");
    assert_eq!(not_provided.http_status(), StatusCode::NOT_FOUND);
    assert!(not_provided.is_not_implemented(), "「未实现」的内部标记必须保留，否则运维侧分不清缺端点与打错路径");

    let field_unsupported = ApiError::not_supported("erase=true is not supported");
    assert_eq!(field_unsupported.code, MatrixErrorCode::Unknown, "501 配 M_UNKNOWN（端点可用，字段/扩展被拒）");
    assert_eq!(field_unsupported.http_status(), StatusCode::NOT_IMPLEMENTED);

    // 404 与 501 是两个不同状态码，ARCH-03 明确禁止合并。
    assert_ne!(
        not_provided.http_status(),
        field_unsupported.http_status(),
        "404 与 501 的区分是刻意的：合并后客户端分不清「换端点」还是「去掉某个字段」"
    );
    assert_ne!(not_provided.code.as_str(), field_unsupported.code.as_str());

    // 反向：真实内部错误不能被伪装成 404/501。
    let internal = ApiError::internal("database unavailable");
    assert_eq!(internal.http_status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(internal.code.as_str(), "M_UNKNOWN");
    assert!(!internal.is_not_implemented());
    assert_ne!(internal.http_status(), not_provided.http_status());
    assert_ne!(internal.http_status(), field_unsupported.http_status());
}

/// BE-9：410 的响应体必须与其它错误同形。`message` 只是字符串，
/// 不允许因为"看起来像 JSON"就改成结构化响应——否则同一 errcode 的
/// 响应形状取决于调用方传了什么文本，客户端无法稳定解析。
#[tokio::test]
async fn be09_gone_response_uses_the_standard_error_envelope() {
    use axum::body::to_bytes;
    use axum::http::StatusCode;

    let looks_like_json = r#"{"deactivated":true,"errcode":"M_FORBIDDEN"}"#;
    let response = ApiError::gone(looks_like_json).into_response();

    assert_eq!(response.status(), StatusCode::GONE);
    let raw = to_bytes(response.into_body(), usize::MAX).await.expect("body must be readable");
    let body: serde_json::Value = serde_json::from_slice(&raw).expect("body must be JSON");

    assert_eq!(body["errcode"], MatrixErrorCode::NotFound.as_str());
    assert_eq!(body["error"], looks_like_json, "message 必须原样作为字符串回显，不能被当成结构化载荷展开");
    assert!(body.get("deactivated").is_none(), "message 里的字段不得提升到响应顶层");
    assert_eq!(body.as_object().map(|obj| obj.len()), Some(2), "响应体只允许标准 {{errcode, error}} 两个字段");
}

/// BE-7：`M_UNKNOWN` 同码多义时，响应体必须带机器可读 `meaning`，
/// 取值与 `M_UNKNOWN_MEANINGS` 一致；五种状态码各对应唯一含义。
#[tokio::test]
async fn be07_m_unknown_responses_carry_a_machine_readable_meaning() {
    use axum::body::to_bytes;

    let cases: Vec<(&str, ApiError)> = vec![
        ("bad_request_unknown", ApiError::bad_request_unknown("unknown login type")),
        ("conflict", ApiError::conflict("state changed concurrently")),
        ("internal", ApiError::internal("bug")),
        ("not_supported", ApiError::not_supported("capability not implemented")),
        ("service_unavailable", ApiError::service_unavailable("maintenance")),
    ];

    let mut statuses = Vec::new();
    for (expected_meaning, err) in cases {
        assert_eq!(err.code, MatrixErrorCode::Unknown);
        assert_eq!(err.unknown_meaning(), Some(expected_meaning), "meaning 必须与登记表一致");

        let status = err.http_status();
        statuses.push(status.as_u16());

        let response = err.into_response();
        assert_eq!(response.status(), status);
        let raw = to_bytes(response.into_body(), usize::MAX).await.expect("body must be readable");
        let body: serde_json::Value = serde_json::from_slice(&raw).expect("body must be JSON");
        assert_eq!(body["errcode"], "M_UNKNOWN");
        assert_eq!(body["meaning"], expected_meaning, "M_UNKNOWN 响应体必须带机器可读 meaning（BE-7）");
    }

    statuses.sort_unstable();
    statuses.dedup();
    assert_eq!(statuses, vec![400, 409, 500, 501, 503], "五个 M_UNKNOWN 状态码必须都被覆盖");
}

/// BE-7：非 `M_UNKNOWN` 响应体保持 `{errcode, error}` 形状，不得新增 `meaning`。
#[tokio::test]
async fn be07_non_unknown_responses_omit_meaning() {
    use axum::body::to_bytes;

    for err in [ApiError::forbidden("no access"), ApiError::not_found("missing"), ApiError::gone("gone")] {
        let code = err.code_str();
        assert_eq!(err.unknown_meaning(), None, "{code} 不是 M_UNKNOWN，不应有 meaning");
        let response = err.into_response();
        let raw = to_bytes(response.into_body(), usize::MAX).await.expect("body must be readable");
        let body: serde_json::Value = serde_json::from_slice(&raw).expect("body must be JSON");
        assert!(body.get("meaning").is_none(), "{code} 的响应体不得出现 meaning");
    }
}

/// BE-7：登记表的含义必须非空且互不重复，否则 `meaning` 字段失去判别力。
#[test]
fn be07_m_unknown_meanings_are_unique_and_non_empty() {
    let mut meanings: Vec<&str> = M_UNKNOWN_MEANINGS.iter().map(|(_, meaning)| *meaning).collect();
    for meaning in &meanings {
        assert!(!meaning.trim().is_empty(), "M_UNKNOWN_MEANINGS 不得出现空含义");
    }
    let total = meanings.len();
    meanings.sort_unstable();
    meanings.dedup();
    assert_eq!(meanings.len(), total, "M_UNKNOWN_MEANINGS 的含义必须互不重复");
}
