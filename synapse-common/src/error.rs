//! `ApiError` + `MatrixErrorCode`: the unified HTTP/JSON error envelope for all handlers.

use std::sync::{Arc, OnceLock};

use axum::{
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::metrics::MetricsCollector;

static ERROR_METRICS: OnceLock<Arc<MetricsCollector>> = OnceLock::new();

/// Initialise the global error-metrics collector used by `ApiError::into_response`.
pub fn init_error_metrics(collector: Arc<MetricsCollector>) {
    let _ = ERROR_METRICS.set(collector);
}

mod code;

pub use code::MatrixErrorCode;

mod constructors;
mod constructors_domain;
mod kind;

pub use kind::{ApiErrorKind, M_UNKNOWN_MEANINGS, STATUS_DIVERGENCE_WHITELIST};

// ---------------------------------------------------------------------------
// ApiError — structured error with kind / code / cause
// ---------------------------------------------------------------------------

/// Type alias for an opaque, cloneable underlying error cause carried by `ApiError`.
pub type ApiErrorCause = Arc<dyn std::error::Error + Send + Sync>;

/// Error types that can be preserved as an [`ApiError::cause`].
///
/// Implemented for everything `std::error::Error + Send + Sync + 'static`.
/// Notably this includes `Box<dyn Error + Send + Sync>`, which this toolchain
/// already implements `Error` for — so `BeaconService::create_beacon`'s boxed
/// return type is accepted without a separate impl.
pub trait IntoApiErrorCause {
    /// Converts `self` into the stored cause.
    fn into_api_error_cause(self) -> ApiErrorCause;
}

/// Boxes a concrete error into the erased cause.
///
/// A free function rather than an expression inside the trait body: within
/// `impl<E: Error + Send + Sync + 'static> IntoApiErrorCause for E`,
/// `Arc::new(err) as Arc<dyn Error + Send + Sync>` cannot be proven `Send`/`Sync`,
/// because the compiler does not carry the impl-level bounds into the cast. Here
/// they are visible on the parameter.
fn erased_cause<E>(err: E) -> ApiErrorCause
where
    E: std::error::Error + Send + Sync + 'static,
{
    Arc::new(err)
}

impl<E> IntoApiErrorCause for E
where
    E: std::error::Error + Send + Sync + 'static,
{
    fn into_api_error_cause(self) -> ApiErrorCause {
        erased_cause(self)
    }
}

#[derive(Debug)]
struct RetryAfterMsCause(u64);

impl std::fmt::Display for RetryAfterMsCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "retry_after_ms={}", self.0)
    }
}

impl std::error::Error for RetryAfterMsCause {}

/// Structured API error: an HTTP semantic kind, a Matrix errcode, a user-facing
/// message, and an optional underlying cause for logging.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    /// HTTP semantic category that drives the response status code.
    pub kind: ApiErrorKind,
    /// Matrix-spec error code emitted in the response body's `errcode` field.
    pub code: MatrixErrorCode,
    /// User-facing error message; for `Internal` errors this is masked before
    /// being returned to the client (see [`ApiError::message`]).
    pub message: String,
    /// Optional opaque underlying error, surfaced through `std::error::Error::source`.
    #[serde(skip)]
    pub cause: Option<ApiErrorCause>,
}

// --- PartialEq: compare kind, code, message only (cause is opaque) ---

impl PartialEq for ApiError {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.code == other.code && self.message == other.message
    }
}

impl Eq for ApiError {}

// --- Display / Error ---

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ApiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause.as_ref().map(|c| c.as_ref() as &(dyn std::error::Error + 'static))
    }
}

// ---------------------------------------------------------------------------
// Builder / convenience methods
// ---------------------------------------------------------------------------

impl ApiError {
    /// Override the Matrix error code (use sparingly).
    pub fn with_code(mut self, code: MatrixErrorCode) -> Self {
        self.code = code;
        self
    }

    // -- kind predicates (replace match / matches!) --

