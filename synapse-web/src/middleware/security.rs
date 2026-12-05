use crate::utils::auth::resolve_request_id;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, Request};
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::response::Response;
use synapse_common::error::ApiError;
use tracing::Instrument;

/// See [`security_headers_middleware`].
pub async fn security_headers_middleware(request: Request<Body>, next: axum::middleware::Next) -> Response {
    let mut response = next.run(request).await;

    // Keep a handler-provided (and typically stricter) policy intact instead of
    // overwriting it — media download handlers set `default-src 'none'`, which
    // this middleware must not loosen.
    response.headers_mut().entry("Content-Security-Policy").or_insert(HeaderValue::from_static(
        "default-src 'none'; \
         script-src 'self' 'wasm-unsafe-eval'; \
         style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob: mxc: https:; \
         media-src 'self' mxc: https:; \
         connect-src 'self' https: wss: ws:; \
         frame-src https:; \
         frame-ancestors 'none'; \
         object-src 'none'; \
         base-uri 'self'; \
         form-action 'self'",
    ));

    // WEB-11: anti-framing. `frame-ancestors 'none'` above stops modern browsers
    // from embedding responses in a frame; `X-Frame-Options: DENY` covers older
    // ones that predate CSP level 2.
    response.headers_mut().insert("X-Frame-Options", HeaderValue::from_static("DENY"));

    response.headers_mut().insert("X-Content-Type-Options", HeaderValue::from_static("nosniff"));

    response.headers_mut().insert("Referrer-Policy", HeaderValue::from_static("strict-origin-when-cross-origin"));

    response.headers_mut().insert(
        "Permissions-Policy",
        HeaderValue::from_static(
            "camera=(), microphone=(), geolocation=(), \
             payment=(), usb=(), magnetometer=(), \
             gyroscope=(), accelerometer=(), \
             interest-cohort=()",
        ),
    );

    // HSTS: 默认启用，max-age=31536000（1年），包含子域名
    // 可通过 HSTS_MAX_AGE_SECS=0 禁用
    let hsts_max_age: u64 = std::env::var("HSTS_MAX_AGE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(31536000);
    if hsts_max_age > 0 {
        let hsts_value = if std::env::var("HSTS_INCLUDE_SUB_DOMAINS").unwrap_or_default().to_lowercase() == "true" {
            format!("max-age={hsts_max_age}; includeSubDomains")
        } else {
            format!("max-age={hsts_max_age}")
        };
        if let Ok(value) = HeaderValue::from_str(&hsts_value) {
            response.headers_mut().insert("Strict-Transport-Security", value);
        }
    }

    response
}

/// See [`request_debug_middleware`].
pub async fn request_debug_middleware(request: Request<Body>, next: Next) -> Response {
    let debug = tracing::enabled!(tracing::Level::DEBUG);
    let method = debug.then(|| request.method().clone());
    let path = debug.then(|| request.uri().path().to_string());
    if let (Some(ref method), Some(ref path)) = (&method, &path) {
        tracing::debug!("Processing request: {} {}", method, path);
    }

    let response = next.run(request).await;

    if let (Some(method), Some(path)) = (method, path) {
        tracing::debug!("Completed request: {} {} - {}", method, path, response.status());
    }

    response
}

/// ISSUE-07: 裸 413 兜底映射 —— tower_http `RequestBodyLimitLayer` 与 axum
/// `DefaultBodyLimit` 拒绝超大请求体时返回 text/plain 裸 413，客户端 SDK
/// 解析不到 errcode，只能报 "Unknown error"。此处统一改写为标准 Matrix
/// 错误 JSON（M_TOO_LARGE），与 `ApiError::too_large` 的响应格式一致。
pub async fn payload_too_large_json_middleware(request: Request<Body>, next: Next) -> Response {
    let response = next.run(request).await;

    if response.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
        return ApiError::too_large("Uploaded content exceeds the maximum allowed size".to_string()).into_response();
    }

    response
}

