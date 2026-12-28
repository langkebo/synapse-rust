//! 配置加载后的归一化与可观测辅助（从 `loader.rs` 拆出，守住单文件行数棘轮）。

use std::collections::HashMap;

use super::Config;

/// 审计 #22：`rate_limit.yaml` 的 `trusted_proxies` 支持 `${ENV}` 占位符，
/// 与 `homeserver.yaml` 共用 `${SYNAPSE_NETWORK_SUBNET}`（单一事实来源）。
pub(crate) fn deserialize_env_string_list<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = <Vec<String> as serde::Deserialize>::deserialize(deserializer)?;
    raw.iter().map(|v| super::resolve_env_in_string(v).map_err(serde::de::Error::custom)).collect()
}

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
    "password_config",
    "client_access",
    "auth_secrets",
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
    "retention",
    "policy_server",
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

/// 归一化三处 `server_name`：以 `server.server_name` 为单一真相源
/// （缺省/空白回退 `server.name`，再空则 `localhost`）；
/// `federation.server_name` 与 `worker.replication.server_name` 省略时沿用该值，
/// 显式写成不同值时保留原值（兼容子域委派/测试夹具的本地多名称场景）。
///
/// 差异告警统一由 [`log_startup_advisories`] 在日志系统初始化后输出（`Config::load`
/// 里的 `tracing::warn!` 会被丢弃，见审计 #19）。
/// B-08/B-09：`client_access` 的 URL、包名、Origin 与代理/证书白名单支持
/// `${ENV:-default}` 占位符（与 `rate_limit.trusted_proxies` 共用解析逻辑）。
pub(crate) fn resolve_client_access_env(
    config: &mut crate::config::client_access::ClientAccessConfig,
) -> Result<(), String> {
    for origin in &mut config.allowed_client_origins {
        *origin = super::resolve_env_in_string(origin)?;
    }
    for value in
        [&mut config.attestation_verification_url, &mut config.attestation_expected_package_name].into_iter().flatten()
    {
        *value = super::resolve_env_in_string(value)?;
    }
    for value in config.attestation_expected_package_names.values_mut() {
        *value = super::resolve_env_in_string(value)?;
    }
    for list in [
        &mut config.mtls_trusted_proxies,
        &mut config.mtls_allowed_cert_sha256,
        &mut config.mtls_allowed_forwarder_identities,
    ] {
        for item in list {
            *item = super::resolve_env_in_string(item)?;
        }
    }
    Ok(())
}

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
    }
    if config.worker.replication.server_name.trim().is_empty() {
        config.worker.replication.server_name = canonical;
    }
}

