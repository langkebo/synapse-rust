//! MatrixErrorCode 映射与 HTTP 状态/errcode 分歧守卫用例。

use super::*;

// -----------------------------------------------------------------------
// MatrixErrorCode::as_str()
// -----------------------------------------------------------------------

#[test]
fn test_matrix_error_code_as_str() {
    assert_eq!(MatrixErrorCode::Forbidden.as_str(), "M_FORBIDDEN");
    assert_eq!(MatrixErrorCode::Unknown.as_str(), "M_UNKNOWN");
    assert_eq!(MatrixErrorCode::NotFound.as_str(), "M_NOT_FOUND");
    assert_eq!(MatrixErrorCode::BadJson.as_str(), "M_BAD_JSON");
    assert_eq!(MatrixErrorCode::Unauthorized.as_str(), "M_UNAUTHORIZED");
    assert_eq!(MatrixErrorCode::Unimplemented.as_str(), "M_UNRECOGNIZED");
    assert_eq!(MatrixErrorCode::UserDeactivated.as_str(), "M_USER_DEACTIVATED");
    assert_eq!(MatrixErrorCode::LimitExceeded.as_str(), "M_LIMIT_EXCEEDED");
    assert_eq!(MatrixErrorCode::RequestTimeout.as_str(), "M_REQUEST_TIMEOUT");
}

#[test]
fn test_matrix_error_code_as_str_all_variants() {
    // Spot-check that every variant returns a non-empty M_ prefixed string
    let codes = [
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
        MatrixErrorCode::BadPagination,
    ];
    for code in &codes {
        let s = code.as_str();
        assert!(s.starts_with("M_"), "as_str() for {code:?} did not start with M_: got {s}");
        assert!(!s.is_empty(), "as_str() for {code:?} returned empty string");
    }
}

// -----------------------------------------------------------------------
// MatrixErrorCode::http_status()
// -----------------------------------------------------------------------

