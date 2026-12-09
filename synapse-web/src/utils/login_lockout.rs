//! 登录失败锁定（D8 + SEC-05）—— 单一实现，单一真相源。
//!
//! ## 为什么单独成模块（2026-10-10）
//!
//! 这段逻辑原先长在 `routes/auth_compat.rs` 里，并带着三个**硬编码常量**
//! （`LOGIN_MAX_ATTEMPTS = 5` / `LOGIN_MAX_IP_ATTEMPTS = 30` /
//! `LOGIN_LOCKOUT_TTL_SECS = 900`），与 `homeserver.yaml` 的
//! `security.login_failure_lockout_threshold` /
//! `security.login_lockout_max_ip_attempts` /
//! `security.login_lockout_duration_seconds` **并存**：
//!
//! * 服务层 `synapse-services/src/auth/login.rs` 用**配置值**；
//! * 路由层用**硬编码**，配置改了完全不生效。
//!
//! 实测证据：运行配置写 `login_lockout_duration_seconds: 300`，
//! 而 `POST /login` 返回 `retry_after_ms: 900000`（=900s，代码默认值）。
//!
//! 抽出来还有一个直接收益：`routes/auth_compat.rs` 与本文件都受
//! `scripts/ci/check_file_size_ratchet.py` 约束（受保护文件**只许缩小**），
//! 把跨切的锁定关注点从路由文件里挪走同时让两边都合规。
//!
//! ## 2026-10-18 收敛：服务层副本已删除
//!
//! `synapse-services/src/auth/login.rs` 曾另有一套 `auth:failures:{user_id}` /
//! `auth:lockout:{user_id}` 计数与锁定，只读两个配置值、**不读**总开关与
//! allowlist，且返回的 429 不带 `retry_after_ms`。它与本模块语义重复、行为
//! 不一致，已整体删除。现在账户级锁定**只**在这里实现，服务层不再做限流。
//!
//! ## 两套阈值（SEC-05）
//!
//! * `login_fail:{ip}:{username}` —— 按 (IP, 用户名) 对，挡单账号爆破；
//! * `login_ip_fail:{ip}` —— 按 IP 聚合，挡「同一出口轮换用户名」的喷洒式爆破。
//!
//! ## 受信出口豁免
//!
//! `security.login_lockout_ip_allowlist` 中的 IP/CIDR **既不拒绝也不计数** ——
//! 因为按 IP 聚合的锁定会把同一出口（CI runner、NAT 办公网）的**所有**账号
//! 一起拒掉。豁免只作用于锁定，密码校验与限流照常生效，不构成认证绕过后门。

use std::net::IpAddr;

use synapse_common::ApiError;

/// 总开关关闭时只告警一次。
///
/// 用 `static` 而不是每次请求都 `warn!`：关锁定期间登录是热点路径，
/// 逐请求打日志会淹没真正的告警。但也不能静默——带着 `false` 上线
/// 意味着暴力破解防护为零，必须在日志里留下痕迹。
fn warn_lockout_disabled_once() {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::warn!(
            "Login lockout is DISABLED (security.login_lockout_enabled = false). \
             Brute-force protection is OFF — intended for test/debug deployments only; \
             set it back to true before going to production."
        );
    }
}

/// 登录锁定是否启用（配置默认 true）。
fn lockout_enabled(config: &synapse_common::config::Config) -> bool {
    config.security.login_lockout_enabled
}

/// Does `ip` match any entry of `allowlist`?
///
/// Entries may be a bare address (`127.0.0.1`, `::1`) or a CIDR block
/// (`10.0.0.0/8`, `fd00::/8`). Blank entries are ignored, so a trailing comma in
/// a config list is harmless.
///
/// Single implementation on purpose: `routes::admin::register`（管理员注册 IP 策略）
/// 与登录锁定豁免都要回答"这个 IP 可信吗"。两份实现 = 改了 A 忘了 B 的风险。
pub(crate) fn ip_in_allowlist(ip: IpAddr, allowlist: &[String]) -> bool {
    allowlist.iter().any(|entry| {
        let candidate = entry.trim();
        if candidate.is_empty() {
            return false;
        }
        candidate
            .parse::<ipnetwork::IpNetwork>()
            .map(|network| network.contains(ip))
            .or_else(|_| candidate.parse::<IpAddr>().map(|allowed| allowed == ip))
            .unwrap_or(false)
    })
}

