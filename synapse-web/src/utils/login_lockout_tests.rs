use super::*;
use deadpool_redis::{Config as RedisPoolConfig, Runtime as RedisRuntime};
use std::sync::atomic::{AtomicU64, Ordering};

/// Build a `CacheManager` whose Redis backend is unreachable.
///
/// Port 1 is reserved (tcpmux) and never listening, so connect attempts fail
/// immediately instead of hanging.
fn cache_with_unreachable_redis() -> synapse_cache::CacheManager {
    const BROKEN_URL: &str = "redis://127.0.0.1:1";
    let pool = RedisPoolConfig::from_url(BROKEN_URL)
        .create_pool(Some(RedisRuntime::Tokio1))
        .expect("failed to build Redis pool for degraded-lockout test");
    synapse_cache::CacheManager::with_redis_pool_and_url(pool, &synapse_cache::CacheConfig::default(), BROKEN_URL)
}

/// Build a `Config` whose lockout policy is fail-closed.
fn fail_closed_config() -> synapse_common::config::Config {
    let mut config = synapse_common::config::Config::default();
    config.security.login_lockout_fail_open_on_redis_error = false;
    config
}

/// 连接本机 Redis；连不上时返回 `None`，由调用方跳过用例。
///
/// 与 `synapse-cache` 的 `redis_backed_manager` 同一约定（800ms 探活）。
async fn redis_backed_cache() -> Option<synapse_cache::CacheManager> {
    let pool = RedisPoolConfig::from_url("redis://127.0.0.1:6379").create_pool(Some(RedisRuntime::Tokio1)).ok()?;
    let probe = tokio::time::timeout(std::time::Duration::from_millis(800), pool.get()).await.ok()?.ok()?;
    drop(probe);
    Some(synapse_cache::CacheManager::with_redis_pool(pool, &synapse_cache::CacheConfig::default()))
}

/// 每次调用生成一个本次运行专属的 `10.x.y.z` 地址。
///
/// 锁定桶以 IP 为键且默认窗口 900 秒：写死的地址会在重复运行之间残留计数，
/// 让「首次失败不该锁」之类的断言随运行历史漂移。地址落在 `10.0.0.0/8` 内，
/// 以便 CIDR 豁免用例直接使用。
fn unique_ip() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let mixed = (nanos ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9))
        .wrapping_add(SEQUENCE.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x2545_F491_4F6C_DD1D));
    format!("10.{}.{}.{}", (mixed >> 8) % 256, (mixed >> 16) % 256, (mixed >> 24) % 256)
}

/// Regression guard（2026-10-10）：锁定时长必须**取自配置**，而不是本地常量。
///
/// 修复前 `auth_compat.rs` 硬编码 `LOGIN_LOCKOUT_TTL_SECS = 900`，
/// 与 `homeserver.yaml` 的 `login_lockout_duration_seconds`（dev 栈为 300）
/// 并存 —— 改配置完全不影响行为。实测 `POST /login` 返回
/// `retry_after_ms: 900000`，而运行配置写的是 300。
/// 若有人再把时长写死回常量，本用例会红。
#[test]
fn lockout_retry_after_follows_config_not_hardcoded_constant() {
    let mut config = synapse_common::config::Config::default();

    config.security.login_lockout_duration_seconds = 300;
    assert_eq!(
        lockout_retry_after_ms(&config),
        300_000,
        "配置写 300 秒时 retry_after 必须是 300000ms（曾错误地恒为 900000）"
    );

    config.security.login_lockout_duration_seconds = 45;
    assert_eq!(lockout_retry_after_ms(&config), 45_000, "配置变更必须立刻反映到 retry_after");

    // 饱和运算：极大配置值不得 panic 或回绕成小数字。
    config.security.login_lockout_duration_seconds = u64::MAX;
    assert_eq!(lockout_retry_after_ms(&config), u64::MAX, "饱和而非回绕");
}

