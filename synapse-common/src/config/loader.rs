//! Configuration loading and environment variable resolution.
//!
//! Handles loading `Config` from file + environment, and resolving
//! `${ENV_VAR}` placeholders in config values.

use config::Config as ConfigBuilder;
use regex::Regex;
use std::collections::HashMap;
use std::path::PathBuf;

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
fn single_underscore_env_aliases<I>(vars: I) -> HashMap<String, String>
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

/// Assemble the file + environment sources shared by [`Config::load`] and its tests.
///
/// The legacy alias source is added **before** the canonical one so
/// `SYNAPSE__REDIS__HOST` always wins over `SYNAPSE_REDIS__HOST` when both are set.
fn builder_with_env_sources(
    file_source: impl config::Source + Send + Sync + 'static,
) -> config::builder::ConfigBuilder<config::builder::DefaultState> {
    let mut builder = ConfigBuilder::builder().add_source(file_source);

    let aliases: HashMap<String, String> = single_underscore_env_aliases(
        std::env::vars_os().filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?))),
    );
    if !aliases.is_empty() {
        tracing::debug!(
            count = aliases.len(),
            "applying legacy single-underscore environment overrides (SYNAPSE_<SECTION>__<KEY>)"
        );
        builder = builder.add_source(config::Environment::default().separator("__").source(Some(aliases)));
    }

    builder.add_source(config::Environment::with_prefix("SYNAPSE").separator("__"))
}

impl Config {
    /// Load configuration from file (`SYNAPSE_CONFIG_PATH`) and environment overrides.
    pub fn load() -> Result<Self, Box<dyn std::error::Error>> {
        let config_path = std::env::var("SYNAPSE_CONFIG_PATH").unwrap_or_else(|_| "./homeserver.yaml".to_string());

        tracing::info!("Loading configuration from: {}", config_path);

        let config = builder_with_env_sources(config::File::with_name(&config_path)).build()?;

        let mut config_values: Self = match config.clone().try_deserialize() {
            Ok(values) => values,
            Err(err) => return Err(explain_upstream_only_section(&config, err)),
        };

        tracing::info!("Configuration loaded, resolving environment variables...");
        tracing::debug!(
            "Before resolution - federation.signing_key: [REDACTED] ({} chars)",
            config_values.federation.signing_key.as_ref().map_or(0, |k| k.len())
        );
        tracing::debug!(
            "Before resolution - security.secret: [REDACTED] ({} chars)",
            config_values.security.secret.len()
        );

        config_values.resolve_env_variables().map_err(|e| format!("Failed to resolve environment variables: {e}"))?;

        // INF-03: development builds may auto-generate an ephemeral CSRF secret
        // (with a WARN); production builds leave it unset so `validate` fails startup.
        config_values.security.finalize_csrf_secret();

        config_values.validate().map_err(|e| format!("Configuration validation failed: {e}"))?;

        tracing::info!("Environment variables resolved successfully");
        tracing::debug!(
            "After resolution - federation.signing_key: [REDACTED] ({} chars)",
            config_values.federation.signing_key.as_ref().map_or(0, |k| k.len())
        );
        tracing::debug!(
            "After resolution - security.secret: [REDACTED] ({} chars)",
            config_values.security.secret.len()
        );

        Ok(config_values)
    }

