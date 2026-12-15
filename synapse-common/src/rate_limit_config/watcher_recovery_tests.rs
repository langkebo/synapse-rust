//! The watcher must recover the config **from a manager that started on the
//! fallback**.
//!
//! Regression context: when `RATE_LIMIT_CONFIG_PATH` was missing the server
//! built a `Default`-based manager and returned `(Some(manager), None)` —
//! **no watcher**. So a dedicated file that appeared after boot (volume
//! mounted later, config-management catching up) was never adopted, and the
//! fallback lasted for the whole process lifetime.
//!
//! `reload()` is what the watcher calls, so this pins the property the fix
//! depends on: a fallback-seeded manager reloads successfully once the file
//! exists, and its source flips to `File`.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

fn temp_yaml_path(tag: &str) -> std::path::PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("synapse_rl_watch_{tag}_{}_{n}.yaml", std::process::id()))
}

#[tokio::test]
async fn fallback_manager_adopts_a_file_that_appears_later() {
    let path = temp_yaml_path("appears");
    let _ = std::fs::remove_file(&path);

    // Start as the server does when the file is absent: fallback config,
    // with the manager pointed at the (not yet existing) path.
    let fallback: RateLimitConfigFile = (&crate::config::RateLimitConfig {
        default: RateLimitRule { per_second: 20, burst_size: 40 },
        ..Default::default()
    })
        .into();
    let manager = RateLimitConfigManager::new(fallback, path.clone());
    assert_eq!(manager.degradation().source, ConfigSource::Defaults, "前置条件：此时应以回退值启动");

    // The file shows up, carrying a *different* rule.
    let on_disk =
        RateLimitConfigFile { default: RateLimitRule { per_second: 50, burst_size: 100 }, ..Default::default() };
    std::fs::write(&path, serde_norway::to_string(&on_disk).expect("serialize")).expect("write");

    manager.reload().await.expect("文件出现后 reload 必须成功");

    assert_eq!(manager.get_config().default.per_second, 50, "必须接管磁盘上的配置");
    let after = manager.degradation();
    assert_eq!(after.source, ConfigSource::File, "来源必须翻转为 File");
    assert!(!after.is_degraded(), "接管后不应再报告 degraded");

    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn fallback_manager_stays_degraded_while_file_is_absent() {
    let path = temp_yaml_path("absent");
    let _ = std::fs::remove_file(&path);

    let fallback: RateLimitConfigFile = (&crate::config::RateLimitConfig {
        default: RateLimitRule { per_second: 20, burst_size: 40 },
        ..Default::default()
    })
        .into();
    let manager = RateLimitConfigManager::new(fallback, path.clone());

    assert!(manager.reload().await.is_err(), "文件不存在时 reload 必须失败");
    let d = manager.degradation();
    assert!(d.is_degraded());
    assert_eq!(d.consecutive_failures, 1);
    assert_eq!(manager.get_config().default.per_second, 20, "失败时仍应沿用回退值服务");
}