/// Regression guard（2026-10-10）：受信出口 IP 必须免于登录锁定。
///
/// 动机：按 IP 聚合的锁定（默认 30 次 / 900 秒）会把同一出口的**所有**用户名
/// 一起拒掉。实测 CI 出口被锁后，`scripts/api_test/run_api_tests.py` 拿不到
/// user/admin token，静默降级为匿名探测却仍报「100/100 优秀」。
/// 豁免只作用于锁定：这里断言「失败多次也不锁」且「计数器不增长」。
#[tokio::test]
async fn allowlisted_ip_is_exempt_from_login_lockout() {
    let Some(cache) = redis_backed_cache().await else { return };
    let mut config = fail_closed_config();
    let excused = unique_ip();
    config.security.login_lockout_ip_allowlist = vec![excused.clone()];

    // 远超两个阈值（per-pair 5 / per-IP 30）的失败次数
    let threshold = config.security.login_lockout_max_ip_attempts;
    for _ in 0..(threshold * 2) {
        record_login_failure(&cache, &config, &excused, "ci-runner").await;
    }

    assert!(
        check_login_lockout(&cache, &config, &excused, "ci-runner").await.is_ok(),
        "已在 allowlist 上的出口 IP 不得被锁定"
    );
    assert!(
        check_login_lockout(&cache, &config, &excused, "another-user-same-ip").await.is_ok(),
        "豁免按 IP 生效，同出口换用户名同样不得被锁定"
    );
    let pair_key = format!("login_fail:{excused}:ci-runner");
    assert_eq!(cache.get_counter(&pair_key).await.unwrap(), None, "受信出口的失败不得被计数");
    assert_eq!(cache.get_counter(&format!("login_ip_fail:{excused}")).await.unwrap(), None);

    // 反向对照：同配置下未列入名单的 IP 仍必须被锁 —— 证明豁免不是全局关闸。
    // 必须是 429 而不是 503：后者只说明后端不可用，并没有证明锁定生效。
    let unlisted = unique_ip();
    for _ in 0..config.security.login_failure_lockout_threshold {
        record_login_failure(&cache, &config, &unlisted, "unlisted").await;
    }
    let err = check_login_lockout(&cache, &config, &unlisted, "unlisted")
        .await
        .expect_err("未列入 allowlist 的 IP 必须照常被锁定");
    assert_eq!(err.kind, synapse_common::error::ApiErrorKind::RateLimited);
}

/// CIDR 形式的豁免项（例如 `10.0.0.0/8`）必须生效，而不是只支持裸 IP。
#[tokio::test]
async fn allowlist_accepts_cidr_blocks() {
    let Some(cache) = redis_backed_cache().await else { return };
    let mut config = fail_closed_config();
    config.security.login_lockout_ip_allowlist = vec!["10.0.0.0/8".to_string(), "::1".to_string()];

    let excused = unique_ip();
    let threshold = config.security.login_lockout_max_ip_attempts;
    for _ in 0..(threshold * 2) {
        record_login_failure(&cache, &config, &excused, "cidr-victim").await;
    }
    assert!(
        check_login_lockout(&cache, &config, &excused, "cidr-victim").await.is_ok(),
        "落在 10.0.0.0/8 内的地址必须被豁免"
    );
    assert_eq!(cache.get_counter(&format!("login_ip_fail:{excused}")).await.unwrap(), None, "CIDR 豁免同样不得计数");

    // 对照组：CIDR 外的地址，同样的失败次数之后必须是 429。
    let outside = "192.0.2.1";
    for _ in 0..threshold {
        record_login_failure(&cache, &config, outside, "outside-cidr").await;
    }
    let err = check_login_lockout(&cache, &config, outside, "outside-cidr")
        .await
        .expect_err("CIDR 外的地址达到阈值后必须被锁定");
    assert_eq!(err.kind, synapse_common::error::ApiErrorKind::RateLimited);
}

