use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use super::MatrixErrorCode;

// ApiErrorKind — semantic error category (10 variants replacing 42)
// ---------------------------------------------------------------------------

/// HTTP semantic category that drives the response status. Serializes as snake_case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiErrorKind {
    /// 400 — client request is malformed
    BadRequest,
    /// 401 — authentication required or invalid
    Unauthorized,
    /// 403 — authenticated but not allowed
    Forbidden,
    /// 404 — resource does not exist
    NotFound,
    /// 409 — resource conflict (e.g. duplicate)
    Conflict,
    /// 410 — resource permanently gone
    Gone,
    /// 413 — request body exceeds size limit (M_TOO_LARGE)
    PayloadTooLarge,
    /// 429 — rate limit exceeded
    RateLimited,
    /// 500 — unexpected internal error
    Internal,
    /// 501 — not implemented
    NotImplemented,
    /// 502 — an upstream dependency failed (e.g. the content-scanner webhook or
    /// ClamAV daemon could not produce a verdict)
    BadGateway,
    /// 504 — request timed out
    Timeout,
    /// 503 — service temporarily unavailable (e.g. required dependency offline)
    ServiceUnavailable,
}

impl ApiErrorKind {
    /// Maps this kind to its canonical HTTP status code.
    pub fn default_http_status(&self) -> StatusCode {
        match self {
            Self::BadRequest => StatusCode::BAD_REQUEST,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Conflict => StatusCode::CONFLICT,
            Self::Gone => StatusCode::GONE,
            Self::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
            Self::NotImplemented => StatusCode::NOT_IMPLEMENTED,
            Self::BadGateway => StatusCode::BAD_GATEWAY,
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::ServiceUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP status divergence registry (BE-2)
// ---------------------------------------------------------------------------

/// `(kind, code)` pairs where a constructor **intentionally** sets an HTTP
/// status (via [`ApiErrorKind::default_http_status`]) that differs from the
/// Matrix-spec status implied by the errcode ([`MatrixErrorCode::http_status`]).
///
/// The single source of truth for an `ApiError`'s HTTP status is its `kind`
/// (see `ApiError::into_response`); `code` only fills the body's `errcode`
/// field. The two are set independently, so a divergence is legal — but it must
/// be *known*. Every divergence reachable through an `ApiError` constructor is
/// listed here with a reason; the guard test
/// `test_api_error_status_divergences_are_registered` fails on any unregistered
/// divergence, and `test_status_divergence_whitelist_has_no_stale_entries`
/// fails if an entry here stops being reachable.
pub const STATUS_DIVERGENCE_WHITELIST: &[(ApiErrorKind, MatrixErrorCode)] = &[
    // `gone()`: 410 Gone. Matrix defines no M_GONE, so the errcode is
    // M_NOT_FOUND (whose spec status is 404).
    (ApiErrorKind::Gone, MatrixErrorCode::NotFound),
    // `service_unavailable()`: 503 with no dedicated Matrix errcode → M_UNKNOWN
    // (whose spec status is 500).
    (ApiErrorKind::ServiceUnavailable, MatrixErrorCode::Unknown),
    // `server_not_trusted()`: 403 Forbidden to the caller. M_SERVER_NOT_TRUSTED's
    // canonical status is 502, which is only meaningful on the federation hop.
    (ApiErrorKind::Forbidden, MatrixErrorCode::ServerNotTrusted),
    // `conflict()`: generic 409 conflict with no catch-all Matrix errcode →
    // M_UNKNOWN (whose spec status is 500).
    (ApiErrorKind::Conflict, MatrixErrorCode::Unknown),
    // `not_supported()`: 501 Not Implemented for a known-but-unimplemented
    // extension field (e.g. an MSC field this server refuses to silently drop).
    // Matrix defines no errcode for 501 → M_UNKNOWN (whose spec status is 500).
    (ApiErrorKind::NotImplemented, MatrixErrorCode::Unknown),
    // `bad_request_unknown()`: the request is well-formed but names a variant
    // this endpoint does not implement (e.g. an unknown `type` on
    // `POST /login`). `login.yaml` mandates 400 there, while M_UNKNOWN's
    // spec status is 500.
    (ApiErrorKind::BadRequest, MatrixErrorCode::Unknown),
    // `bad_gateway()`: 502 for a failed outbound hop (MSC4195 cross-server
    // `get_token` forwarding). Matrix defines no M_BAD_GATEWAY → M_UNKNOWN
    // (whose spec status is 500); 502 is what upstream returns here.
    (ApiErrorKind::BadGateway, MatrixErrorCode::Unknown),
];

/// BE-7：`M_UNKNOWN` **同码多义**的机器可读登记表。
///
/// Matrix 没有为 409/501/503 定义更贴切的 errcode，这些语义都落到 catch-all
/// `M_UNKNOWN` 上 —— 只读 `errcode` 的客户端无法区分「请求里有不支持的字段」
/// 和「服务端坏了」。本表把每一个可达的 `(kind, 构造器)` 与它的含义钉死，
/// 并由 `test_m_unknown_meanings_table_is_exhaustive` 守卫：
/// 任何产出 `M_UNKNOWN` 却未登记在这里的 kind，或表里已不可达的条目，都会失败。
///
/// 客户端应结合 HTTP 状态码判别：`400` = 请求内容问题，`409` = 状态冲突，
/// `500` = 服务端缺陷，`501` = 该字段/能力未实现，`502` = 转发给对端的那一跳失败，
/// `503` = 暂不可用。
/// 同时 `M_UNKNOWN` 响应体在 `errcode` / `error` 之外附带 `meaning` 字段
/// （取值即本表第二列），客户端无需解析状态码即可拿到同一语义（BE-7）。
pub const M_UNKNOWN_MEANINGS: &[(ApiErrorKind, &str)] = &[
    (ApiErrorKind::BadRequest, "bad_request_unknown"),
    (ApiErrorKind::Conflict, "conflict"),
    (ApiErrorKind::Internal, "internal"),
    (ApiErrorKind::NotImplemented, "not_supported"),
    (ApiErrorKind::BadGateway, "bad_gateway"),
    (ApiErrorKind::ServiceUnavailable, "service_unavailable"),
];