    /// Returns `true` if `kind == BadRequest`.
    pub fn is_bad_request(&self) -> bool {
        self.kind == ApiErrorKind::BadRequest
    }
    /// Returns `true` if `kind == Unauthorized`.
    pub fn is_unauthorized(&self) -> bool {
        self.kind == ApiErrorKind::Unauthorized
    }
    /// Returns `true` if `kind == Forbidden`.
    pub fn is_forbidden(&self) -> bool {
        self.kind == ApiErrorKind::Forbidden
    }
    /// Returns `true` if `kind == NotFound`.
    pub fn is_not_found(&self) -> bool {
        self.kind == ApiErrorKind::NotFound
    }
    /// Returns `true` if `kind == Conflict`.
    pub fn is_conflict(&self) -> bool {
        self.kind == ApiErrorKind::Conflict
    }
    /// Returns `true` if `kind == Gone`.
    pub fn is_gone(&self) -> bool {
        self.kind == ApiErrorKind::Gone
    }
    /// Returns `true` if `kind == RateLimited`.
    pub fn is_rate_limited(&self) -> bool {
        self.kind == ApiErrorKind::RateLimited
    }
    /// Returns `true` if `kind == Internal`.
    pub fn is_internal(&self) -> bool {
        self.kind == ApiErrorKind::Internal
    }
    /// Returns `true` if this error represents an unimplemented operation.
    ///
    /// Code-aware: the `Unimplemented` errcode shares the wire string
    /// `M_UNRECOGNIZED` with the (unrelated) `Unrecognized` errcode, so the
    /// distinction lives in the code, not the HTTP status.
    pub fn is_not_implemented(&self) -> bool {
        self.kind == ApiErrorKind::NotImplemented || self.code == MatrixErrorCode::Unimplemented
    }
    /// Returns `true` if `kind == Timeout`.
    pub fn is_timeout(&self) -> bool {
        self.kind == ApiErrorKind::Timeout
    }

    // -- code predicates (for specific Matrix error code checks) --

    /// Returns `true` if the Matrix code equals `code`.
    pub fn code_is(&self, code: MatrixErrorCode) -> bool {
        self.code == code
    }

    // -- accessors --

    /// Returns a reference to the Matrix error code.
    pub fn code(&self) -> &MatrixErrorCode {
        &self.code
    }

    /// Returns the Matrix error code by value.
    pub fn matrix_code(&self) -> MatrixErrorCode {
        self.code
    }

