//! Observability for rate-limit configuration degradation.
//!
//! ## Why
//!
//! Before this, a missing/unparseable `RATE_LIMIT_CONFIG_PATH` caused the
//! server to fall back to `RateLimitConfigFile::default()` **silently**:
//! the only trace was a single `tracing::warn!`, with no metric and no
//! health signal. An operator who wrote limits into the config file had
//! them dropped without any machine-readable indication.
//!
//! A failing hot-reload was worse: the watcher retries every
//! `reload_interval_seconds` (default 30s) and logs one WARN per attempt
//! forever, while the process keeps serving the **last-good** config. A
//! single-file bind mount whose inode is invalidated by an atomic host-side
//! replace reproduces exactly this (see docs/audit/P4_performance_baseline_2026-09-11.md §5.6).

use super::*;
use tempfile::NamedTempFile;

#[tokio::test]
async fn manager_loaded_from_file_reports_file_source() {
    let file = NamedTempFile::new().expect("temp file");
    let config = RateLimitConfigFile::default();
    std::fs::write(file.path(), serde_norway::to_string(&config).expect("serialize")).expect("write");

    let manager = RateLimitConfigManager::from_file(file.path()).await.expect("load");
    let degradation = manager.degradation();

    assert_eq!(degradation.source, ConfigSource::File);
    assert_eq!(degradation.consecutive_failures, 0);
    assert_eq!(degradation.total_failures, 0);
    assert!(degradation.last_error.is_none(), "刚加载成功的配置不应带错误");
}

#[tokio::test]
async fn manager_built_from_defaults_reports_default_source() {
    let manager =
        RateLimitConfigManager::new(RateLimitConfigFile::default(), PathBuf::from("/nonexistent/rate_limit.yaml"));
    let degradation = manager.degradation();

    assert_eq!(
        degradation.source,
        ConfigSource::Defaults,
        "用内置默认值构造时必须标记为 Defaults —— 这正是「配置文件缺失」的降级路径"
    );
}

#[tokio::test]
async fn reload_failure_records_error_and_counters() {
    let file = NamedTempFile::new().expect("temp file");
    std::fs::write(file.path(), serde_norway::to_string(&RateLimitConfigFile::default()).expect("ser")).expect("write");
    let manager = RateLimitConfigManager::from_file(file.path()).await.expect("load");
    assert_eq!(manager.degradation().consecutive_failures, 0);

    // Break the file, then delete it — the two realistic failure modes
    // (parse error vs. vanished path, the latter being the bind-mount case).
    std::fs::write(file.path(), "this: [is not: valid yaml").expect("write");
    assert!(manager.reload().await.is_err());
    let after_parse = manager.degradation();
    assert_eq!(after_parse.consecutive_failures, 1);
    assert_eq!(after_parse.total_failures, 1);
    assert!(after_parse.last_error.is_some(), "解析失败必须记录错误信息");

    std::fs::remove_file(file.path()).expect("remove");
    assert!(manager.reload().await.is_err());
    let after_missing = manager.degradation();
    assert_eq!(after_missing.consecutive_failures, 2, "连续失败必须累加");
    assert_eq!(after_missing.total_failures, 2);
    let err = after_missing.last_error.expect("must record error");
    assert!(
        err.contains("No such file") || err.contains("Failed to read"),
        "错误信息应说明是读取失败（挂载 inode 失效场景），实际: {err}"
    );
}

#[tokio::test]
async fn successful_reload_clears_degradation() {
    let file = NamedTempFile::new().expect("temp file");
    std::fs::write(file.path(), serde_norway::to_string(&RateLimitConfigFile::default()).expect("ser")).expect("write");
    let manager = RateLimitConfigManager::from_file(file.path()).await.expect("load");

    std::fs::remove_file(file.path()).expect("remove");
    assert!(manager.reload().await.is_err());
    assert_eq!(manager.degradation().consecutive_failures, 1);

    std::fs::write(file.path(), serde_norway::to_string(&RateLimitConfigFile::default()).expect("ser"))
        .expect("restore");
    manager.reload().await.expect("reload should recover");

    let recovered = manager.degradation();
    assert_eq!(recovered.consecutive_failures, 0, "恢复后连续失败计数必须清零");
    assert!(recovered.last_error.is_none(), "恢复后不得残留错误");
    assert_eq!(recovered.total_failures, 1, "累计失败数保留用于事后分析");
}

