//! Configuration loading and environment variable resolution.
//!
//! Handles loading `Config` from file + environment, and resolving
//! `${ENV_VAR}` placeholders in config values.

use config::Config as ConfigBuilder;
use regex::Regex;
use std::collections::HashMap;
use std::path::PathBuf;

use super::{Config, SecretRef};

#[path = "loader_support.rs"]
pub(crate) mod loader_support;
use super::loader_mapping::{explain_upstream_only_section, reject_upstream_shapes};
use loader_support::{normalize_server_name, resolve_client_access_env, single_underscore_env_aliases};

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
        reject_upstream_shapes(&config_values)?;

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

        // 审计 #12：环境变量覆盖告警必须在 tracing subscriber 初始化之后输出
        // （`Config::load` 调用时日志系统尚未 setup，在这里 `tracing::warn!`
        // 会被直接丢弃）。故由调用方在初始化日志后调用 `log_env_overrides()`。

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
        self.server.registration_shared_secret = self
            .server
            .registration_shared_secret
            .take()
            .map(|v| resolve_optional_secret_or_env(&v).map_err(|e| format!("server.registration_shared_secret: {e}")))
            .transpose()?;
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
        self.security.admin_mfa_shared_secret = resolve_optional_secret_or_env(&self.security.admin_mfa_shared_secret)
            .map_err(|e| format!("security.admin_mfa_shared_secret: {e}"))?;

        self.search.elasticsearch_url = resolve_env_in_string(&self.search.elasticsearch_url)?;

        if self.smtp.enabled {
            self.smtp.host = resolve_env_in_string(&self.smtp.host)?;
            self.smtp.username = resolve_env_in_string(&self.smtp.username)?;
            self.smtp.from = resolve_env_in_string(&self.smtp.from)?;
        }

        // `auth_secrets.smtp_password` 是服务器侧口令来源：配置后覆盖 `smtp.password`，
        // 使主进程与邮件 worker 使用同一份解析后的口令（配置转储仍保持脱敏）。
        // 注意：homeserver.yaml 的 `smtp.password` 此时可以为空（由本段提供唯一口令），
        // 因此必须先解析本段，再决定是否回退解析 `smtp.password`；否则会在空值上提前报错。
        if let Some(smtp_password) = &self.auth_secrets.smtp_password {
            let value = smtp_password.resolve().map_err(|e| format!("auth_secrets.smtp_password: {e}"))?;
            if value.is_empty() {
                return Err("auth_secrets.smtp_password must not be empty".to_string());
            }
            self.smtp.password = value;
        } else if self.smtp.enabled {
            self.smtp.password =
                resolve_secret_or_env(&self.smtp.password).map_err(|e| format!("smtp.password: {e}"))?;
        }

        self.admin_registration.shared_secret = resolve_optional_secret_or_env(&self.admin_registration.shared_secret)
            .map_err(|e| format!("admin_registration.shared_secret: {e}"))?;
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

        // matrix_rtc：**无条件**插值（不跟随 is_enabled），实现见 `MatrixRtcConfig::resolve_env`。
        self.matrix_rtc.resolve_env()?;

        if self.voip.is_enabled() {
            self.voip.turn_shared_secret = self
                .voip
                .turn_shared_secret
                .take()
                .map(|v| resolve_secret_or_env(&v).map_err(|e| format!("voip.turn_shared_secret: {e}")))
                .transpose()?;
            if self.voip.turn_shared_secret.is_none() {
                if let Some(path) = self.voip.turn_shared_secret_path.take() {
                    let path = resolve_env_in_string(&path)?;
                    let value = std::fs::read_to_string(&path)
                        .map_err(|e| format!("voip.turn_shared_secret_path {path}: {e}"))?;
                    let value = value.trim_end_matches(['\r', '\n']).to_string();
                    if value.is_empty() {
                        return Err(format!("voip.turn_shared_secret_path {path} is empty"));
                    }
                    self.voip.turn_shared_secret = Some(value);
                }
            }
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

        // 审计 #22：`rate_limit.trusted_proxies` 支持 `${SYNAPSE_NETWORK_SUBNET:-...}`，
        // 与 YAML/compose 子网共用同一个环境变量（单一事实来源）。
        for proxy in &mut self.rate_limit.trusted_proxies {
            *proxy = resolve_env_in_string(proxy)?;
        }

        // B-08/B-09：client_access 的 URL、包名、Origin 与代理/证书白名单解析 env 占位符。
        resolve_client_access_env(&mut self.client_access)?;

        // server_name 单一真相源：归一化三处 `server_name`（见 loader_support 模块）。
        normalize_server_name(self);

        Ok(())
    }
}

/// Resolve `${ENV_VAR}` placeholders in a string value.
///
/// Supports four syntaxes:
/// - `${VAR}` — replace with env var value, or empty string if unset
/// - `${VAR:-default}` — use default if env var is unset
/// - `${VAR:=assign}` — use default if env var is unset (deprecated, warns)
/// - `${VAR:?error}` — error if env var is unset
pub(crate) fn resolve_env_in_string(value: &str) -> Result<String, String> {
    resolve_env_in_string_with(value, &|var| std::env::var(var))
}

/// 允许未启用功能保留空值的敏感字段：空值原样返回，非空时按 `resolve_secret_or_env`
/// 执行占位符/空值/长度 fail-closed 校验。
pub(crate) fn resolve_optional_secret_or_env(value: &str) -> Result<String, String> {
    if value.trim().is_empty() {
        return Ok(value.to_string());
    }
    resolve_secret_or_env(value)
}

/// 解析敏感配置值：先展开 `${ENV}`，再按统一 SecretRef 规则解析
/// `env:` / `file:` / `kms:` / `hsm:` 引用；普通明文（仅本地兼容）原样返回。
pub(crate) fn resolve_secret_or_env(value: &str) -> Result<String, String> {
    let expanded = resolve_env_in_string(value)?;
    let trimmed = expanded.trim();
    let is_ref = ["env:", "file:", "kms:", "hsm:"].iter().any(|prefix| trimmed.starts_with(prefix));
    let resolved = if is_ref { SecretRef::from(trimmed).resolve()? } else { expanded };
    let resolved_trimmed = resolved.trim();
    if resolved_trimmed.is_empty() {
        return Err("resolved secret is empty".to_string());
    }
    if resolved_trimmed.starts_with("__REQUIRED_")
        || resolved_trimmed.starts_with("__PROVISIONED_")
        || resolved_trimmed.contains("CHANGE_ME")
    {
        return Err("resolved secret is still a placeholder".to_string());
    }
    Ok(resolved)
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
mod tests;
