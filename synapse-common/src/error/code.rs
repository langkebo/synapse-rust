//! Matrix 规范错误码（`MatrixErrorCode`）及其字符串/HTTP 状态映射。
//!
//! 从原 `error.rs` 上帝文件拆分而来（M-2 可维护性治理）。

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// MatrixErrorCode — Matrix spec error codes
// ---------------------------------------------------------------------------

/// Matrix error code — maps to a `M_*` string and an HTTP status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixErrorCode {
    /// M_FORBIDDEN: Authenticated but lacks permission for this action.
    Forbidden,
    /// M_UNKNOWN_TOKEN: The provided access token is not valid.
    UnknownToken,
    /// M_MISSING_TOKEN: No access token was provided.
    MissingToken,
    /// M_BAD_JSON: The request body is valid JSON but does not match the expected structure.
    BadJson,
    /// M_NOT_JSON: The request body could not be decoded as JSON (not JSON at all).
    NotJson,
    /// M_NOT_FOUND: The requested resource does not exist.
    NotFound,
    /// M_LIMIT_EXCEEDED: Too many requests; rate limit applied.
    LimitExceeded,
    /// M_UNKNOWN: Fallback for unknown Matrix error codes.
    Unknown,
    /// M_UNRECOGNIZED: The endpoint or method is not recognized by this server.
    ///
    /// Per Matrix spec, `M_UNRECOGNIZED` is returned with HTTP 404 (unknown
    /// endpoint) or 405 (method not allowed). `http_status()` below maps it to
    /// 404; the router-level 405 case is handled by the method-not-allowed
    /// middleware, which emits the errcode directly.
    Unrecognized,
    /// M_UNAUTHORIZED: Authentication required.
    Unauthorized,
    /// M_USER_DEACTIVATED: The user account has been deactivated.
    UserDeactivated,
    /// M_USER_IN_USE: The desired user ID is already taken.
    UserInUse,
    /// M_INVALID_USERNAME: The username is invalid.
    InvalidUsername,
    /// M_APPSERVICE_LOGIN_UNSUPPORTED: an application service asked `/register`
    /// for a virtual user **without** `inhibit_login: true` (MSC4190). The server
    /// must not mint an access token on the appservice's behalf here — the AS gets
    /// one for its users through `POST /login` with `m.login.application_service`.
    AppserviceLoginUnsupported,
    /// M_ROOM_IN_USE: The desired room alias is already taken.
    RoomInUse,
    /// M_INVALID_ROOM_STATE: The room state is invalid for this operation.
    InvalidRoomState,
    /// M_THREEPID_IN_USE: The third-party ID is already in use.
    ThreepidInUse,
    /// M_THREEPID_NOT_FOUND: The third-party ID was not found.
    ThreepidNotFound,
    /// M_THREEPID_AUTH_FAILED: Authentication failed for a third-party ID operation.
    ThreepidAuthFailed,
    /// M_THREEPID_DENIED: The third-party ID is denied from being used.
    ThreepidDenied,
    /// M_SERVER_NOT_TRUSTED: The destination server is not trusted.
    ServerNotTrusted,
    /// M_UNSUPPORTED_ROOM_VERSION: The requested room version is not supported.
    UnsupportedRoomVersion,
    /// M_INCOMPATIBLE_ROOM_VERSION: The room version is incompatible.
    IncompatibleRoomVersion,
    /// M_BAD_STATE: The room state does not match the expected state.
    BadState,
    /// M_GUEST_ACCESS_FORBIDDEN: Guest access is not allowed.
    GuestAccessForbidden,
    /// M_CAPTCHA_NEEDED: A captcha is required before registration.
    CaptchaNeeded,
    /// M_CAPTCHA_INVALID: The provided captcha is invalid.
    CaptchaInvalid,
    /// M_MISSING_PARAM: A required parameter is missing.
    MissingParam,
    /// M_INVALID_PARAM: A parameter is invalid.
    InvalidParam,
    /// M_TOO_LARGE: The request body or file is too large.
    TooLarge,
    /// M_EXCLUSIVE: The operation conflicts with an exclusive resource.
    Exclusive,
    /// M_RESOURCE_LIMIT_EXCEEDED: A server resource limit has been exceeded.
    ResourceLimitExceeded,
    /// M_CANNOT_LEAVE_SERVER_NOTICE_ROOM: Cannot leave a server notice room.
    CannotLeaveServerNoticeRoom,
    /// M_UNRECOGNIZED: The operation is not implemented (shared with `Unrecognized`).
    ///
    /// Normalized to HTTP 404 (see `Unrecognized`); there is no Matrix errcode
    /// for 501, so an unimplemented endpoint is presented as "unknown endpoint".
    Unimplemented,
    /// M_REQUEST_TIMEOUT: The request timed out.
    RequestTimeout,
    /// M_USER_LIMIT_EXCEEDED: The server has reached its user account limit (MSC4335).
    UserLimitExceeded,
    /// M_UNKNOWN_POS: The sliding-sync `pos` token is invalid or expired (MSC4186).
    UnknownPos,
    /// M_BAD_PAGINATION: Bad pagination query parameters (e.g. unparseable `since` token).
    BadPagination,
    /// M_CONTENT_SCAN_FAILED: The content scanner failed (MSC3806 fail-closed).
    ContentScanFailed,
    /// M_CONTENT_SCAN_DISABLED: The content scanner is disabled (MSC3806).
    ContentScanDisabled,
    /// M_KEY_TOO_LARGE: A profile field name exceeds the maximum length (MSC4133).
    KeyTooLarge,
    /// M_PROFILE_TOO_LARGE: The stored profile would exceed its size limit (MSC4133).
    ProfileTooLarge,
    /// M_UNKNOWN_DEVICE: The requested device does not exist (Matrix 1.17, MSC4326).
    UnknownDevice,
    /// M_FEDPROXY_DESTINATION_DENIED: The MSC4512 `fed_proxy` destination is
    /// this server itself, or a server that is broadly refused for federation.
    FedProxyDestinationDenied,
    /// M_FEDPROXY_PATH_NOT_ALLOWED: The MSC4512 `fed_proxy` path is not under
    /// the calling appservice's `proxy_prefix`, or contains `.`/`..` segments.
    FedProxyPathNotAllowed,
    /// M_FEDPROXY_CONNECTION_FAILED: The MSC4512 `fed_proxy` request could not
    /// be delivered to the destination server.
    FedProxyConnectionFailed,
    /// M_ADMIN_MFA_REQUIRED: 管理端点要求 MFA，但请求未携带验证码。
    ///
    /// 这是本仓自定义的 errcode（`/_synapse/admin` 不是客户端-服务端规范面），
    /// 存在的唯一目的是让客户端能把「请补 MFA 验证码」与「权限不足 / 验证码错误」
    /// 区分开：三者都是 403，只有 `errcode` 能表达可操作的下一步。
    AdminMfaRequired,
    /// M_CLIENT_PROOF_REQUIRED: 关闭式客户端接入要求携带合法的 TJG-Client-Proof。
    ClientProofRequired,
    /// M_CLIENT_PROOF_REPLAY: Proof nonce 已被使用（重放）。
    ClientProofReplay,
    /// M_CLIENT_FORBIDDEN: Origin 或客户端来源不在允许列表内。
    ClientForbidden,
    /// M_CLIENT_REVOKED: 设备安装已被管理员吊销。
    ClientRevoked,
    /// M_CLIENT_ATTESTATION_REQUIRED: 当前策略要求应用证明但客户端未提供。
    ClientAttestationRequired,
    /// M_CLIENT_ATTESTATION_UNAVAILABLE: 应用证明验证服务临时不可用，客户端可稍后重试。
    ClientAttestationUnavailable,
    /// M_CLIENT_BINDING_MISMATCH: Token 与设备安装/公钥绑定不匹配。
    ClientBindingMismatch,
}

