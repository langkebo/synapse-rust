//! Configuration validation logic.
//!
//! Validates the loaded `Config` for correctness, security requirements,
//! and best-practice recommendations.

use super::Config;

impl Config {
    /// Validate the configuration for correctness and security.
    pub fn validate(&self) -> Result<(), String> {
        // 审计 #7 / 规则 2：`registrations_require_3pid` 要求注册期绑定 3PID，本仓
        // 不支持。非空时拒绝启动并给出替代建议，而不是静默忽略。
        if !self.server.registrations_require_3pid.is_empty() {
            return Err(format!(
                "server.registrations_require_3pid is set to {:?}, but this server does not support \
                 requiring 3PID bindings during registration. Remove server.registrations_require_3pid \
                 and use one of: (a) server.registration_requires_token = true plus registration tokens \
                 (POST /_matrix/client/v3/register with m.login.registration_token), or \
                 (b) server.enable_registration_captcha = true with SMTP/SMS configured, or \
                 (c) server.enable_registration_without_verification = true for open registration.",
                self.server.registrations_require_3pid
            ));
        }

        // 审计 #10 / 规则 2：`enable_registration_captcha` 走本仓自有 captcha_service，
        // 必须有可用的投递通道（SMTP 或 SMS）；都没有时注册验证码发不出去，启动时明确 warn。
        if self.server.enable_registration_captcha && !self.smtp.enabled && !self.sms.enabled {
            tracing::warn!(
                "server.enable_registration_captcha is true but neither smtp.enabled nor sms.enabled is \
                 configured; the registration captcha endpoints (/register/captcha/send) cannot deliver \
                 codes and registration verification will fail until a delivery channel is enabled."
            );
        }

        if self.admin_registration.enabled && self.admin_registration.shared_secret.is_empty() {
            return Err("admin_registration.enabled is true but shared_secret is not configured. \
                 Please set admin_registration.shared_secret in your configuration file."
                .to_string());
        }

        if self.security.admin_mfa_required {
            if self.security.admin_mfa_shared_secret.is_empty() {
                return Err(
                    "security.admin_mfa_required is true but admin_mfa_shared_secret is not configured.".to_string()
                );
            }

            // SEC-03：只校验"非空"是不够的 —— 示例值 `CHANGE_ME` 能通过，而 TOTP
            // 解码器会把任何非法 Base32 字符串**静默**当成原始字节密钥。结果是
            // 运维以为 MFA 已启用，实际共享的是一个公开的、可预测的密钥。
            validate_admin_mfa_secret(&self.security.admin_mfa_shared_secret)?;
        }

        if self.security.secret.is_empty() {
            return Err("security.secret is not configured. \
                 Please set security.secret in your configuration file."
                .to_string());
        }

        // P2-2: two switches now feed the same feature. `media.url_preview_enabled`
        // wins (see `Config::url_preview_enabled`); shout when the legacy
        // `experimental.msc4452_enabled` says the opposite so a half-migrated
        // homeserver.yaml is visible at startup instead of silently overridden.
        if let Some(enabled) = self.media.url_preview_enabled {
            if enabled != self.experimental.msc4452_enabled {
                tracing::warn!(
                    media_url_preview_enabled = enabled,
                    experimental_msc4452_enabled = self.experimental.msc4452_enabled,
                    "media.url_preview_enabled and experimental.msc4452_enabled disagree; \
                     media.url_preview_enabled takes precedence"
                );
            }
        }

        // IMP-04：MSC4388 的会话寿命、进程内上限与限流原先是写死的常量，现在可配。
        // 数值校验在 `rendezvous::RendezvousConfig::validate`（本文件已贴着 600 行棘轮上限）。
        self.rendezvous.validate()?;

        // 审查 Ticket #16：csrf_secret 显式配置为空字符串时会绕过 default_fn，
        // 导致 CSRF token 签名密钥为空，使 CSRF 保护完全失效。强制要求非空。
        //
        // INF-03：生产（release）构建下**未配置** csrf_secret 必须启动失败，
        // 而不是静默生成一个按进程随机的临时密钥（会让所有 token 在重启/多实例间失效）。
        // 开发（debug）构建允许缺省，由 `SecurityConfig::finalize_csrf_secret` 生成随机值并告警。
        match &self.security.csrf_secret {
            Some(secret) if secret.is_empty() => {
                return Err("security.csrf_secret is empty. CSRF protection requires a non-empty secret. \
                     Either remove the csrf_secret field to auto-generate one (development only), \
                     or set it to a random string of at least 32 characters."
                    .to_string());
            }
            None if !cfg!(debug_assertions) => {
                return Err("security.csrf_secret is not configured. In production (release builds) \
                     it must be set explicitly to a random string of at least 32 characters. \
                     Refusing to start with an auto-generated ephemeral CSRF secret."
                    .to_string());
            }
            _ => {}
        }

        // 审查 #15：security.secret 是 HS256/JWT 签名密钥，除长度外还必须校验
        // 熵，防止弱熵密钥（如 32 个 'a'）被接受后可被离线爆破伪造。
        // 复用 SecurityValidator::validate_jwt_secret（此前为死代码，仅测试引用）。
        crate::security::SecurityValidator::validate_jwt_secret(&self.security.secret)?;

        // federation.signing_key_master_key 用于在库里加密联邦签名私钥。
        // HKDF 对**任何**输入（含空串）都能派生出可用的 AES 密钥，因此短密钥会
        // 产出带 `enc:` 前缀、看似加密却毫无保密性的数据 —— 拿到库导出即可解出
        // 联邦签名私钥。`resolve_env_variables` 已把空白值归一化为 None，这里对
        // 仍然存在的值强制长度下限（与 encrypt_key/decrypt_key 共用同一常量）。
        if let Some(master_key) = &self.federation.signing_key_master_key {
            if master_key.len() < crate::key_encryption::MIN_MASTER_KEY_LEN {
                return Err(format!(
                    "federation.signing_key_master_key must be at least {} bytes but is {} bytes. \
                     A short key does not protect the federation signing key stored at rest. \
                     Generate one with `openssl rand -hex 32`.",
                    crate::key_encryption::MIN_MASTER_KEY_LEN,
                    master_key.len()
                ));
            }
        }

        // MSC3861 / H-1：MAS 半配置必须**启动失败**。此前 `mas.enabled = true` 而
        // `issuer_url`/`client_id` 为空时配置被接受、运行时却什么都没接（库级存在、运行时
        // 未接线），运维以为认证已委托给 MAS —— 静默空操作比拒绝启动危险得多。
        if self.mas.enabled {
            if self.mas.issuer_url.trim().is_empty() {
                return Err("mas.enabled is true but mas.issuer_url is not configured. Set mas.issuer_url to your \
                     Matrix Authentication Service issuer (e.g. https://mas.example.com), or set \
                     mas.enabled = false to keep the built-in token validation."
                    .to_string());
            }
            if self.mas.client_id.trim().is_empty() {
                return Err("mas.enabled is true but mas.client_id is not configured. The client id is the \
                     audience anchor for MAS access tokens (a token minted for another client must not \
                     be accepted here), so MAS cannot be enabled without it."
                    .to_string());
            }
        }

        // 上游一致（对照报告 §18.3 #3 / M-1）：Redis 6+ ACL 的 `username` 必须同时配
        // `password`。只给 username 时 `connection_url()` 生成 `redis://user@host`，
        // Redis 会按"无密码连接"处理 —— 运维以为启用了 ACL，实际没有任何认证。
        // 空白值按"未配置"处理，与 `connection_url()` 的过滤口径保持一致。
        let redis_username = self.redis.username.as_deref().filter(|value| !value.trim().is_empty());
        let redis_password = self.redis.password.as_deref().filter(|value| !value.trim().is_empty());
        if redis_username.is_some() && redis_password.is_none() {
            return Err("redis.username is configured but redis.password is not. Redis 6+ ACL usernames \
                 require a password: a username-only URL (redis://user@host) connects without \
                 authentication. Set redis.password (or SYNAPSE__REDIS__PASSWORD), or remove \
                 redis.username."
                .to_string());
        }

        // CORS `*` + credentials must fail fast. A wildcard origin combined with
        // `allow_credentials = true` is an invalid, unsafe combination: browsers
        // reject it, and any lenient proxy that forwards it leaks credentialed
        // responses to arbitrary origins. Warn-only let a misconfiguration ship to
        // production silently, so we reject the config at startup instead.
        if self.cors.allowed_origins.iter().any(|o| o == "*") && self.cors.allow_credentials {
            return Err("cors.allowed_origins contains '*' while cors.allow_credentials is true. \
                 This combination is unsafe and rejected by browsers: credentialed requests cannot \
                 use a wildcard origin. List explicit origins instead (or set \
                 cors.allow_credentials = false)."
                .to_string());
        }

        if self.security.allow_legacy_hashes {
            tracing::warn!(
                "DEPRECATED: security.allow_legacy_hashes is enabled. \
                 Legacy SHA-256 password hashes are deprecated and will be removed in a future version. \
                 Please migrate all passwords to Argon2 by forcing password resets. \
                 Set allow_legacy_hashes: false after migration is complete."
            );
        }

        // Argon2 parameter floor enforcement: auto-raise below minimum and warn
        let argon2_config = crate::argon2_config::Argon2Config::from(&self.security);
        if argon2_config.m_cost != self.security.argon2_m_cost
            || argon2_config.t_cost != self.security.argon2_t_cost
            || argon2_config.p_cost != self.security.argon2_p_cost
        {
            tracing::warn!(
                "Argon2 parameters were below enforced floor and have been automatically raised. \
                 Config: m_cost={}, t_cost={}, p_cost={}. \
                 Effective: m_cost={}, t_cost={}, p_cost={}.",
                self.security.argon2_m_cost,
                self.security.argon2_t_cost,
                self.security.argon2_p_cost,
                argon2_config.m_cost,
                argon2_config.t_cost,
                argon2_config.p_cost
            );
        }

        // OWASP recommendation warning (below recommended but above floor)
        if let Err(e) = argon2_config.validate_owasp() {
            tracing::warn!(
                "Argon2 parameters do not meet OWASP recommendations: {}. \
                 Current: m_cost={}, t_cost={}, p_cost={}. \
                 Recommended minimum: m_cost=65536, t_cost=3, p_cost=1.",
                e,
                argon2_config.m_cost,
                argon2_config.t_cost,
                argon2_config.p_cost
            );
        }

        // IMP-02 / 5.2.7.0：matrix_rtc 的配置正确性。置于 Ok 之前 ⇒ 非法配置启动即失败。
        self.matrix_rtc.validate()?;

        Ok(())
    }
}

