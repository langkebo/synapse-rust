use crate::routes::context::SyncContext;
use crate::routes::extractors::MatrixQuery;
use crate::routes::AuthenticatedUser;
use axum::{
    extract::{Json, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::Value;
use synapse_common::rate_limit_config::RateLimitConfigFile;
use synapse_common::ApiError;
use synapse_services::sync_service::{SyncServiceRequest, SyncToken};

/// S26 / B-2: 429 与长轮询互为掩护 —— 限流触发必须独立计数。
/// v2 /sync 用该计数器作告警，与 sliding_sync 的 `sliding_sync_rate_limited_total` 分离。
/// 若滑稽：v2 sync 429 > 0 → 长轮询失效；若正常：v2 sync 429 ≈ 0。
const SYNC_RATE_LIMITED_COUNTER: &str = "sync_rate_limited_total";

/// 记录一次 v2 /sync 限流拒绝（429）。
fn record_rate_limited(metrics: &synapse_common::metrics::MetricsCollector) {
    let counter = metrics
        .get_counter(SYNC_RATE_LIMITED_COUNTER)
        .unwrap_or_else(|| metrics.register_counter(SYNC_RATE_LIMITED_COUNTER.to_string()));
    counter.inc();
}

/// N1: 客户端请求的 `?timeout=` 超过服务端上限而被截断时计数。
///
/// 正常客户端不会触发；持续 > 0 说明有客户端（或压测）试图用超长轮询占住连接。
const SYNC_TIMEOUT_CLAMPED_COUNTER: &str = "sync_timeout_clamped_total";

fn record_timeout_clamped(metrics: &synapse_common::metrics::MetricsCollector) {
    let counter = metrics
        .get_counter(SYNC_TIMEOUT_CLAMPED_COUNTER)
        .unwrap_or_else(|| metrics.register_counter(SYNC_TIMEOUT_CLAMPED_COUNTER.to_string()));
    counter.inc();
}

fn clamp_sync_timeout(requested_ms: u64, max_ms: u64, metrics: &synapse_common::metrics::MetricsCollector) -> u64 {
    if requested_ms > max_ms {
        record_timeout_clamped(metrics);
        max_ms
    } else {
        requested_ms
    }
}

struct SyncParams {
    ctx: SyncContext,
    user_id: String,
    device_id: Option<String>,
    timeout: u64,
    is_full_state: bool,
    request_id: String,
    set_presence: String,
    filter: Option<String>,
    since: Option<String>,
    /// MSC4222: `?use_state_after=true`（不稳定拼写 `org.matrix.msc4222.use_state_after`）。
    use_state_after: bool,
    /// 客户端用的是**不稳定**拼写时为 true ⇒ 响应字段镜像为
    /// `org.matrix.msc4222.state_after`（MSC4222 §Unstable prefix）。
    state_after_is_unstable: bool,
}

/// Build an effective `SyncRateLimitOverride`-like struct from the context's
/// rate-limit config manager (dynamic) falling back to the static config.
fn resolve_rate_limit_override(ctx: &SyncContext) -> (bool, bool, u32, u32, u32, u32) {
    if let Some(manager) = &ctx.rate_limit_config_manager {
        let config: RateLimitConfigFile = manager.get_config();
        (
            config.fail_open_on_error,
            config.sync.enabled,
            config.sync.initial.per_second,
            config.sync.initial.burst_size,
            config.sync.incremental.per_second,
            config.sync.incremental.burst_size,
        )
    } else {
        let config = &ctx.config.rate_limit;
        (
            config.fail_open_on_error,
            config.sync.enabled,
            config.sync.initial.per_second,
            config.sync.initial.burst_size,
            config.sync.incremental.per_second,
            config.sync.incremental.burst_size,
        )
    }
}

/// Query parameters accepted by [`sync`].
///
/// Deliberately **not** `deny_unknown_fields`: the handler used to take a bare
/// `Query<Value>` and ignored unknown parameters. Every field stays a raw
/// string so a malformed value keeps falling back to the default instead of
/// turning into an extractor rejection.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct SyncQuery {
    timeout: Option<String>,
    full_state: Option<String>,
    set_presence: Option<String>,
    filter: Option<String>,
    since: Option<String>,
    #[serde(rename = "org.matrix.msc4222.use_state_after")]
    unstable_use_state_after: Option<String>,
    use_state_after: Option<String>,
}

/// See [`sync`].
pub(crate) async fn sync(
    State(ctx): State<SyncContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixQuery(query): MatrixQuery<SyncQuery>,
) -> Result<Json<Value>, ApiError> {
    let user_id = auth_user.user_id;
    let device_id = auth_user.device_id;

    let requested_timeout = parse_u64_query_param(query.timeout.as_deref()).unwrap_or(30000);
    // N1: never honour an unbounded client `?timeout=` — a client could pin a
    // request (and its task) for hours. `performance.sync_max_timeout_ms`
    // defaults to 120_000.
    let max_timeout = ctx.config.performance.sync_max_timeout_ms;
    let timeout = clamp_sync_timeout(requested_timeout, max_timeout, &ctx.metrics);
    let is_full_state = parse_bool_query_param(query.full_state.as_deref()).unwrap_or(false);
    let request_id = crate::utils::auth::resolve_request_id(&headers);
    let set_presence = query.set_presence.clone().unwrap_or_else(|| "online".to_string());
    let filter = query.filter.clone();
    let mut since = query.since.clone();
    let (use_state_after, state_after_is_unstable) = resolve_use_state_after(&query);

    // P-049: Validate timeout is non-negative. `parse_u64_query_param` already
    // rejects negative values (u64 cannot represent them) but silently falls
    // back to the default. Detect a present-but-negative value and reject it
    // with M_BAD_JSON instead of silently using the default.
    if let Some(t) = query.timeout.as_deref().and_then(|raw| raw.parse::<i64>().ok()) {
        if t < 0 {
            return Err(ApiError::bad_request("timeout must be a non-negative integer".to_string()));
        }
    }

    // P-048: Validate the since token before using it. A malformed token
    // (e.g. "invalid_token") cannot be parsed as a SyncToken and must be
    // rejected. An empty string is treated as "no since" (initial sync).
    //
    // P-048 / B2 fix: Use M_BAD_PAGINATION (HTTP 400) instead of
    // M_UNKNOWN_TOKEN (HTTP 401). The access token is valid; only the
    // pagination cursor is bad. Per Matrix client-server spec,
    // M_BAD_PAGINATION is the correct errcode for "bad pagination query
    // parameters" such as an unparseable `since` token. Returning 401
    // M_UNKNOWN_TOKEN here caused SDK clients to discard their access
    // token and force the user to re-login, which is wrong.
    if let Some(ref since_token) = since {
        if since_token.trim().is_empty() {
            since = None;
        } else if SyncToken::parse(since_token).is_none() {
            return Err(ApiError::bad_pagination("Invalid since token".to_string()));
        }
    }

    let (fail_open_on_error, sync_rate_limit_enabled, init_per_second, init_burst_size, inc_per_second, inc_burst_size) =
        resolve_rate_limit_override(&ctx);

    if sync_rate_limit_enabled {
        let is_initial = since.is_none();
        let (per_second, burst_size) =
            if is_initial { (init_per_second, init_burst_size) } else { (inc_per_second, inc_burst_size) };

        let device_id_for_ratelimit = device_id.as_deref().unwrap_or("default");
        let kind = if is_initial { "initial" } else { "incremental" };
        let rate_limit_key = format!("ratelimit:sync:{user_id}:{device_id_for_ratelimit}:{kind}");
        let decision = match ctx.cache.rate_limit_token_bucket_take(&rate_limit_key, per_second, burst_size).await {
            Ok(decision) => decision,
            Err(error) => {
                if fail_open_on_error {
                    tracing::warn!(
                        request_id = %request_id,
                        user_id = %user_id,
                        device_id = %device_id_for_ratelimit,
                        kind,
                        error = %error,
                        "Sync rate limiter failed; allowing request"
                    );
                    synapse_cache::RateLimitDecision { allowed: true, retry_after_seconds: 0, remaining: burst_size }
                } else {
                    return Err(ApiError::internal_with_context("Sync rate limit failed", &error));
                }
            }
        };
        if !decision.allowed {
            let retry_after_ms = decision.retry_after_seconds.saturating_mul(1000);
            record_rate_limited(&ctx.metrics);
            return Err(ApiError::rate_limited_with_retry(retry_after_ms));
        }
    }

    execute_sync(SyncParams {
        ctx,
        user_id,
        device_id,
        timeout,
        is_full_state,
        request_id,
        set_presence,
        filter,
        since,
        use_state_after,
        state_after_is_unstable,
    })
    .await
}

async fn execute_sync(params: SyncParams) -> Result<Json<Value>, ApiError> {
    // Server-side timeout = client's requested timeout + 15s buffer (covers
    // response serialization overhead). S13/N6: 与 room_sync_with_timeout 共用
    // 同一公式，禁止再出现不一致的硬编码外层超时。
    let server_timeout = synapse_common::constants::sync_server_timeout(params.timeout);

    let sync_result = tokio::time::timeout(
        server_timeout,
        params.ctx.sync_service.sync_with_request(SyncServiceRequest {
            user_id: &params.user_id,
            device_id: params.device_id.as_deref(),
            timeout: params.timeout,
            is_full_state: params.is_full_state,
            set_presence: &params.set_presence,
            filter_id: params.filter.as_deref(),
            since: params.since.as_deref(),
            use_state_after: params.use_state_after,
            state_after_is_unstable: params.state_after_is_unstable,
        }),
    )
    .await;

    match sync_result {
        Ok(Ok(result)) => Ok(Json(result)),
        Ok(Err(e)) => {
            // BE-09：4xx 是客户端侧错误（例如 `?filter=` 指向不存在的 filter ⇒
            // 404 `M_NOT_FOUND`），按 ERROR 记录会把正常的参数错误算进服务端错误率、
            // 并让按 ERROR grep 的告警持续误报。只有 5xx 才是真正的服务端故障。
            if e.kind.default_http_status().is_client_error() {
                ::tracing::debug!(
                    request_id = %params.request_id,
                    user_id = %params.user_id,
                    error = %e,
                    "Sync request rejected"
                );
            } else {
                ::tracing::error!(
                    request_id = %params.request_id,
                    user_id = %params.user_id,
                    error = %e,
                    "Sync error"
                );
            }
            Err(e)
        }
        Err(_) => {
            ::tracing::error!(request_id = %params.request_id, user_id = %params.user_id, "Sync timeout");
            Err(ApiError::internal("Sync operation timed out".to_string()))
        }
    }
}

/// Query parameters accepted by [`get_events`].
///
/// Deliberately **not** `deny_unknown_fields`: the handler used to take a bare
/// `Query<Value>` and ignored unknown parameters. `timeout` stays a raw string
/// so a malformed value keeps falling back to the default instead of turning
/// into an extractor rejection.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct EventsParams {
    from: Option<String>,
    timeout: Option<String>,
}

