//! MSC4388 rendezvous transport for QR code sign-in.
//!
//! MSC4388 replaces MSC4108's ETag/`text/plain` relay with a JSON API guarded by
//! a `sequence_token` compare-and-swap. The two devices exchange opaque strings;
//! a stale token is reported as `409 IO_ELEMENT_MSC4388_CONCURRENT_WRITE`, and a
//! repeated `{txnId}` replays the recorded response instead of re-applying it.
//!
//! Endpoints (unstable `io.element.msc4388` prefix):
//!   GET    /rendezvous                — discover / `create_available`
//!   POST   /rendezvous                — create session
//!   GET    /rendezvous/{id}           — read session (poll)
//!   PUT    /rendezvous/{id}/{txnId}   — CAS update
//!   DELETE /rendezvous/{id}           — close session
//!
//! Everything is gated by `experimental.msc4388_mode` (`off` by default). The
//! session store itself lives in [`synapse_services::msc4388_rendezvous`].
//!
//! ## 限流（IMP-04）
//!
//! 5 条端点共用一层 `rendezvous.rate_limit` 的**按 IP** 令牌桶，挂在路由层而不是
//! handler 内，这样它先于 `OptionalAuthenticatedUser` 执行 —— 持坏 token 的请求
//! 也拿不到"先做一次数据库/token 校验"的机会。顺序因此是：
//! 关闭态(404，直接放行不计数) → 限流(429 + `Retry-After`) → 401/403 → 业务。
//!
//! 令牌桶复用全局限流器的同一套实现（`CacheManager::rate_limit_token_bucket_take`），
//! 因此 Redis 可用时天然是跨实例共享的，IP 归因也与登录锁定、全局限流一致
//! （`trusted_proxies` / `ip_header_priority`）。

use crate::routes::context::AuthContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::OptionalAuthenticatedUser;
use crate::routes::AppState;
use crate::utils::ip::effective_client_ip;
use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::net::SocketAddr;
use synapse_cache::CacheKeyBuilder;
use synapse_common::config::Msc4388Mode;
use synapse_common::ApiError;
use synapse_services::msc4388_rendezvous::Msc4388SendOutcome;

/// Unstable errcode for a lost CAS race, per MSC4388 §Unstable prefix.
const CONCURRENT_WRITE_ERRCODE: &str = "IO_ELEMENT_MSC4388_CONCURRENT_WRITE";

/// 令牌桶的端点标识，与全局限流器拼键的方式一致（`ratelimit:ip:{ip}:{id}`）。
const RATE_LIMIT_ENDPOINT_ID: &str = "msc4388_rendezvous";

/// See [`create_msc4388_rendezvous_router`].
pub fn create_msc4388_rendezvous_router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/_matrix/client/unstable/io.element.msc4388/rendezvous", get(discover).post(create_session))
        .route("/_matrix/client/unstable/io.element.msc4388/rendezvous/{id}", get(read_session).delete(delete_session))
        .route("/_matrix/client/unstable/io.element.msc4388/rendezvous/{id}/{txn_id}", axum::routing::put(send))
        .layer(axum::middleware::from_fn_with_state(state.clone(), rate_limit_layer))
        .with_state(state)
}