#[tokio::test]
async fn degradation_is_readable_from_the_shared_handle() {
    // The watcher holds an Arc; the health endpoint holds a clone. They must
    // observe the same state.
    let file = NamedTempFile::new().expect("temp file");
    std::fs::write(file.path(), serde_norway::to_string(&RateLimitConfigFile::default()).expect("ser")).expect("write");
    let manager = Arc::new(RateLimitConfigManager::from_file(file.path()).await.expect("load"));
    let clone = manager.clone();

    std::fs::remove_file(file.path()).expect("remove");
    assert!(clone.reload().await.is_err());

    assert_eq!(manager.degradation().consecutive_failures, 1);
}

#[tokio::test]
async fn reload_is_a_noop_when_the_file_is_unchanged() {
    // The watcher polls every `reload_interval_seconds` (default 30s) forever.
    // Re-applying an identical file is pure cost: it took the config write
    // lock and emitted an INFO line every tick — measured 480 identical lines
    // in 4 hours on the deployed server 2026-09-12.
    //
    // `from_file` seeds the change-detector with the bytes it parsed, so a
    // freshly constructed manager is already "in sync". That makes the very
    // first watcher tick the common case, not an edge case.
    let file = NamedTempFile::new().expect("temp file");
    std::fs::write(file.path(), serde_norway::to_string(&RateLimitConfigFile::default()).expect("ser")).expect("write");
    let manager = RateLimitConfigManager::from_file(file.path()).await.expect("load");

    // Plant a marker in memory. If `reload()` re-applied the (unchanged) file
    // it would overwrite this marker with the file's value.
    let shared = manager.get_config_ref();
    {
        let mut cfg = shared.write();
        cfg.default.per_second = 123_456;
    }

    for attempt in 1..=3 {
        manager.reload().await.expect("reload of an unchanged file must succeed");
        assert_eq!(
                manager.get_config().default.per_second,
                123_456,
                "reload #{attempt} re-applied a byte-identical file: every watcher tick would then take                  the config write lock and log a line for nothing"
            );
    }
}

#[tokio::test]
async fn reload_applies_an_actual_content_change() {
    let file = NamedTempFile::new().expect("temp file");
    std::fs::write(file.path(), serde_norway::to_string(&RateLimitConfigFile::default()).expect("ser")).expect("write");
    let manager = RateLimitConfigManager::from_file(file.path()).await.expect("load");

    let mut changed = RateLimitConfigFile::default();
    changed.default.per_second = 42;
    std::fs::write(file.path(), serde_norway::to_string(&changed).expect("ser")).expect("rewrite");
    manager.reload().await.expect("reload after real change");

    assert_eq!(manager.get_config().default.per_second, 42, "a real content change must be picked up");
}

#[tokio::test]
async fn reload_after_recovery_is_applied_even_if_contents_match_defaults() {
    // Boot on defaults (file absent), then create the file. Its contents equal
    // the built-in defaults, so change-detection must not mistake "we now
    // honour the file" for "nothing changed".
    let file = NamedTempFile::new().expect("temp file");
    let path = file.path().to_path_buf();
    std::fs::write(&path, serde_norway::to_string(&RateLimitConfigFile::default()).expect("ser")).expect("write");

    let manager = RateLimitConfigManager::new(RateLimitConfigFile::default(), path);
    assert_eq!(manager.degradation().source, ConfigSource::Defaults);

    manager.reload().await.expect("reload should adopt the file");
    assert_eq!(
        manager.degradation().source,
        ConfigSource::File,
        "a successful read must move the source to File even when the contents equal the defaults"
    );
}

#[test]
fn config_source_labels_are_stable() {
    // Operators grep these labels; renaming is a breaking change.
    assert_eq!(ConfigSource::File.as_str(), "file");
    assert_eq!(ConfigSource::Defaults.as_str(), "defaults");
}