/// See [`get_events`].
pub(crate) async fn get_events(
    State(ctx): State<SyncContext>,
    auth_user: AuthenticatedUser,
    MatrixQuery(params): MatrixQuery<EventsParams>,
) -> Result<Json<Value>, ApiError> {
    let EventsParams { from, timeout } = params;
    let from = from.as_deref().unwrap_or("0");
    let timeout = timeout.as_deref().and_then(|raw| raw.parse::<u64>().ok()).unwrap_or(30000);

    let result = ctx.sync_service.get_events(&auth_user.user_id, from, timeout).await?;

    Ok(Json(result))
}

fn parse_u64_query_param(raw: Option<&str>) -> Option<u64> {
    raw?.parse::<u64>().ok()
}

/// MSC4222: 解析 `use_state_after` 的 opt-in。
///
/// 稳定名与不稳定名都接受；**不稳定名优先**（客户端若明确用了 unstable 拼写，
/// 响应就回 `org.matrix.msc4222.state_after`，这符合 MSC 的 unstable-prefix 约定）。
/// 返回 `(是否启用, 是否不稳定拼写)`。
fn resolve_use_state_after(params: &SyncQuery) -> (bool, bool) {
    if parse_bool_query_param(params.unstable_use_state_after.as_deref()).unwrap_or(false) {
        return (true, true);
    }
    (parse_bool_query_param(params.use_state_after.as_deref()).unwrap_or(false), false)
}