/// MSC4388 端点的按 IP 限流；配置见 [`synapse_common::config::RendezvousRateLimit`]。
///
/// 关闭态（`msc4388_mode: off`）直接放行：这些请求最终由 handler 回 404，让它们
/// 消耗令牌只会给灰度前的连通性探测留下与功能无关的 429。
async fn rate_limit_layer(State(state): State<AppState>, request: Request<Body>, next: Next) -> Response {
    let config = &state.services.core.config;

    if config.experimental.msc4388_mode == Msc4388Mode::Off || !config.rendezvous.rate_limit.enabled {
        return next.run(request).await;
    }

    let limit = config.rendezvous.rate_limit;
    let rate_limit = &config.rate_limit;
    let peer_addr = request.extensions().get::<ConnectInfo<SocketAddr>>().map(|connect_info| connect_info.0);
    // 与全局限流器/登录锁定共用同一套归因，否则客户端可以用伪造的
    // `X-Forwarded-For` 绕过其中一侧。
    let ip = effective_client_ip(
        request.headers(),
        peer_addr,
        rate_limit.trust_forwarded,
        &rate_limit.ip_header_priority,
        &rate_limit.trusted_proxies,
    );
    let cache_key = CacheKeyBuilder::ip_rate_limit(&ip, RATE_LIMIT_ENDPOINT_ID);

    match state.cache.rate_limit_token_bucket_take(&cache_key, limit.per_second, limit.burst).await {
        Ok(decision) if decision.allowed => next.run(request).await,
        Ok(decision) => {
            let path = request.uri().path().to_string();
            tracing::warn!(
                target: "rate_limit",
                event = "rate_limit_rejected",
                client_ip = %ip,
                request_path = %path,
                endpoint = RATE_LIMIT_ENDPOINT_ID,
                per_second = limit.per_second,
                burst_size = limit.burst,
                retry_after_seconds = decision.retry_after_seconds,
                "MSC4388 rate limit rejected request"
            );

            let retry_after_ms = decision.retry_after_seconds.saturating_mul(1000);
            let mut response = ApiError::rate_limited_with_retry(retry_after_ms).into_response();
            if let Ok(value) = decision.retry_after_seconds.to_string().parse() {
                response.headers_mut().insert("retry-after", value);
            }
            response
        }
        Err(error) => {
            // 与全局限流器同一个开关：默认放行（MSC4388 自身还有进程内会话上限兜底），
            // 显式关掉 fail-open 时则拒绝。
            if rate_limit.fail_open_on_error {
                tracing::warn!(target: "rate_limit", client_ip = %ip, %error, "MSC4388 rate limiter unavailable, allowing request");
                next.run(request).await
            } else {
                tracing::error!(target: "rate_limit", client_ip = %ip, %error, "MSC4388 rate limiter unavailable, rejecting request");
                ApiError::rate_limited("").into_response()
            }
        }
    }
}

/// `POST /rendezvous` body. `data` may be absent (the MSC treats it as empty).
#[derive(Debug, Deserialize)]
struct CreateRequest {
    #[serde(default)]
    data: String,
}

/// `PUT /rendezvous/{id}/{txnId}` body.
#[derive(Debug, Deserialize)]
struct UpdateRequest {
    sequence_token: String,
    data: String,
}

#[derive(Debug, Serialize)]
struct DiscoverResponse {
    create_available: bool,
}

#[derive(Debug, Serialize)]
struct CreateResponse {
    id: String,
    sequence_token: String,
    expires_in_ms: i64,
}

#[derive(Debug, Serialize)]
struct ReadResponse {
    data: String,
    sequence_token: String,
    expires_in_ms: i64,
}

#[derive(Debug, Serialize)]
struct UpdateResponse {
    sequence_token: String,
}

/// GET /rendezvous — advertise whether this requester may create a session.
///
/// Answers `404 M_UNRECOGNIZED` when the feature is off, per the MSC's "404 when
/// the API is not enabled" rule.
async fn discover(State(ctx): State<AuthContext>, user: OptionalAuthenticatedUser) -> Result<Response, ApiError> {
    let mode = enabled_mode(&ctx)?;
    let create_available = match mode {
        Msc4388Mode::Off => return Err(disabled()),
        Msc4388Mode::Open => true,
        // `Authenticated` is only reachable when the caller is logged in.
        Msc4388Mode::Authenticated => user.user_id.is_some(),
    };

    Ok(axum::Json(DiscoverResponse { create_available }).into_response())
}

/// POST /rendezvous — create a session and return its id / first token.
///
/// The body is parsed *after* the `msc4388_mode` check on purpose: when the
/// feature is off the endpoint must answer `404 M_UNRECOGNIZED` even for a
/// request that carries no JSON body (an extractor would answer `400` first).
async fn create_session(
    State(ctx): State<AuthContext>,
    user: OptionalAuthenticatedUser,
    body: Bytes,
) -> Result<Response, ApiError> {
    let mode = enabled_mode(&ctx)?;
    if mode == Msc4388Mode::Authenticated && user.user_id.is_none() {
        return Err(ApiError::forbidden("Only authenticated users may create a rendezvous session"));
    }

    let request = parse_create_body(&body)?;
    let created = ctx.rendezvous_service.msc4388_create(request.data, user.user_id.is_some()).await?;
    Ok(axum::Json(CreateResponse {
        id: created.id,
        sequence_token: created.sequence_token,
        expires_in_ms: created.expires_in_ms,
    })
    .into_response())
}