    /// Resolve `${ENV_VAR}`, `${ENV_VAR:-default}`, `${ENV_VAR:=assign}`,
    /// and `${ENV_VAR:?error}` placeholders in all config fields.
    pub fn resolve_env_variables(&mut self) -> Result<(), String> {
        self.server.name = resolve_env_in_string(&self.server.name)?;
        self.server.host = resolve_env_in_string(&self.server.host)?;
        self.server.public_baseurl =
            self.server.public_baseurl.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.server.signing_key_path =
            self.server.signing_key_path.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.server.macaroon_secret_key =
            self.server.macaroon_secret_key.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.server.server_name = self.server.server_name.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.server.registration_shared_secret =
            self.server.registration_shared_secret.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.server.admin_contact = self.server.admin_contact.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.server.web_client_location =
            self.server.web_client_location.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.server.map_style_url = self.server.map_style_url.take().map(|v| resolve_env_in_string(&v)).transpose()?;

        self.database.host = resolve_env_in_string(&self.database.host)?;
        self.database.username = resolve_env_in_string(&self.database.username)?;
        self.database.password = resolve_env_in_string(&self.database.password)?;
        self.database.name = resolve_env_in_string(&self.database.name)?;

        self.redis.host = resolve_env_in_string(&self.redis.host)?;
        // `username` 与 `password` 走同一条插值路径：两者的取值约束是绑定的
        // （username 必须配 password，见 `Config::validate`），只解析其一会让
        // 运维只能把用户名写死在配置文件里。
        self.redis.username = self.redis.username.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.redis.password = self.redis.password.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.redis.key_prefix = resolve_env_in_string(&self.redis.key_prefix)?;

        self.logging.level = resolve_env_in_string(&self.logging.level)?;
        self.logging.format = resolve_env_in_string(&self.logging.format)?;
        self.logging.log_file = self.logging.log_file.take().map(|v| resolve_env_in_string(&v)).transpose()?;

        self.federation.server_name = resolve_env_in_string(&self.federation.server_name)?;
        self.federation.signing_key =
            self.federation.signing_key.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.federation.key_id = self.federation.key_id.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        self.federation.signing_key_master_key =
            self.federation.signing_key_master_key.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        if self.federation.signing_key_master_key.as_deref().is_some_and(|key| key.trim().is_empty()) {
            // `${FEDERATION_MASTER_KEY:-}` with the variable unset resolves to the
            // **empty string**, not to "absent". Left as `Some("")` it takes the
            // *encrypt* branch in `KeyRotationManager::resolve_stored_secret_key`
            // with an empty HKDF input — i.e. the federation signing key is written
            // with an `enc:` prefix under a key that contains no secret at all,
            // while the fail-closed "no master key configured" path is skipped.
            // Normalise at this single boundary where config text becomes typed
            // config, so the rest of the code only ever sees `Some(real key)`/`None`.
            tracing::info!(
                "federation.signing_key_master_key resolved to an empty value — treating it as not configured"
            );
            self.federation.signing_key_master_key = None;
        }
        self.federation.ca_file = self
            .federation
            .ca_file
            .take()
            .map(|v| resolve_env_in_string(&v.to_string_lossy()).map(PathBuf::from))
            .transpose()?;
        self.federation.client_ca_file = self
            .federation
            .client_ca_file
            .take()
            .map(|v| resolve_env_in_string(&v.to_string_lossy()).map(PathBuf::from))
            .transpose()?;

        for server in &mut self.federation.trusted_key_servers {
            server.server_name = resolve_env_in_string(&server.server_name)?;
        }

        self.security.secret = resolve_env_in_string(&self.security.secret)?;
        self.security.admin_mfa_shared_secret = resolve_env_in_string(&self.security.admin_mfa_shared_secret)?;

        self.search.elasticsearch_url = resolve_env_in_string(&self.search.elasticsearch_url)?;

        if self.smtp.enabled {
            self.smtp.host = resolve_env_in_string(&self.smtp.host)?;
            self.smtp.username = resolve_env_in_string(&self.smtp.username)?;
            self.smtp.password = resolve_env_in_string(&self.smtp.password)?;
            self.smtp.from = resolve_env_in_string(&self.smtp.from)?;
        }

        if self.oidc.enabled {
            self.oidc.issuer = resolve_env_in_string(&self.oidc.issuer)?;
            self.oidc.client_id = resolve_env_in_string(&self.oidc.client_id)?;
            self.oidc.client_secret = self.oidc.client_secret.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        }

        if self.saml.enabled {
            self.saml.metadata_url = self.saml.metadata_url.take().map(|v| resolve_env_in_string(&v)).transpose()?;
            self.saml.sp_entity_id = resolve_env_in_string(&self.saml.sp_entity_id)?;
        }

        self.admin_registration.shared_secret = resolve_env_in_string(&self.admin_registration.shared_secret)?;
        self.admin_registration.ip_whitelist = self
            .admin_registration
            .ip_whitelist
            .iter()
            .map(|value| resolve_env_in_string(value))
            .collect::<Result<Vec<_>, _>>()?;
        self.admin_registration.approval_tokens = self
            .admin_registration
            .approval_tokens
            .iter()
            .map(|value| resolve_env_in_string(value))
            .collect::<Result<Vec<_>, _>>()?;

        // matrix_rtc：**无条件**插值（不跟随 is_enabled）。
        // 与 `voip` 的写法有意不同：voip 只在 is_enabled 时插值，于是「只填了
        // turn_shared_secret 却忘了 turn_uris」这类半配置不会被解析，错误会在
        // 运行期才暴露。matrix_rtc 的字段全是可选字符串，无条件解析的成本可忽略，
        // 且能让 5.2.7.0 的解耦路径（只配 livekit、不配 voip）正常工作。
        for t in &mut self.matrix_rtc.transports {
            t.url = resolve_env_in_string(&t.url)?;
            if let Some(v) = t.livekit_service_url.take() {
                t.livekit_service_url = Some(resolve_env_in_string(&v)?);
            }
            if let Some(v) = t.livekit_api_key.take() {
                t.livekit_api_key = Some(resolve_env_in_string(&v)?);
            }
            if let Some(v) = t.livekit_api_secret.take() {
                t.livekit_api_secret = Some(resolve_env_in_string(&v)?);
            }
            if let Some(v) = t.livekit_api_url.take() {
                t.livekit_api_url = Some(resolve_env_in_string(&v)?);
            }
        }

        if self.voip.is_enabled() {
            self.voip.turn_shared_secret =
                self.voip.turn_shared_secret.take().map(|v| resolve_env_in_string(&v)).transpose()?;
            // `turn_uris` / `stun_uris` 里的主机名由部署环境决定（本机 127.0.0.1 只对宿主机
            // 有效，局域网设备必须拿到宿主机的 LAN IP），因此同样支持 `${TURN_HOST}` 插值。
            for uri in &mut self.voip.turn_uris {
                *uri = resolve_env_in_string(uri)?;
            }
            for uri in &mut self.voip.stun_uris {
                *uri = resolve_env_in_string(uri)?;
            }
        }

        if self.push.is_enabled() {
            self.push.push_gateway_url =
                self.push.push_gateway_url.take().map(|v| resolve_env_in_string(&v)).transpose()?;
        }

        self.worker.instance_name = resolve_env_in_string(&self.worker.instance_name)?;
        for instance in self.worker.instance_map.values_mut() {
            instance.host = resolve_env_in_string(&instance.host)?;
        }
        // `worker.stream_writers` 的每个元素也走同一条插值路径：`docker/config/homeserver.yaml`
        // 把 `events` / `device_lists` 写成 `${WORKER_EVENT_WRITER:-master}`，让同一份配置
        // 既服务单进程部署（不设变量 ⇒ `master` = 默认值 ⇒ 拓扑校验零告警），也服务
        // `docker-compose.workers.yml`（设为 `event_persister` ⇒ 声明与真实拓扑一致）。
        // 不解析就会把整个字面量当实例名，拓扑校验会报 unknown instance。
        for writers in [
            &mut self.worker.stream_writers.events,
            &mut self.worker.stream_writers.typing,
            &mut self.worker.stream_writers.to_device,
            &mut self.worker.stream_writers.account_data,
            &mut self.worker.stream_writers.receipts,
            &mut self.worker.stream_writers.presence,
            &mut self.worker.stream_writers.push_rules,
            &mut self.worker.stream_writers.device_lists,
        ] {
            for writer in writers.iter_mut() {
                *writer = resolve_env_in_string(writer)?;
            }
        }
        self.worker.replication.server_name = resolve_env_in_string(&self.worker.replication.server_name)?;
        self.worker.replication.http.host = resolve_env_in_string(&self.worker.replication.http.host)?;
        self.worker.replication.http.secret =
            self.worker.replication.http.secret.take().map(|value| resolve_env_in_string(&value)).transpose()?;
        self.worker.replication.http.secret_path =
            self.worker.replication.http.secret_path.take().map(|value| resolve_env_in_string(&value)).transpose()?;

        Ok(())
    }
}