fn parse_bool_query_param(raw: Option<&str>) -> Option<bool> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Some(true),
        "0" | "false" | "no" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // S26 / B-2: 429 计数器独立于慢请求计数器。
    // 若 sync_rate_limited_total > 0，说明 v2 /sync 触发限流，
    // 这在长轮询失效（A-3）时是重要告警信号。

    #[test]
    fn test_record_rate_limited_increments_dedicated_counter() {
        let metrics = synapse_common::metrics::MetricsCollector::new();
        record_rate_limited(&metrics);
        record_rate_limited(&metrics);
        let counter = metrics.get_counter(SYNC_RATE_LIMITED_COUNTER).expect("rate-limited counter must be registered");
        assert_eq!(counter.get(), 2, "每次 429 拒绝都必须独立计数");
    }

    // N1: 客户端 `?timeout=` 超过服务端上限时截断并计数。
    #[test]
    fn n1_clamp_sync_timeout_caps_and_counts() {
        let metrics = synapse_common::metrics::MetricsCollector::new();

        assert_eq!(clamp_sync_timeout(30_000, 120_000, &metrics), 30_000);
        assert_eq!(metrics.get_counter(SYNC_TIMEOUT_CLAMPED_COUNTER).map(|c| c.get()), None, "未超限不应注册计数");

        assert_eq!(clamp_sync_timeout(86_400_000, 120_000, &metrics), 120_000);
        let counter = metrics.get_counter(SYNC_TIMEOUT_CLAMPED_COUNTER).expect("超限必须计数");
        assert_eq!(counter.get(), 1);
    }

    // ── MSC4222：`use_state_after` opt-in 解析 ─────────────────────────────

    /// 稳定与不稳定两种拼写都接受；不稳定拼写**优先**（响应字段要镜像它）。
    #[test]
    fn msc4222_use_state_after_accepts_both_spellings() {
        let unstable = SyncQuery { unstable_use_state_after: Some("true".to_string()), ..Default::default() };
        assert_eq!(resolve_use_state_after(&unstable), (true, true), "不稳定拼写 ⇒ (启用, 不稳定=true)");

        let stable = SyncQuery { use_state_after: Some("true".to_string()), ..Default::default() };
        assert_eq!(resolve_use_state_after(&stable), (true, false), "稳定拼写 ⇒ (启用, 不稳定=false)");

        let both = SyncQuery {
            use_state_after: Some("false".to_string()),
            unstable_use_state_after: Some("1".to_string()),
            ..Default::default()
        };
        assert_eq!(resolve_use_state_after(&both), (true, true), "两种都给时不稳定名优先");

        let absent = SyncQuery::default();
        assert_eq!(resolve_use_state_after(&absent), (false, false), "缺省不启用");
    }

    /// 只有真值才启用：`false`/`0`/乱码都不算 opt-in（避免拼错就静默改变响应形状）。
    #[test]
    fn msc4222_use_state_after_requires_a_truthy_value() {
        for falsy in ["false", "0", "yes-please"] {
            let params = SyncQuery { use_state_after: Some(falsy.to_string()), ..Default::default() };
            assert_eq!(resolve_use_state_after(&params), (false, false), "非真值不得启用：{falsy}");
        }
        for truthy in ["1", "true", "YES"] {
            let params = SyncQuery { use_state_after: Some(truthy.to_string()), ..Default::default() };
            assert_eq!(resolve_use_state_after(&params), (true, false), "真值应启用：{truthy}");
        }
    }
}