    /// Returns the Matrix error code as a static string (`"M_FORBIDDEN"`, etc.).
    pub fn code_str(&self) -> &'static str {
        self.code.as_str()
    }

    /// BE-7：返回该错误在 `M_UNKNOWN` 之下的机器可读含义。
    ///
    /// 只有 `errcode == M_UNKNOWN` 才有值，取自 [`M_UNKNOWN_MEANINGS`]；
    /// 响应体据此附带 `meaning` 字段，客户端不必再靠 HTTP 状态码猜
    /// 「请求内容问题 / 状态冲突 / 服务端缺陷 / 未实现 / 暂不可用」。
    pub fn unknown_meaning(&self) -> Option<&'static str> {
        if self.code != MatrixErrorCode::Unknown {
            return None;
        }
        M_UNKNOWN_MEANINGS.iter().find(|(kind, _)| *kind == self.kind).map(|(_, meaning)| *meaning)
    }

    /// Returns the user-facing error message.
    pub fn message(&self) -> String {
        match self.kind {
            ApiErrorKind::Internal => {
                tracing::error!(
                    kind = ?self.kind,
                    code = %self.code,
                    message = %self.message,
                    "Internal error returned to client"
                );
                "An internal error occurred".to_string()
            }
            _ => self.message.clone(),
        }
    }

    /// Returns the full internal message (for logging, never shown to clients).
    pub fn internal_message(&self) -> &str {
        &self.message
    }

    /// Returns the canonical HTTP status for this error.
    pub fn http_status(&self) -> StatusCode {
        self.kind.default_http_status()
    }

    /// Returns the retry-after hint in milliseconds for rate-limited errors,
    /// or `None` for non-rate-limited errors.
    pub fn retry_after_ms(&self) -> Option<u64> {
        if self.kind == ApiErrorKind::RateLimited {
            self.cause
                .as_ref()
                .and_then(|cause| cause.downcast_ref::<RetryAfterMsCause>().map(|retry| retry.0))
                .or(Some(5000))
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// IntoResponse (Axum integration)
// ---------------------------------------------------------------------------

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let errcode = self.code_str().to_string();
        let error_msg = self.message();
        // Use `kind` (explicit HTTP semantic kind) for the HTTP status code,
        // and `code` (Matrix error code) only for the `errcode` JSON field.
        // The two are set independently by each constructor, so an errcode is
        // not hard-wired to a single HTTP status.
        let status_code = self.kind.default_http_status();

        // Emit metrics
        if let Some(collector) = ERROR_METRICS.get() {
            let metric_name = format!("http_errors_total_{}", errcode);
            if let Some(counter) = collector.get_counter(&metric_name) {
                counter.inc();
            } else {
                let mut labels = std::collections::HashMap::new();
                labels.insert("errcode".to_string(), errcode.clone());
                let counter = collector.register_counter_with_labels(metric_name, labels);
                counter.inc();
            }
        }

        let retry_after_ms = self.retry_after_ms();

        let mut body = json!({
            "errcode": errcode,
            "error": error_msg
        });

        // BE-7：`M_UNKNOWN` 同码多义，附带机器可读 `meaning`；其它 errcode
        // 保持 `{errcode, error}` 形状不变（不引入无意义字段）。
        if let Some(meaning) = self.unknown_meaning() {
            body["meaning"] = json!(meaning);
        }

        if let Some(ms) = retry_after_ms {
            body["retry_after_ms"] = json!(ms);
        }

        let mut response = (status_code, Json(body)).into_response();

        // S-9-A1: Standardize rate limit headers on 429 responses
        // - Retry-After: Standard RFC 7231 header with seconds (rounded up)
        // - X-RateLimit-Retry-After-Ms: Millisecond precision for Matrix clients
        // - X-RateLimit-Limit: Current rate limit threshold (from config or default)
        // - X-RateLimit-Remaining: Remaining requests in current window (always 0 on 429)
        if let Some(ms) = retry_after_ms {
            let retry_after_seconds = ms.saturating_add(999) / 1000;
            if let Ok(value) = HeaderValue::from_str(&retry_after_seconds.to_string()) {
                response.headers_mut().insert("retry-after", value);
            }
            if let Ok(value) = HeaderValue::from_str(&ms.to_string()) {
                response.headers_mut().insert("x-ratelimit-retry-after-ms", value);
            }
            // Always set remaining to 0 on 429
            response.headers_mut().insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
        }
        response
    }
}

/// Custom headers written by error responses (see `into_response` above) that
/// browser clients must be able to read. The CORS `Access-Control-Expose-Headers`
/// list in synapse-web (`middleware/cors.rs`) re-exports this constant so the
/// writer and the exposure list can never drift apart (联调报告 L-4).
pub const ERROR_EXPOSED_HEADERS: &str =
    "X-Request-ID, X-CSRF-Token, X-Matrix-Error, Retry-After, X-RateLimit-Limit, X-RateLimit-Remaining, X-RateLimit-Retry-After-Ms";

