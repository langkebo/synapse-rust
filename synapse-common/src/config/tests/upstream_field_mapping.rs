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
    let message = crate::config::loader_mapping::explain_upstream_only_section(&listeners, err).to_string();
    assert!(message.contains("listeners"), "{message}");
    assert!(message.contains("server.host"), "must name the replacement: {message}");

    let media_store = build("media_store:\n  url_preview_enabled: true\n");
    let err = media_store.clone().try_deserialize::<Config>().expect_err("`media_store:` must be rejected");
    let message = crate::config::loader_mapping::explain_upstream_only_section(&media_store, err).to_string();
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
        let message = crate::config::loader_mapping::explain_upstream_only_section(&source, err).to_string();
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
    let message = crate::config::loader_mapping::explain_upstream_only_section(&source, err).to_string();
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

// ---------------------------------------------------------------------------
// 阶段 C（审计 #14–#18）：上游形状与根级键的定向诊断
// ---------------------------------------------------------------------------

fn explain(yaml: &str) -> String {
    let build = |yaml: &str| {
        config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
            .build()
            .expect("config build")
    };
    let source = build(yaml);
    let err = source.clone().try_deserialize::<Config>().expect_err("上游形状必须被拒绝");
    crate::config::loader_mapping::explain_upstream_only_section(&source, err).to_string()
}

/// 审计 #14：上游 `database: { name: psycopg2, args: {...} }` 给出扁平字段映射。
#[test]
fn upstream_database_args_shape_maps_to_flat_fields() {
    let message = explain("database:\n  name: psycopg2\n  args:\n    user: synapse\n    dbname: synapse\n");
    assert!(message.contains("psycopg2"), "{message}");
    assert!(message.contains("database.args"), "{message}");
    assert!(message.contains("database.username"), "{message}");
    assert!(message.contains("database.name"), "{message}");
    assert!(message.contains("CONFIG_MAPPING.md"), "{message}");

    let unknown = explain("database:\n  host: localhost\n  db_pool: 10\n");
    assert!(unknown.contains("db_pool"), "{unknown}");
    assert!(unknown.contains("database.max_size"), "{unknown}");
}

/// 审计 #14：反序列化通过但 `database.name` 是驱动名时必须拒绝启动（规则 2）。
#[test]
fn database_driver_name_is_rejected_after_deserialization() {
    let mut config = Config::default();
    config.database.name = "psycopg2".to_string();
    let err = crate::config::loader_mapping::reject_upstream_shapes(&config)
        .expect_err("driver name as database name must be rejected");
    assert!(err.to_string().contains("database.host"), "{err}");

    config.database.name = "synapse".to_string();
    crate::config::loader_mapping::reject_upstream_shapes(&config).expect("real database name must pass");
}

/// 审计 #15：上游 `redis.dbid` 不支持（固定 DB 0），未知键同样定向报错。
#[test]
fn upstream_redis_dbid_and_unknown_keys_are_rejected() {
    let message = explain("redis:\n  enabled: true\n  dbid: 2\n");
    assert!(message.contains("dbid"), "{message}");
    assert!(message.contains("DB 0"), "{message}");
    assert!(message.contains("CONFIG_MAPPING.md"), "{message}");

    let unknown = explain("redis:\n  host: localhost\n  db: 2\n");
    assert!(unknown.contains("unexpected key `db`"), "{unknown}");
    assert!(unknown.contains("connection_timeout_ms"), "{unknown}");
}

