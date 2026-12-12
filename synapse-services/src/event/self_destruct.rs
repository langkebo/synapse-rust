//! MSC2228（IMP-01）：`m.self_destruct` 的发送侧校验与到期抹除调度器。
//!
//! 两件事放在一起，是因为它们共享同一套"什么算合法声明"的知识：
//!
//! * [`validate_content`] 在**认证之后、事件构造之前**跑（HTTP 处理层），把服务器策略
//!   （是否启用、上限、状态事件禁入）一次性判掉，畸形请求不进写路径；
//! * [`sweep_due`] 是后台循环的单轮实现：取到期行 → 抹除事件内容 → 记终态。
//!
//! 调度表本身在 [`synapse_storage::event::self_destruct`]；这里只负责策略与编排。

use std::time::Duration;

use serde_json::Value;
use synapse_common::config::SelfDestructConfig;
use synapse_common::error::{ApiError, ApiResult};
use synapse_common::time::current_timestamp_millis;
use synapse_storage::event::self_destruct as store;
use tracing::{error, warn};

use crate::room::MessagingService;

/// 事件内容里声明自毁的字段名（MSC2228）。
pub const SELF_DESTRUCT_KEY: &str = "m.self_destruct";

/// 失败重试的退避上限（5 分钟）。
const MAX_RETRY_BACKOFF_MS: i64 = 5 * 60 * 1000;

/// 通过校验后的自毁计划。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelfDestructPlan {
    /// 到期时间（毫秒时间戳），已确认落在 `(now, now + max_self_destruct_ms]` 区间内。
    pub expiry_ts: i64,
}

/// 只读解析：内容里是否声明了自毁、`expiry_ts` 是否为整数。
///
/// **不含策略判定**。写入路径用它决定"要不要在同一事务里登记调度行"——此时
/// [`validate_content`] 已经在处理层跑过，重复判策略只会让两处规则漂移。
pub fn parse_expiry(content: &Value) -> Option<i64> {
    content.get(SELF_DESTRUCT_KEY)?.get("expiry_ts")?.as_i64()
}

/// 发送路径的登记入口：内容里声明了自毁，就把调度行写进**调用方事务**。
///
/// 普通事件解析出 `None`，一次 `get` 就走开；登记失败必须让整次发送回滚 ——
/// 事件已落库而没有调度行，等于"永不自毁"，而且客户端拿到 200 后再也不会重发。
pub async fn schedule_declared(
    conn: &mut sqlx::PgConnection,
    event_id: &str,
    room_id: &str,
    content: &Value,
    created_ts: i64,
) -> ApiResult<()> {
    let Some(expiry_ts) = parse_expiry(content) else {
        return Ok(());
    };
    store::schedule(conn, event_id, room_id, expiry_ts, created_ts)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to schedule self-destruct event", e))
}

/// 发送侧校验。
///
/// * 没有 `m.self_destruct` ⇒ `Ok(None)`，与普通事件完全同路径；
/// * 有，但服务器关闭了该能力 ⇒ 403 —— 拒绝而不是"存下来永不过期"，后者是静默错误；
/// * 状态事件带 `m.self_destruct` ⇒ 403（MSC2228 只覆盖时间线事件）；
/// * `expiry_ts` 不是整数 / 已过期 / 超过 `max_self_destruct_ms` ⇒ 400 `M_BAD_JSON`；
/// * 可选的 `destroy_after_ms` 超出 `[1, max_self_destruct_ms]` ⇒ 400 `M_BAD_JSON`。
pub fn validate_content(
    content: &Value,
    state_key: Option<&str>,
    now: i64,
    config: &SelfDestructConfig,
) -> ApiResult<Option<SelfDestructPlan>> {
    let Some(raw) = content.get(SELF_DESTRUCT_KEY) else {
        return Ok(None);
    };

    if !config.enabled {
        return Err(ApiError::forbidden("m.self_destruct is disabled on this server"));
    }
    if state_key.is_some() {
        return Err(ApiError::forbidden("m.self_destruct is only allowed on timeline events"));
    }

    let expiry_ts = raw
        .get("expiry_ts")
        .and_then(Value::as_i64)
        .ok_or_else(|| ApiError::bad_request("m.self_destruct.expiry_ts must be an integer (ms since epoch)"))?;

    if expiry_ts <= now {
        return Err(ApiError::bad_request("m.self_destruct.expiry_ts must be in the future"));
    }
    if expiry_ts - now > config.max_self_destruct_ms {
        return Err(ApiError::bad_request(format!(
            "m.self_destruct.expiry_ts must be at most {} ms in the future",
            config.max_self_destruct_ms
        )));
    }

    // `destroy_after_ms` 是客户端声明的相对时长。调度以 `expiry_ts` 为准（计划 §5.1.4 把它
    // 定为必填），这里只做范围校验 —— 放行一个超出服务器上限的声明等于让策略形同虚设。
    if let Some(relative) = raw.get("destroy_after_ms") {
        let ms = relative.as_i64().filter(|ms| (1..=config.max_self_destruct_ms).contains(ms));
        if ms.is_none() {
            return Err(ApiError::bad_request(format!(
                "m.self_destruct.destroy_after_ms must be an integer between 1 and {}",
                config.max_self_destruct_ms
            )));
        }
    }

    Ok(Some(SelfDestructPlan { expiry_ts }))
}