// ---------------------------------------------------------------------------
// From impls (error conversion)
// ---------------------------------------------------------------------------

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        // Classify via the structured database error kind (SQLSTATE) instead of
        // fragile string matching on the display text. `is_unique_violation()`
        // is populated by the Postgres driver from the 23505 unique_violation
        // code, so localized/custom messages can't cause false negatives or
        // positives (审查 #19).
        let is_unique_violation = err.as_database_error().map(|e| e.is_unique_violation()).unwrap_or(false);

        // Metrics: this `From` impl is the single point every storage-layer
        // `sqlx::Error` funnels through on its way to an `ApiError`, so it is the
        // natural place to count DB failures. `db_query_duration_ms` is fed
        // separately by `DbQueryMetricsLayer` (sqlx reports duration but no
        // success flag — see `db_query_metrics.rs`).
        //
        // Two "expected" variants are excluded on purpose:
        //   * `RowNotFound` — a normal "no rows matched" outcome. Counting it
        //     would make `db_query_errors` track empty fetches, not failures.
        //   * unique violations — business-level conflicts, classified as 400 below.
        if !is_unique_violation && !matches!(&err, sqlx::Error::RowNotFound) {
            if let Some(metrics) = crate::server_metrics::global_server_metrics() {
                metrics.db_query_errors.inc();
            }
        }

        if is_unique_violation {
            tracing::error!(%err, "duplicate database entry");
            ApiError::bad_request("A duplicate entry was found")
        } else {
            tracing::error!(%err, "database error");
            ApiError::database("A database error occurred")
        }
    }
}

impl From<redis::RedisError> for ApiError {
    fn from(err: redis::RedisError) -> Self {
        tracing::error!(%err, "redis error");
        ApiError::cache(err.to_string())
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(err: serde_json::Error) -> Self {
        ApiError::not_json(err.to_string())
    }
}

impl From<std::string::FromUtf8Error> for ApiError {
    fn from(_err: std::string::FromUtf8Error) -> Self {
        ApiError::validation("Invalid UTF-8 encoding")
    }
}

impl From<std::num::ParseIntError> for ApiError {
    fn from(_err: std::num::ParseIntError) -> Self {
        ApiError::validation("Invalid number format")
    }
}

impl From<std::io::Error> for ApiError {
    fn from(err: std::io::Error) -> Self {
        ApiError::internal(err.to_string())
    }
}

// ---------------------------------------------------------------------------
// ApiResponse (unchanged)
// ---------------------------------------------------------------------------

/// Uniform envelope for HTTP handler return values: a `status` string plus
/// either `data` (success) or `error` + `errcode` (failure).
#[derive(Debug, Serialize, Deserialize)]
pub struct ApiResponse<T> {
    /// Always `"ok"` for successes or `"error"` for failures.
    pub status: String,
    /// Success payload; `None` on error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    /// Error message; `None` on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Matrix error code; `None` on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errcode: Option<String>,
    /// Retry-after hint in milliseconds; `None` unless rate-limited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
}

impl<T> ApiResponse<T> {
    /// Wraps `data` in a successful `ApiResponse`.
    pub fn success(data: T) -> Self {
        Self { status: "ok".to_string(), data: Some(data), error: None, errcode: None, retry_after_ms: None }
    }

    /// Wraps an error message and Matrix errcode in an `ApiResponse`.
    pub fn error(error: String, errcode: String) -> Self {
        Self {
            status: "error".to_string(),
            data: None,
            error: Some(error),
            errcode: Some(errcode),
            retry_after_ms: None,
        }
    }

    /// Wraps an error message and Matrix errcode with a `retry_after_ms` hint.
    pub fn error_with_retry(error: String, errcode: String, retry_after_ms: u64) -> Self {
        Self {
            status: "error".to_string(),
            data: None,
            error: Some(error),
            errcode: Some(errcode),
            retry_after_ms: Some(retry_after_ms),
        }
    }
}

impl<T> IntoResponse for ApiResponse<T>
where
    T: Serialize,
{
    fn into_response(self) -> Response {
        let status_code = if self.status == "ok" {
            StatusCode::OK
        } else {
            // 收敛到 MatrixErrorCode::from_str + http_status() 单一映射源，
            // 消除第三套硬编码 errcode→状态码映射的漂移（未知 errcode 落 500）。
            self.errcode
                .as_deref()
                .and_then(MatrixErrorCode::from_str)
                .map(|code| code.http_status())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        };
        (status_code, Json(self)).into_response()
    }
}

// ---------------------------------------------------------------------------
// Type alias
// ---------------------------------------------------------------------------

/// Standard `Result` alias for handler return types: `Result<T, ApiError>`.
pub type ApiResult<T> = Result<T, ApiError>;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