/// Redis **已启用但运行中出错**（连不上、超时、熔断器打开）时，默认配置
/// （`login_lockout_fail_open_on_redis_error = false`）承诺拒绝登录。
///
/// 回归背景：判定原先走 `CacheManager::get`，它把后端错误压成 `Ok(None)`，
/// 于是被当成「没有失败记录」直接放行 —— 承诺的 503 只在「根本没配
/// Redis」时才兑现。计数器同时会静默回退到进程内 L1，等于每个实例各发
/// 一份爆破预算。
#[tokio::test]
async fn runtime_redis_error_refuses_login_when_fail_closed() {
    let cache = cache_with_unreachable_redis();
    let config = fail_closed_config();
    let (ip, username) = ("203.0.113.21", "outage-victim");

    let err = check_login_lockout(&cache, &config, ip, username)
        .await
        .expect_err("a Redis outage must refuse login when fail_open_on_redis_error=false");
    assert_eq!(err.kind, synapse_common::error::ApiErrorKind::ServiceUnavailable);

    // 记录失败同样不得落到进程内：否则恢复后、或多实例之间，计数各说各话。
    record_login_failure(&cache, &config, ip, username).await;
    assert!(
        !matches!(cache.get::<u64>(&format!("login_fail:{ip}:{username}")).await, Ok(Some(_))),
        "Redis 出错时失败计数不得回退到 L1"
    );
}

/// 同一场故障下，显式配置 `fail_open_on_redis_error = true` 才允许放行。
#[tokio::test]
async fn runtime_redis_error_allows_login_only_when_fail_open() {
    let cache = cache_with_unreachable_redis();
    let mut config = synapse_common::config::Config::default();
    config.security.login_lockout_fail_open_on_redis_error = true;

    assert!(
        check_login_lockout(&cache, &config, "203.0.113.22", "fail-open").await.is_ok(),
        "fail_open_on_redis_error=true 跳过锁定检查"
    );
}

/// The counter is scoped per `(ip, username)`: one victim's failures must not
/// lock out unrelated identifiers.
#[tokio::test]
async fn lockout_counter_is_scoped_per_ip_and_username() {
    let Some(cache) = redis_backed_cache().await else { return };
    let config = fail_closed_config();
    let (ip, other_ip) = (unique_ip(), unique_ip());

    for _ in 0..config.security.login_failure_lockout_threshold {
        record_login_failure(&cache, &config, &ip, "scoped-victim").await;
    }

    let err = check_login_lockout(&cache, &config, &ip, "scoped-victim")
        .await
        .expect_err("the targeted identifier must be locked");
    assert_eq!(err.kind, synapse_common::error::ApiErrorKind::RateLimited);
    assert!(
        check_login_lockout(&cache, &config, &ip, "other-user").await.is_ok(),
        "a different username from the same IP must not inherit the lock"
    );
    assert!(
        check_login_lockout(&cache, &config, &other_ip, "scoped-victim").await.is_ok(),
        "the same username from a different IP must not inherit the lock"
    );
}

/// When Redis is simply not configured at all, the pre-existing
/// `login_lockout_fail_open_on_redis_error` semantics stay in force: without
/// a shared backend there is nothing to read, so the flag alone decides.
#[tokio::test]
async fn lockout_is_skipped_when_redis_is_unconfigured() {
    let cache = synapse_cache::CacheManager::new(&synapse_cache::CacheConfig::default());
    assert!(!cache.is_redis_enabled(), "in-memory cache must report Redis as disabled");

    let mut lenient = synapse_common::config::Config::default();
    lenient.security.login_lockout_fail_open_on_redis_error = true;

    for _ in 0..(lenient.security.login_failure_lockout_threshold * 3) {
        record_login_failure(&cache, &lenient, "203.0.113.10", "no-redis").await;
    }
    assert!(
        check_login_lockout(&cache, &lenient, "203.0.113.10", "no-redis").await.is_ok(),
        "fail_open_on_redis_error=true keeps the documented allow-through behaviour"
    );

    let mut strict = synapse_common::config::Config::default();
    strict.security.login_lockout_fail_open_on_redis_error = false;
    assert!(
        check_login_lockout(&cache, &strict, "203.0.113.11", "no-redis-strict").await.is_err(),
        "fail_open_on_redis_error=false must refuse login while the backend is unavailable"
    );
}