#[test]
fn test_matrix_error_code_http_status() {
    assert_eq!(MatrixErrorCode::Forbidden.http_status(), StatusCode::FORBIDDEN);
    assert_eq!(MatrixErrorCode::NotFound.http_status(), StatusCode::NOT_FOUND);
    assert_eq!(MatrixErrorCode::BadJson.http_status(), StatusCode::BAD_REQUEST);
    assert_eq!(MatrixErrorCode::LimitExceeded.http_status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(MatrixErrorCode::Unimplemented.http_status(), StatusCode::NOT_FOUND);
    assert_eq!(MatrixErrorCode::Unrecognized.http_status(), StatusCode::NOT_FOUND);
    assert_eq!(MatrixErrorCode::Unknown.http_status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(MatrixErrorCode::Unauthorized.http_status(), StatusCode::UNAUTHORIZED);
    assert_eq!(MatrixErrorCode::ServerNotTrusted.http_status(), StatusCode::BAD_GATEWAY);
    assert_eq!(MatrixErrorCode::TooLarge.http_status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(MatrixErrorCode::RequestTimeout.http_status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(MatrixErrorCode::UserInUse.http_status(), StatusCode::BAD_REQUEST);
}

#[test]
fn test_matrix_error_code_http_status_all_variants() {
    // Verify every variant's http_status matches its expected grouping
    let auth_codes = [MatrixErrorCode::UnknownToken, MatrixErrorCode::MissingToken, MatrixErrorCode::Unauthorized];
    for code in &auth_codes {
        assert_eq!(code.http_status(), StatusCode::UNAUTHORIZED, "{code:?} should be UNAUTHORIZED");
    }

    let bad_request_codes = [
        MatrixErrorCode::BadJson,
        MatrixErrorCode::NotJson,
        MatrixErrorCode::InvalidUsername,
        MatrixErrorCode::UserInUse,
        MatrixErrorCode::InvalidRoomState,
        MatrixErrorCode::UnsupportedRoomVersion,
        MatrixErrorCode::IncompatibleRoomVersion,
        MatrixErrorCode::BadState,
        MatrixErrorCode::CaptchaNeeded,
        MatrixErrorCode::CaptchaInvalid,
        MatrixErrorCode::MissingParam,
        MatrixErrorCode::InvalidParam,
        MatrixErrorCode::ThreepidNotFound,
        MatrixErrorCode::BadPagination,
    ];
    for code in &bad_request_codes {
        assert_eq!(code.http_status(), StatusCode::BAD_REQUEST, "{code:?} should be BAD_REQUEST");
    }

    // COMPAT-03: M_UNRECOGNIZED variants normalize to 404, not 400/501.
    let not_found_codes = [
        MatrixErrorCode::NotFound,
        MatrixErrorCode::Unrecognized,
        MatrixErrorCode::Unimplemented,
        MatrixErrorCode::UnknownDevice,
    ];
    for code in &not_found_codes {
        assert_eq!(code.http_status(), StatusCode::NOT_FOUND, "{code:?} should be NOT_FOUND");
    }

    let forbidden_codes = [
        MatrixErrorCode::Forbidden,
        MatrixErrorCode::UserDeactivated,
        MatrixErrorCode::ThreepidAuthFailed,
        MatrixErrorCode::ThreepidDenied,
        MatrixErrorCode::GuestAccessForbidden,
        MatrixErrorCode::ResourceLimitExceeded,
        MatrixErrorCode::CannotLeaveServerNoticeRoom,
    ];
    for code in &forbidden_codes {
        assert_eq!(code.http_status(), StatusCode::FORBIDDEN, "{code:?} should be FORBIDDEN");
    }

    let conflict_codes = [MatrixErrorCode::RoomInUse, MatrixErrorCode::ThreepidInUse, MatrixErrorCode::Exclusive];
    for code in &conflict_codes {
        assert_eq!(code.http_status(), StatusCode::CONFLICT, "{code:?} should be CONFLICT");
    }
}

// -----------------------------------------------------------------------
// BE-2: HTTP status / errcode divergence guard
// -----------------------------------------------------------------------

/// Every constructor that pins a *fixed* `(kind, code)` pair, as
/// `(name, ApiError)`.
///
/// `conflict_with` and the `with_code` builder are deliberately excluded:
/// they are open escape hatches that accept an arbitrary errcode.
///
/// NB: when adding an `ApiError` constructor, add it here too — this list is
/// exactly what the divergence guard iterates over.
fn all_fixed_api_error_constructors() -> Vec<(&'static str, ApiError)> {
    vec![
        ("bad_request", ApiError::bad_request("x")),
        ("bad_request_unknown", ApiError::bad_request_unknown("x")),
        ("unknown_pos", ApiError::unknown_pos("x")),
        ("bad_pagination", ApiError::bad_pagination("x")),
        ("key_too_large", ApiError::key_too_large("x")),
        ("profile_too_large", ApiError::profile_too_large("x")),
        ("unauthorized", ApiError::unauthorized("x")),
        ("invalid_credentials", ApiError::invalid_credentials()),
        ("forbidden", ApiError::forbidden("x")),
        ("not_found", ApiError::not_found("x")),
        ("not_implemented", ApiError::not_implemented("x")),
        ("conflict", ApiError::conflict("x")),
        ("internal", ApiError::internal("x")),
        ("service_unavailable", ApiError::service_unavailable("x")),
        ("bad_gateway", ApiError::bad_gateway("x")),
        ("content_scan_failed", ApiError::content_scan_failed("x")),
        ("content_scan_disabled", ApiError::content_scan_disabled("x")),
        ("fed_proxy_destination_denied", ApiError::fed_proxy_destination_denied("x")),
        ("fed_proxy_path_not_allowed", ApiError::fed_proxy_path_not_allowed("x")),
        ("fed_proxy_connection_failed", ApiError::fed_proxy_connection_failed("x")),
        ("not_supported", ApiError::not_supported("x")),
        ("database_with_context", ApiError::database_with_context("x", &"y")),
        ("internal_with_context", ApiError::internal_with_context("x", &"y")),
        ("database", ApiError::database("x")),
        ("database_with_cause", ApiError::database_with_cause("x", io_err())),
        ("internal_with_cause", ApiError::internal_with_cause("x", io_err())),
        ("internal_with_boxed_cause", ApiError::internal_with_boxed_cause("x", Box::new(io_err()))),
        ("cache", ApiError::cache("x")),
        ("gone", ApiError::gone("x")),
        ("authentication", ApiError::authentication("x")),
        ("validation", ApiError::validation("x")),
        ("invalid_input", ApiError::invalid_input("x")),
        ("crypto", ApiError::crypto("x")),
        ("rate_limited", ApiError::rate_limited("x")),
        ("rate_limited_with_retry", ApiError::rate_limited_with_retry(1000)),
        ("missing_token", ApiError::missing_token("Missing access token")),
        ("not_json", ApiError::not_json("x")),
        ("user_deactivated", ApiError::user_deactivated("x")),
        ("invalid_username", ApiError::invalid_username("x")),
        ("user_in_use", ApiError::user_in_use("x")),
        ("room_in_use", ApiError::room_in_use("x")),
        ("invalid_room_state", ApiError::invalid_room_state("x")),
        ("threepid_in_use", ApiError::threepid_in_use("x")),
        ("threepid_not_found", ApiError::threepid_not_found("x")),
        ("threepid_auth_failed", ApiError::threepid_auth_failed("x")),
        ("threepid_denied", ApiError::threepid_denied("x")),
        ("server_not_trusted", ApiError::server_not_trusted("x")),
        ("unsupported_room_version", ApiError::unsupported_room_version("x")),
        ("incompatible_room_version", ApiError::incompatible_room_version("x")),
        ("bad_state", ApiError::bad_state("x")),
        ("guest_access_forbidden", ApiError::guest_access_forbidden("x")),
        ("captcha_needed", ApiError::captcha_needed("x")),
        ("captcha_invalid", ApiError::captcha_invalid("x")),
        ("missing_param", ApiError::missing_param("x")),
        ("invalid_param", ApiError::invalid_param("x")),
        ("too_large", ApiError::too_large("x")),
        ("exclusive", ApiError::exclusive("x")),
        ("resource_limit_exceeded", ApiError::resource_limit_exceeded("x")),
        ("cannot_leave_server_notice_room", ApiError::cannot_leave_server_notice_room("x")),
        ("unknown", ApiError::unknown("x")),
        ("unrecognized", ApiError::unrecognized("x")),
        ("request_timeout", ApiError::request_timeout("x")),
        ("decryption_error", ApiError::decryption_error("x")),
        ("encryption_error", ApiError::encryption_error("x")),
    ]
}

fn io_err() -> std::io::Error {
    std::io::Error::other("y")
}

fn is_registered_status_divergence(kind: ApiErrorKind, code: MatrixErrorCode) -> bool {
    STATUS_DIVERGENCE_WHITELIST.iter().any(|(k, c)| *k == kind && *c == code)
}

/// `ApiError::into_response` derives the HTTP status from `kind` while the
/// errcode comes from `code`. Any constructor whose `kind` status differs
/// from its `code` spec status is a "divergence" and must be registered in
/// `STATUS_DIVERGENCE_WHITELIST`.
#[test]
fn test_api_error_status_divergences_are_registered() {
    let mut unregistered = Vec::new();
    for (name, err) in all_fixed_api_error_constructors() {
        let kind_status = err.kind.default_http_status();
        let code_status = err.code.http_status();
        if kind_status != code_status && !is_registered_status_divergence(err.kind, err.code) {
            unregistered.push(format!("{name}: kind={:?}({kind_status}) code={:?}({code_status})", err.kind, err.code));
        }
    }
    assert!(
        unregistered.is_empty(),
        "unregistered HTTP status divergence(s) — fix the constructor or add to STATUS_DIVERGENCE_WHITELIST:\n{}",
        unregistered.join("\n")
    );
}

/// The registry must not rot: every entry must be both *reachable* through a
/// constructor and *actually divergent*. A stale entry is a bug.
#[test]
fn test_status_divergence_whitelist_has_no_stale_entries() {
    let observed: Vec<(ApiErrorKind, MatrixErrorCode)> = all_fixed_api_error_constructors()
        .into_iter()
        .filter(|(_, err)| err.kind.default_http_status() != err.code.http_status())
        .map(|(_, err)| (err.kind, err.code))
        .collect();

    for entry in STATUS_DIVERGENCE_WHITELIST {
        assert!(
                observed.contains(entry),
                "STATUS_DIVERGENCE_WHITELIST entry {entry:?} is stale — no constructor produces it (or it no longer diverges)"
            );
    }
    for pair in &observed {
        assert!(
            is_registered_status_divergence(pair.0, pair.1),
            "constructor divergence {pair:?} is missing from STATUS_DIVERGENCE_WHITELIST"
        );
    }
}

/// Mutation-check (铁律 8): prove the guard can actually fail. A real
/// divergence nobody registered must be rejected; a registered one accepted.
#[test]
fn test_status_divergence_guard_can_fail() {
    // Forbidden(403) + M_NOT_FOUND(404) is a genuine divergence, unregistered.
    assert!(!is_registered_status_divergence(ApiErrorKind::Forbidden, MatrixErrorCode::NotFound));
    // Sanity: a registered divergence is accepted.
    assert!(is_registered_status_divergence(ApiErrorKind::Gone, MatrixErrorCode::NotFound));
}

/// BE-7：`M_UNKNOWN` 是 catch-all，同一 errcode 在 400/409/500/501/503 上
/// 各表示一件事。只读 `errcode` 的客户端无法区分，所以这张表必须**穷尽**
/// 且**不腐化**：任何产出 `M_UNKNOWN` 的 kind 都要登记，登记过的 kind 也必须
/// 仍可达。
#[test]
fn test_m_unknown_meanings_table_is_exhaustive() {
    let observed: Vec<ApiErrorKind> = all_fixed_api_error_constructors()
        .into_iter()
        .filter(|(_, err)| err.code == MatrixErrorCode::Unknown)
        .map(|(_, err)| err.kind)
        .collect();

    for kind in &observed {
        assert!(
            M_UNKNOWN_MEANINGS.iter().any(|(k, _)| k == kind),
            "kind {kind:?} produces M_UNKNOWN but is not registered in M_UNKNOWN_MEANINGS"
        );
    }
    for (kind, constructor) in M_UNKNOWN_MEANINGS {
        assert!(
            observed.contains(kind),
            "M_UNKNOWN_MEANINGS entry `{constructor}` ({kind:?}) is stale — no constructor produces M_UNKNOWN for it"
        );
    }

    // 五种状态码缺一不可，否则「同码多义」只是换了个地方藏起来。
    let mut statuses: Vec<u16> =
        M_UNKNOWN_MEANINGS.iter().map(|(kind, _)| kind.default_http_status().as_u16()).collect();
    statuses.sort_unstable();
    statuses.dedup();
    assert_eq!(
        statuses,
        vec![400, 409, 500, 501, 502, 503],
        "M_UNKNOWN must stay registered for 400/409/500/501/502/503"
    );
}
