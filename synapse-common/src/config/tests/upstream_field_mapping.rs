//! P2-1 / P2-2 配置面映射：上游专有 section 的定向报错、`media.url_preview_enabled`
//! 的优先级，以及与之配套的 `deny_unknown_fields` 基线断言。
//!
//! 单独成文件：`check_file_size_ratchet.py` 冻结了 `config/tests.rs` 的上限（只许缩小），
//! 新增用例按既有做法挂到子模块。

use super::*;
use serde_json::json;

/// P2-2: `media.url_preview_enabled` is the upstream spelling for the URL-preview
/// switch. It must deserialize, and it must outrank the legacy
/// `experimental.msc4452_enabled` in a single shared resolver so the capability
/// bit and the endpoint's 403 gate cannot disagree.
#[test]
fn media_url_preview_enabled_deserializes_and_takes_precedence() {
    let media: MediaConfig = serde_json::from_value(json!({"url_preview_enabled": false})).unwrap();
    assert_eq!(media.url_preview_enabled, Some(false));

    let mut config = Config::default();
    assert!(!config.url_preview_enabled(), "default: previews are off");
    config.experimental.msc4452_enabled = true;
    assert!(config.url_preview_enabled(), "legacy switch still works when media.* is unset");
    config.media.url_preview_enabled = Some(false);
    assert!(!config.url_preview_enabled(), "media.url_preview_enabled wins over the legacy switch");
    config.media.url_preview_enabled = Some(true);
    config.experimental.msc4452_enabled = false;
    assert!(config.url_preview_enabled(), "media.url_preview_enabled can switch previews on by itself");
}

/// P2-1: upstream-only sections are rejected with the replacement, not with a
/// bare `unknown field`. These sections used to fail deserialization with a serde
/// message that reads like a typo, so operators could not tell an intentional
/// omission from a mistake.
#[test]
fn upstream_only_config_sections_explain_the_replacement() {
    let build = |yaml: &str| {
        config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
            .build()
            .expect("config build")
    };

    let listeners = build("listeners:\n  - port: 8008\n");
    let err = listeners.clone().try_deserialize::<Config>().expect_err("`listeners:` must be rejected");
    let message = crate::config::loader::loader_support::explain_upstream_only_section(&listeners, err).to_string();
    assert!(message.contains("listeners"), "{message}");
    assert!(message.contains("server.host"), "must name the replacement: {message}");

    let media_store = build("media_store:\n  url_preview_enabled: true\n");
    let err = media_store.clone().try_deserialize::<Config>().expect_err("`media_store:` must be rejected");
    let message = crate::config::loader::loader_support::explain_upstream_only_section(&media_store, err).to_string();
    assert!(message.contains("media.url_preview_enabled"), "must name the replacement: {message}");

    // The `media:` spelling is accepted (P2-2) — this is the point of the mapping.
    let media = build("media:\n  url_preview_enabled: true\n");
    assert!(media.get_table("media").is_ok(), "the supported spelling must survive loading");
}

#[test]
fn test_config_rejects_unknown_top_level_key() {
    // deny_unknown_fields：未知顶层配置键应在反序列化时报 "unknown field"，
    // 而非被 serde 静默丢弃（审查 #11，防止运维配置了不存在的字段却误以为生效）。
    let json = serde_json::json!({"unknown_key": "x"});
    let err = serde_json::from_value::<Config>(json).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("unknown field"), "应报 unknown field，实际：{msg}");
}

/// 上游 `enable_registration_without_verification`：默认 false，显式 true 可反序列化。
#[test]
fn enable_registration_without_verification_defaults_false() {
    let build = |extra: serde_json::Value| {
        let mut server = json!({
            "name": "example.com",
            "enable_registration": true,
            "enable_registration_captcha": false,
            "background_tasks_interval": 60,
            "expire_access_token": true,
            "expire_access_token_lifetime": 86400,
            "refresh_token_sliding_window_size": 3600,
        });
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                server[k] = v.clone();
            }
        }
        serde_json::from_value::<ServerConfig>(server).expect("server config")
    };

    assert!(!build(json!({})).enable_registration_without_verification, "上游默认 false");
    assert!(build(json!({"enable_registration_without_verification": true})).enable_registration_without_verification);
}