/// 启动期非致命告警（审计 #19–#25、§六）：必须由 [`Config::log_env_overrides`]
/// 在 tracing subscriber 初始化之后调用，否则会被日志系统丢弃。
pub(crate) fn log_startup_advisories(config: &Config) {
    let canonical = config
        .server
        .server_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(config.server.name.as_str())
        .trim();
    if config.server.name.trim() != canonical {
        tracing::warn!(
            server_name = canonical,
            name = %config.server.name,
            "server.name differs from server.server_name; server.server_name is the authoritative Matrix local name"
        );
    }
    if config.federation.server_name != canonical {
        tracing::warn!(
            canonical,
            federation = %config.federation.server_name,
            "federation.server_name differs from server.server_name; both are accepted as local names"
        );
    }
    if config.worker.replication.server_name != canonical {
        tracing::warn!(
            canonical,
            replication = %config.worker.replication.server_name,
            "worker.replication.server_name differs from server.server_name"
        );
    }

    // 审计 #18：url_preview 开关曾有双源（media.url_preview_enabled 优先，legacy
    // experimental.msc4452_enabled 兜底）；两者不一致时明确告警。
    if let Some(enabled) = config.media.url_preview_enabled {
        if enabled != config.experimental.msc4452_enabled {
            tracing::warn!(
                media_url_preview_enabled = enabled,
                experimental_msc4452_enabled = config.experimental.msc4452_enabled,
                "media.url_preview_enabled overrides deprecated experimental.msc4452_enabled; remove the legacy key"
            );
        }
    }

    // 审计 #25：Prometheus 端点无鉴权对外暴露时告警。
    if config.prometheus.enabled && config.prometheus.public {
        tracing::warn!(
            port = config.prometheus.port,
            path = %config.prometheus.path,
            "prometheus.public is true: /metrics is exposed without authentication; set prometheus.public: false or protect the port at the reverse proxy/firewall"
        );
    }

    // 审计 #24：service_version 固定为构建版本，显式写成其它值时告警。
    if config.telemetry.service_version != env!("CARGO_PKG_VERSION") {
        tracing::warn!(
            configured = %config.telemetry.service_version,
            expected = env!("CARGO_PKG_VERSION"),
            "telemetry.service_version differs from the binary version; telemetry will report the configured value"
        );
    }

    // §六：matrix_rtc 的 livekit 凭据缺失 / advertise_msc4195_stable 无签发能力时告警。
    if config.matrix_rtc.advertise_msc4195_stable && !config.matrix_rtc.transports.iter().any(|t| t.can_issue_tokens())
    {
        tracing::warn!(
            "matrix_rtc.advertise_msc4195_stable is true but no matrix_rtc.transports entry has livekit_api_key + livekit_api_secret; clients will be told MSC4195 is available but no LiveKit token can be issued"
        );
    }
    for (index, transport) in config.matrix_rtc.transports.iter().enumerate() {
        if !transport.can_issue_tokens() {
            tracing::warn!(
                index,
                transport_type = %transport.transport_type,
                "matrix_rtc transport is advertised without livekit_api_key + livekit_api_secret; it will be announced but cannot issue LiveKit tokens"
            );
        }
    }

    let client_access = &config.client_access;
    if client_access.middleware_enabled()
        && client_access.attestation_verifier_mode == crate::config::client_access::AttestationVerifierMode::Development
    {
        tracing::warn!(
            "client_access attestation verifier is in DEVELOPMENT mode (contract stub without platform signature \
             verification){opt_in}; replace it with a production Play Integrity / App Attest / DeviceCheck verifier \
             before relying on attestation for real clients",
            opt_in = if client_access.allow_development_verifier {
                " and explicitly allowed via client_access.allow_development_verifier=true for local/testing"
            } else {
                ""
            }
        );
    }
    if client_access.middleware_enabled()
        && client_access.effective_mtls_mode() == crate::config::client_access::MtlsMode::Optional
    {
        tracing::info!(
            "client_access mTLS mode is optional: clients without a certificate are allowed, presented gateway \
             certificates are still verified; switch to required after client certificate rollout"
        );
    }
}

/// 列出所有生效的环境变量覆盖键（规范名 `SYNAPSE__<SECTION>__<FIELD>` 与遗留
/// 单下划线别名都算），返回形如 `server.enable_registration` 的点分键名。
///
/// 只返回键名，不返回值：覆盖项可能包含密钥，日志里不得出现明文。
pub(crate) fn env_override_keys<I>(vars: I) -> Vec<String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let vars: Vec<(String, String)> = vars.into_iter().collect();
    let mut keys: Vec<String> = vars
        .iter()
        .filter_map(|(name, _)| name.strip_prefix("SYNAPSE__"))
        .filter(|rest| !rest.is_empty())
        .map(|rest| rest.to_ascii_lowercase().replace("__", "."))
        .collect();
    keys.extend(single_underscore_env_aliases(vars).keys().map(|key| key.to_ascii_lowercase().replace("__", ".")));
    keys.sort();
    keys.dedup();
    keys
}

/// 审计 #12 / 规则 1：启动时把被环境变量覆盖的配置键统一打一条 WARN。
///
/// `SYNAPSE__*` 是显式临时覆盖通道，但存在第二份来源时必须可观测，避免
/// `homeserver.yaml` 与 `.env` 长期不一致却没人发现。
pub(crate) fn warn_on_env_overrides() {
    let vars =
        std::env::vars_os().filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)));
    let keys = env_override_keys(vars);
    if keys.is_empty() {
        return;
    }
    tracing::warn!(
        count = keys.len(),
        keys = %keys.join(", "),
        "configuration keys are overridden by environment variables (`SYNAPSE__<SECTION>__<FIELD>`); \
         homeserver.yaml values are ignored for these fields"
    );
}

impl Config {
    /// 审计 #12 / 配置原则 1：日志系统初始化后输出环境变量覆盖告警。
    ///
    /// 只列出被覆盖的键名（不打值），并额外提示注册开关的生效值，避免
    /// `homeserver.yaml` 与 `.env` 出现第二份来源却无人察觉。
    /// 同时输出阶段 D 的启动期 advisory（server_name 差异、url_preview 双源、
    /// prometheus.public、telemetry.service_version、matrix_rtc 凭据）。
    pub fn log_env_overrides(&self) {
        warn_on_env_overrides();
        warn_on_registration_env_override(self);
        log_startup_advisories(self);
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