// ---------------------------------------------------------------------------
// D8: Login failure lockout (Redis-backed, fail-closed on backend errors)
// ---------------------------------------------------------------------------
//
// ⚠️ 所有阈值与时长都来自 `config.security.*`，**不得**再引入本地常量。
//
// 2026-10-10 修复：此前这里有三个硬编码常量
//   `LOGIN_MAX_ATTEMPTS = 5` / `LOGIN_MAX_IP_ATTEMPTS = 30` /
//   `LOGIN_LOCKOUT_TTL_SECS = 900`
// 与 `homeserver.yaml` 的
//   `security.login_failure_lockout_threshold: 5` /
//   `security.login_lockout_duration_seconds: 300`
// **同时存在**，于是同一语义有两个真相源：
//   - 服务层 `auth/login.rs` 用配置值（300s）；
//   - 本层用硬编码（900s），配置改了**完全不生效**。
// 实测证据：`curl POST /login` 返回 `retry_after_ms: 900000`，而运行配置写的是 300。
// 另外「按 IP 聚合 30 次 ⇒ 锁 900 秒」会把同出口的所有账号一起拒掉 ——
// CI / NAT 办公网因此整体登录失败（API 全量测试被降级为匿名探测却仍报满分，
// 见 scripts/api_test/run_api_tests.py 的 auth-coverage 门禁）。
//
// 现在：阈值取 `login_failure_lockout_threshold`（按 (ip,username) 对）
//       与 `login_lockout_max_ip_attempts`（按 IP 聚合），
//       时长取 `login_lockout_duration_seconds`，
//       并支持 `login_lockout_ip_allowlist` 豁免受信出口。

/// 把配置里的「秒」换算成 `retry_after_ms`，饱和运算避免溢出。
fn lockout_retry_after_ms(config: &synapse_common::config::Config) -> u64 {
    config.security.login_lockout_duration_seconds.saturating_mul(1000)
}

/// 渐进退避：第 `level` 档（从 1 起）的 `retry_after_ms`。
///
/// `base * 2^(level-1)`，并以 `login_lockout_max_duration_seconds` 封顶。
/// 档位随「已锁定状态下的重试次数」增长，因此持续爆破的代价指数上升；
/// 封顶则保证误伤不会变成实质性的长期拒绝服务。
fn backoff_retry_after_ms(config: &synapse_common::config::Config, level: u32) -> u64 {
    let base_seconds = config.security.login_lockout_duration_seconds;
    // 上限小于基数时取两者较大值：否则「第 1 档」会被压到低于配置的锁定窗口，
    // 让锁定看起来完全不生效。
    let cap = config.security.login_lockout_max_duration_seconds.max(base_seconds);
    let shift = level.saturating_sub(1).min(16);
    lockout_retry_after_ms(config).saturating_mul(1u64 << shift).min(cap.saturating_mul(1000))
}

/// 由「连续失败次数」推出退避档位：**达到阈值仍是第 1 档**（base），
/// 此后每在锁定状态下多试一次升一档。
///
/// 档位本身不需要超过 `u32`（`backoff_retry_after_ms` 另外做了 16 档封顶），故在此饱和收敛。
fn backoff_level(failures: u64, threshold: u64) -> u32 {
    u32::try_from(failures.saturating_sub(threshold).max(1)).unwrap_or(u32::MAX)
}

/// 受信出口豁免：命中则**既不拒绝也不计数**。
///
/// 只豁免「锁定」；密码校验与限流照常，因此不会成为绕过认证的后门。
fn lockout_exempt(config: &synapse_common::config::Config, ip: &str) -> bool {
    if config.security.login_lockout_ip_allowlist.is_empty() {
        return false;
    }
    ip.parse::<std::net::IpAddr>()
        .map(|addr| ip_in_allowlist(addr, &config.security.login_lockout_ip_allowlist))
        .unwrap_or(false)
}

/// WEB-18: canonicalise the per-username bucket key.
///
/// The bucket used the raw identifier, so `Alice`, `ALICE` and ` alice ` were
/// three independent budgets and an attacker could pick a variant per attempt.
/// Registration restricts localparts to `^[a-z0-9._=\-]{1,255}$`, and MXID /
/// email identifiers are case-insensitive in practice, so ASCII lowercasing
/// (plus trimming) is safe and closes the variant bypass.
fn lockout_username(username: &str) -> String {
    username.trim().to_ascii_lowercase()
}

