//! Display / Debug / PartialEq / kind 判定与访问器用例。

use super::*;

// -----------------------------------------------------------------------
// ApiError Display formatting
// -----------------------------------------------------------------------

#[test]
fn test_api_error_display_without_source() {
    let err = ApiError::bad_request("test message");
    assert_eq!(format!("{}", err), "M_BAD_JSON: test message");
}

#[test]
fn test_api_error_display_internal_message() {
    let err = ApiError::internal("something went wrong");
    assert_eq!(format!("{}", err), "M_UNKNOWN: something went wrong");
}

#[test]
fn test_api_error_debug_not_empty() {
    let err = ApiError::forbidden("debug test");
    assert!(!format!("{:?}", err).is_empty());
}

#[test]
fn test_api_error_display_contains_message() {
    let err = ApiError::not_found("resource not found");
    assert!(format!("{}", err).contains("resource not found"));
    assert!(format!("{}", err).contains("M_NOT_FOUND"));
}

// -----------------------------------------------------------------------
// ApiError PartialEq
// -----------------------------------------------------------------------

#[test]
fn test_api_error_partial_eq_equal() {
    let err1 = ApiError::bad_request("msg");
    let err2 = ApiError::bad_request("msg");
    assert_eq!(err1, err2);
}

#[test]
fn test_api_error_partial_eq_different_kind() {
    let err1 = ApiError::bad_request("msg");
    let err2 = ApiError::forbidden("msg");
    assert_ne!(err1, err2);
}

#[test]
fn test_api_error_partial_eq_different_message() {
    let err1 = ApiError::bad_request("msg one");
    let err2 = ApiError::bad_request("msg two");
    assert_ne!(err1, err2);
}

// -----------------------------------------------------------------------
// ApiError builder methods
// -----------------------------------------------------------------------

#[test]
fn test_api_error_with_code() {
    let err = ApiError::bad_request("msg").with_code(MatrixErrorCode::InvalidParam);
    assert_eq!(err.code, MatrixErrorCode::InvalidParam);
}

// -----------------------------------------------------------------------
// ApiError predicate methods
// -----------------------------------------------------------------------

#[test]
fn test_api_error_is_bad_request() {
    assert!(ApiError::bad_request("msg").is_bad_request());
    assert!(!ApiError::forbidden("msg").is_bad_request());
}

#[test]
fn test_api_error_is_unauthorized() {
    assert!(ApiError::unauthorized("msg").is_unauthorized());
    assert!(!ApiError::bad_request("msg").is_unauthorized());
}

#[test]
fn test_api_error_is_forbidden() {
    assert!(ApiError::forbidden("msg").is_forbidden());
    assert!(!ApiError::bad_request("msg").is_forbidden());
}

#[test]
fn test_api_error_is_not_found() {
    assert!(ApiError::not_found("msg").is_not_found());
    assert!(!ApiError::bad_request("msg").is_not_found());
}

#[test]
fn test_api_error_is_conflict() {
    assert!(ApiError::conflict("msg").is_conflict());
    assert!(!ApiError::bad_request("msg").is_conflict());
}

#[test]
fn test_api_error_is_gone() {
    assert!(ApiError::gone("msg").is_gone());
    assert!(!ApiError::bad_request("msg").is_gone());
}

#[test]
fn test_api_error_is_rate_limited() {
    assert!(ApiError::rate_limited("msg").is_rate_limited());
    assert!(!ApiError::bad_request("msg").is_rate_limited());
}

#[test]
fn test_api_error_is_internal() {
    assert!(ApiError::internal("msg").is_internal());
    assert!(!ApiError::bad_request("msg").is_internal());
}

#[test]
fn test_api_error_is_not_implemented() {
    assert!(ApiError::not_implemented("msg").is_not_implemented());
    assert!(!ApiError::bad_request("msg").is_not_implemented());
}

#[test]
fn test_api_error_is_timeout() {
    assert!(ApiError::request_timeout("msg").is_timeout());
    assert!(!ApiError::bad_request("msg").is_timeout());
}

#[test]
fn test_api_error_code_is() {
    let err = ApiError::bad_request("msg");
    assert!(err.code_is(MatrixErrorCode::BadJson));
    assert!(!err.code_is(MatrixErrorCode::NotFound));
}

// -----------------------------------------------------------------------
// ApiError accessor methods
// -----------------------------------------------------------------------

#[test]
fn test_api_error_code_accessor() {
    let err = ApiError::forbidden("msg");
    assert_eq!(err.code(), &MatrixErrorCode::Forbidden);
    assert_eq!(err.matrix_code(), MatrixErrorCode::Forbidden);
    assert_eq!(err.code_str(), "M_FORBIDDEN");
}

#[test]
fn test_api_error_message_for_internal() {
    let err = ApiError::internal("secret details");
    // `message()` masks the internal details for clients
    assert_eq!(err.message(), "An internal error occurred");
}

#[test]
fn test_api_error_message_for_non_internal() {
    let err = ApiError::bad_request("bad input");
    assert_eq!(err.message(), "bad input");
}

#[test]
fn test_api_error_internal_message() {
    let err = ApiError::internal("secret details");
    assert_eq!(err.internal_message(), "secret details");
}

