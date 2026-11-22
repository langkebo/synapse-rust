//! 默认值断言（拆分自 `tests.rs`：`check_file_size_ratchet.py` 冻结了父文件上限）。

use crate::common::config::*;

#[test]
fn test_dehydrated_device_cleanup_interval_default() {
    assert_eq!(default_dehydrated_device_cleanup_interval_secs(), 3600);
}

#[test]
fn test_circuit_breaker_config_defaults() {
    let config = CircuitBreakerConfig::default();

    assert!(config.enabled);
    assert_eq!(config.failure_threshold, 10);
    assert_eq!(config.success_threshold, 3);
    assert_eq!(config.timeout_ms, 60_000);
    assert_eq!(config.window_size_seconds, 120);
}
