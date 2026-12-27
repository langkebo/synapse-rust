//! 上游 `homeserver.yaml` 形状诊断与映射（阶段 C：审计 #14–#18）。
//!
//! 规则 3（见 `.trae/rules/project_rules.md` §9.3）：本仓保留自己的 `Config`
//! 形状，不搞双轨 schema。反序列化失败时把上游专有段、根级键与上游形状
//! （`database.args`、`redis.dbid`、`url_preview.enabled` …）翻译成带目标
//! 位置的定向错误；反序列化成功但语义明显是上游误用（如
//! `database.name: psycopg2`）时由 [`reject_upstream_shapes`] 拒绝启动。

use config::Config as ConfigBuilder;

use super::Config;

const MAP: &str = "See docs/synapse-rust/CONFIG_MAPPING.md for the full upstream -> synapse-rust mapping.";

fn boxed(msg: String) -> Box<dyn std::error::Error> {
    Box::new(config::ConfigError::Message(msg))
}

/// 把已构建的配置源反序列化成 JSON 根表，用于探测上游根级键/段是否存在。
fn root_table(config: &ConfigBuilder) -> serde_json::Map<String, serde_json::Value> {
    config
        .clone()
        .try_deserialize::<serde_json::Value>()
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

const DATABASE_DRIVERS: &[&str] = &["psycopg2", "psycopg2cffi", "asyncpg", "sqlite3"];

const DATABASE_KNOWN: &[&str] = &[
    "host",
    "port",
    "username",
    "password",
    "name",
    "max_size",
    "min_idle",
    "connection_timeout",
    "max_lifetime_secs",
    "idle_timeout_secs",
    "min_idle_floor",
    "statement_timeout_secs",
    "lock_timeout_secs",
    "idle_in_transaction_timeout_secs",
];

fn database_shape_advice(detail: &str) -> String {
    format!(
        "Upstream `database:` shape is not supported by synapse-rust ({detail}). Use flat fields: \
         `host`, `port`, `username`, `password`, `name` (the PostgreSQL database name, e.g. `synapse`), \
         `max_size` (upstream `cp_max`), `min_idle` (upstream `cp_min`), `connection_timeout`, \
         `max_lifetime_secs`, `idle_timeout_secs`, `min_idle_floor`, `statement_timeout_secs`, \
         `lock_timeout_secs`, `idle_in_transaction_timeout_secs`. Upstream `database.args` maps \
         `user` -> `database.username`, `password` -> `database.password`, `dbname` -> `database.name`, \
         `host` -> `database.host`, `port` -> `database.port`, `cp_min` -> `database.min_idle`, \
         `cp_max` -> `database.max_size`. `DATABASE_URL` is only consumed by the deployment \
         entrypoint/migrator/backup scripts, not by the application config; either keep `DB_*` env \
         interpolation in YAML or write the flat fields. {MAP}"
    )
}

fn redis_advice(detail: &str) -> String {
    format!(
        "Upstream `redis:` shape is not supported by synapse-rust ({detail}). Use flat fields: `enabled`, \
         `host`, `port`, `username`, `password`, `key_prefix`, `pool_size`, `connection_timeout_ms`, \
         `command_timeout_ms`, `circuit_breaker`. Redis DB 0 is always used (upstream `dbid` is not \
         supported). `REDIS_URL` is only consumed by deployment entrypoint/wait scripts, not by the \
         application config; keep `REDIS_HOST`/`REDIS_PORT`/`REDIS_PASSWORD` env interpolation or flat \
         fields. {MAP}"
    )
}

/// Turn a `deny_unknown_fields` failure into actionable advice when the file
/// contains an upstream-only section, root key or upstream section shape (§9.3
/// 规则 3).
///
/// Copying an upstream `homeserver.yaml` used to fail with a bare
/// `unknown field 'listeners'`, which reads like a typo. These shapes are
/// intentional differences, so the error names the replacement instead; anything
/// else keeps the original serde message as the fallback.
pub(crate) fn explain_upstream_only_section(
    config: &ConfigBuilder,
    err: config::ConfigError,
) -> Box<dyn std::error::Error> {
    const UPSTREAM_ONLY: &[(&str, &str)] = &[
        (
            "oidc",
            "external OIDC login has been removed from synapse-rust. Remove `oidc:`; only local \
             registration/login, email verification and admin account creation are supported.",
        ),
        (
            "builtin_oidc",
            "the built-in OIDC provider has been removed from synapse-rust. Remove `builtin_oidc:`; \
             only local registration/login, email verification and admin account creation are supported.",
        ),
        (
            "saml",
            "SAML SSO has been removed from synapse-rust. Remove `saml:`; only local registration/login, \
             email verification and admin account creation are supported.",
        ),
        (
            "cas",
            "CAS SSO has been removed from synapse-rust. Remove `cas:`; only local registration/login, \
             email verification and admin account creation are supported.",
        ),
        (
            "mas",
            "Matrix Authentication Service integration has been removed from synapse-rust. Remove `mas:`; \
             only local registration/login, email verification and admin account creation are supported.",
        ),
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
        (
            "tls",
            "synapse-rust does not terminate TLS itself. Bind with `server.host`/`server.port` and \
             `federation.federation_port`; put the TLS certificate at a reverse proxy in front of this process.",
        ),
        ("user_directory", "synapse-rust does not model `user_directory:`. User search uses `search.*`."),
        ("caches", "synapse-rust does not model upstream `caches:`. Configure the cache with `redis:`."),
        (
            "spam_checker",
            "synapse-rust does not load upstream `spam_checker:` modules. Use `content_scanner:` or \
             `third_party_rules:`.",
        ),
        (
            "password_providers",
            "synapse-rust does not load upstream `password_providers:`. Use `password_config:` for local \
             passwords; external OIDC/SAML/SSO login has been removed.",
        ),
        ("server_notices", "synapse-rust does not model `server_notices:`."),
        ("account_validity", "synapse-rust does not model `account_validity:`."),
        ("consent", "synapse-rust does not model `consent:`."),
        ("deactivate_account", "synapse-rust does not model `deactivate_account:`."),
        ("stats", "synapse-rust does not model `stats:`. Use `prometheus:` for metrics."),
        ("experimental_features", "synapse-rust uses `experimental:` instead of upstream `experimental_features:`."),
        ("modules", "synapse-rust does not load Synapse `modules:`."),
        ("oembed", "synapse-rust URL previews do not fetch upstream `oembed:` providers."),
        (
            "captcha",
            "synapse-rust does not use upstream reCAPTCHA `captcha:`. Enable the built-in captcha service \
             with `server.enable_registration_captcha: true` (requires `smtp.enabled` or `sms.enabled`).",
        ),
    ];

    for (key, advice) in UPSTREAM_ONLY {
        // The sections differ in shape upstream (`listeners:` is a sequence,
        // `media_store:`/`sentry:` are maps), so probe both containers instead of
        // assuming `get_table` — that would miss `listeners:` and fall back to the
        // bare serde message.
        if config.get_array(key).is_ok() || config.get_table(key).is_ok() {
            return boxed(format!("Configuration section `{key}:` is not supported by synapse-rust. {advice} {MAP}"));
        }
    }

    let root = root_table(config);

    // 审计 #14：上游 `database:` 的 SQLAlchemy 形状（`name: psycopg2` + `args: {...}`）
    // 未被本仓读取；加了 `deny_unknown_fields` 后在 `args` 上报错，这里给出扁平字段映射。
    if let Some(database) = root.get("database").and_then(serde_json::Value::as_object) {
        if let Some(driver) = database
            .get("name")
            .and_then(serde_json::Value::as_str)
            .filter(|name| DATABASE_DRIVERS.contains(&name.trim().to_ascii_lowercase().as_str()))
        {
            return boxed(database_shape_advice(&format!(
                "`database.name: {driver}` is an API driver name, not a database name"
            )));
        }
        if database.contains_key("args") {
            return boxed(database_shape_advice("`database.args` is not read"));
        }
        if let Some(key) = database.keys().find(|key| !DATABASE_KNOWN.contains(&key.as_str())) {
            return boxed(database_shape_advice(&format!("unexpected key `{key}`")));
        }
    }

    // 审计 #15：上游 `redis.dbid` 未实现（固定 DB 0）；扁平字段之外的键一律定向报错。
    if let Some(redis) = root.get("redis").and_then(serde_json::Value::as_object) {
        if redis.contains_key("dbid") {
            return boxed(redis_advice("`redis.dbid` is not supported"));
        }
        const REDIS_KNOWN: &[&str] = &[
            "enabled",
            "host",
            "port",
            "username",
            "password",
            "key_prefix",
            "pool_size",
            "connection_timeout_ms",
            "command_timeout_ms",
            "circuit_breaker",
        ];
        if let Some(key) = redis.keys().find(|key| !REDIS_KNOWN.contains(&key.as_str())) {
            return boxed(redis_advice(&format!("unexpected key `{key}`")));
        }
    }

    // 审计 #18：`url_preview.enabled` 不在本仓 `UrlPreviewConfig` 内（单一来源是
    // `media.url_preview_enabled`）；其余未实现键（allowlist/url_blacklist/...）明确报错。
    if let Some(preview) = root.get("url_preview").and_then(serde_json::Value::as_object) {
        if preview.contains_key("enabled") {
            return boxed(format!(
                "Upstream `url_preview.enabled` is not read by synapse-rust. Move it to \
                 `media.url_preview_enabled` (boolean, e.g. `media:\n  url_preview_enabled: false`). \
                 The legacy `experimental.msc4452_enabled` is a deprecated alias only; `url_preview:` \
                 accepts only `ip_range_blacklist`. {MAP}"
            ));
        }
        if let Some(key) = preview.keys().find(|key| key.as_str() != "ip_range_blacklist") {
            return boxed(format!(
                "Upstream `url_preview.{key}` is not supported by synapse-rust. Only \
                 `url_preview.ip_range_blacklist` (list of CIDR ranges) is honoured; allowlists, URL \
                 blacklists/allowlists, spider size and root-domain checks are not implemented. Remove \
                 `url_preview.{key}`. {MAP}"
            ));
        }
    }

    // 审计 #16：上游 `email:` 段 -> 本仓 `smtp:` 段。
    if root.contains_key("email") {
        return boxed(format!(
            "Upstream `email:` section is not supported by synapse-rust. Use `smtp:` instead: \
             `smtp_host` -> `smtp.host`, `smtp_port` -> `smtp.port`, `smtp_user` -> `smtp.username`, \
             `smtp_pass` -> `smtp.password`, `notif_from` -> `smtp.from`, `enable_tls` -> `smtp.tls`, \
             `force_tls` -> `smtp.force_tls`, and set `smtp.enabled: true`. {MAP}"
        ));
    }

    // 审计 #10：上游 reCAPTCHA 键本仓未实现，先于通用根键映射给出替代方案。
    for key in ["recaptcha_public_key", "recaptcha_private_key", "recaptcha_siteverify_api"] {
        if root.contains_key(key) {
            return boxed(format!(
                "Upstream root key `{key}:` (reCAPTCHA) is not supported by synapse-rust. \
                 synapse-rust uses its own captcha service (`POST /_matrix/client/v3/register/captcha/send` \
                 and `/verify`), enabled with `server.enable_registration_captcha: true` (requires \
                 `smtp.enabled` or `sms.enabled` to deliver codes). For no verification use \
                 `server.enable_registration_without_verification: true`; for invitation-only use \
                 `server.registration_requires_token: true`. {MAP}"
            ));
        }
    }

    // 审计 #10：上游根级 `enable_registration_captcha` 在本仓位于 `server:` 下，
    // 且语义是自有 captcha_service 而非 reCAPTCHA。
    if root.contains_key("enable_registration_captcha") {
        return boxed(format!(
            "Upstream root key `enable_registration_captcha:` is not valid at the top level in \
             synapse-rust. Move it to `server.enable_registration_captcha` (note: synapse-rust uses its \
             own captcha service, not reCAPTCHA: codes are delivered via `smtp.enabled`/`sms.enabled`). {MAP}"
        ));
    }

    // 审计 #13：上游 `form_secret`（CSRF 表单签名）对应本仓 `security.csrf_secret`。
    if root.contains_key("form_secret") {
        return boxed(format!(
            "Upstream root key `form_secret:` is not valid at the top level in synapse-rust. \
             Set `security.csrf_secret` instead (upstream `macaroon_secret_key` -> \
             `server.macaroon_secret_key`, `registration_shared_secret` -> \
             `server.registration_shared_secret`). {MAP}"
        ));
    }

    // 审计 #9：上游 `trusted_third_party_id_servers` 对应本仓 `identity.trusted_servers`。
    if root.contains_key("trusted_third_party_id_servers") {
        return boxed(format!(
            "Upstream root key `trusted_third_party_id_servers:` is not valid at the top level in \
             synapse-rust. Move the list to `identity.trusted_servers`. {MAP}"
        ));
    }

    // 审计 #16 / #17：上游根级*段*（非标量）-> 本仓对应段。
    const ROOT_SECTION_REMAP: &[(&str, &str)] = &[
        ("metrics", "Use `prometheus:` (`enabled`, `port`, `path`, `public`) instead."),
        ("opentracing", "Use `telemetry:` (OpenTelemetry OTLP) instead; Jaeger/Zipkin exporters are not supported."),
        ("oidc_providers", "External OIDC/SSO login has been removed from synapse-rust."),
        ("saml2_config", "SAML login has been removed from synapse-rust."),
        ("log_config", "Use `logging:` instead (`level`, `format`, `log_file`)."),
        (
            "turn_uri",
            "Use `voip.turn_uris: [\"...\"]` instead, together with `voip.turn_shared_secret` / \
             `voip.turn_user_lifetime` / `voip.turn_allow_guests`.",
        ),
        ("turn_uris", "Use `voip.turn_uris` instead, together with `voip.turn_shared_secret`."),
        ("turn_shared_secret", "Use `voip.turn_shared_secret` instead."),
        ("turn_user_lifetime", "Use `voip.turn_user_lifetime` instead."),
        ("turn_allow_guests", "Use `voip.turn_allow_guests` instead."),
    ];
    for (key, advice) in ROOT_SECTION_REMAP {
        if root.contains_key(*key) {
            return boxed(format!(
                "Upstream root key `{key}:` is not valid at the top level in synapse-rust. {advice} {MAP}"
            ));
        }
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
        // 审计 #16：日志级别与 URL preview IP 封禁列表（形状不变）。
        ("log_level", "logging.level"),
        ("url_preview_ip_range_blacklist", "url_preview.ip_range_blacklist"),
    ];
    for (key, target) in ROOT_KEY_REMAP {
        if root.contains_key(*key) {
            return boxed(format!(
                "Upstream root key `{key}:` is not valid at the top level in synapse-rust. \
                 Move it to `{target}` (keeping the same value shape). {MAP}"
            ));
        }
    }

    // 审计 #16：上游根级 `url_preview_enabled` -> `media.url_preview_enabled`。
    if root.contains_key("url_preview_enabled") {
        return boxed(format!(
            "Upstream root key `url_preview_enabled:` is not valid at the top level in synapse-rust. \
             Move it to `media.url_preview_enabled` (boolean; booleans cannot use `${{VAR}}` \
             interpolation — override at runtime with `SYNAPSE__MEDIA__URL_PREVIEW_ENABLED=true`). {MAP}"
        ));
    }

    // 审计 #16：上游根级 `rc_*` 限流规则 -> `rate_limit:` + `docker/config/rate_limit.yaml`。
    if let Some(key) = root.keys().find(|key| key.starts_with("rc_")) {
        return boxed(format!(
            "Upstream root key `{key}:` (rate-limit rules) is not supported by synapse-rust. \
             Configure the `rate_limit:` section in homeserver.yaml and per-endpoint rules in \
             `docker/config/rate_limit.yaml` (upstream `per_second` -> `per_second`, `burst_count` -> \
             `burst_size`). {MAP}"
        ));
    }

    // 审计 #18：其余 `url_preview_*` 根键（allowlist / url_blacklist / max_spider_size /
    // check_root_domain …）本仓未实现，明确拒绝而不是静默忽略。
    if let Some(key) = root.keys().find(|key| key.starts_with("url_preview_")) {
        return boxed(format!(
            "Upstream root key `{key}:` (URL preview option) is not implemented by synapse-rust. \
             Only `url_preview.ip_range_blacklist` is honoured; allowlists, URL blacklists/allowlists, \
             spider size and root-domain checks are not supported. Remove `{key}`. {MAP}"
        ));
    }

    // 审计 #12 / 规则 1：bool/int/float 字段无法用 `${VAR}` 插值（YAML 解析后是字符串，
    // serde 报 invalid type/digit），直接给出可执行的替代写法。
    let message = err.to_string();
    if message.contains("${") && message.contains("invalid") {
        return boxed(format!(
            "Configuration error: {message}. Hint: boolean/integer fields cannot use `${{VAR}}` \
             interpolation in YAML. Write a literal value, or override the field with an environment \
             variable `SYNAPSE__<SECTION>__<FIELD>` (e.g. `SYNAPSE__SERVER__ENABLE_REGISTRATION=true`); \
             startup logs a WARN listing every environment-overridden key. {MAP}"
        ));
    }

    Box::new(err)
}

/// 反序列化成功但语义明显是上游误用时拒绝启动（规则 2：写完必须生效或明确报错）。
///
/// 目前覆盖审计 #14：`database.name: psycopg2`（上游 SQLAlchemy 驱动名）会被
/// `DatabaseConfig.name` 当成 PostgreSQL 库名静默接受；这里直接拒绝并给出映射。
pub(crate) fn reject_upstream_shapes(config: &Config) -> Result<(), Box<dyn std::error::Error>> {
    if DATABASE_DRIVERS.contains(&config.database.name.trim().to_ascii_lowercase().as_str()) {
        return Err(boxed(database_shape_advice(&format!(
            "`database.name: {}` is an API driver name, not a database name",
            config.database.name
        ))));
    }
    Ok(())
}