#[test]
fn test_api_error_http_status() {
    let err = ApiError::not_found("gone");
    assert_eq!(err.http_status(), StatusCode::NOT_FOUND);

    let err = ApiError::forbidden("no access");
    assert_eq!(err.http_status(), StatusCode::FORBIDDEN);
}

#[test]
fn test_api_error_retry_after_ms_for_rate_limited_without_cause() {
    let err = ApiError::rate_limited("slow down");
    assert_eq!(err.retry_after_ms(), Some(5000));
}

#[test]
fn test_api_error_retry_after_ms_for_rate_limited_with_retry() {
    let err = ApiError::rate_limited_with_retry(3000);
    assert_eq!(err.retry_after_ms(), Some(3000));
}

#[test]
fn test_api_error_retry_after_ms_for_non_rate_limited() {
    let err = ApiError::bad_request("nope");
    assert_eq!(err.retry_after_ms(), None);
}

#[test]
fn test_api_error_domain_constructors() {
    // user_deactivated
    let err = ApiError::user_deactivated("account disabled");
    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.code, MatrixErrorCode::UserDeactivated);

    // invalid_username
    let err = ApiError::invalid_username("bad chars");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::InvalidUsername);

    // user_in_use
    let err = ApiError::user_in_use("user taken");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::UserInUse);

    // room_in_use
    let err = ApiError::room_in_use("room in use");
    assert_eq!(err.kind, ApiErrorKind::Conflict);
    assert_eq!(err.code, MatrixErrorCode::RoomInUse);

    // invalid_room_state
    let err = ApiError::invalid_room_state("wrong state");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::InvalidRoomState);

    // threepid_in_use
    let err = ApiError::threepid_in_use("email in use");
    assert_eq!(err.kind, ApiErrorKind::Conflict);
    assert_eq!(err.code, MatrixErrorCode::ThreepidInUse);

    // threepid_not_found
    let err = ApiError::threepid_not_found("email not found");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::ThreepidNotFound);

    // threepid_auth_failed
    let err = ApiError::threepid_auth_failed("auth failed");
    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.code, MatrixErrorCode::ThreepidAuthFailed);

    // threepid_denied
    let err = ApiError::threepid_denied("denied");
    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.code, MatrixErrorCode::ThreepidDenied);

    // server_not_trusted
    let err = ApiError::server_not_trusted("untrusted");
    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.code, MatrixErrorCode::ServerNotTrusted);

    // unsupported_room_version
    let err = ApiError::unsupported_room_version("bad version");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::UnsupportedRoomVersion);

    // incompatible_room_version
    let err = ApiError::incompatible_room_version("wrong version");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::IncompatibleRoomVersion);

    // bad_state
    let err = ApiError::bad_state("bad state");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::BadState);

    // guest_access_forbidden
    let err = ApiError::guest_access_forbidden("guest blocked");
    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.code, MatrixErrorCode::GuestAccessForbidden);

    // captcha_needed
    let err = ApiError::captcha_needed("captcha required");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::CaptchaNeeded);

    // captcha_invalid
    let err = ApiError::captcha_invalid("wrong captcha");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::CaptchaInvalid);

    // missing_param
    let err = ApiError::missing_param("missing field");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::MissingParam);

    // invalid_param
    let err = ApiError::invalid_param("bad field");
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert_eq!(err.code, MatrixErrorCode::InvalidParam);

    // too_large
    let err = ApiError::too_large("too big");
    assert_eq!(err.kind, ApiErrorKind::PayloadTooLarge);
    assert_eq!(err.code, MatrixErrorCode::TooLarge);

    // exclusive
    let err = ApiError::exclusive("exclusive");
    assert_eq!(err.kind, ApiErrorKind::Conflict);
    assert_eq!(err.code, MatrixErrorCode::Exclusive);

    // resource_limit_exceeded
    let err = ApiError::resource_limit_exceeded("over limit");
    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.code, MatrixErrorCode::ResourceLimitExceeded);

    // cannot_leave_server_notice_room
    let err = ApiError::cannot_leave_server_notice_room("stuck");
    assert_eq!(err.kind, ApiErrorKind::Forbidden);
    assert_eq!(err.code, MatrixErrorCode::CannotLeaveServerNoticeRoom);

    // unknown
    let err = ApiError::unknown("unknown error");
    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.code, MatrixErrorCode::Unknown);

    // unrecognized
    let err = ApiError::unrecognized("unrecognized");
    assert_eq!(err.kind, ApiErrorKind::NotFound);
    assert_eq!(err.code, MatrixErrorCode::Unrecognized);

    // request_timeout
    let err = ApiError::request_timeout("timed out");
    assert_eq!(err.kind, ApiErrorKind::Timeout);
    assert_eq!(err.code, MatrixErrorCode::RequestTimeout);

    // decryption_error
    let err = ApiError::decryption_error("decrypt failed");
    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.code, MatrixErrorCode::Unknown);

    // encryption_error
    let err = ApiError::encryption_error("encrypt failed");
    assert_eq!(err.kind, ApiErrorKind::Internal);
    assert_eq!(err.code, MatrixErrorCode::Unknown);
}