/// 一轮扫描的统计。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepReport {
    /// 本轮取出的到期行数。
    pub scanned: usize,
    /// 成功抹除的事件数。
    pub redacted: usize,
    /// 事件行已不存在、仅标记 `vanished` 的条数。
    pub vanished: usize,
    /// 失败后已排下次重试的条数。
    pub retried: usize,
    /// 失败达到 `max_retry`、转入死信的条数。
    pub dead_lettered: usize,
}

/// 扫一轮到期事件并抹除。
///
/// 逐行处理而不是一条大 SQL：每行都要走 [`MessagingService::redact_event_content`]
/// 才能保持 `is_redacted` 与内容一致（缓存失效、关联表清理都在那里面）。单行失败
/// 不会中断整轮——这正是 `retry_count` / `next_retry_ts` 存在的意义。
pub async fn sweep_due(messaging: &MessagingService, config: &SelfDestructConfig) -> SweepReport {
    let pool = messaging.event_writer.pool();
    let now = current_timestamp_millis();

    let due = match store::fetch_due(pool, now, config.batch_size, config.max_retry).await {
        Ok(due) => due,
        Err(error) => {
            error!(error = %error, "MSC2228 sweeper: failed to fetch due self-destruct events");
            return SweepReport::default();
        }
    };

    let mut report = SweepReport { scanned: due.len(), ..SweepReport::default() };

    for row in due {
        match store::is_live_event(pool, &row.event_id).await {
            Ok(true) => {}
            Ok(false) => {
                // 事件已被保留期清理 / 房间 purge 删掉：不是错误，记终态即可。
                if let Err(error) = store::mark_vanished(pool, &row.event_id, now).await {
                    warn!(error = %error, event_id = %row.event_id, "MSC2228 sweeper: failed to mark vanished");
                }
                report.vanished += 1;
                continue;
            }
            Err(error) => {
                warn!(error = %error, event_id = %row.event_id, "MSC2228 sweeper: liveness probe failed");
                report.retried += 1;
                record_retry(pool, &row, now, config, &error.to_string()).await;
                continue;
            }
        }

        match messaging.redact_event_content(&row.event_id, &row.room_id, None).await {
            Ok(()) => {
                if let Err(error) = store::mark_done(pool, &row.event_id).await {
                    warn!(error = %error, event_id = %row.event_id, "MSC2228 sweeper: failed to mark done");
                }
                report.redacted += 1;
            }
            Err(error) => {
                if record_retry(pool, &row, now, config, &error.message).await {
                    report.dead_lettered += 1;
                } else {
                    report.retried += 1;
                }
            }
        }
    }

    report
}

/// 记一次失败；返回 `true` 表示已转入死信（不再重试）。
///
/// 死信不靠哨兵时间戳表达：`retry_count` 达到 `max_retry` 后
/// [`store::fetch_due`] 的 `retry_count < max_retry` 条件会让该行不再出现，
/// 但行本身连同 `last_error` 留在表里供运维排查。
async fn record_retry(
    pool: &sqlx::PgPool,
    row: &store::DueSelfDestruct,
    now: i64,
    config: &SelfDestructConfig,
    message: &str,
) -> bool {
    let attempts = row.retry_count.saturating_add(1);
    // 指数退避：1s、2s、4s…，封顶 `MAX_RETRY_BACKOFF_MS`；死信那一轮写的退避值已无意义，
    // 但仍写一个合法时刻，避免把"不再重试"和"立刻重试"混在同一个默认值 0 上。
    let backoff = 1000i64.saturating_mul(1i64 << attempts.min(20));
    let next_retry_ts = now + backoff.min(MAX_RETRY_BACKOFF_MS);

    if let Err(error) = store::record_failure(pool, &row.event_id, next_retry_ts, message).await {
        error!(error = %error, event_id = %row.event_id, "MSC2228 sweeper: failed to record failure");
    }
    attempts >= config.max_retry
}

