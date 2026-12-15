//! `rate_limit.yaml` is the **live** rate-limit configuration (see
//! `synapse-web/src/middleware/rate_limit.rs`: the file replaces the whole
//! `rate_limit:` section of `homeserver.yaml`).
//!
//! Before this, the struct used serde's default behaviour: unknown keys were
//! **silently ignored**. A one-character typo therefore removed a limit with
//! no error, no warning, and no health signal — the operator would believe
//! the rule was enforced while it was simply dropped.
//!
//! Concrete near-miss: `per_second` mistyped as `per_sec` parses cleanly and
//! silently falls back to the `Default` value.
//!
//! These tests pin `deny_unknown_fields` on the live config, at both the
//! top level and inside the `sync` sub-section.

use super::*;

#[test]
fn unknown_top_level_key_is_rejected() {
    // `per_sec` is not a field; before the fix this parsed and the limit vanished.
    let yaml = "\
enabled: true
default:
  per_second: 10
  burst_size: 20
bogus_hypothetical_key: 5
";
    let result: Result<RateLimitConfigFile, _> = serde_norway::from_str(yaml);
    let err = result.expect_err("未知顶层键必须被拒绝，否则配置写错会被静默忽略");
    let msg = err.to_string();
    assert!(
        msg.contains("bogus_hypothetical_key") || msg.contains("unknown field"),
        "错误信息应指出是未知字段，实际: {msg}"
    );
}

#[test]
fn unknown_key_inside_sync_is_rejected() {
    let yaml = "\
enabled: true
sync:
  enabled: true
  typo_here: 3
";
    let result: Result<RateLimitConfigFile, _> = serde_norway::from_str(yaml);
    assert!(result.is_err(), "sync 段内的未知键同样必须被拒绝");
}

#[test]
fn unknown_key_inside_a_rule_is_rejected() {
    // The most likely real-world typo: a misspelled rule key.
    let yaml = "\
enabled: true
default:
  per_sec: 10
  burst_size: 20
";
    let result: Result<RateLimitConfigFile, _> = serde_norway::from_str(yaml);
    assert!(result.is_err(), "限流规则内的拼写错误必须被拒绝");
}

#[test]
fn the_shipped_config_still_parses() {
    // Strictness must not reject the configuration we actually ship.
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../docker/config/rate_limit.yaml");
    let text = std::fs::read_to_string(path).expect("shipped rate_limit.yaml must be readable");
    let parsed: RateLimitConfigFile =
        serde_norway::from_str(&text).expect("shipped rate_limit.yaml must parse under strict rules");
    assert!(parsed.default.per_second > 0, "应解析出默认限流规则");
}

#[test]
fn the_deploy_config_still_parses() {
    // There is only one shipped config tree (`docker/config/`), mounted by
    // both compose stacks; keep asserting the sync limiter stays enabled.
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../docker/config/rate_limit.yaml");
    let text = std::fs::read_to_string(path).expect("rate_limit.yaml must be readable");
    let parsed: RateLimitConfigFile =
        serde_norway::from_str(&text).expect("rate_limit.yaml must parse under strict rules");
    assert!(parsed.sync.enabled, "sync 限流应为启用（见 S 系列修复）");
}

#[test]
fn default_config_round_trips_through_yaml() {
    // `RateLimitConfigFile::default()` is the fallback when the file is
    // missing; it must satisfy the same strict schema.
    let text = serde_norway::to_string(&RateLimitConfigFile::default()).expect("serialize");
    let reparsed: RateLimitConfigFile =
        serde_norway::from_str(&text).expect("默认配置必须能通过严格校验（否则缺失文件时无法回退）");
    assert_eq!(reparsed.enabled, RateLimitConfigFile::default().enabled);
}