/// 登录锁定后端（Redis）不可用时，按
/// `config.security.login_lockout_fail_open_on_redis_error` 裁决：
/// - `false`（默认）：返回 503，Redis 不可用期间拒绝所有登录，关闭暴力破解窗口；
/// - `true`：跳过锁定检查，登录照常进行（仅当 Redis 与 synapse 同进程内嵌、没有外部
///   依赖时才可接受）。
///
/// 两种「不可用」走同一裁决：Redis 根本没配置，以及 Redis 已配置但运行中出错
/// （连不上、超时、熔断器打开）。后者原先被 `CacheManager::get` 压成 `Ok(None)`，
/// 被当成「没有失败记录」放行 —— 503 只在没配置 Redis 时才兑现。
fn lockout_backend_unavailable(
    config: &synapse_common::config::Config,
    ip: &str,
    username: &str,
    cause: &synapse_common::ApiError,
) -> Result<(), ApiError> {
    if config.security.login_lockout_fail_open_on_redis_error {
        tracing::warn!(
            ip = %ip,
            username = %username,
            error = %cause,
            "Login lockout check skipped: lockout backend unavailable (fail_open_on_redis_error=true)"
        );
        return Ok(());
    }
    tracing::error!(
        ip = %ip,
        username = %username,
        error = %cause,
        "Login refused: lockout backend unavailable and fail_open_on_redis_error=false"
    );
    Err(ApiError::service_unavailable("Login temporarily unavailable: account lockout backend offline".to_string()))
}

/// Check if the user is locked out due to too many failed login attempts.
pub(crate) async fn check_login_lockout(
    cache: &synapse_cache::CacheManager,
    config: &synapse_common::config::Config,
    ip: &str,
    username: &str,
) -> Result<(), ApiError> {
    // 测试/调试阶段的总开关：关闭时既不判定也不计数（见 `lockout_enabled`）。
    if !lockout_enabled(config) {
        warn_lockout_disabled_once();
        return Ok(());
    }

    if lockout_exempt(config, ip) {
        tracing::debug!(
            ip = %ip,
            username = %username,
            "Login lockout exempt: IP is on security.login_lockout_ip_allowlist"
        );
        return Ok(());
    }

    if !cache.is_redis_enabled() {
        return lockout_backend_unavailable(
            config,
            ip,
            username,
            &ApiError::service_unavailable("Login lockout backend is not configured".to_string()),
        );
    }
    let per_pair_threshold = u64::from(config.security.login_failure_lockout_threshold);
    let key = format!("login_fail:{ip}:{}", lockout_username(username));
    // 计数器窗口 = 配置的锁定时长，且**只在该键创建时安装**（见
    // `CacheManager::increment_counter`）：窗口不随重试顺延，否则攻击者只要在
    // 到期前再试一次就能把受害者的账号永久锁死。
    let window_secs = config.security.login_lockout_duration_seconds;
    // 读的是共享计数器：Redis 出错时交裁决，不得当成「没有失败记录」。
    let locked_at = match cache.get_counter(&key).await {
        Ok(count) => count.filter(|count| *count >= per_pair_threshold),
        Err(e) => return lockout_backend_unavailable(config, ip, username, &e),
    };
    if let Some(count) = locked_at {
        // 已锁定状态下的每一次重试都推高档位：持续爆破的 retry_after 指数增长
        // （封顶 `login_lockout_max_duration_seconds`），而窗口本身不延长。
        let failures = escalate_locked_counter(cache, &key, window_secs, count).await;
        let retry_after_ms = backoff_retry_after_ms(config, backoff_level(failures, per_pair_threshold));
        tracing::warn!(
            ip = %ip,
            username = %username,
            count = failures,
            threshold = per_pair_threshold,
            retry_after_ms,
            "Login locked out due to too many failures"
        );
        return Err(ApiError::rate_limited_with_retry(retry_after_ms));
    }

    // SEC-05: per-IP aggregate cap, independent of the username so a single
    // address cannot rotate names to dodge the per-pair bucket.
    let ip_threshold = u64::from(config.security.login_lockout_max_ip_attempts);
    let ip_key = format!("login_ip_fail:{ip}");
    let locked_at = match cache.get_counter(&ip_key).await {
        Ok(count) => count.filter(|count| *count >= ip_threshold),
        Err(e) => return lockout_backend_unavailable(config, ip, username, &e),
    };
    match locked_at {
        Some(count) => {
            let failures = escalate_locked_counter(cache, &ip_key, window_secs, count).await;
            let retry_after_ms = backoff_retry_after_ms(config, backoff_level(failures, ip_threshold));
            tracing::warn!(
                ip = %ip,
                count = failures,
                threshold = ip_threshold,
                retry_after_ms,
                "Login locked out: too many failures from this IP"
            );
            Err(ApiError::rate_limited_with_retry(retry_after_ms))
        }
        None => Ok(()),
    }
}