/// The budgets [`request_timeout_middleware`] enforces.
///
/// Built by the server assembly (`synapse_rust::server::router::build_router`) from
/// `server.request_timeout_secs` / `server.long_poll_request_timeout_secs`, with the
/// documented defaults (`DEFAULT_REQUEST_TIMEOUT_SECS` /
/// `DEFAULT_LONG_POLL_REQUEST_TIMEOUT_SECS`) already applied.
///
/// These used to be read from the undocumented `REQUEST_TIMEOUT_SECS` /
/// `LONG_POLL_REQUEST_TIMEOUT_SECS` environment variables *per request* — a second
/// configuration surface that no config file, doc or script mentioned, and that no
/// test could exercise without mutating process-global state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestTimeouts {
    /// Budget for an ordinary request.
    pub default_secs: u64,
    /// Budget for a long-polling endpoint (`/sync`, `/events`), before the
    /// `?timeout=` allowance is applied.
    pub long_poll_secs: u64,
    /// Hard ceiling for a client-requested `?timeout=` on a long-polling
    /// endpoint. Without it a client could pin a request for hours.
    pub sync_max_secs: u64,
}

/// See [`request_timeout_middleware`].
pub async fn request_timeout_middleware(
    State(timeouts): State<RequestTimeouts>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let timeout_secs = resolve_request_timeout_secs(&request, timeouts);
    let result = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), next.run(request)).await;

    match result {
        Ok(response) => response,
        Err(_) => {
            tracing::warn!("Request timeout after {}s", timeout_secs);
            ApiError::request_timeout(format!("Request processing exceeded server timeout of {}s", timeout_secs))
                .into_response()
        }
    }
}

/// The budget for one request: the long-poll branch (if the path is one) may grow
/// it to cover a client-requested `?timeout=`, plus 15s of slack.
fn resolve_request_timeout_secs(request: &Request<Body>, timeouts: RequestTimeouts) -> u64 {
    if !is_long_polling_endpoint(request.uri().path()) {
        return timeouts.default_secs;
    }

    let query_timeout_secs = parse_timeout_query_secs(request.uri().query())
        .map_or(0, |timeout_secs| timeout_secs.min(timeouts.sync_max_secs).saturating_add(15));

    timeouts.long_poll_secs.max(query_timeout_secs)
}

fn parse_timeout_query_secs(query: Option<&str>) -> Option<u64> {
    let query = query?;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key == "timeout" {
            let timeout_ms = value.parse::<u64>().ok()?;
            return Some(timeout_ms.div_ceil(1000));
        }
    }
    None
}

fn is_long_polling_endpoint(path: &str) -> bool {
    path.ends_with("/sync")
        || path.ends_with("/events")
        || path.contains("/_matrix/client/unstable/org.matrix.msc3575/sync")
        || path.contains("/_matrix/client/unstable/org.matrix.simplified_msc3575/sync")
}

/// See [`request_id_middleware`].
pub async fn request_id_middleware(mut request: Request<Body>, next: Next) -> Response {
    let request_id = resolve_request_id(request.headers());

    if let Ok(v) = HeaderValue::from_str(&request_id) {
        request.headers_mut().insert("x-request-id", v);
    }

    // D1 (P0, OBS-D1): Create a root span with request_id as a field.
    // RequestIdPropagationLayer reads this field in on_new_span and stores it
    // in the span's extensions for propagation to all children.
    let span = tracing::info_span!("http_request", request_id = %request_id);

    let mut response = next.run(request).instrument(span).await;

    if let Ok(v) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert("x-request-id", v);
    }

    response
}