/// GET /rendezvous/{id} — poll the current payload and next sequence token.
async fn read_session(
    State(ctx): State<AuthContext>,
    MatrixPath(id): MatrixPath<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    enabled_mode(&ctx)?;

    // The session id is a bearer capability, so it must never be reachable by
    // navigating to the URL directly (the id would land in history / Referer).
    if is_top_level_navigation(&headers) {
        return Err(ApiError::forbidden("Rendezvous sessions must be accessed by a Matrix client, not a browser"));
    }

    let snapshot = ctx.rendezvous_service.msc4388_get(&id).await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(ReadResponse {
            data: snapshot.data,
            sequence_token: snapshot.sequence_token,
            expires_in_ms: snapshot.expires_in_ms,
        }),
    )
        .into_response())
}

/// PUT /rendezvous/{id}/{txnId} — compare-and-swap the payload.
///
/// Like [`create_session`], the body is parsed only once the feature is known to
/// be enabled so a disabled endpoint keeps answering `404`.
async fn send(
    State(ctx): State<AuthContext>,
    MatrixPath((id, txn_id)): MatrixPath<(String, String)>,
    body: Bytes,
) -> Result<Response, ApiError> {
    enabled_mode(&ctx)?;

    let request: UpdateRequest =
        serde_json::from_slice(&body).map_err(|error| ApiError::not_json(format!("Invalid JSON body: {error}")))?;

    match ctx.rendezvous_service.msc4388_send(&id, &txn_id, &request.sequence_token, request.data).await? {
        Msc4388SendOutcome::Updated { sequence_token } => {
            Ok(axum::Json(UpdateResponse { sequence_token }).into_response())
        }
        Msc4388SendOutcome::ConcurrentWrite => Ok(concurrent_write_response()),
    }
}

/// DELETE /rendezvous/{id} — close the session. Unknown ids are `404`.
async fn delete_session(
    State(ctx): State<AuthContext>,
    MatrixPath(id): MatrixPath<String>,
) -> Result<Response, ApiError> {
    enabled_mode(&ctx)?;
    ctx.rendezvous_service.msc4388_delete(&id).await?;
    Ok((StatusCode::OK, axum::Json(json!({}))).into_response())
}

/// Read the serving policy, mapping `off` to the "endpoint not enabled" 404.
fn enabled_mode(ctx: &AuthContext) -> Result<Msc4388Mode, ApiError> {
    match ctx.config.experimental.msc4388_mode {
        Msc4388Mode::Off => Err(disabled()),
        mode => Ok(mode),
    }
}

fn disabled() -> ApiError {
    ApiError::unrecognized("MSC4388 rendezvous endpoints are not enabled on this homeserver".to_string())
}

/// Decode the create body, treating an absent body as `{ "data": "" }` per the MSC.
fn parse_create_body(body: &Bytes) -> Result<CreateRequest, ApiError> {
    if body.is_empty() {
        return Ok(CreateRequest { data: String::new() });
    }
    serde_json::from_slice(body).map_err(|error| ApiError::not_json(format!("Invalid JSON body: {error}")))
}

fn concurrent_write_response() -> Response {
    (
        StatusCode::CONFLICT,
        axum::Json(json!({
            "errcode": CONCURRENT_WRITE_ERRCODE,
            "error": "The provided sequence token is stale; re-read the session and retry with a new transaction id"
        })),
    )
        .into_response()
}