/// TOTP 共享密钥的最小长度（Base32 字符数）。16 个字符 = 80 bit。
const MIN_ADMIN_MFA_SECRET_CHARS: usize = 16;

/// 已知的示例/占位符片段（小写比较）。命中等价于密钥公开。
const ADMIN_MFA_SECRET_PLACEHOLDERS: &[&str] =
    &["change_me", "changeme", "change-me", "replace_me", "placeholder", "your-", "xxxx", "todo"];

/// 校验管理员 TOTP 共享密钥（SEC-03）。
///
/// 只判"非空"会让 `CHANGE_ME` 这类示例值通过；同时 `synapse-web` 的 TOTP 解码器
/// 会把非法 Base32 **静默**退化成"原始字节当密钥"。两者叠加 = MFA 形同虚设。
/// 因此这里要求：非占位符、长度 ≥ 80 bit、且是合法的 RFC 4648 Base32。
fn validate_admin_mfa_secret(secret: &str) -> Result<(), String> {
    let trimmed = secret.trim();
    let lowered = trimmed.to_ascii_lowercase();

    if let Some(placeholder) = ADMIN_MFA_SECRET_PLACEHOLDERS.iter().find(|p| lowered.contains(*p)) {
        return Err(format!(
            "security.admin_mfa_shared_secret contains the placeholder {placeholder:?}. \
             A placeholder secret is publicly known, which makes TOTP useless. \
             Generate a real Base32 secret with `openssl rand 20 | base32` (or run \
             docker/deploy/scripts/generate-secrets.sh)."
        ));
    }

    // 与 TOTP 解码器同规则：忽略空格与 `-`，`=` 起为填充。
    let normalized: String =
        trimmed.chars().take_while(|ch| *ch != '=').filter(|ch| !matches!(ch, ' ' | '-')).collect();

    if normalized.len() < MIN_ADMIN_MFA_SECRET_CHARS {
        return Err(format!(
            "security.admin_mfa_shared_secret is too short ({} Base32 characters, at least {} required). \
             Short TOTP secrets are brute-forceable. Generate one with `openssl rand 20 | base32`.",
            normalized.len(),
            MIN_ADMIN_MFA_SECRET_CHARS
        ));
    }

    if let Some(bad) = normalized.chars().find(|ch| !matches!(ch.to_ascii_uppercase(), 'A'..='Z' | '2'..='7')) {
        return Err(format!(
            "security.admin_mfa_shared_secret is not valid Base32 (unexpected character {bad:?}). \
             Use the RFC 4648 Base32 alphabet (A-Z and 2-7); a non-Base32 string cannot be \
             entered into an authenticator app and would be used as a raw-byte secret instead."
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_config() -> Config {
        let mut c = Config::default();
        c.security.secret = "a-very-secure-secret-that-is-long-enough".to_string();
        c
    }

    #[test]
    fn validate_ok_with_valid_config() {
        let config = valid_config();
        assert!(config.validate().is_ok());
    }

    // 部署实测（2026）：`homeserver.yaml` 里 `signing_key_master_key: "${FEDERATION_MASTER_KEY:-}"`
    // 在变量未设置时解析为**空字符串**而不是"未配置"，于是 `KeyRotationManager`
    // 走了加密分支并用空的 HKDF 输入派生出 AES 密钥 —— 联邦签名私钥以 `enc:`
    // 前缀入库，看似加密实则零保密性，且 fail-closed 分支被绕过。
    // MSC3861 / H-1：`mas.enabled = true` 却是半配置（缺 issuer_url 或 client_id）时，
    // 必须**启动失败**而不是静默空操作 —— 后者正是"库级存在、运行时未接线"的形态：
    // 配置被接受、行为不变，运维以为已把认证委托给 MAS（对照报告 §18.3 #19）。
    #[test]
    fn validate_rejects_mas_enabled_without_issuer_or_client_id() {
        let mut config = valid_config();
        config.mas.enabled = true;

        let err = config.validate().unwrap_err();
        assert!(err.contains("mas."), "错误必须点名 mas 配置段：{err}");

        config.mas.issuer_url = "https://mas.example.com".to_string();
        let err = config.validate().unwrap_err();
        assert!(err.contains("client_id"), "缺 client_id 必须被拒（audience 锚点）：{err}");

        config.mas.client_id = "synapse-hs".to_string();
        assert!(config.validate().is_ok(), "issuer_url + client_id 齐备后应通过");
    }

    #[test]
    fn validate_ignores_mas_section_when_disabled() {
        let mut config = valid_config();
        config.mas.enabled = false;
        config.mas.issuer_url = String::new();
        config.mas.client_id = String::new();

        assert!(config.validate().is_ok(), "未启用 MAS 时半配置不应阻塞启动（默认关闭）");
    }

    // 上游一致（对照报告 §18.3 #3 / M-1）：Redis 6+ ACL 的 `username` **必须**同时配
    // `password`。只给 username 时 `connection_url()` 会生成 `redis://user@host`，
    // Redis 把它当成"无密码连接" —— 运维看起来配了 ACL，实际没有任何认证，属静默降级。
    #[test]
    fn validate_rejects_redis_username_without_password() {
        let mut config = valid_config();
        config.redis.username = Some("acl-user".to_string());
        config.redis.password = None;

        let err = config.validate().unwrap_err();
        assert!(err.contains("redis.username"), "{err}");
        assert!(err.contains("password"), "{err}");
    }

    #[test]
    fn validate_accepts_redis_username_with_password() {
        let mut config = valid_config();
        config.redis.username = Some("acl-user".to_string());
        config.redis.password = Some("secret".to_string());

        assert!(config.validate().is_ok());
    }

    #[test]
    fn validate_ignores_empty_redis_username() {
        // 与 `connection_url()` 的过滤口径一致：空白用户名视为"未配置"，
        // 不能因为一个空串就让启动失败。
        let mut config = valid_config();
        config.redis.username = Some(String::new());
        config.redis.password = None;

        assert!(config.validate().is_ok());
    }

    // C12：CORS 通配源 `*` 搭配 `allow_credentials = true` 是浏览器拒绝的不安全组合，
    // 之前仅告警、配置仍被接受，可能带着错误配置上线 —— 现在与 MAS/Redis 一致直接拒绝启动。
    #[test]
    fn validate_rejects_wildcard_cors_origin_with_credentials() {
        let mut config = valid_config();
        config.cors.allowed_origins = vec!["*".to_string()];
        config.cors.allow_credentials = true;

        let err = config.validate().unwrap_err();
        assert!(err.contains("cors"), "错误必须点名 cors 配置段：{err}");
        assert!(err.contains('*'), "{err}");
        assert!(err.contains("allow_credentials"), "{err}");
    }

    #[test]
    fn validate_allows_wildcard_cors_origin_without_credentials() {
        let mut config = valid_config();
        config.cors.allowed_origins = vec!["*".to_string()];
        config.cors.allow_credentials = false;

        assert!(config.validate().is_ok(), "无凭据时通配源是允许的");
    }

    #[test]
    fn validate_allows_explicit_cors_origins_with_credentials() {
        let mut config = valid_config();
        config.cors.allowed_origins = vec!["https://app.example.com".to_string()];
        config.cors.allow_credentials = true;

        assert!(config.validate().is_ok(), "显式源 + 凭据是合法组合");
    }

    #[test]
    fn validate_rejects_short_signing_key_master_key() {
        let mut config = valid_config();
        config.federation.signing_key_master_key = Some("too-short".to_string());
        let err = config.validate().unwrap_err();
        assert!(err.contains("signing_key_master_key"), "{err}");
        assert!(err.contains("at least"), "{err}");
    }

    #[test]
    fn validate_accepts_minimum_length_signing_key_master_key() {
        let mut config = valid_config();
        config.federation.signing_key_master_key = Some("k".repeat(crate::key_encryption::MIN_MASTER_KEY_LEN));
        assert!(config.validate().is_ok());
    }

    #[test]
    fn validate_accepts_absent_signing_key_master_key() {
        // `None` is the supported "no encryption at rest" state: the key manager then
        // decides via `allow_plaintext_signing_keys` (refuse by default).
        let mut config = valid_config();
        config.federation.signing_key_master_key = None;
        assert!(config.validate().is_ok());
    }

    #[test]
    fn validate_rejects_empty_secret() {
        let mut config = Config::default();
        config.security.secret = String::new();
        let err = config.validate().unwrap_err();
        assert!(err.contains("secret is not configured"));
    }

    #[test]
    fn validate_rejects_short_secret() {
        let mut config = Config::default();
        config.security.secret = "too-short".to_string();
        let err = config.validate().unwrap_err();
        assert!(err.contains("at least 32 characters"));
    }

    // 审查 #15：弱熵密钥（32 个 'a'）长度达标但熵不足，应被拒绝，
    // 否则 HS256 token 可被离线爆破伪造。
    #[test]
    fn validate_rejects_low_entropy_secret() {
        let mut config = Config::default();
        config.security.secret = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(); // 32 个 'a'
        let err = config.validate().unwrap_err();
        assert!(err.contains("low entropy"), "low-entropy secret must be rejected: {err}");
    }

    #[test]
    fn validate_rejects_admin_registration_without_shared_secret() {
        let mut config = valid_config();
        config.admin_registration.enabled = true;
        config.admin_registration.shared_secret = String::new();
        let err = config.validate().unwrap_err();
        assert!(err.contains("shared_secret is not configured"));
    }

    #[test]
    fn validate_allows_admin_registration_with_shared_secret() {
        let mut config = valid_config();
        config.admin_registration.enabled = true;
        config.admin_registration.shared_secret = "a-shared-secret".to_string();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn validate_rejects_admin_mfa_without_shared_secret() {
        let mut config = valid_config();
        config.security.admin_mfa_required = true;
        config.security.admin_mfa_shared_secret = String::new();
        let err = config.validate().unwrap_err();
        assert!(err.contains("admin_mfa_shared_secret is not configured"));
    }

    #[test]
    fn validate_allows_admin_mfa_with_shared_secret() {
        let mut config = valid_config();
        config.security.admin_mfa_required = true;
        // SEC-03 之后密钥必须是合法 Base32 且 ≥16 字符；`mfa-secret` 这类示例值
        // 会被拒绝（认证器 App 也无法录入）。此处用 RFC 4648 的标准样例密钥。
        config.security.admin_mfa_shared_secret = "JBSWY3DPEHPK3PXP".to_string();
        assert!(config.validate().is_ok());
    }

    /// SEC-03 门禁：示例/占位符密钥必须让**启动失败**，而不是被当成真密钥。
    #[test]
    fn validate_rejects_placeholder_admin_mfa_secret() {
        for placeholder in [
            "CHANGE_ME",
            "changeme",
            // docker/deploy/.env.example 用过的值
            "CHANGE_ME_must_be_base32_at_least_16_chars",
            "__CHANGE_ME_generate_with_generate_secrets__",
        ] {
            let mut config = valid_config();
            config.security.admin_mfa_required = true;
            config.security.admin_mfa_shared_secret = placeholder.to_string();
            let err = config.validate().unwrap_err();
            assert!(
                err.contains("placeholder"),
                "placeholder {placeholder:?} must be rejected as a placeholder, got: {err}"
            );
        }
    }

    /// SEC-03：过短的 Base32 密钥可被穷举，必须拒绝。
    #[test]
    fn validate_rejects_short_admin_mfa_secret() {
        let mut config = valid_config();
        config.security.admin_mfa_required = true;
        config.security.admin_mfa_shared_secret = "JBSWY3DP".to_string(); // 8 字符 = 40 bit
        let err = config.validate().unwrap_err();
        assert!(err.contains("too short"), "short MFA secret must be rejected: {err}");
    }

    /// SEC-03：非法 Base32 必须启动失败 —— 此前 `decode_secret` 会把它静默当成
    /// 原始字节密钥，MFA 仍然"能用"，因而没人发现配置错了。
    #[test]
    fn validate_rejects_non_base32_admin_mfa_secret() {
        let mut config = valid_config();
        config.security.admin_mfa_required = true;
        // 长度够、但含 Base32 字母表之外的字符（小写 s / 数字 0 / 数字 1 / `!`）。
        config.security.admin_mfa_shared_secret = "notbase32secretvalue!".to_string();
        let err = config.validate().unwrap_err();
        assert!(err.contains("not valid Base32"), "non-Base32 MFA secret must be rejected: {err}");
    }

    /// 未启用 MFA 时不校验密钥（`.env` 里的空占位不应阻止开发环境启动）。
    #[test]
    fn validate_ignores_admin_mfa_secret_when_mfa_disabled() {
        let mut config = valid_config();
        config.security.admin_mfa_required = false;
        config.security.admin_mfa_shared_secret = "CHANGE_ME".to_string();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn validate_short_secret_error_includes_actual_length() {
        let mut config = Config::default();
        config.security.secret = "abc".to_string();
        let err = config.validate().unwrap_err();
        assert!(err.contains("3"));
    }

    // 审查 Ticket #16：csrf_secret 显式配置为空字符串必须被拒绝，
    // 否则 CSRF token 签名密钥为空使保护完全失效。
    #[test]
    fn validate_rejects_empty_csrf_secret() {
        let mut config = valid_config();
        config.security.csrf_secret = Some(String::new());
        let err = config.validate().unwrap_err();
        assert!(err.contains("csrf_secret is empty"), "empty csrf_secret must be rejected: {err}");
    }

    #[test]
    fn validate_accepts_non_empty_csrf_secret() {
        let mut config = valid_config();
        config.security.csrf_secret = Some("a-32-byte-random-string-cere-1234".to_string());
        assert!(config.validate().is_ok());
    }

    // INF-03：debug 构建允许缺省（由 finalize_csrf_secret 生成随机值并告警）；
    // release 构建缺省必须启动失败。两种构建共用同一 validate 逻辑，这里用显式
    // None 断言 debug 下通过，并单独测试 finalize 的生成行为。
    #[test]
    fn validate_allows_unset_csrf_secret_in_debug_build() {
        let mut config = valid_config();
        config.security.csrf_secret = None;
        // debug（测试）构建下缺省允许，不阻塞启动。
        assert!(config.validate().is_ok());
    }

    #[test]
    fn finalize_csrf_secret_generates_when_unset_in_debug_build() {
        let mut config = valid_config();
        config.security.csrf_secret = None;
        config.security.finalize_csrf_secret();
        assert!(
            config.security.csrf_secret.as_deref().is_some_and(|s| !s.is_empty()),
            "debug 构建应生成非空的临时 csrf_secret"
        );
    }

    #[test]
    fn finalize_csrf_secret_preserves_explicit_value() {
        let mut config = valid_config();
        config.security.csrf_secret = Some("explicit-secret".to_string());
        config.security.finalize_csrf_secret();
        assert_eq!(config.security.csrf_secret.as_deref(), Some("explicit-secret"));
    }
}