/// Converts axum's default empty-body 405 responses into Matrix-compliant
/// M_UNRECOGNIZED JSON. The Router::fallback handles path-not-found (404);
/// this middleware catches method-not-allowed (405) which axum auto-generates
/// when a path matches but the method doesn't.
pub async fn method_not_allowed_middleware(request: Request<Body>, next: Next) -> Response {
    let response = next.run(request).await;

    if response.status() != axum::http::StatusCode::METHOD_NOT_ALLOWED {
        return response;
    }

    // Only replace empty-body 405s to avoid clobbering custom 405 responses.
    let body_size = response
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    if body_size > 0 {
        return response;
    }

    (
        axum::http::StatusCode::METHOD_NOT_ALLOWED,
        axum::Json(serde_json::json!({
            "errcode": "M_UNRECOGNIZED",
            "error": "Method not allowed for this endpoint"
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::{middleware, routing::get, Router};
    use std::time::Duration;
    use tower::ServiceExt;

    #[test]
    fn test_parse_timeout_query_secs() {
        assert_eq!(parse_timeout_query_secs(Some("since=1&timeout=90000&foo=bar")), Some(90));
        assert_eq!(parse_timeout_query_secs(Some("timeout=30001")), Some(31));
        assert_eq!(parse_timeout_query_secs(Some("timeout=abc")), None);
        assert_eq!(parse_timeout_query_secs(None), None);
    }

    // WEB-11: every response must be un-framable. `frame-ancestors 'none'` for
    // CSP-aware browsers, `X-Frame-Options: DENY` for legacy ones.
    #[tokio::test]
    async fn test_security_headers_include_anti_framing() {
        async fn ok_handler() -> StatusCode {
            StatusCode::OK
        }

        let app = Router::new().route("/any", get(ok_handler)).layer(middleware::from_fn(security_headers_middleware));

        let request = Request::builder()
            .method(axum::http::Method::GET)
            .uri("/any")
            .body(Body::empty())
            .expect("request should build");

        let response = app.oneshot(request).await.expect("request should succeed");
        let headers = response.headers();

        assert_eq!(headers.get("X-Frame-Options").and_then(|v| v.to_str().ok()), Some("DENY"));
        let csp = headers.get("Content-Security-Policy").and_then(|v| v.to_str().ok()).unwrap_or_default();
        assert!(csp.contains("frame-ancestors 'none'"), "CSP missing frame-ancestors: {csp}");
    }

    // ISSUE-07: body limit 层产生的裸 413（text/plain）必须被改写为
    // M_TOO_LARGE JSON，客户端 SDK 才能识别 errcode。
    #[tokio::test]
    async fn test_payload_too_large_returns_matrix_json_error() {
        async fn plain_413_handler() -> (StatusCode, &'static str) {
            (StatusCode::PAYLOAD_TOO_LARGE, "length limit exceeded")
        }

        let app = Router::new()
            .route("/_matrix/media/v3/upload", axum::routing::post(plain_413_handler))
            .layer(middleware::from_fn(payload_too_large_json_middleware));
        let request = Request::builder()
            .method(axum::http::Method::POST)
            .uri("/_matrix/media/v3/upload")
            .body(Body::empty())
            .expect("request should build");

        let response = app.oneshot(request).await.expect("request should succeed");
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);

        let body = axum::body::to_bytes(response.into_body(), 4096).await.expect("body should be readable");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("body must be JSON, not text/plain");
        assert_eq!(json["errcode"], "M_TOO_LARGE");
        assert!(json["error"].as_str().is_some_and(|s| !s.is_empty()));
    }

    // ISSUE-07: 非 413 响应不得被改写。
    #[tokio::test]
    async fn test_payload_too_large_middleware_passes_through_other_statuses() {
        async fn ok_handler() -> StatusCode {
            StatusCode::OK
        }

        let app =
            Router::new().route("/ok", get(ok_handler)).layer(middleware::from_fn(payload_too_large_json_middleware));
        let request =
            Request::builder().method(axum::http::Method::GET).uri("/ok").body(Body::empty()).expect("request");

        let response = app.oneshot(request).await.expect("request should succeed");
        assert_eq!(response.status(), StatusCode::OK);
    }

    // N1: `?timeout=` 必须被 `sync_max_secs` 截断，不能无限延长请求预算。
    #[test]
    fn n1_resolve_request_timeout_caps_client_timeout() {
        let timeouts = RequestTimeouts { default_secs: 30, long_poll_secs: 90, sync_max_secs: 120 };
        let request = Request::builder()
            .method(axum::http::Method::GET)
            .uri("/_matrix/client/v3/sync?timeout=86400000")
            .body(Body::empty())
            .expect("request should build");

        // 120s cap + 15s slack.
        assert_eq!(resolve_request_timeout_secs(&request, timeouts), 135);
    }

    #[tokio::test(start_paused = true)]
    async fn test_request_timeout_middleware_allows_sync_long_poll_request() {
        async fn slow_sync_handler() -> StatusCode {
            // sleep-reason: 故障注入（慢 handler，验证超时中间件）
            tokio::time::sleep(Duration::from_secs(90)).await;
            StatusCode::OK
        }

        // Budgets are middleware state now (they used to be process-global env
        // vars, which made this test mutate state every other test shares).
        let timeouts = RequestTimeouts { default_secs: 30, long_poll_secs: 90, sync_max_secs: 120 };

        let app = Router::new()
            .route("/_matrix/client/v3/sync", get(slow_sync_handler))
            .layer(middleware::from_fn_with_state(timeouts, request_timeout_middleware));
        let request = Request::builder()
            .method(axum::http::Method::GET)
            .uri("/_matrix/client/v3/sync?timeout=90000")
            .body(Body::empty())
            .expect("request should build");

        let response_task =
            tokio::spawn(async move { app.oneshot(request).await.expect("sync request should succeed") });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(90)).await;

        let response = response_task.await.expect("join should succeed");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1024).await.expect("body should be readable");
        let body_text = String::from_utf8_lossy(&body);

        assert_eq!(status, StatusCode::OK);
        assert!(!body_text.contains("M_REQUEST_TIMEOUT"));
    }

    #[tokio::test(start_paused = true)]
    async fn test_request_timeout_middleware_times_out_non_sync_request() {
        async fn slow_handler() -> StatusCode {
            // sleep-reason: 故障注入（慢 handler，验证超时中间件）
            tokio::time::sleep(Duration::from_secs(40)).await;
            StatusCode::OK
        }

        let timeouts = RequestTimeouts { default_secs: 30, long_poll_secs: 90, sync_max_secs: 120 };

        let app = Router::new()
            .route("/rooms/test/send", get(slow_handler))
            .layer(middleware::from_fn_with_state(timeouts, request_timeout_middleware));
        let request = Request::builder()
            .method(axum::http::Method::GET)
            .uri("/rooms/test/send")
            .body(Body::empty())
            .expect("request should build");

        let response_task =
            tokio::spawn(
                async move { app.oneshot(request).await.expect("request should succeed with timeout response") },
            );
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(31)).await;

        let response = response_task.await.expect("join should succeed");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1024).await.expect("body should be readable");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("response should be json");

        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(json["errcode"], "M_REQUEST_TIMEOUT");
        assert!(json["error"].as_str().expect("error should be string").contains("30"));
    }

    async fn request_id_echo_handler(headers: axum::http::HeaderMap) -> String {
        headers.get("x-request-id").and_then(|value| value.to_str().ok()).unwrap_or_default().to_string()
    }

    #[tokio::test]
    async fn test_request_id_middleware_injects_header_for_downstream() {
        let app = Router::new()
            .route("/request-id", get(request_id_echo_handler))
            .layer(middleware::from_fn(request_id_middleware));

        let request = Request::builder()
            .method(axum::http::Method::GET)
            .uri("/request-id")
            .body(Body::empty())
            .expect("request should build");

        let response = app.oneshot(request).await.expect("request should succeed");
        let header_value = response
            .headers()
            .get("x-request-id")
            .and_then(|value| value.to_str().ok())
            .expect("response should include x-request-id")
            .to_string();
        let body = axum::body::to_bytes(response.into_body(), 1024).await.expect("body should be readable");
        let body_text = String::from_utf8_lossy(&body).to_string();

        assert!(!header_value.is_empty());
        assert_eq!(header_value, body_text);
    }

    #[tokio::test]
    async fn test_method_not_allowed_passthrough_with_body() {
        use axum::{
            body::Body,
            http::{Request, StatusCode},
            middleware,
            response::Response,
            routing::any,
            Router,
        };
        use tower::ServiceExt;

        // A handler that returns a custom 405 with a body and Content-Length,
        // exercising the middleware's pass-through path (body_size > 0).
        async fn custom_405() -> Response {
            Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(axum::http::header::CONTENT_LENGTH, "18")
                .body(Body::from(r#"{"error":"custom"}"#))
                .unwrap()
        }

        let app =
            Router::new().route("/test", any(custom_405)).layer(middleware::from_fn(method_not_allowed_middleware));

        let response =
            app.oneshot(Request::builder().method("POST").uri("/test").body(Body::empty()).unwrap()).await.unwrap();

        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);

        let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
        let body_str = String::from_utf8(body.to_vec()).unwrap();
        assert_eq!(body_str, r#"{"error":"custom"}"#);
    }
}