/// 已锁定状态下的重试把计数器再加一，用来推高退避档位。
///
/// 这次递增失败时退回已知的计数：锁定本身不解除（调用方照样返回 429），
/// 只是这一次不升档。这里是「保持拒绝」方向上的降级，不是放行。
async fn escalate_locked_counter(cache: &synapse_cache::CacheManager, key: &str, window_secs: u64, known: u64) -> u64 {
    match cache.increment_counter(key, window_secs).await {
        Ok(failures) => failures.max(known),
        Err(e) => {
            tracing::warn!(
                cache_key = %key,
                error = %e,
                "Lockout escalation not recorded; the lock stays in force at its current level"
            );
            known
        }
    }
}

/// Record a failed login attempt.
///
/// 计数器写不进 Redis 时记一条 error：这次失败没有被共享计数器记下。
/// 调用方不必改变响应 —— 口令已经校验失败，请求本来就会被拒。
pub(crate) async fn record_login_failure(
    cache: &synapse_cache::CacheManager,
    config: &synapse_common::config::Config,
    ip: &str,
    username: &str,
) {
    // 总开关关闭时不计数：否则关掉锁定后计数器仍在写，重新打开时
    // 整个测试期间累积的失败会立刻把用户锁死。
    if !lockout_enabled(config) {
        return;
    }

    // 受信出口既不拒绝也不计数：否则 CI/NAT 出口会在多轮测试中把 IP 桶刷爆，
    // 连带把**同出口的正常用户**锁死 900 秒。
    if lockout_exempt(config, ip) {
        tracing::debug!(
            ip = %ip,
            username = %username,
            "Login failure not counted: IP is on security.login_lockout_ip_allowlist"
        );
        return;
    }

    // 没配 Redis 就没有共享计数器；是否拒绝登录由 `check_login_lockout` 决定，
    // 这里只需在 fail-closed 配置下留下「失败未被计数」的痕迹。
    if !cache.is_redis_enabled() {
        if !config.security.login_lockout_fail_open_on_redis_error {
            tracing::error!(
                ip = %ip,
                username = %username,
                "Login failure not counted: lockout backend is not configured and fail_open_on_redis_error=false"
            );
        }
        return;
    }

    // 计数器 TTL 与锁定时长同源，避免「锁定还没到期、计数器先过期」导致锁定
    // 提前失效（或反之，残留计数把下次登录立刻锁死）。
    //
    // 关键：TTL 只在**窗口开启时**安装一次（`increment_counter` 的固定窗口语义）。
    // 此前这里是 `get` + `set(ttl)`，每次都顺延窗口；配合 L1 忽略 per-write TTL
    // 的缺陷（builder 默认 2 小时），实际效果是「失败一次就锁 2 小时且可被无限续期」。
    let ttl = config.security.login_lockout_duration_seconds;

    let key = format!("login_fail:{ip}:{}", lockout_username(username));
    let pair_threshold = config.security.login_failure_lockout_threshold;
    if let Some(count) = bump_failure_counter(cache, &key, ttl, pair_threshold).await {
        tracing::warn!(
            ip = %ip,
            username = %username,
            count,
            "Login failure threshold reached; account is now locked out"
        );
    }

    // SEC-05: bump the per-IP aggregate bucket on every failure (any username),
    // so rotating names still accumulates against the address.
    let ip_key = format!("login_ip_fail:{ip}");
    let ip_threshold = config.security.login_lockout_max_ip_attempts;
    if let Some(count) = bump_failure_counter(cache, &ip_key, ttl, ip_threshold).await {
        tracing::warn!(ip = %ip, count, "Per-IP login failure threshold reached");
    }
}

/// 把某个锁定桶加一；恰好达到阈值时返回新计数，供调用方打「开始锁定」的日志。
///
/// Redis 出错时返回 `None` 并记 error —— 这次失败没有进入共享计数器。
async fn bump_failure_counter(cache: &synapse_cache::CacheManager, key: &str, ttl: u64, threshold: u32) -> Option<u64> {
    match cache.increment_counter(key, ttl).await {
        Ok(count) if count == u64::from(threshold) => Some(count),
        Ok(_) => None,
        Err(e) => {
            tracing::error!(cache_key = %key, error = %e, "Login failure NOT counted: lockout backend error");
            None
        }
    }
}

/// Clear login failure counter on successful login.
///
/// SEC-05: only the per-(IP, username) bucket is cleared. The per-IP aggregate
/// (`login_ip_fail:{ip}`) is left to decay via TTL — otherwise one valid account
/// would let an attacker also spraying other names reset the address-level cap.
pub(crate) async fn clear_login_failures(cache: &synapse_cache::CacheManager, ip: &str, username: &str) {
    if !cache.is_redis_enabled() {
        return;
    }
    let key = format!("login_fail:{ip}:{}", lockout_username(username));
    cache.delete(&key).await;
}

#[cfg(test)]
#[path = "login_lockout_tests.rs"]
mod lockout_degradation_tests;