/// Turn a `deny_unknown_fields` failure into actionable advice when the file
/// contains a section that exists upstream but is deliberately not modelled here
/// (P2-1).
///
/// Copying an upstream `homeserver.yaml` used to fail with a bare
/// `unknown field 'listeners'`, which reads like a typo. These sections are
/// intentional omissions, so the error names the replacement instead; anything
/// else keeps the original serde message as the fallback.
pub(super) fn explain_upstream_only_section(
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

/// Resolve `${ENV_VAR}` placeholders in a string value.
///
/// Supports four syntaxes:
/// - `${VAR}` — replace with env var value, or empty string if unset
/// - `${VAR:-default}` — use default if env var is unset
/// - `${VAR:=assign}` — use default if env var is unset (deprecated, warns)
/// - `${VAR:?error}` — error if env var is unset
fn resolve_env_in_string(value: &str) -> Result<String, String> {
    resolve_env_in_string_with(value, &|var| std::env::var(var))
}

#[allow(
    clippy::expect_used,
    reason = "the regex literal is static and its capture groups 0/1 always exist for a match"
)]
pub(crate) fn resolve_env_in_string_with<F>(value: &str, lookup: &F) -> Result<String, String>
where
    F: Fn(&str) -> Result<String, std::env::VarError>,
{
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\$\{([^}]+)\}").expect("static regex is valid"));
    let mut result = value.to_string();

    for cap in re.captures_iter(value) {
        let full_match = cap.get(0).expect("capture group 0 always exists in captures_iter").as_str();
        let inner = cap.get(1).expect("capture group 1 always exists for this regex").as_str();

        let replacement = if inner.contains(":-") {
            let parts: Vec<&str> = inner.splitn(2, ":-").collect();
            let var_name = parts[0];
            let default_value = parts[1];

            let resolved = lookup(var_name).unwrap_or_else(|_| default_value.to_string());
            tracing::debug!("Resolved env var {} (with default): {} -> {}", var_name, full_match, resolved);
            resolved
        } else if inner.contains(":=") {
            let parts: Vec<&str> = inner.splitn(2, ":=").collect();
            let var_name = parts[0];
            let default_value = parts[1];

            let val = lookup(var_name).unwrap_or_else(|_| default_value.to_string());
            tracing::warn!(
                "Config uses ':=' (assign) syntax for env var {} - this is a security risk and will be removed in a future version. Use ':-' (default) instead.",
                var_name
            );
            val
        } else if inner.contains(":?") {
            let parts: Vec<&str> = inner.splitn(2, ":?").collect();
            let var_name = parts[0];
            let error_msg = parts[1];

            let val = match lookup(var_name) {
                Ok(v) => v,
                Err(_) => {
                    return Err(format!("Environment variable {var_name} is required: {error_msg}"));
                }
            };
            tracing::debug!("Resolved required env var {}: {} -> {}", var_name, full_match, val);
            val
        } else {
            let resolved = lookup(inner).unwrap_or_else(|_| "".to_string());
            tracing::debug!("Resolved env var {}: {} -> {}", inner, full_match, resolved);
            resolved
        };

        result = result.replace(full_match, &replacement);
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{builder_with_env_sources, resolve_env_in_string_with, single_underscore_env_aliases};
    use std::collections::HashMap;
    use std::env::VarError;

    fn lookup_from<'a>(map: &'a HashMap<&str, &str>) -> impl Fn(&str) -> Result<String, VarError> + 'a {
        |var: &str| map.get(var).map(|v| v.to_string()).ok_or(VarError::NotPresent)
    }

    // ── 环境变量**覆盖**的拼写（INF-10）────────────────────────────

    /// README 曾写 `SYNAPSE_REDIS__HOST`（`SYNAPSE` 后**单**下划线），而
    /// `config::Environment` 只认 `SYNAPSE__REDIS__HOST`（**双**下划线）。
    ///
    /// INF-10 的处理：保留双下划线为规范写法，同时把单下划线形式当作别名
    /// （见 [`single_underscore_env_aliases`]），两者都生效；同时设置时规范写法优先。
    /// 本用例断言真实装配路径（[`builder_with_env_sources`]），不反序列化整份
    /// `Config`，避免被无关字段的必填性干扰。
    #[test]
    fn env_override_accepts_both_separators_after_the_prefix() {
        let yaml = "redis:\n  host: from-file\n  port: 6379\n";
        let build = || {
            builder_with_env_sources(config::File::from_str(yaml, config::FileFormat::Yaml))
                .build()
                .expect("config build")
        };

        // 场景 A：双下划线（规范写法）—— 必须生效。
        crate::config::test_env::set("SYNAPSE__REDIS__HOST", "double-underscore");
        assert_eq!(
            build().get_string("redis.host").expect("redis.host"),
            "double-underscore",
            "`SYNAPSE__REDIS__HOST` 必须能覆盖配置文件里的 redis.host"
        );
        crate::config::test_env::remove("SYNAPSE__REDIS__HOST");

        // 场景 B：单下划线（README 的旧写法）—— 作为别名生效。
        crate::config::test_env::set("SYNAPSE_REDIS__HOST", "single-underscore");
        assert_eq!(
            build().get_string("redis.host").expect("redis.host"),
            "single-underscore",
            "`SYNAPSE_REDIS__HOST`（前缀后单下划线）必须作为别名生效"
        );
        crate::config::test_env::remove("SYNAPSE_REDIS__HOST");

        // 场景 C：两者同时设置 —— 规范写法优先。
        crate::config::test_env::set("SYNAPSE_REDIS__HOST", "single-underscore");
        crate::config::test_env::set("SYNAPSE__REDIS__HOST", "double-underscore");
        assert_eq!(
            build().get_string("redis.host").expect("redis.host"),
            "double-underscore",
            "同时设置时 `SYNAPSE__REDIS__HOST` 必须覆盖别名"
        );
        crate::config::test_env::remove("SYNAPSE__REDIS__HOST");
        crate::config::test_env::remove("SYNAPSE_REDIS__HOST");
    }

    /// 运行时开关（`SYNAPSE_` 后单下划线、**没有** `__` 分隔层级）不能被当成
    /// 配置别名 —— 否则 `Config` 的 `deny_unknown_fields` 会让启动失败。
    #[test]
    fn single_underscore_aliases_ignore_runtime_switches() {
        let vars = vec![
            ("SYNAPSE_CONFIG_PATH".to_string(), "./homeserver.yaml".to_string()),
            ("SYNAPSE_WORKER_ID".to_string(), "worker-1".to_string()),
            ("SYNAPSE_SKIP_DB_INIT".to_string(), "1".to_string()),
        ];
        assert!(single_underscore_env_aliases(vars).is_empty());
    }

    /// 只有 `__` 嵌套 + 已知顶层 section 才被别名化；未知 section 与非 Unicode
    /// 之外的杂项一律忽略，避免把拼错的名字变成启动期错误。
    #[test]
    fn single_underscore_aliases_only_map_known_sections() {
        let vars = vec![
            ("SYNAPSE_REDIS__HOST".to_string(), "legacy".to_string()),
            ("SYNAPSE_ADMIN_REGISTRATION__SHARED_SECRET".to_string(), "s3cret".to_string()),
            ("SYNAPSE_FOO__BAR".to_string(), "ignored".to_string()),
            ("SYNAPSE_REDIS___HOST".to_string(), "malformed".to_string()),
            ("SYNAPSE_REDIS__PASSWORD".to_string(), String::new()),
        ];
        let aliases = single_underscore_env_aliases(vars);

        assert_eq!(aliases.get("REDIS__HOST").map(String::as_str), Some("legacy"));
        assert_eq!(aliases.get("ADMIN_REGISTRATION__SHARED_SECRET").map(String::as_str), Some("s3cret"));
        assert!(!aliases.contains_key("FOO__BAR"), "未知顶层 section 不能被别名化");
        assert!(!aliases.contains_key("REDIS___HOST"), "畸形分隔符（三下划线）必须忽略");
        assert!(!aliases.contains_key("REDIS__PASSWORD"), "空值不能覆盖配置文件");
    }

    // ── C9: 部署侧用 env 覆盖 bool（管理员 MFA）──────────────────────

    /// C9 的支点：`security.admin_mfa_required` 是 **bool**，`homeserver.yaml`
    /// 的 `${VAR}` 插值只作用于 String 字段，无法用它开启 MFA。部署侧只能靠
    /// `SYNAPSE__SECURITY__ADMIN_MFA_REQUIRED=true` 覆盖 —— 依赖 config crate
    /// 把环境变量里的字符串 "true" 强制转成 bool。钉死这条行为，否则 config
    /// 升级后可能静默失效，管理员 MFA 会在无人察觉的情况下被关掉。
    #[test]
    fn env_override_coerces_string_to_bool_for_admin_mfa() {
        let yaml = "security:\n  admin_mfa_required: false\n";
        let build = || {
            config::Config::builder()
                .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
                .add_source(config::Environment::with_prefix("SYNAPSE").separator("__"))
                .build()
                .expect("config build")
        };

        crate::config::test_env::set("SYNAPSE__SECURITY__ADMIN_MFA_REQUIRED", "true");
        assert!(
            build().get_bool("security.admin_mfa_required").expect("admin_mfa_required"),
            "`SYNAPSE__SECURITY__ADMIN_MFA_REQUIRED=true` 必须把字符串强制转成 bool true"
        );
        crate::config::test_env::remove("SYNAPSE__SECURITY__ADMIN_MFA_REQUIRED");
    }

    // ── 登录锁定豁免名单是列表：env 覆盖**不可用**（实测）────────────

    /// 实测：`security.login_lockout_ip_allowlist`（`Vec<String>`）**无法**用
    /// `SYNAPSE__…` 环境变量覆盖。三种格式均失败（config crate 0.14）：
    /// 逗号分隔 / JSON 数组 / 带下标（`…_ALLOWLIST__0`）—— 前两者报
    /// `expected an array`，带下标则退化成 map 仍报 `expected an array`。
    ///
    /// 钉死该事实是为了**防止**运维手册写出「用 `SYNAPSE__SECURITY__..._ALLOWLIST`
    /// 开豁免」这种看似合理、实则静默不生效的指引。结论：只能写在 `homeserver.yaml`。
    #[test]
    fn list_valued_security_field_cannot_be_overridden_by_env() {
        let yaml = "security:\n  login_lockout_ip_allowlist: []\n";
        let build = || {
            config::Config::builder()
                .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
                .add_source(config::Environment::with_prefix("SYNAPSE").separator("__"))
                .build()
                .expect("config build")
        };
        for (label, value) in [("comma", "127.0.0.1,10.0.0.0/8"), ("json", "[\"127.0.0.1\"]")] {
            crate::config::test_env::set("SYNAPSE__SECURITY__LOGIN_LOCKOUT_IP_ALLOWLIST", value);
            assert!(
                build().get_array("security.login_lockout_ip_allowlist").is_err(),
                "格式 `{label}` 若开始生效，说明 config crate 行为变了 —— 应更新用例与文档"
            );
            crate::config::test_env::remove("SYNAPSE__SECURITY__LOGIN_LOCKOUT_IP_ALLOWLIST");
        }
        // 对照：YAML 列表是唯一可行通道，必须真的解析成两项。
        let parsed: crate::config::security::SecurityConfig = serde_norway::from_str(
            "secret: s\nexpiry_time: 1\nrefresh_token_expiry: 2\n\
             login_lockout_ip_allowlist:\n  - 127.0.0.1\n  - 10.0.0.0/8\n",
        )
        .expect("yaml list must deserialize");
        assert_eq!(parsed.login_lockout_ip_allowlist.len(), 2, "YAML 才是该字段的官方通道");
    }

    // ── ${VAR} simple substitution ─────────────────────────────────

    #[test]
    fn resolves_env_var() {
        let vars = HashMap::from([("HOST", "localhost")]);
        let result = resolve_env_in_string_with("${HOST}:8080", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "localhost:8080");
    }

    #[test]
    fn unresolved_var_becomes_empty() {
        let vars = HashMap::new();
        let result = resolve_env_in_string_with("host=${MISSING}", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "host=");
    }

    #[test]
    fn no_placeholders_returns_unchanged() {
        let vars = HashMap::new();
        let result = resolve_env_in_string_with("plain text", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "plain text");
    }

    #[test]
    fn resolves_multiple_vars() {
        let vars = HashMap::from([("HOST", "example.com"), ("PORT", "443")]);
        let result = resolve_env_in_string_with("https://${HOST}:${PORT}", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "https://example.com:443");
    }

    // ── ${VAR:-default} syntax ─────────────────────────────────────

    #[test]
    fn default_syntax_uses_var_when_set() {
        let vars = HashMap::from([("HOST", "prod.example.com")]);
        let result = resolve_env_in_string_with("${HOST:-localhost}", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "prod.example.com");
    }

    #[test]
    fn default_syntax_falls_back_to_default() {
        let vars = HashMap::new();
        let result = resolve_env_in_string_with("${HOST:-localhost}", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "localhost");
    }

    #[test]
    fn default_syntax_with_empty_default() {
        let vars = HashMap::new();
        let result = resolve_env_in_string_with("${HOST:-}", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "");
    }

    // ── ${VAR:=assign} syntax ──────────────────────────────────────

    #[test]
    fn assign_syntax_uses_var_when_set() {
        let vars = HashMap::from([("TOKEN", "secret123")]);
        let result = resolve_env_in_string_with("${TOKEN:=fallback}", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "secret123");
    }

    #[test]
    fn assign_syntax_falls_back_to_default() {
        let vars = HashMap::new();
        let result = resolve_env_in_string_with("${TOKEN:=fallback}", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "fallback");
    }

    // ── ${VAR:?error} syntax ───────────────────────────────────────

    #[test]
    fn required_syntax_returns_value_when_set() {
        let vars = HashMap::from([("SECRET", "key123")]);
        let result = resolve_env_in_string_with("${SECRET:?Must set SECRET}", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "key123");
    }

    #[test]
    fn required_syntax_errors_when_unset() {
        let vars = HashMap::new();
        let err = resolve_env_in_string_with("${SECRET:?Must set SECRET}", &lookup_from(&vars)).unwrap_err();
        assert!(err.contains("SECRET is required"));
        assert!(err.contains("Must set SECRET"));
    }

    // ── Edge cases ─────────────────────────────────────────────────

    #[test]
    fn empty_string_input() {
        let vars = HashMap::new();
        let result = resolve_env_in_string_with("", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "");
    }

    #[test]
    fn adjacent_placeholders() {
        let vars = HashMap::from([("A", "hello"), ("B", "world")]);
        let result = resolve_env_in_string_with("${A}${B}", &lookup_from(&vars)).unwrap();
        assert_eq!(result, "helloworld");
    }

    #[test]
    fn nested_braces_in_default_value() {
        let vars = HashMap::new();
        let result = resolve_env_in_string_with("${VAR:-default{with}braces}", &lookup_from(&vars)).unwrap();
        // Regex \$\{([^}]+)\} stops at the first }, so it captures
        // "VAR:-default{with" and "braces}" remains as literal text.
        assert_eq!(result, "default{withbraces}");
    }
}