/// P2: 连续失败越多退避越长，且必然封顶在 `login_lockout_max_duration_seconds`。
///
/// 需求来自联调报告的 I-03：固定 300 秒的等长锁定既拦不住持续爆破（每 5 分钟
/// 送 5 次免费尝试），又会对误操作的用户造成同等伤害。指数退避让持续爆破的
/// 代价快速上升，封顶则避免退避本身变成拒绝服务。
#[tokio::test]
async fn lockout_backoff_escalates_then_caps() {
    let Some(cache) = redis_backed_cache().await else { return };
    let mut config = fail_closed_config();
    config.security.login_failure_lockout_threshold = 2;
    config.security.login_lockout_duration_seconds = 1;
    config.security.login_lockout_max_duration_seconds = 4;

    let ip = unique_ip();
    let username = "escalate-victim";
    for _ in 0..config.security.login_failure_lockout_threshold {
        record_login_failure(&cache, &config, &ip, username).await;
    }

    let mut observed = Vec::new();
    for _ in 0..5 {
        let err = check_login_lockout(&cache, &config, &ip, username)
            .await
            .expect_err("threshold reached ⇒ still locked while the window is open");
        observed.push(err.retry_after_ms().expect("429 must carry retry_after_ms"));
    }

    assert_eq!(observed[0], 1_000, "第 1 档必须等于配置的锁定窗口（1s）：{observed:?}");
    assert!(observed[1] > observed[0], "已锁定状态下的重试必须升档：{observed:?}");
    assert_eq!(*observed.last().unwrap(), 4_000, "必须封顶在 max_duration=4s：{observed:?}");
    assert!(observed.windows(2).all(|window| window[1] >= window[0]), "退避必须单调不减：{observed:?}");
}

/// P2：窗口起点固定在**首次失败**，已锁定状态下的重试只升档、不顺延窗口。
///
/// 这是「永久锁」的真正成因：计数器 TTL 每次失败都顺延（滑窗），攻击者只要在
/// 到期前再试一次，受害者就永远出不来。固定窗口保证锁定一定自然到期。
#[tokio::test]
async fn lockout_window_expires_even_under_continued_attempts() {
    let Some(cache) = redis_backed_cache().await else { return };
    let mut config = fail_closed_config();
    config.security.login_failure_lockout_threshold = 1;
    config.security.login_lockout_duration_seconds = 1;
    config.security.login_lockout_max_duration_seconds = 4;

    let ip = unique_ip();
    let username = "window-victim";
    record_login_failure(&cache, &config, &ip, username).await;
    assert!(check_login_lockout(&cache, &config, &ip, username).await.is_err(), "首次失败即达阈值，必须锁定");

    // 攻击者在窗口内持续重试——每次都会升档，但都不得顺延窗口。
    for _ in 0..4 {
        let _ = check_login_lockout(&cache, &config, &ip, username).await;
    }

    // sleep-reason: 等锁定期窗口（1s 冷却）
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;

    assert!(
        check_login_lockout(&cache, &config, &ip, username).await.is_ok(),
        "窗口从首次失败起算，持续重试不得把它无限顺延"
    );
}

/// WEB-18: identifier variants must share one bucket, otherwise an attacker
/// gets a fresh budget per spelling (`Alice` / `ALICE` / ` alice `).
#[tokio::test]
async fn lockout_bucket_ignores_username_case_and_whitespace_variants() {
    let Some(cache) = redis_backed_cache().await else { return };
    let mut config = fail_closed_config();
    config.security.login_failure_lockout_threshold = 2;
    let ip = unique_ip();

    record_login_failure(&cache, &config, &ip, "Alice").await;
    assert!(
        check_login_lockout(&cache, &config, &ip, " alice ").await.is_ok(),
        "只失败一次（阈值 2）时不得锁定 —— 证明下面的锁定来自共享的桶"
    );
    record_login_failure(&cache, &config, &ip, " ALICE ").await;

    let err = check_login_lockout(&cache, &config, &ip, " alice ")
        .await
        .expect_err("case/whitespace variants of the same identifier must share the lockout budget");
    assert_eq!(err.kind, synapse_common::error::ApiErrorKind::RateLimited);
    assert!(
        check_login_lockout(&cache, &config, &ip, "alice").await.is_err(),
        "the canonical spelling must be locked as well"
    );
}