/// 审计 #18：`url_preview.enabled` 指向 `media.url_preview_enabled`，未实现键明确拒绝。
#[test]
fn upstream_url_preview_shape_is_diagnosed() {
    let message = explain("url_preview:\n  enabled: true\n");
    assert!(message.contains("media.url_preview_enabled"), "{message}");

    let unsupported = explain("url_preview:\n  url_blacklist:\n    - example.com\n");
    assert!(unsupported.contains("url_preview.url_blacklist"), "{unsupported}");
    assert!(unsupported.contains("not supported"), "{unsupported}");

    // 唯一被接受的键仍可反序列化。
    let preview: crate::config::UrlPreviewConfig =
        serde_json::from_value(json!({"ip_range_blacklist": ["10.0.0.0/8"]})).expect("blacklist accepted");
    assert_eq!(preview.ip_range_blacklist, vec!["10.0.0.0/8".to_string()]);
}

/// 审计 #16 / #17：上游根级段与根级键映射到本仓位置，扩展的上游专有段有定向提示。
#[test]
fn upstream_root_sections_and_keys_map_to_this_repo() {
    for (yaml, expected) in [
        ("email:\n  smtp_host: smtp.example.com\n", "smtp.host"),
        ("metrics:\n  enabled: true\n", "prometheus:"),
        ("opentracing:\n  enabled: false\n", "telemetry:"),
        ("oidc_providers:\n  - id: foo\n", "removed"),
        ("saml2_config:\n  enabled: true\n", "removed"),
        ("log_config: /etc/log.yaml\n", "logging:"),
        ("log_level: INFO\n", "logging.level"),
        ("turn_uri: turn:example.com\n", "voip.turn_uris"),
        ("turn_shared_secret: secret\n", "voip.turn_shared_secret"),
        ("url_preview_enabled: true\n", "media.url_preview_enabled"),
        ("url_preview_ip_range_blacklist:\n  - 10.0.0.0/8\n", "url_preview.ip_range_blacklist"),
        ("rc_login:\n  per_second: 0.1\n", "rate_limit"),
        ("url_preview_ip_range_allowlist:\n  - 10.0.0.0/8\n", "not implemented"),
        ("user_directory:\n  enabled: true\n", "search.*"),
        ("tls:\n  cert: /cert.pem\n", "reverse proxy"),
        ("experimental_features:\n  msc1234: true\n", "experimental:"),
    ] {
        let message = explain(yaml);
        assert!(message.contains(expected), "`{yaml}` should map to `{expected}`: {message}");
        assert!(message.contains("CONFIG_MAPPING.md"), "should point at mapping doc: {message}");
    }
}

#[cfg(test)]
mod trusted_proxies_env_tests {
    //! 审计 #22：`rate_limit.yaml` 的 `trusted_proxies` 与 `homeserver.yaml` 共用
    //! `${SYNAPSE_NETWORK_SUBNET:-...}`（单一事实来源）。加载时必须展开占位符，
    //! 否则 IP 比对会拿字面量去匹配、代理信任静默失效。

    use crate::rate_limit_config::RateLimitConfigFile;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("synapse_rl_proxy_{tag}_{}.yaml", std::process::id()))
    }

    #[tokio::test]
    async fn trusted_proxies_placeholder_resolves_with_default() {
        let path = temp_path("default");
        let yaml = "enabled: true\ntrusted_proxies:\n  - \"${SYNAPSE_RATE_LIMIT_TEST_UNSET:-192.168.97.0/24}\"\n";
        std::fs::write(&path, yaml).expect("write");
        let cfg = RateLimitConfigFile::load(&path).await.expect("placeholder with default must load");
        assert_eq!(cfg.trusted_proxies, vec!["192.168.97.0/24".to_string()]);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn trusted_proxies_required_placeholder_failure_is_error() {
        let path = temp_path("required");
        let yaml = "enabled: true\ntrusted_proxies:\n  - \"${SYNAPSE_RATE_LIMIT_TEST_UNSET:?must be set}\"\n";
        std::fs::write(&path, yaml).expect("write");
        let err = RateLimitConfigFile::load(&path).await.expect_err("missing required env must fail loudly");
        assert!(err.to_string().contains("SYNAPSE_RATE_LIMIT_TEST_UNSET"), "{err}");
        let _ = std::fs::remove_file(&path);
    }
}
