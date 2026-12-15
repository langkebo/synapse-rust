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
    "password_config",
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

    // 审计 #11 / 规则 3：本仓保留 `server:` 嵌套形状（不搞双轨 schema），把上游
    // 根级键给出定向错误 + 目标位置映射，而不是裸 `unknown field`。
    const MAP: &str = "See docs/synapse-rust/CONFIG_MAPPING.md for the full upstream -> synapse-rust mapping.";

    let root = root_table(config);

    // 审计 #10：上游 reCAPTCHA 键本仓未实现，先于通用根键映射给出替代方案。
    for key in ["recaptcha_public_key", "recaptcha_private_key", "recaptcha_siteverify_api"] {
        if root.contains_key(key) {
            return Box::new(config::ConfigError::Message(format!(
                "Upstream root key `{key}:` (reCAPTCHA) is not supported by synapse-rust. \
                 synapse-rust uses its own captcha service (`POST /_matrix/client/v3/register/captcha/send` \
                 and `/verify`), enabled with `server.enable_registration_captcha: true` (requires \
                 `smtp.enabled` or `sms.enabled` to deliver codes). For no verification use \
                 `server.enable_registration_without_verification: true`; for invitation-only use \
                 `server.registration_requires_token: true`. {MAP}"
            )));
        }
    }

    // 审计 #10：上游根级 `enable_registration_captcha` 在本仓位于 `server:` 下，
    // 且语义是自有 captcha_service 而非 reCAPTCHA。
    if root.contains_key("enable_registration_captcha") {
        return Box::new(config::ConfigError::Message(format!(
            "Upstream root key `enable_registration_captcha:` is not valid at the top level in \
             synapse-rust. Move it to `server.enable_registration_captcha` (note: synapse-rust uses its \
             own captcha service, not reCAPTCHA: codes are delivered via `smtp.enabled`/`sms.enabled`). {MAP}"
        )));
    }

    // 审计 #13：上游 `form_secret`（CSRF 表单签名）对应本仓 `security.csrf_secret`。
    if root.contains_key("form_secret") {
        return Box::new(config::ConfigError::Message(format!(
            "Upstream root key `form_secret:` is not valid at the top level in synapse-rust. \
             Set `security.csrf_secret` instead (upstream `macaroon_secret_key` -> \
             `server.macaroon_secret_key`, `registration_shared_secret` -> \
             `server.registration_shared_secret`). {MAP}"
        )));
    }

    // 审计 #9：上游 `trusted_third_party_id_servers` 对应本仓 `identity.trusted_servers`。
    if root.contains_key("trusted_third_party_id_servers") {
        return Box::new(config::ConfigError::Message(format!(
            "Upstream root key `trusted_third_party_id_servers:` is not valid at the top level in \
             synapse-rust. Move the list to `identity.trusted_servers`. {MAP}"
        )));
    }

    // 审计 #11：上游根级键 -> 本仓 `server:` 嵌套键（形状保持数组/标量不变）。
    const ROOT_KEY_REMAP: &[(&str, &str)] = &[
        ("enable_registration", "server.enable_registration"),
        ("enable_registration_without_verification", "server.enable_registration_without_verification"),
        ("registration_requires_token", "server.registration_requires_token"),
        ("registrations_require_3pid", "server.registrations_require_3pid"),
        ("enable_3pid_changes", "server.enable_3pid_changes"),
        ("registration_shared_secret", "server.registration_shared_secret"),
        ("server_name", "server.server_name"),
        ("public_baseurl", "server.public_baseurl"),
        ("macaroon_secret_key", "server.macaroon_secret_key"),
        ("signing_key_path", "server.signing_key_path"),
        ("max_upload_size", "server.max_upload_size"),
        ("media_store_path", "server.media_path"),
        ("admin_contact", "server.admin_contact"),
        ("web_client_location", "server.web_client_location"),
        ("map_style_url", "server.map_style_url"),
        ("serve_server_wellknown", "server.serve_server_wellknown"),
        ("allow_guest_registration", "server.allow_guest_registration"),
        ("inhibit_user_in_use_error", "server.inhibit_user_in_use_error"),
        ("request_token_inhibit_3pid_errors", "server.request_token_inhibit_3pid_errors"),
        ("expire_access_token", "server.expire_access_token"),
        ("expire_access_token_lifetime", "server.expire_access_token_lifetime"),
        ("auto_join_rooms", "server.auto_join_rooms"),
        ("autocreate_auto_join_rooms", "server.autocreate_auto_join_rooms"),
        ("presence_enabled", "server.presence_enabled"),
        ("app_service_config_files", "server.app_service_config_files"),
        ("allow_public_rooms_without_auth", "server.allow_public_rooms_without_auth"),
        ("allow_public_rooms_over_federation", "server.allow_public_rooms_over_federation"),
        ("encryption_enabled_by_default_for_room_type", "server.encryption_enabled_by_default_for_room_type"),
    ];
    for (key, target) in ROOT_KEY_REMAP {
        if root.contains_key(*key) {
            return Box::new(config::ConfigError::Message(format!(
                "Upstream root key `{key}:` is not valid at the top level in synapse-rust. \
                 Move it to `{target}` (keeping the same value shape). {MAP}"
            )));
        }
    }

    // 审计 #12 / 规则 1：bool/int/float 字段无法用 `${VAR}` 插值（YAML 解析后是字符串，
    // serde 报 invalid type/digit），直接给出可执行的替代写法。
    let message = err.to_string();
    if message.contains("${") && message.contains("invalid") {
        return Box::new(config::ConfigError::Message(format!(
            "Configuration error: {message}. Hint: boolean/integer fields cannot use `${{VAR}}` \
             interpolation in YAML. Write a literal value, or override the field with an environment \
             variable `SYNAPSE__<SECTION>__<FIELD>` (e.g. `SYNAPSE__SERVER__ENABLE_REGISTRATION=true`); \
             startup logs a WARN listing every environment-overridden key. {MAP}"
        )));
    }

    Box::new(err)
}

/// 把已构建的配置源反序列化成 JSON 根表，用于探测上游根级键是否存在。
fn root_table(config: &ConfigBuilder) -> serde_json::Map<String, serde_json::Value> {
    config
        .clone()
        .try_deserialize::<serde_json::Value>()
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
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

/// 列出所有生效的环境变量覆盖键（规范名 `SHAPE__<SECTION>__<FIELD>` 与遗留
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
    pub fn log_env_overrides(&self) {
        warn_on_env_overrides();
        warn_on_registration_env_override(self);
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
