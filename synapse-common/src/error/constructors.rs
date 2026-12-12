use super::*;

// ---------------------------------------------------------------------------
// Constructors (backward-compatible factory methods)
// ---------------------------------------------------------------------------

impl ApiError {
    // -- core constructors --

    /// Builds a 400 `M_BAD_JSON` error. Generic catch-all for malformed client input.
    /// Builds a 400 Bad Request error with `M_BAD_JSON` errcode.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::BadRequest, code: MatrixErrorCode::BadJson, message: message.into(), cause: None }
    }

    /// Builds a 400 `M_UNKNOWN` error for a request that is well-formed but
    /// names a variant this endpoint does not implement — e.g. an unknown
    /// `type` on `POST /login`, which `login.yaml` requires to be 400. Distinct
    /// from [`bad_request`](Self::bad_request) (`M_BAD_JSON`): the JSON is
    /// valid, the named variant is not supported.
    pub fn bad_request_unknown(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::BadRequest, code: MatrixErrorCode::Unknown, message: message.into(), cause: None }
    }

    /// MSC4186: Construct an `M_UNKNOWN_POS` error — the sliding-sync `pos`
    /// token is invalid or expired. Clients branch on this errcode to reset
    /// their position and resync, distinguishing it from other 400 responses.
    pub fn unknown_pos(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::BadRequest, code: MatrixErrorCode::UnknownPos, message: message.into(), cause: None }
    }

    /// P-048 / B2 fix: Return HTTP 400 + M_BAD_PAGINATION when a pagination
    /// parameter (e.g. `since` token on `/sync`) is unparseable or invalid.
    /// Previously this used `ApiError::authentication()` → HTTP 401 M_UNKNOWN_TOKEN,
    /// which is wrong because the access token is valid — only the pagination
    /// cursor is bad. Matrix spec defines M_BAD_PAGINATION for "bad pagination
    /// query parameters" with HTTP 400 (Bad Request).
    pub fn bad_pagination(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::BadPagination,
            message: message.into(),
            cause: None,
        }
    }

    /// MSC4133: the profile field **name** is longer than the spec's 255 bytes.
    ///
    /// 400 with `M_KEY_TOO_LARGE` (not `M_BAD_JSON`): the JSON is well-formed,
    /// the key is simply too long — clients branch on this to trim it.
    pub fn key_too_large(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::KeyTooLarge,
            message: message.into(),
            cause: None,
        }
    }

    /// MSC4133: storing this value would push the profile past its 64 KiB limit.
    pub fn profile_too_large(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::ProfileTooLarge,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 401 error with `M_UNAUTHORIZED` Matrix code.
    ///
    /// NOTE: `M_UNAUTHORIZED` is not a client-server spec errcode. Reserved for
    /// **non-access-token** credential failures on paths where the client's
    /// session token is not the thing being checked: federation X-Matrix
    /// signatures and replication secrets, OpenID token verification,
    /// OIDC/SAML credentials. Client-facing access-token, appservice
    /// (`as_token`/`hs_token`) *or* signed-media failures must use
    /// [`ApiError::missing_token`] / [`ApiError::unknown_token`] so SDKs can
    /// branch without being misled into a session re-login.
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Unauthorized,
            code: MatrixErrorCode::Unauthorized,
            message: message.into(),
            cause: None,
        }
    }

    /// Matrix spec: 401 + `M_UNKNOWN_TOKEN` when a token was presented but is
    /// not recognised (expired, revoked, unknown) — clients branch on this to
    /// trigger re-login / token refresh.
    pub fn unknown_token(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Unauthorized,
            code: MatrixErrorCode::UnknownToken,
            message: message.into(),
            cause: None,
        }
    }

    /// Matrix spec (`client-server/login.yaml`) mandates HTTP 403 + M_FORBIDDEN
    /// when a login attempt fails (wrong password or unknown user) — 401 is
    /// reserved for missing/invalid access tokens, so using it here made generic
    /// 401 handling (e.g. token refresh) misfire on the login endpoint.
    ///
    /// UIA password checks share this constructor: Synapse's `LoginError` is
    /// likewise 403 + M_FORBIDDEN.
    pub fn invalid_credentials() -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::Forbidden,
            message: "Invalid credentials".to_string(),
            cause: None,
        }
    }

    /// Builds a 403 error with `M_FORBIDDEN` Matrix code.
    /// Builds a 403 Forbidden error with `M_FORBIDDEN` errcode.
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Forbidden, code: MatrixErrorCode::Forbidden, message: message.into(), cause: None }
    }

    /// Builds a 404 error with `M_NOT_FOUND` Matrix code.
    /// Builds a 404 Not Found error with `M_NOT_FOUND` errcode.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::NotFound, code: MatrixErrorCode::NotFound, message: message.into(), cause: None }
    }

    /// Builds a 404 `M_UNRECOGNIZED` error for an unimplemented endpoint.
    ///
    /// Matrix defines no errcode for HTTP 501, so unimplemented endpoints are
    /// presented to clients as 404 `M_UNRECOGNIZED` (the spec-canonical status
    /// for "this endpoint/method is not recognized"). The distinction between
    /// "not implemented" and "unknown path" is preserved internally via
    /// [`ApiError::is_not_implemented`], which inspects the code.
    pub fn not_implemented(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::NotFound,
            code: MatrixErrorCode::Unimplemented,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a generic 409 Conflict error.
    ///
    /// Matrix defines no catch-all errcode for 409, so this carries `M_UNKNOWN`.
    /// Prefer a specific constructor — [`user_in_use`](Self::user_in_use) (400),
    /// [`room_in_use`](Self::room_in_use), [`threepid_in_use`](Self::threepid_in_use),
    /// or [`conflict_with`](Self::conflict_with) — whenever the conflict has a
    /// known Matrix errcode.
    ///
    /// Historically this hard-coded `M_USER_IN_USE`, which mislabelled every
    /// generic conflict (e.g. a duplicate tag reporting "user in use"). The
    /// intentional status/errcode divergence is registered in
    /// [`STATUS_DIVERGENCE_WHITELIST`].
    pub fn conflict(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Conflict, code: MatrixErrorCode::Unknown, message: message.into(), cause: None }
    }

    /// Conflict with a specific Matrix error code.
    pub fn conflict_with(code: MatrixErrorCode, message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Conflict, code, message: message.into(), cause: None }
    }

    /// Builds a 500 `M_UNKNOWN` internal error.
    /// Builds a 500 Internal error with `M_UNKNOWN` errcode.
    pub fn internal(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Internal, code: MatrixErrorCode::Unknown, message: message.into(), cause: None }
    }

    /// 503 Service Unavailable — required dependency (Redis, etc.) offline.
    /// Use this when the server cannot fulfill a request due to a downstream
    /// dependency being unavailable. The Matrix error code is M_UNKNOWN since
    /// 5xx responses typically don't carry a specific Matrix error code in the
    /// body, but having a stable code helps client retry logic.
    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::ServiceUnavailable,
            code: MatrixErrorCode::Unknown,
            message: message.into(),
            cause: None,
        }
    }

    /// 502 Bad Gateway —— 上游（对端服务器）没有给出可用答复。
    ///
    /// 与 [`service_unavailable`](Self::service_unavailable) 的区别是**方向**：
    /// 503 表示本机依赖不可用，502 表示本机正常、是**转发出去的那一跳**失败了。
    /// Matrix 没有为 502 定义专门 errcode，故用 catch-all `M_UNKNOWN`
    /// （其规范状态是 500），这一处状态/errcode 分叉登记在
    /// [`STATUS_DIVERGENCE_WHITELIST`] 与 [`M_UNKNOWN_MEANINGS`]。
    ///
    /// 典型场景：MSC4195 跨服务器 `get_token` 转发（上游
    /// `matrixrtc_livekit.py` 的 `_bad_gateway_error()`）。
    pub fn bad_gateway(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::BadGateway, code: MatrixErrorCode::Unknown, message: message.into(), cause: None }
    }

    /// MSC3806: Content scan failed — fail-closed.
    /// Returns 502 Bad Gateway + `M_CONTENT_SCAN_FAILED`.
    pub fn content_scan_failed(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadGateway,
            code: MatrixErrorCode::ContentScanFailed,
            message: message.into(),
            cause: None,
        }
    }

    /// MSC3806: Content scanner is disabled.
    /// Returns 501 Not Implemented + `M_CONTENT_SCAN_DISABLED`.
    pub fn content_scan_disabled(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::NotImplemented,
            code: MatrixErrorCode::ContentScanDisabled,
            message: message.into(),
            cause: None,
        }
    }

    /// MSC4190: an application service called `POST /register` for a virtual user
    /// without `inhibit_login: true`.
    ///
    /// 返回 400 + `M_APPSERVICE_LOGIN_UNSUPPORTED`（与上游同码同状态）。语义是
    /// "服务器不会替 AS 登录"：AS 要么显式 `inhibit_login: true` 只建用户，要么改用
    /// `m.login.application_service` 走 `/login` 拿 token。
    pub fn appservice_login_unsupported(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::AppserviceLoginUnsupported,
            message: message.into(),
            cause: None,
        }
    }

    /// MSC4512: the `fed_proxy` destination is this server itself, or a server
    /// that is broadly refused for federation.
    /// Returns 403 Forbidden + `M_FEDPROXY_DESTINATION_DENIED`.
    pub fn fed_proxy_destination_denied(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::FedProxyDestinationDenied,
            message: message.into(),
            cause: None,
        }
    }

    /// MSC4512: the `fed_proxy` path is not under the calling appservice's
    /// `proxy_prefix`, or contains `.`/`..` segments.
    /// Returns 403 Forbidden + `M_FEDPROXY_PATH_NOT_ALLOWED`.
    pub fn fed_proxy_path_not_allowed(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Forbidden,
            code: MatrixErrorCode::FedProxyPathNotAllowed,
            message: message.into(),
            cause: None,
        }
    }

    /// MSC4512: the `fed_proxy` request could not be delivered to the
    /// destination server.
    /// Returns 502 Bad Gateway + `M_FEDPROXY_CONNECTION_FAILED`.
    pub fn fed_proxy_connection_failed(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadGateway,
            code: MatrixErrorCode::FedProxyConnectionFailed,
            message: message.into(),
            cause: None,
        }
    }

    /// A well-formed request for a feature this server does not implement.
    /// Returns **501 Not Implemented** + `M_UNKNOWN`.
    ///
    /// Distinct from [`not_implemented`](Self::not_implemented), which is a 404
    /// `M_UNRECOGNIZED` for an endpoint that does not exist at all. Use this one
    /// when the endpoint exists and the request is understood, but a specific
    /// field or extension is unsupported: the alternative is to accept the field
    /// and silently discard it, which turns a client's explicit instruction into
    /// a no-op that looks like success.
    ///
    /// Matrix defines no errcode for 501, so the code is the catch-all
    /// `M_UNKNOWN` — registered as a status divergence for exactly that reason.
    pub fn not_supported(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::NotImplemented,
            code: MatrixErrorCode::Unknown,
            message: message.into(),
            cause: None,
        }
    }

    /// Log a database error and return an Internal error whose message carries the
    /// operation context only (the underlying DB error is logged, not exposed to the
    /// client). This is the canonical constructor for storage-layer failures where
    /// leaking SQL/table details to the client is undesirable.
    /// Builds a 500 Internal error for database failures, masking the DB detail from the client.
    pub fn database_with_context(context: &str, err: &dyn std::fmt::Display) -> Self {
        tracing::error!(%context, %err, "database error");
        Self {
            kind: ApiErrorKind::Internal,
            code: MatrixErrorCode::Unknown,
            message: format!("Database error: {context}"),
            cause: None,
        }
    }

    /// Log an internal error and return an Internal error whose message carries the
    /// operation context only (mirrors `database_with_context` for non-DB failures).
    /// Builds a 500 Internal error wrapping a generic operation context for opaque failures.
    pub fn internal_with_context(context: &str, err: &dyn std::fmt::Display) -> Self {
        tracing::error!(%context, %err, "internal error");
        Self {
            kind: ApiErrorKind::Internal,
            code: MatrixErrorCode::Unknown,
            message: format!("Internal error: {context}"),
            cause: None,
        }
    }

    /// Builds a 500 `M_UNKNOWN` error for a database failure.
    pub fn database(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Internal, code: MatrixErrorCode::Unknown, message: message.into(), cause: None }
    }

    /// Like [`database_with_context`](Self::database_with_context), but **keeps the
    /// underlying error** in [`cause`](Self::cause).
    ///
    /// `cause` is `#[serde(skip)]`, so it is never serialised into a response body —
    /// the client still only sees `Database error: <context>`. What changes is that
    /// logs and `std::error::Error::source()` can recover the real failure.
    ///
    /// Prefer this over `database_with_context` wherever a concrete error is in
    /// hand. The `&dyn Display` variant only logs, and in a test binary (no tracing
    /// subscriber installed) that log goes nowhere — leaving the unactionable
    /// `cause: None` that made a real DB failure undiagnosable.
    pub fn database_with_cause<E>(context: &str, err: E) -> Self
    where
        E: IntoApiErrorCause,
    {
        let cause = err.into_api_error_cause();
        tracing::error!(%context, error = %cause, "database error");
        Self {
            kind: ApiErrorKind::Internal,
            code: MatrixErrorCode::Unknown,
            message: format!("Database error: {context}"),
            cause: Some(cause),
        }
    }

    /// Like [`internal_with_context`](Self::internal_with_context), but **keeps the
    /// underlying error** in [`cause`](Self::cause).
    ///
    /// See [`database_with_cause`](Self::database_with_cause) for the rationale and
    /// why it is safe to keep the detail (`cause` never reaches the client).
    pub fn internal_with_cause<E>(context: &str, err: E) -> Self
    where
        E: IntoApiErrorCause,
    {
        let cause = err.into_api_error_cause();
        tracing::error!(%context, error = %cause, "internal error");
        Self {
            kind: ApiErrorKind::Internal,
            code: MatrixErrorCode::Unknown,
            message: format!("Internal error: {context}"),
            cause: Some(cause),
        }
    }

    /// Like [`internal_with_cause`](Self::internal_with_cause), for an
    /// **already-boxed** error.
    ///
    /// Exists because `Box<dyn Error + Send + Sync>` does not implement
    /// `std::error::Error` in Rust 1.93 (its blanket `impl<E: Error> Error for Box<E>`
    /// needs `E: Sized`, which a trait object is not). So the generic constructor
    /// cannot accept it, and this overload takes the box directly — no cast on a
    /// generic parameter, so the `Send`/`Sync` bounds hold.
    ///
    /// `BeaconService::create_beacon` returns exactly this shape.
    pub fn internal_with_boxed_cause(context: &str, err: Box<dyn std::error::Error + Send + Sync>) -> Self {
        tracing::error!(%context, error = %err, "internal error");
        Self {
            kind: ApiErrorKind::Internal,
            code: MatrixErrorCode::Unknown,
            message: format!("Internal error: {context}"),
            cause: Some(Arc::from(err)),
        }
    }

    /// Builds a 500 `M_UNKNOWN` error prefixed with `Cache error:` for a cache backend failure.
    pub fn cache(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Internal,
            code: MatrixErrorCode::Unknown,
            message: format!("Cache error: {}", message.into()),
            cause: None,
        }
    }

    /// Builds a 410 error using `M_NOT_FOUND` Matrix code.
    pub fn gone(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Gone, code: MatrixErrorCode::NotFound, message: message.into(), cause: None }
    }

    /// Builds a 401 error with `M_UNKNOWN_TOKEN` Matrix code.
    pub fn authentication(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Unauthorized,
            code: MatrixErrorCode::UnknownToken,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_INVALID_PARAM` error for failed input validation.
    pub fn validation(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::InvalidParam,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 `M_INVALID_PARAM` error for malformed input.
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::BadRequest,
            code: MatrixErrorCode::InvalidParam,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 500 `M_UNKNOWN` error for a cryptographic failure.
    pub fn crypto(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::Internal, code: MatrixErrorCode::Unknown, message: message.into(), cause: None }
    }

    /// Builds a 429 `M_LIMIT_EXCEEDED` error. Uses the caller-supplied message
    /// when non-empty, otherwise falls back to a generic one.
    pub fn rate_limited(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            kind: ApiErrorKind::RateLimited,
            code: MatrixErrorCode::LimitExceeded,
            message: if message.is_empty() { "Rate limited".to_string() } else { message },
            cause: None,
        }
    }

    /// Builds a 429 error carrying a specific `retry_after_ms` hint.
    pub fn rate_limited_with_retry(retry_after_ms: u64) -> Self {
        Self {
            kind: ApiErrorKind::RateLimited,
            code: MatrixErrorCode::LimitExceeded,
            message: "Rate limited".to_string(),
            cause: Some(Arc::new(RetryAfterMsCause(retry_after_ms))),
        }
    }

    /// Builds a 401 `M_MISSING_TOKEN` error for absent or malformed access tokens.
    ///
    /// Matrix spec: used when the client never presented a usable token
    /// (missing header, malformed `Bearer` prefix, empty token).
    pub fn missing_token(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Unauthorized,
            code: MatrixErrorCode::MissingToken,
            message: message.into(),
            cause: None,
        }
    }

    /// Builds a 400 error with `M_NOT_JSON` when JSON parsing fails.
    pub fn not_json(message: impl Into<String>) -> Self {
        Self { kind: ApiErrorKind::BadRequest, code: MatrixErrorCode::NotJson, message: message.into(), cause: None }
    }
}
