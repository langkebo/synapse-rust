//! 配置加载后的归一化与可观测辅助（从 `loader.rs` 拆出，守住单文件行数棘轮）。

use config::Config as ConfigBuilder;
use std::collections::HashMap;

use super::Config;

/// Top-level `Config` sections a legacy environment alias may target (INF-10).
///
/// Kept as an explicit allow-list instead of "whatever follows the prefix": the
/// process also reads many `SYNAPSE_<SWITCH>` variables at runtime
/// (`SYNAPSE_CONFIG_PATH`, `SYNAPSE_WORKER_ID`, `SYNAPSE_SKIP_DB_INIT`,
/// `SYNAPSE_TEST_ALLOW_PUBLIC_SCHEMA_WIPE`, …). Those are **not** configuration
/// and must never be reinterpreted as keys — `Config` denies unknown fields, so a
/// mis-mapped switch would abort startup instead of being ignored.
const ENV_ALIAS_SECTIONS: &[&str] = &[
    "server",
    "database",
    "redis",
    "logging",
    "federation",
    "security",
    "search",
    "rate_limit",
    "admin_registration",
    "worker",
    "cors",
    "smtp",
    "sms",
    "voip",
    "push",
    "url_preview",
    "media",
    "oidc",
    "builtin_oidc",
    "saml",
    "retention",
    "policy_server",
    "mas",
    "telemetry",
    "prometheus",
    "performance",
    "task_scheduler",
    "experimental",
    "identity",
    "translate",
    "content_scanner",
    "third_party_rules",
];

/// Map the legacy `SYNAPSE_<SECTION>__<KEY>` spelling (single underscore after the
/// prefix) onto the canonical `SYNAPSE__<SECTION>__<KEY>` one (INF-10).
///
/// README and older deployment notes used `SYNAPSE_REDIS__HOST`, which the
/// `config` crate silently ignored. Rather than accepting every `SYNAPSE_*`
/// variable as a nested key (which would turn runtime switches into unknown
/// config fields), only names that (a) carry a `__` nesting separator and
/// (b) start with a known [`ENV_ALIAS_SECTIONS`] name are aliased. Returned keys
/// have the `SYNAPSE` prefix stripped, ready for
/// `config::Environment::separator("__")`. Empty values are skipped so an
/// exported-but-blank variable does not override the file.
pub(crate) fn single_underscore_env_aliases<I>(vars: I) -> HashMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut aliases = HashMap::new();
    for (name, value) in vars {
        // The canonical form is `SYNAPSE__…`; its remainder starts with `_`, so it
        // never matches an allow-listed section and stays with the real source.
        let Some(rest) = name.strip_prefix("SYNAPSE_") else { continue };
        let Some((section, _)) = rest.split_once("__") else { continue };
        if !ENV_ALIAS_SECTIONS.contains(&section.to_ascii_lowercase().as_str()) {
            continue;
        }
        // Reject malformed nestings (`REDIS___HOST`, trailing `__`): they would
        // produce a key with an empty `_`-prefixed segment, which `Config`'s
        // `deny_unknown_fields` turns into a startup failure instead of an ignore.
        if rest.split("__").any(|segment| segment.is_empty() || segment.starts_with('_')) {
            continue;
        }
        if value.is_empty() {
            continue;
        }
        aliases.insert(rest.to_string(), value);
    }
    aliases
}

