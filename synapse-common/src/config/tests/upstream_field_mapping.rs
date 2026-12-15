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

/// 审计 #8 / #9：`registration_requires_token` 默认 false、`enable_3pid_changes` 默认 true。
#[test]
fn registration_and_3pid_fields_have_upstream_defaults() {
    let server: ServerConfig = serde_json::from_value(json!({
        "name": "example.com",
        "enable_registration": true,
        "enable_registration_captcha": false,
        "background_tasks_interval": 60,
        "expire_access_token": true,
        "expire_access_token_lifetime": 86400,
        "refresh_token_sliding_window_size": 3600,
    }))
    .expect("server config");
    assert!(!server.registration_requires_token);
    assert!(server.enable_3pid_changes);
    assert!(server.registrations_require_3pid.is_empty());
}

/// 审计 #7 / 规则 2：`registrations_require_3pid` 非空时拒绝启动并给出替代建议。
#[test]
fn registrations_require_3pid_is_rejected_at_startup() {
    let mut config = Config::default();
    config.server.registrations_require_3pid = vec!["email".to_string()];
    let err = config.validate().expect_err("非空 registrations_require_3pid 必须拒绝启动");
    assert!(err.contains("registrations_require_3pid"), "{err}");
    assert!(err.contains("server.registration_requires_token"), "must suggest a replacement: {err}");
}

/// 审计 #10 / #11 / #13：上游根级键给出定向错误 + 映射目标，而不是裸 `unknown field`。
#[test]
fn upstream_root_keys_explain_their_mapped_location() {
    let build = |yaml: &str| {
        config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
            .build()
            .expect("config build")
    };

    for (yaml, expected) in [
        ("enable_registration: true\n", "server.enable_registration"),
        ("enable_registration_without_verification: true\n", "server.enable_registration_without_verification"),
        ("registration_requires_token: true\n", "server.registration_requires_token"),
        ("enable_3pid_changes: false\n", "server.enable_3pid_changes"),
        ("registration_shared_secret: secret\n", "server.registration_shared_secret"),
        ("server_name: example.com\n", "server.server_name"),
        ("macaroon_secret_key: secret\n", "server.macaroon_secret_key"),
        ("signing_key_path: /etc/synapse/signing.key\n", "server.signing_key_path"),
        ("max_upload_size: 50000000\n", "server.max_upload_size"),
        ("media_store_path: /data/media\n", "server.media_path"),
        ("form_secret: secret\n", "security.csrf_secret"),
        ("trusted_third_party_id_servers:\n  - vector.im\n", "identity.trusted_servers"),
        ("enable_registration_captcha: true\n", "server.enable_registration_captcha"),
        ("recaptcha_public_key: site-key\n", "captcha"),
        ("recaptcha_private_key: secret-key\n", "captcha"),
    ] {
        let source = build(yaml);
        let err = source.clone().try_deserialize::<Config>().expect_err("upstream root key must be rejected");
        let message = crate::config::loader::loader_support::explain_upstream_only_section(&source, err).to_string();
        assert!(message.contains(expected), "`{yaml}` should point to `{expected}`: {message}");
        assert!(message.contains("CONFIG_MAPPING.md"), "should reference the mapping doc: {message}");
    }
}

/// 审计 #12 / 规则 1：bool/int 的 `${VAR}` 插值失败时给出可执行的替代写法。
#[test]
fn bool_env_placeholder_error_gets_actionable_hint() {
    let source = config::Config::builder()
        .add_source(config::File::from_str(
            "server:\n  enable_registration: \"${ENABLE_REGISTRATION}\"\n",
            config::FileFormat::Yaml,
        ))
        .build()
        .expect("config build");
    let err = config::ConfigError::Message(
        "invalid type: string \"${ENABLE_REGISTRATION}\", expected a boolean for key `server.enable_registration`"
            .to_string(),
    );
    let message = crate::config::loader::loader_support::explain_upstream_only_section(&source, err).to_string();
    assert!(message.contains("Hint:"), "must include an actionable hint: {message}");
    assert!(message.contains("SYNAPSE__SERVER__ENABLE_REGISTRATION"), "{message}");
}

/// 审计 #12 / 规则 1：环境变量覆盖键可被观测（只列键名、包含遗留别名、排除运行时开关）。
#[test]
fn env_override_keys_lists_canonical_and_legacy_names() {
    let keys = crate::config::loader::loader_support::env_override_keys([
        ("SYNAPSE__SERVER__ENABLE_REGISTRATION".to_string(), "true".to_string()),
        ("SYNAPSE_REDIS__HOST".to_string(), "127.0.0.1".to_string()),
        ("SYNAPSE__PASSWORD_CONFIG__ENABLED".to_string(), "false".to_string()),
        ("SYNAPSE_CONFIG_PATH".to_string(), "/app/homeserver.yaml".to_string()),
    ]);
    assert_eq!(keys, vec!["password_config.enabled", "redis.host", "server.enable_registration"]);
}