/// 后台循环：按 `sweep_interval_secs` 反复跑 [`sweep_due`]，直到 `shutdown` 广播或发送端消失。
pub async fn run_sweeper(
    messaging: MessagingService,
    config: SelfDestructConfig,
    mut shutdown: tokio::sync::broadcast::Receiver<()>,
) {
    let interval = Duration::from_secs(config.sweep_interval_secs.max(1));
    // 用 `interval` 而非「扫完再 `sleep`」：周期不随一轮扫描的耗时漂移，`shutdown` 也能在
    // 等待期间被立即响应；首轮 tick 立刻触发，与「先扫一轮」的旧语义一致。
    let mut ticker = tokio::time::interval(interval);
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = shutdown.recv() => return,
        }
        let report = sweep_due(&messaging, &config).await;
        if report.scanned > 0 {
            tracing::info!(
                scanned = report.scanned,
                redacted = report.redacted,
                vanished = report.vanished,
                retried = report.retried,
                dead_lettered = report.dead_lettered,
                "MSC2228 sweeper: pass finished"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use synapse_common::error::MatrixErrorCode;

    fn config() -> SelfDestructConfig {
        SelfDestructConfig::default()
    }

    #[test]
    fn absent_field_is_plain_event() {
        let content = json!({"body": "hi", "msgtype": "m.text"});
        assert_eq!(validate_content(&content, None, 1_000, &config()).unwrap(), None);
        assert_eq!(parse_expiry(&content), None);
    }

    #[test]
    fn valid_expiry_is_accepted() {
        let now = 1_000_000;
        let content = json!({SELF_DESTRUCT_KEY: {"expiry_ts": now + 60_000}});
        let plan = validate_content(&content, None, now, &config()).unwrap().expect("accepted");
        assert_eq!(plan.expiry_ts, now + 60_000);
        assert_eq!(parse_expiry(&content), Some(now + 60_000));
    }

    #[test]
    fn state_events_are_rejected() {
        let now = 1_000_000;
        let content = json!({SELF_DESTRUCT_KEY: {"expiry_ts": now + 1_000}});
        let error = validate_content(&content, Some(""), now, &config()).unwrap_err();
        assert_eq!(error.code(), &MatrixErrorCode::Forbidden);
    }

    #[test]
    fn disabled_server_rejects_instead_of_storing_forever() {
        let now = 1_000_000;
        let content = json!({SELF_DESTRUCT_KEY: {"expiry_ts": now + 1_000}});
        let mut config = config();
        config.enabled = false;
        let error = validate_content(&content, None, now, &config).unwrap_err();
        assert_eq!(error.code(), &MatrixErrorCode::Forbidden);
    }

    #[test]
    fn non_integer_expiry_is_bad_json() {
        let now = 1_000_000;
        for bad in [json!({"expiry_ts": "soon"}), json!({"expiry_ts": 1.5}), json!({}), json!("x")] {
            let content = json!({SELF_DESTRUCT_KEY: bad});
            let error = validate_content(&content, None, now, &config()).unwrap_err();
            assert_eq!(error.code(), &MatrixErrorCode::BadJson, "content: {content}");
        }
    }

    #[test]
    fn past_expiry_is_bad_json() {
        let now = 1_000_000;
        let content = json!({SELF_DESTRUCT_KEY: {"expiry_ts": now}});
        let error = validate_content(&content, None, now, &config()).unwrap_err();
        assert_eq!(error.code(), &MatrixErrorCode::BadJson);
    }

    #[test]
    fn expiry_beyond_cap_is_bad_json() {
        let now = 1_000_000;
        let max = config().max_self_destruct_ms;
        let content = json!({SELF_DESTRUCT_KEY: {"expiry_ts": now + max + 1}});
        let error = validate_content(&content, None, now, &config()).unwrap_err();
        assert_eq!(error.code(), &MatrixErrorCode::BadJson);

        let edge = json!({SELF_DESTRUCT_KEY: {"expiry_ts": now + max}});
        assert!(validate_content(&edge, None, now, &config()).unwrap().is_some());
    }

    #[test]
    fn destroy_after_ms_is_range_checked() {
        let now = 1_000_000;
        let max = config().max_self_destruct_ms;

        for bad in [json!(0), json!(-5), json!(max + 1), json!("soon"), json!(1.5)] {
            let content = json!({SELF_DESTRUCT_KEY: {"expiry_ts": now + 1_000, "destroy_after_ms": bad}});
            let error = validate_content(&content, None, now, &config()).unwrap_err();
            assert_eq!(error.code(), &MatrixErrorCode::BadJson, "destroy_after_ms: {bad}");
        }

        // 边界（1 与上限）都放行；调度仍以 `expiry_ts` 为准。
        for ok in [json!(1), json!(max)] {
            let content = json!({SELF_DESTRUCT_KEY: {"expiry_ts": now + 1_000, "destroy_after_ms": ok}});
            let plan = validate_content(&content, None, now, &config()).unwrap().expect("accepted");
            assert_eq!(plan.expiry_ts, now + 1_000, "destroy_after_ms must not override expiry_ts");
        }
    }
}