impl MatrixErrorCode {
    /// Returns the canonical `"M_*"` string for this error code.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Forbidden => "M_FORBIDDEN",
            Self::UnknownToken => "M_UNKNOWN_TOKEN",
            Self::MissingToken => "M_MISSING_TOKEN",
            Self::BadJson => "M_BAD_JSON",
            Self::NotJson => "M_NOT_JSON",
            Self::NotFound => "M_NOT_FOUND",
            Self::LimitExceeded => "M_LIMIT_EXCEEDED",
            Self::Unknown => "M_UNKNOWN",
            Self::Unrecognized => "M_UNRECOGNIZED",
            Self::Unauthorized => "M_UNAUTHORIZED",
            Self::UserDeactivated => "M_USER_DEACTIVATED",
            Self::UserInUse => "M_USER_IN_USE",
            Self::InvalidUsername => "M_INVALID_USERNAME",
            Self::AppserviceLoginUnsupported => "M_APPSERVICE_LOGIN_UNSUPPORTED",
            Self::RoomInUse => "M_ROOM_IN_USE",
            Self::InvalidRoomState => "M_INVALID_ROOM_STATE",
            Self::ThreepidInUse => "M_THREEPID_IN_USE",
            Self::ThreepidNotFound => "M_THREEPID_NOT_FOUND",
            Self::ThreepidAuthFailed => "M_THREEPID_AUTH_FAILED",
            Self::ThreepidDenied => "M_THREEPID_DENIED",
            Self::ServerNotTrusted => "M_SERVER_NOT_TRUSTED",
            Self::UnsupportedRoomVersion => "M_UNSUPPORTED_ROOM_VERSION",
            Self::IncompatibleRoomVersion => "M_INCOMPATIBLE_ROOM_VERSION",
            Self::BadState => "M_BAD_STATE",
            Self::GuestAccessForbidden => "M_GUEST_ACCESS_FORBIDDEN",
            Self::CaptchaNeeded => "M_CAPTCHA_NEEDED",
            Self::CaptchaInvalid => "M_CAPTCHA_INVALID",
            Self::MissingParam => "M_MISSING_PARAM",
            Self::InvalidParam => "M_INVALID_PARAM",
            Self::TooLarge => "M_TOO_LARGE",
            Self::Exclusive => "M_EXCLUSIVE",
            Self::ResourceLimitExceeded => "M_RESOURCE_LIMIT_EXCEEDED",
            Self::CannotLeaveServerNoticeRoom => "M_CANNOT_LEAVE_SERVER_NOTICE_ROOM",
            Self::Unimplemented => "M_UNRECOGNIZED",
            Self::RequestTimeout => "M_REQUEST_TIMEOUT",
            Self::UserLimitExceeded => "M_USER_LIMIT_EXCEEDED",
            Self::UnknownPos => "M_UNKNOWN_POS",
            Self::BadPagination => "M_BAD_PAGINATION",
            Self::ContentScanFailed => "M_CONTENT_SCAN_FAILED",
            Self::ContentScanDisabled => "M_CONTENT_SCAN_DISABLED",
            Self::KeyTooLarge => "M_KEY_TOO_LARGE",
            Self::ProfileTooLarge => "M_PROFILE_TOO_LARGE",
            Self::UnknownDevice => "M_UNKNOWN_DEVICE",
            Self::FedProxyDestinationDenied => "M_FEDPROXY_DESTINATION_DENIED",
            Self::FedProxyPathNotAllowed => "M_FEDPROXY_PATH_NOT_ALLOWED",
            Self::FedProxyConnectionFailed => "M_FEDPROXY_CONNECTION_FAILED",
            Self::AdminMfaRequired => "M_ADMIN_MFA_REQUIRED",
            Self::ClientProofRequired => "M_CLIENT_PROOF_REQUIRED",
            Self::ClientProofReplay => "M_CLIENT_PROOF_REPLAY",
            Self::ClientForbidden => "M_CLIENT_FORBIDDEN",
            Self::ClientRevoked => "M_CLIENT_REVOKED",
            Self::ClientAttestationRequired => "M_CLIENT_ATTESTATION_REQUIRED",
            Self::ClientAttestationUnavailable => "M_CLIENT_ATTESTATION_UNAVAILABLE",
            Self::ClientBindingMismatch => "M_CLIENT_BINDING_MISMATCH",
        }
    }

    /// Returns the Matrix-spec HTTP status associated with this error code.
    ///
    /// NOT the source of truth for a live `ApiError`'s HTTP status: on the wire
    /// the status is derived from the error's `kind` (`ApiErrorKind::default_http_status`),
    /// while the errcode only fills the body's `errcode` field. This mapping is
    /// used by the test-only `ApiResponse` path and as the reference side of the
    /// `STATUS_DIVERGENCE_WHITELIST` guard (`ApiError::into_response` never calls
    /// this). Do not treat a difference between the two as a bug — register
    /// intentional divergences in that whitelist instead.
    pub fn http_status(&self) -> StatusCode {
        match self {
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::UnknownToken => StatusCode::UNAUTHORIZED,
            Self::MissingToken => StatusCode::UNAUTHORIZED,
            Self::BadJson => StatusCode::BAD_REQUEST,
            Self::NotJson => StatusCode::BAD_REQUEST,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::LimitExceeded => StatusCode::TOO_MANY_REQUESTS,
            Self::Unknown => StatusCode::INTERNAL_SERVER_ERROR,
            // Matrix spec: M_UNRECOGNIZED ↔ 404 (unknown endpoint) or 405 (bad
            // method). Normalize to 404 here; the 405 case is emitted by the
            // method-not-allowed middleware, not via this mapping.
            Self::Unrecognized => StatusCode::NOT_FOUND,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::UserDeactivated => StatusCode::FORBIDDEN,
            Self::UserInUse => StatusCode::BAD_REQUEST,
            // MSC4190：AS 注册虚拟用户时漏传 `inhibit_login: true` ⇒ 400。
            Self::AppserviceLoginUnsupported => StatusCode::BAD_REQUEST,
            Self::InvalidUsername => StatusCode::BAD_REQUEST,
            Self::RoomInUse => StatusCode::CONFLICT,
            Self::InvalidRoomState => StatusCode::BAD_REQUEST,
            Self::ThreepidInUse => StatusCode::CONFLICT,
            Self::ThreepidNotFound => StatusCode::BAD_REQUEST,
            Self::ThreepidAuthFailed => StatusCode::FORBIDDEN,
            Self::ThreepidDenied => StatusCode::FORBIDDEN,
            Self::ServerNotTrusted => StatusCode::BAD_GATEWAY,
            Self::UnsupportedRoomVersion => StatusCode::BAD_REQUEST,
            Self::IncompatibleRoomVersion => StatusCode::BAD_REQUEST,
            Self::BadState => StatusCode::BAD_REQUEST,
            Self::GuestAccessForbidden => StatusCode::FORBIDDEN,
            Self::CaptchaNeeded => StatusCode::BAD_REQUEST,
            Self::CaptchaInvalid => StatusCode::BAD_REQUEST,
            Self::MissingParam => StatusCode::BAD_REQUEST,
            Self::InvalidParam => StatusCode::BAD_REQUEST,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Exclusive => StatusCode::CONFLICT,
            Self::ResourceLimitExceeded => StatusCode::FORBIDDEN,
            Self::CannotLeaveServerNoticeRoom => StatusCode::FORBIDDEN,
            // No Matrix errcode exists for 501; present unimplemented endpoints
            // as 404 M_UNRECOGNIZED instead (see `Unimplemented` docs).
            Self::Unimplemented => StatusCode::NOT_FOUND,
            Self::RequestTimeout => StatusCode::GATEWAY_TIMEOUT,
            // MSC4335: Too many users — 429 with retry-after semantics
            Self::UserLimitExceeded => StatusCode::TOO_MANY_REQUESTS,
            Self::UnknownPos => StatusCode::BAD_REQUEST,
            Self::BadPagination => StatusCode::BAD_REQUEST,
            Self::ContentScanFailed => StatusCode::BAD_GATEWAY,
            Self::ContentScanDisabled => StatusCode::NOT_IMPLEMENTED,
            // Both are "the input was invalid" (spec: HTTP 400), but with a
            // specific errcode so clients can tell them apart from M_BAD_JSON.
            Self::KeyTooLarge => StatusCode::BAD_REQUEST,
            Self::ProfileTooLarge => StatusCode::BAD_REQUEST,
            Self::UnknownDevice => StatusCode::NOT_FOUND,
            Self::FedProxyDestinationDenied => StatusCode::FORBIDDEN,
            Self::FedProxyPathNotAllowed => StatusCode::FORBIDDEN,
            Self::FedProxyConnectionFailed => StatusCode::BAD_GATEWAY,
            // 与同义分支保持一致：缺 MFA 仍是「已认证但权限不足」⇒ 403，仅 errcode 不同。
            Self::AdminMfaRequired => StatusCode::FORBIDDEN,
            Self::ClientProofRequired => StatusCode::UNAUTHORIZED,
            Self::ClientProofReplay => StatusCode::FORBIDDEN,
            Self::ClientForbidden => StatusCode::FORBIDDEN,
            Self::ClientRevoked => StatusCode::FORBIDDEN,
            Self::ClientAttestationRequired => StatusCode::FORBIDDEN,
            Self::ClientAttestationUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::ClientBindingMismatch => StatusCode::FORBIDDEN,
        }
    }

    /// 从 Matrix errcode 字符串解析变体。这是字符串→变体的单一权威来源，
    /// 供 `Deserialize` 与 `ApiResponse::into_response` 复用，避免三处映射漂移。
    ///
    /// 返回 `Option<Self>`（未知 errcode → `None`）而非 `std::str::FromStr` 的
    /// `Result`，因容错语义不匹配该 trait；故允许 `should_implement_trait`。
    // reason: 容错解析返回 `Option`（未知 errcode → None），与 `FromStr` 的 `Result` 语义不匹配；详见上方文档注释
    #[allow(clippy::should_implement_trait)]
    /// Parses a `M_*` string into a `MatrixErrorCode`. Returns `None` if unknown.
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "M_FORBIDDEN" => Some(Self::Forbidden),
            "M_UNKNOWN_TOKEN" => Some(Self::UnknownToken),
            "M_MISSING_TOKEN" => Some(Self::MissingToken),
            "M_BAD_JSON" => Some(Self::BadJson),
            "M_NOT_JSON" => Some(Self::NotJson),
            "M_NOT_FOUND" => Some(Self::NotFound),
            "M_LIMIT_EXCEEDED" => Some(Self::LimitExceeded),
            "M_UNKNOWN" => Some(Self::Unknown),
            "M_UNRECOGNIZED" => Some(Self::Unrecognized),
            "M_UNAUTHORIZED" => Some(Self::Unauthorized),
            "M_USER_DEACTIVATED" => Some(Self::UserDeactivated),
            "M_USER_IN_USE" => Some(Self::UserInUse),
            "M_APPSERVICE_LOGIN_UNSUPPORTED" => Some(Self::AppserviceLoginUnsupported),
            "M_INVALID_USERNAME" => Some(Self::InvalidUsername),
            "M_ROOM_IN_USE" => Some(Self::RoomInUse),
            "M_INVALID_ROOM_STATE" => Some(Self::InvalidRoomState),
            "M_THREEPID_IN_USE" => Some(Self::ThreepidInUse),
            "M_THREEPID_NOT_FOUND" => Some(Self::ThreepidNotFound),
            "M_THREEPID_AUTH_FAILED" => Some(Self::ThreepidAuthFailed),
            "M_THREEPID_DENIED" => Some(Self::ThreepidDenied),
            "M_SERVER_NOT_TRUSTED" => Some(Self::ServerNotTrusted),
            "M_UNSUPPORTED_ROOM_VERSION" => Some(Self::UnsupportedRoomVersion),
            "M_INCOMPATIBLE_ROOM_VERSION" => Some(Self::IncompatibleRoomVersion),
            "M_BAD_STATE" => Some(Self::BadState),
            "M_GUEST_ACCESS_FORBIDDEN" => Some(Self::GuestAccessForbidden),
            "M_CAPTCHA_NEEDED" => Some(Self::CaptchaNeeded),
            "M_CAPTCHA_INVALID" => Some(Self::CaptchaInvalid),
            "M_MISSING_PARAM" => Some(Self::MissingParam),
            "M_INVALID_PARAM" => Some(Self::InvalidParam),
            "M_TOO_LARGE" => Some(Self::TooLarge),
            "M_EXCLUSIVE" => Some(Self::Exclusive),
            "M_RESOURCE_LIMIT_EXCEEDED" => Some(Self::ResourceLimitExceeded),
            "M_CANNOT_LEAVE_SERVER_NOTICE_ROOM" => Some(Self::CannotLeaveServerNoticeRoom),
            "M_REQUEST_TIMEOUT" => Some(Self::RequestTimeout),
            "M_USER_LIMIT_EXCEEDED" => Some(Self::UserLimitExceeded),
            "M_UNKNOWN_POS" => Some(Self::UnknownPos),
            "M_BAD_PAGINATION" => Some(Self::BadPagination),
            "M_CONTENT_SCAN_FAILED" => Some(Self::ContentScanFailed),
            "M_CONTENT_SCAN_DISABLED" => Some(Self::ContentScanDisabled),
            "M_KEY_TOO_LARGE" => Some(Self::KeyTooLarge),
            "M_PROFILE_TOO_LARGE" => Some(Self::ProfileTooLarge),
            "M_UNKNOWN_DEVICE" => Some(Self::UnknownDevice),
            "M_FEDPROXY_DESTINATION_DENIED" => Some(Self::FedProxyDestinationDenied),
            "M_FEDPROXY_PATH_NOT_ALLOWED" => Some(Self::FedProxyPathNotAllowed),
            "M_FEDPROXY_CONNECTION_FAILED" => Some(Self::FedProxyConnectionFailed),
            "M_ADMIN_MFA_REQUIRED" => Some(Self::AdminMfaRequired),
            "M_CLIENT_PROOF_REQUIRED" => Some(Self::ClientProofRequired),
            "M_CLIENT_PROOF_REPLAY" => Some(Self::ClientProofReplay),
            "M_CLIENT_FORBIDDEN" => Some(Self::ClientForbidden),
            "M_CLIENT_REVOKED" => Some(Self::ClientRevoked),
            "M_CLIENT_ATTESTATION_REQUIRED" => Some(Self::ClientAttestationRequired),
            "M_CLIENT_ATTESTATION_UNAVAILABLE" => Some(Self::ClientAttestationUnavailable),
            "M_CLIENT_BINDING_MISMATCH" => Some(Self::ClientBindingMismatch),
            _ => None,
        }
    }
}

