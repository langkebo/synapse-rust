use super::*;

impl ApiError {
    // -- domain-specific constructors (delegate to core with specific code) --

    /// Builds a 403 `M_USER_DEACTIVATED` error.
    pub fn user_deactivated(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::UserDeactivated,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_INVALID_USERNAME` error.
    pub fn invalid_username(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::InvalidUsername,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_USER_IN_USE` error for duplicate user IDs.
    pub fn user_in_use(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::BadRequest, code: MatrixErrorCode::UserInUse, message: message.into(), cause: None }
    }

    /// Builds a 409 `M_ROOM_IN_USE` error.
    pub fn room_in_use(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Conflict, code: MatrixErrorCode::RoomInUse, message: message.into(), cause: None }
    }

    /// Builds a 400 `M_INVALID_ROOM_STATE` error.
    pub fn invalid_room_state(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::InvalidRoomState,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 409 `M_THREEPID_IN_USE` error for duplicate third-party IDs.
    pub fn threepid_in_use(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Conflict,
            code: MatrixErrorCode::ThreepidInUse,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_THREEPID_NOT_FOUND` error.
    pub fn threepid_not_found(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::ThreepidNotFound,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 403 `M_THREEPID_AUTH_FAILED` error.
    pub fn threepid_auth_failed(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::ThreepidAuthFailed,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 403 `M_THREEPID_DENIED` error.
    pub fn threepid_denied(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::ThreepidDenied,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 403 `M_SERVER_NOT_TRUSTED` error.
    pub fn server_not_trusted(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::ServerNotTrusted,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_UNSUPPORTED_ROOM_VERSION` error.
    pub fn unsupported_room_version(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::UnsupportedRoomVersion,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_INCOMPATIBLE_ROOM_VERSION` error.
    pub fn incompatible_room_version(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::IncompatibleRoomVersion,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_BAD_STATE` error.
    pub fn bad_state(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::BadRequest, code: MatrixErrorCode::BadState, message: message.into(), cause: None }
    }

    /// Builds a 403 `M_GUEST_ACCESS_FORBIDDEN` error.
    pub fn guest_access_forbidden(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::GuestAccessForbidden,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 403 `M_ADMIN_MFA_REQUIRED` error.
    ///
    /// 仅用于「请求未携带 MFA 验证码」这一种情况：与 `M_FORBIDDEN` 的权限不足、
    /// 验证码错误区分开，客户端据此提示用户补输验证码而不是报「无权限」。
    pub fn admin_mfa_required(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::AdminMfaRequired,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 403 `M_SAML_SIGNATURE_INVALID` error.
    pub fn saml_signature_invalid(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::SamlSignatureInvalid,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_SAML_LOGOUT_INVALID` error.
    pub fn saml_logout_invalid(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::SamlLogoutInvalid,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 409 `M_SAML_ACCOUNT_CONFLICT` error.
    pub fn saml_account_conflict(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Conflict,
            code: MatrixErrorCode::SamlAccountConflict,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 404 `M_SAML_USER_NOT_FOUND` error.
    pub fn saml_user_not_found(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::NotFound,
            code: MatrixErrorCode::SamlUserNotFound,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_CAPTCHA_NEEDED` error.
    pub fn captcha_needed(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::CaptchaNeeded,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_CAPTCHA_INVALID` error.
    pub fn captcha_invalid(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::CaptchaInvalid,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_MISSING_PARAM` error.
    pub fn missing_param(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::MissingParam,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_INVALID_PARAM` error.
    pub fn invalid_param(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::InvalidParam,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 413 `M_TOO_LARGE` error.
    pub fn too_large(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::PayloadTooLarge,
            code: MatrixErrorCode::TooLarge,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 409 `M_EXCLUSIVE` error.
    pub fn exclusive(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Conflict, code: MatrixErrorCode::Exclusive, message: message.into(), cause: None }
    }

    /// Builds a 403 `M_RESOURCE_LIMIT_EXCEEDED` error.
    pub fn resource_limit_exceeded(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::ResourceLimitExceeded,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 403 `M_CANNOT_LEAVE_SERVER_NOTICE_ROOM` error.
    pub fn cannot_leave_server_notice_room(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::CannotLeaveServerNoticeRoom,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 500 `M_UNKNOWN` error.
    pub fn unknown(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Internal, code: MatrixErrorCode::Unknown, message: message.into(), cause: None }
    }

    /// Builds a 404 `M_UNRECOGNIZED` error for unrecognized request payloads.
    pub fn unrecognized(message: impl Into<String>) -> Self {
        // M_UNRECOGNIZED maps to HTTP 404 per Matrix spec (unknown endpoint).
        // The router-level fallback for truly unknown paths is hardcoded in
        // assembly.rs; this constructor is used for otherwise-unrecognized
        // requests that reach a handler.
        Self { kind: ApiErrorKind::NotFound, code: MatrixErrorCode::Unrecognized, message: message.into(), cause: None }
    }

    /// Builds a 504 `M_REQUEST_TIMEOUT` error for upstream timeout.
    pub fn request_timeout(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Timeout,
            code: MatrixErrorCode::RequestTimeout,
            message: message.into(),
            cause: None,
        }
    }

    // -- encryption / decryption (map to Internal with specific message) --

    /// Builds a 500 Internal error for decryption failures.
    pub fn decryption_error(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Internal, code: MatrixErrorCode::Unknown, message: message.into(), cause: None }
    }

    /// Builds a 500 `M_UNKNOWN` error for encryption failure.
    pub fn encryption_error(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Internal, code: MatrixErrorCode::Unknown, message: message.into(), cause: None }
    }
}