/// Turn a `deny_unknown_fields` failure into actionable advice when the file
/// contains a section that exists upstream but is deliberately not modelled here
/// (P2-1).
///
/// Copying an upstream `homeserver.yaml` used to fail with a bare
/// `unknown field 'listeners'`, which reads like a typo. These sections are
/// intentional omissions, so the error names the replacement instead; anything
/// else keeps the original serde message as the fallback.
pub(crate) fn explain_upstream_only_section(
    config: &ConfigBuilder,
    err: config::ConfigError,
) -> Box<dyn std::error::Error> {
    const UPSTREAM_ONLY: [(&str, &str); 3] = [
        (
            "listeners",
            "synapse-rust does not read `listeners:`. Bind with `server.host` + `server.port` \
             (client/federation share the port) and `federation.federation_port`; TLS is terminated \
             by a reverse proxy in front of this process.",
        ),
        (
            "media_store",
            "synapse-rust does not read `media_store:`. The only supported media switch is \
             `media.url_preview_enabled` (URL previews); storage providers/thumbnailing are not modelled.",
        ),
        (
            "sentry",
            "synapse-rust has no Sentry integration. Use `logging.*` for output and `telemetry.*` \
             (OpenTelemetry) or `prometheus.*` for metrics.",
        ),
    ];

    for (key, advice) in UPSTREAM_ONLY {
        // The sections differ in shape upstream (`listeners:` is a sequence,
        // `media_store:`/`sentry:` are maps), so probe both containers instead of
        // assuming `get_table` — that would miss `listeners:` and fall back to the
        // bare serde message.
        if config.get_array(key).is_ok() || config.get_table(key).is_ok() {
            return Box::new(config::ConfigError::Message(format!(
                "Configuration section `{key}:` is not supported by synapse-rust. {advice}"
            )));
        }
    }

    Box::new(err)
}

/// 归一化三处 `server_name`：以 `server.server_name` 为单一真相源
/// （缺省/空白回退 `server.name`，再空则 `localhost`）；
/// `federation.server_name` 与 `worker.replication.server_name` 省略时沿用该值，
/// 显式写成不同值时保留原值并告警（兼容子域委派/测试夹具的本地多名称场景）。
pub(crate) fn normalize_server_name(config: &mut Config) {
    let canonical = match config.server.server_name.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => name.to_string(),
        None => match config.server.name.trim() {
            "" => "localhost".to_string(),
            name => name.to_string(),
        },
    };
    if config.server.server_name.as_deref().is_none_or(|name| name.trim().is_empty()) {
        config.server.server_name = Some(canonical.clone());
    }
    if config.federation.server_name.trim().is_empty() {
        config.federation.server_name = canonical.clone();
    } else if config.federation.server_name != canonical {
        tracing::warn!(
            canonical = %canonical,
            federation = %config.federation.server_name,
            "federation.server_name differs from server.server_name; both are accepted as local names"
        );
    }
    if config.worker.replication.server_name.trim().is_empty() {
        config.worker.replication.server_name = canonical;
    } else if config.worker.replication.server_name != canonical {
        tracing::warn!(
            canonical = %canonical,
            replication = %config.worker.replication.server_name,
            "worker.replication.server_name differs from server.server_name"
        );
    }
}

/// 当注册开关被 `SYNAPSE__SERVER__ENABLE_REGISTRATION*` 环境变量覆盖时打一条 WARN。
///
/// bool 字段无法在 YAML 里插值，只能靠 `SYNAPSE__` 环境变量覆盖。环境变量存在时
/// 明确告警，避免 YAML false 与 `.env` true 之间"猜哪边生效"。
pub(crate) fn warn_on_registration_env_override(config: &Config) {
    for (canonical, legacy, effective) in [
        (
            "SYNAPSE__SERVER__ENABLE_REGISTRATION",
            "SYNAPSE_SERVER__ENABLE_REGISTRATION",
            config.server.enable_registration,
        ),
        (
            "SYNAPSE__SERVER__ENABLE_REGISTRATION_WITHOUT_VERIFICATION",
            "SYNAPSE_SERVER__ENABLE_REGISTRATION_WITHOUT_VERIFICATION",
            config.server.enable_registration_without_verification,
        ),
    ] {
        if std::env::var_os(canonical).is_some() || std::env::var_os(legacy).is_some() {
            tracing::warn!(
                env = canonical,
                effective,
                "registration switch is overridden by an environment variable; the homeserver.yaml value is ignored for this field"
            );
        }
    }
}