impl std::fmt::Display for MatrixErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl Serialize for MatrixErrorCode {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for MatrixErrorCode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Self::from_str(&s).ok_or_else(|| {
            serde::de::Error::unknown_variant(
                &s,
                &[
                    "M_FORBIDDEN",
                    "M_UNKNOWN_TOKEN",
                    "M_MISSING_TOKEN",
                    "M_BAD_JSON",
                    "M_NOT_JSON",
                    "M_NOT_FOUND",
                    "M_LIMIT_EXCEEDED",
                    "M_UNKNOWN",
                    "M_UNRECOGNIZED",
                    "M_UNAUTHORIZED",
                    "M_USER_DEACTIVATED",
                    "M_USER_IN_USE",
                    "M_INVALID_USERNAME",
                    "M_ROOM_IN_USE",
                    "M_INVALID_ROOM_STATE",
                    "M_THREEPID_IN_USE",
                    "M_THREEPID_NOT_FOUND",
                    "M_THREEPID_AUTH_FAILED",
                    "M_THREEPID_DENIED",
                    "M_SERVER_NOT_TRUSTED",
                    "M_UNSUPPORTED_ROOM_VERSION",
                    "M_INCOMPATIBLE_ROOM_VERSION",
                    "M_BAD_STATE",
                    "M_GUEST_ACCESS_FORBIDDEN",
                    "M_CAPTCHA_NEEDED",
                    "M_CAPTCHA_INVALID",
                    "M_MISSING_PARAM",
                    "M_INVALID_PARAM",
                    "M_TOO_LARGE",
                    "M_EXCLUSIVE",
                    "M_RESOURCE_LIMIT_EXCEEDED",
                    "M_CANNOT_LEAVE_SERVER_NOTICE_ROOM",
                    "M_REQUEST_TIMEOUT",
                    "M_USER_LIMIT_EXCEEDED",
                    "M_UNKNOWN_POS",
                    "M_BAD_PAGINATION",
                    "M_CONTENT_SCAN_FAILED",
                    "M_CONTENT_SCAN_DISABLED",
                    "M_UNKNOWN_DEVICE",
                    "M_SAML_SIGNATURE_INVALID",
                    "M_SAML_LOGOUT_INVALID",
                    "M_SAML_ACCOUNT_CONFLICT",
                    "M_SAML_USER_NOT_FOUND",
                ],
            )
        })
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ApiError, ApiErrorKind};

    /// H3 (Synapse PR #20181): the stable `M_UNKNOWN_DEVICE` errcode must map to
    /// its canonical string in both directions.
    ///
    /// NB: this code belongs to MSC4326 (_Device masquerading for appservices_).
    /// This server implements no masquerading path, so **no endpoint emits it** —
    /// in particular the device CRUD routes use the spec's `M_NOT_FOUND`
    /// (`synapse-web/src/routes/device.rs::device_not_found_error`, 2026-10-02).
    /// Keep it defined as spec vocabulary; do not re-apply it to device CRUD.
    #[test]
    fn unknown_device_str_roundtrips() {
        assert_eq!(MatrixErrorCode::UnknownDevice.as_str(), "M_UNKNOWN_DEVICE");
        assert_eq!(MatrixErrorCode::UnknownDevice.to_string(), "M_UNKNOWN_DEVICE");
        assert_eq!(MatrixErrorCode::from_str("M_UNKNOWN_DEVICE"), Some(MatrixErrorCode::UnknownDevice));
        assert_eq!(MatrixErrorCode::from_str("M_NOT_A_REAL_CODE"), None);
    }

    #[test]
    fn unknown_device_maps_to_http_404() {
        assert_eq!(MatrixErrorCode::UnknownDevice.http_status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn unknown_device_serializes_and_deserializes() {
        let encoded = serde_json::to_string(&MatrixErrorCode::UnknownDevice).expect("serialize");
        assert_eq!(encoded, "\"M_UNKNOWN_DEVICE\"");
        let decoded: MatrixErrorCode = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, MatrixErrorCode::UnknownDevice);
    }

    /// MSC4512: the three `fed_proxy` errcodes must round-trip and carry the
    /// HTTP statuses the MSC prescribes (403/403/502).
    #[test]
    fn fedproxy_codes_roundtrip_and_map_status() {
        for (code, expected) in [
            (MatrixErrorCode::FedProxyDestinationDenied, "M_FEDPROXY_DESTINATION_DENIED"),
            (MatrixErrorCode::FedProxyPathNotAllowed, "M_FEDPROXY_PATH_NOT_ALLOWED"),
            (MatrixErrorCode::FedProxyConnectionFailed, "M_FEDPROXY_CONNECTION_FAILED"),
        ] {
            assert_eq!(code.as_str(), expected);
            assert_eq!(MatrixErrorCode::from_str(expected), Some(code));
        }

        assert_eq!(MatrixErrorCode::FedProxyDestinationDenied.http_status(), StatusCode::FORBIDDEN);
        assert_eq!(MatrixErrorCode::FedProxyPathNotAllowed.http_status(), StatusCode::FORBIDDEN);
        assert_eq!(MatrixErrorCode::FedProxyConnectionFailed.http_status(), StatusCode::BAD_GATEWAY);
    }

    /// WEB-07/08：SAML 四个专用 errcode 必须可往返，并各带其 HTTP 状态。
    #[test]
    fn saml_codes_roundtrip_and_map_status() {
        for (code, expected, status) in [
            (MatrixErrorCode::ClientProofRequired, "M_CLIENT_PROOF_REQUIRED", StatusCode::UNAUTHORIZED),
            (MatrixErrorCode::ClientProofReplay, "M_CLIENT_PROOF_REPLAY", StatusCode::FORBIDDEN),
            (MatrixErrorCode::ClientForbidden, "M_CLIENT_FORBIDDEN", StatusCode::FORBIDDEN),
            (MatrixErrorCode::ClientRevoked, "M_CLIENT_REVOKED", StatusCode::FORBIDDEN),
            (MatrixErrorCode::ClientAttestationRequired, "M_CLIENT_ATTESTATION_REQUIRED", StatusCode::FORBIDDEN),
            (
                MatrixErrorCode::ClientAttestationUnavailable,
                "M_CLIENT_ATTESTATION_UNAVAILABLE",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (MatrixErrorCode::ClientBindingMismatch, "M_CLIENT_BINDING_MISMATCH", StatusCode::FORBIDDEN),
        ] {
            assert_eq!(code.as_str(), expected);
            assert_eq!(MatrixErrorCode::from_str(expected), Some(code));
            assert_eq!(code.http_status(), status);
            assert_eq!(serde_json::from_str::<MatrixErrorCode>(&format!("\"{expected}\"")).unwrap(), code);
        }
    }

    /// S3：管理员缺 MFA 的专用 errcode 必须可往返，且与 `M_FORBIDDEN` 同为 403。
    ///
    /// 客户端正是靠 `errcode` 区分「请补 MFA 验证码」与「权限不足 / 验证码错误」——
    /// 三者 HTTP 状态都是 403，只有它不一样。
    #[test]
    fn admin_mfa_required_roundtrips_and_maps_403() {
        assert_eq!(MatrixErrorCode::AdminMfaRequired.as_str(), "M_ADMIN_MFA_REQUIRED");
        assert_eq!(MatrixErrorCode::from_str("M_ADMIN_MFA_REQUIRED"), Some(MatrixErrorCode::AdminMfaRequired));
        assert_eq!(MatrixErrorCode::AdminMfaRequired.http_status(), StatusCode::FORBIDDEN);

        let err = ApiError::admin_mfa_required("mfa required");
        assert_eq!(err.code, MatrixErrorCode::AdminMfaRequired);
        assert_eq!(err.kind, ApiErrorKind::Forbidden);
        assert_eq!(err.kind.default_http_status(), StatusCode::FORBIDDEN);
    }
}
