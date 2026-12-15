//! When `RATE_LIMIT_CONFIG_PATH` is missing or unparseable, the server must
//! still honour the `rate_limit:` section of `homeserver.yaml`.
//!
//! Before this, `create_rate_limit_manager` built the fallback from
//! `RateLimitConfigFile::default()` — **hard-coded** values — so an operator
//! who declared limits in `homeserver.yaml` (the documented place) had them
//! silently discarded in favour of built-in constants. Neither file was read.
//!
//! These tests pin the conversion that makes `homeserver.yaml` a real
//! fallback rather than dead configuration.

use super::*;
use crate::config::RateLimitConfig;

fn runtime_view() -> RateLimitConfig {
    // Built with struct-update syntax (not field reassignment after
    // `Default::default()`) to keep `clippy::field_reassign_with_default`
    // quiet — the warning baseline must not grow.
    RateLimitConfig {
        enabled: true,
        default: RateLimitRule { per_second: 7, burst_size: 11 },
        include_headers: false,
        fail_open_on_error: true,
        exempt_paths: vec!["/x".to_string()],
        sync: SyncRateLimitConfigFile {
            enabled: true,
            initial: RateLimitRule { per_second: 3, ..Default::default() },
            incremental: RateLimitRule { burst_size: 77, ..Default::default() },
        },
        trusted_proxies: vec!["10.0.0.0/8".to_string()],
        trust_forwarded: true,
        ..Default::default()
    }
}

#[test]
fn runtime_config_converts_to_file_config_preserving_values() {
    let converted: RateLimitConfigFile = (&runtime_view()).into();

    assert!(converted.enabled);
    assert_eq!(converted.default.per_second, 7, "homeserver.yaml 的 per_second 必须被保留");
    assert_eq!(converted.default.burst_size, 11);
    assert!(!converted.include_headers, "include_headers 必须被保留");
    assert!(converted.fail_open_on_error, "fail_open_on_error 必须被保留");
    assert_eq!(converted.exempt_paths, vec!["/x".to_string()]);
    assert!(converted.sync.enabled, "sync.enabled 必须被保留");
    assert_eq!(converted.sync.initial.per_second, 3);
    assert_eq!(converted.sync.incremental.burst_size, 77);
    assert_eq!(converted.trusted_proxies, vec!["10.0.0.0/8".to_string()]);
    assert!(converted.trust_forwarded);
}

#[test]
fn endpoints_survive_the_conversion() {
    let cfg = RateLimitConfig {
        endpoints: vec![RateLimitEndpointRule {
            path: "/_matrix/client/v3/login".to_string(),
            match_type: RateLimitMatchType::Prefix,
            rule: RateLimitRule { per_second: 5, burst_size: 50 },
        }],
        ..Default::default()
    };

    let converted: RateLimitConfigFile = (&cfg).into();
    assert_eq!(converted.endpoints.len(), 1);
    assert_eq!(converted.endpoints[0].path, "/_matrix/client/v3/login");
    assert_eq!(converted.endpoints[0].rule.burst_size, 50);
}

#[test]
fn conversion_output_passes_validation() {
    // The fallback must be a *valid* config, otherwise `reload()` would
    // reject it and the manager would stay degraded forever.
    let converted: RateLimitConfigFile = (&runtime_view()).into();
    converted.validate().expect("从 homeserver.yaml 转换出的配置必须通过校验");
}

#[test]
fn conversion_does_not_inherit_file_only_defaults_it_should_not() {
    // `backend` / `reload_interval_seconds` have no counterpart in the
    // runtime view; they must take their own defaults rather than garbage.
    let converted: RateLimitConfigFile = (&runtime_view()).into();
    assert_eq!(converted.reload_interval_seconds, default_config_reload_interval());
    assert_eq!(converted.backend, RateLimitBackend::default());
}