/// Detect a top-level, cross-site browser navigation using Fetch Metadata.
///
/// `Sec-Fetch-Mode: navigate` covers every browser navigation; the fallback
/// covers older browsers that only send `Sec-Fetch-Dest`/`Sec-Fetch-Site`.
fn is_top_level_navigation(headers: &HeaderMap) -> bool {
    let value = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());

    match value("sec-fetch-mode") {
        Some("navigate") => true,
        Some(_) => false,
        None => value("sec-fetch-dest") == Some("document") && value("sec-fetch-site") == Some("cross-site"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_static(value));
        }
        headers
    }

    #[test]
    fn navigation_detection_matches_fetch_metadata() {
        assert!(is_top_level_navigation(&headers(&[("sec-fetch-mode", "navigate")])));
        assert!(is_top_level_navigation(&headers(
            &[("sec-fetch-dest", "document"), ("sec-fetch-site", "cross-site"),]
        )));
        assert!(!is_top_level_navigation(&headers(&[("sec-fetch-mode", "cors"), ("sec-fetch-dest", "empty"),])));
        // Same-origin script fetches are not browser navigations.
        assert!(!is_top_level_navigation(&headers(&[
            ("sec-fetch-dest", "document"),
            ("sec-fetch-site", "same-origin"),
        ])));
        assert!(!is_top_level_navigation(&HeaderMap::new()));
    }

    /// IMP-04：MSC4388 的端点共用一层按 IP 令牌桶，耗尽后返回 429 + `Retry-After`。
    /// 这里**不带** `Authorization`，即限流发生在认证提取器之前 —— 否则一个持坏
    /// token 的客户端每次都能先消耗一次 token 校验。
    #[cfg(feature = "test-utils")]
    #[tokio::test]
    async fn rate_limit_layer_rejects_with_retry_after_before_authentication() {
        use synapse_cache::{CacheConfig, CacheManager};
        use synapse_common::config::{ExperimentalConfig, Msc4388Mode, RendezvousRateLimit};
        use synapse_services::ServiceContainer;
        use tower::ServiceExt;

        let mut services = ServiceContainer::new_test().await;
        services.core.config_mut().experimental =
            ExperimentalConfig { msc4388_mode: Msc4388Mode::Open, ..ExperimentalConfig::default() };
        services.core.config_mut().rendezvous.rate_limit =
            RendezvousRateLimit { enabled: true, per_second: 1, burst: 1 };
        let cache = std::sync::Arc::new(CacheManager::new(&CacheConfig::default()));
        // 子路由与 `routes::assembly` 一样以 `Router<AppState>` 形式返回，测试里必须
        // 再套一层 `with_state` 才能得到可直接 `oneshot` 的 `Router<()>`。
        let state = AppState::new(services, cache);
        let app = create_msc4388_rendezvous_router(state.clone()).with_state(state);

        let request = || {
            Request::builder()
                .method("GET")
                .uri("/_matrix/client/unstable/io.element.msc4388/rendezvous")
                .body(Body::empty())
                .expect("request should build")
        };

        let first = app.clone().oneshot(request()).await.expect("first response");
        assert_eq!(first.status(), StatusCode::OK);

        let second = app.oneshot(request()).await.expect("second response");
        assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(second.headers().contains_key("retry-after"), "429 must carry Retry-After");
    }

    /// 关闭态（`msc4388_mode: off`）的请求由 handler 回 404，不该被限流器计费：
    /// 否则灰度前的连通性探测会留下与功能无关的 429。
    #[cfg(feature = "test-utils")]
    #[tokio::test]
    async fn rate_limit_layer_is_bypassed_while_msc4388_is_off() {
        use synapse_cache::{CacheConfig, CacheManager};
        use synapse_common::config::{ExperimentalConfig, Msc4388Mode, RendezvousRateLimit};
        use synapse_services::ServiceContainer;
        use tower::ServiceExt;

        let mut services = ServiceContainer::new_test().await;
        services.core.config_mut().experimental =
            ExperimentalConfig { msc4388_mode: Msc4388Mode::Off, ..ExperimentalConfig::default() };
        services.core.config_mut().rendezvous.rate_limit =
            RendezvousRateLimit { enabled: true, per_second: 1, burst: 1 };
        let cache = std::sync::Arc::new(CacheManager::new(&CacheConfig::default()));
        let state = AppState::new(services, cache);
        let app = create_msc4388_rendezvous_router(state.clone()).with_state(state);

        for _ in 0..3 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri("/_matrix/client/unstable/io.element.msc4388/rendezvous")
                        .body(Body::empty())
                        .expect("request should build"),
                )
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }
}
