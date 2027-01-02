//! 后端专用密钥引用配置（`auth_secrets:`）。
//!
//! 密钥值通过服务器侧引用加载，不进入配置转储与日志；所有类型 `Debug`
//! 输出均已脱敏：
//! - `env:VAR`：环境变量；
//! - `file:/path`：本地文件（建议 0600）；
//! - `kms:<ref>` / `hsm:<ref>`：通过外部解析器命令（`SYNAPSE_AUTH_SECRETS_RESOLVER`，
//!   参数为完整引用字符串，stdout 输出密钥值）接入云 KMS/HSM。
//!
//! 启动校验会检查引用是否存在、长度/强度是否达标、`active_kid` 是否有效、
//! `token_signing` 私钥能否真实解析为 PKCS#8 且与声明算法匹配，并在生产环境
//! 拒绝示例/默认值，避免带病启动。

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize};

/// 敏感值引用：`env:VAR` 或 `file:/path/to/secret`。
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SecretRef(String);

impl From<&str> for SecretRef {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl SecretRef {
    /// 原始引用字符串（不要写入日志）。
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 展开 `${VAR}`/`${VAR:-default}` 占位符后的引用字符串。
    fn expanded(&self) -> Result<String, String> {
        crate::config::loader::resolve_env_in_string(&self.0)
    }

    fn kind_of(reference: &str) -> &'static str {
        if reference.starts_with("env:") {
            "env"
        } else if reference.starts_with("file:") {
            "file"
        } else if reference.starts_with("kms:") || reference.starts_with("hsm:") {
            "kms_or_hsm"
        } else {
            "unsupported"
        }
    }

    /// 来源类别（`env`/`file`/`kms_or_hsm`/`unsupported`），用于脱敏日志与生产信任根校验。
    pub fn source_kind(&self) -> &'static str {
        self.expanded().map_or("unsupported", |value| Self::kind_of(value.trim()))
    }

    /// 引用是否指向外部 KMS/HSM 信任根（生产环境强制要求）。
    pub fn is_external_provider(&self) -> bool {
        matches!(self.source_kind(), "kms_or_hsm")
    }

    /// 解析引用并返回真实密钥值。
    pub fn resolve(&self) -> Result<String, String> {
        let expanded = self.expanded()?;
        let reference = expanded.trim();
        if let Some(var) = reference.strip_prefix("env:") {
            let name = var.trim();
            if name.is_empty() {
                return Err("auth_secrets env reference is empty".to_string());
            }
            std::env::var(name).map_err(|_| format!("auth_secrets environment variable not found: {name}"))
        } else if let Some(path) = reference.strip_prefix("file:") {
            let path = path.trim();
            if path.is_empty() {
                return Err("auth_secrets file reference is empty".to_string());
            }
            let content = std::fs::read_to_string(Path::new(path))
                .map_err(|e| format!("auth_secrets file cannot be read: {path}: {e}"))?;
            Ok(content.trim_end_matches(['\r', '\n']).to_string())
        } else if reference.starts_with("kms:") || reference.starts_with("hsm:") {
            self.resolve_external(reference)
        } else {
            Err(format!(
                "auth_secrets reference must use env:<VAR>, file:<PATH>, kms:<REF> or hsm:<REF> (got source kind {})",
                self.source_kind()
            ))
        }
    }

    /// 通过外部解析器命令接入云 KMS/HSM：命令接收完整引用作为唯一参数，stdout 输出密钥值。
    fn resolve_external(&self, reference: &str) -> Result<String, String> {
        let kind = Self::kind_of(reference);
        let suffix = reference.split_once(':').map_or("", |(_, rest)| rest).trim();
        if suffix.is_empty() {
            return Err(format!("auth_secrets {kind} reference is empty"));
        }
        let resolver = match std::env::var("SYNAPSE_AUTH_SECRETS_RESOLVER") {
            Ok(value) if !value.trim().is_empty() => value,
            _ => {
                return Err(format!("auth_secrets {kind} reference requires SYNAPSE_AUTH_SECRETS_RESOLVER command"));
            }
        };
        let output = std::process::Command::new(resolver.trim())
            .arg(reference)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("auth_secrets {kind} resolver command failed to start: {e}"))?;
        if !output.status.success() {
            return Err(format!("auth_secrets {kind} resolver command exited with status {}", output.status));
        }
        let secret = String::from_utf8(output.stdout)
            .map_err(|_| format!("auth_secrets {kind} resolver output is not valid UTF-8"))?;
        let secret = secret.trim_end_matches(['\r', '\n']).to_string();
        if secret.is_empty() {
            return Err(format!("auth_secrets {kind} resolver returned an empty secret"));
        }
        Ok(secret)
    }
}

impl<'de> Deserialize<'de> for SecretRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self(value))
    }
}

impl fmt::Debug for SecretRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "SecretRef([REDACTED; source={}])", self.source_kind())
    }
}

/// 单个 `kid` 对应的密钥引用。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SecretKeyEntry {
    /// 密钥标识（轮换时新增 `kid` 并切换 `active_kid`）。
    pub kid: String,
    /// 签名算法（`token_signing` 支持 `ES256`/`EdDSA`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<String>,
    /// 密钥值引用。
    pub key: SecretRef,
}

/// 一组按 `kid` 索引的密钥引用与当前激活 `kid`。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SecretRingConfig {
    /// 当前签名/校验使用的 `kid`，必须存在于 `keys`。
    pub active_kid: String,
    /// 密钥引用列表。
    pub keys: Vec<SecretKeyEntry>,
}

/// 未显式设置 `RUST_ENV` 时，release 构建视为生产环境。
fn is_production_env() -> bool {
    match std::env::var("RUST_ENV") {
        Ok(value) => !matches!(value.to_ascii_lowercase().as_str(), "development" | "dev" | "test"),
        Err(_) => !cfg!(debug_assertions),
    }
}

/// 生产环境拒绝示例/默认值占位密钥与弱密钥。
fn validate_production_secret(purpose: &str, kid: &str, value: &str) -> Result<(), String> {
    const PLACEHOLDER_MARKERS: [&str; 12] = [
        "change_me",
        "changeme",
        "change-me",
        "replace_me",
        "replace-me",
        "placeholder",
        "example",
        "sample",
        "insecure",
        "default-secret",
        "your-secret",
        "todo",
    ];
    let lowered = value.to_ascii_lowercase();
    if lowered.starts_with("${") || PLACEHOLDER_MARKERS.iter().any(|marker| lowered.contains(marker)) {
        return Err(format!(
            "auth_secrets.{purpose}.keys.{kid} uses a sample/default secret which is rejected in production"
        ));
    }
    crate::security::SecurityValidator::validate_jwt_secret(value)
        .map_err(|e| format!("auth_secrets.{purpose}.keys.{kid} is too weak for production: {e}"))
}

/// `kid` 字符集与长度约束：仅允许 `[A-Za-z0-9._-]`，长度 1..=64。
///
/// B-07：服务端在配置校验、运行时解析与 JWT header 解析三处统一校验，避免
/// 非法字符进入日志、缓存键或审计字段。
pub fn is_valid_kid(kid: &str) -> bool {
    !kid.is_empty()
        && kid.len() <= 64
        && kid.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// 解析旧邮箱哈希迁移截止时间（RFC3339 → Unix 秒）。
pub fn parse_email_hash_deadline(value: &str) -> Result<i64, String> {
    chrono::DateTime::parse_from_rfc3339(value.trim())
        .map(|dt| dt.timestamp())
        .map_err(|e| format!("auth_secrets.legacy_email_hash_valid_until must be an RFC3339 timestamp: {e}"))
}

fn validate_key_ring(
    purpose: &str,
    active_kid: &str,
    keys: &[SecretKeyEntry],
    expect_private_pem: bool,
    production: bool,
    require_external_provider: bool,
) -> Result<Vec<(String, String)>, String> {
    if active_kid.trim().is_empty() {
        return Err(format!("auth_secrets.{purpose}.active_kid must not be empty"));
    }
    if !is_valid_kid(active_kid) {
        return Err(format!("auth_secrets.{purpose}.active_kid '{}' must match [A-Za-z0-9._-]{{1,64}}", active_kid));
    }
    if keys.is_empty() {
        return Err(format!("auth_secrets.{purpose}.keys must not be empty"));
    }
    let mut seen = HashSet::new();
    for entry in keys {
        if entry.kid.trim().is_empty() {
            return Err(format!("auth_secrets.{purpose}.keys contains an empty kid"));
        }
        if !is_valid_kid(&entry.kid) {
            return Err(format!("auth_secrets.{purpose}.keys.{} must match [A-Za-z0-9._-]{{1,64}}", entry.kid));
        }
        if !seen.insert(entry.kid.as_str()) {
            return Err(format!("auth_secrets.{purpose}.keys contains duplicate kid '{}'", entry.kid));
        }
    }
    if !seen.contains(active_kid) {
        return Err(format!("auth_secrets.{purpose}.active_kid '{}' does not exist in keys", active_kid));
    }
    let mut resolved = Vec::with_capacity(keys.len());
    for entry in keys {
        if expect_private_pem {
            if let Some(algorithm) = entry.algorithm.as_deref() {
                if algorithm != "ES256" && algorithm != "EdDSA" {
                    return Err(format!(
                        "auth_secrets.{purpose}.keys.{} has unsupported algorithm '{}'",
                        entry.kid, algorithm
                    ));
                }
            }
        }
        if require_external_provider && !entry.key.is_external_provider() {
            return Err(format!(
                "auth_secrets.{purpose}.keys.{} uses local source '{}' which is rejected in production; \
                 configure kms:/hsm: with SYNAPSE_AUTH_SECRETS_RESOLVER (or set allow_local_secret_refs=true only for transitional local deployments)",
                entry.kid,
                entry.key.source_kind()
            ));
        }
        let value = entry.key.resolve().map_err(|e| format!("auth_secrets.{purpose}.keys.{}: {e}", entry.kid))?;
        if value.len() < 32 {
            return Err(format!(
                "auth_secrets.{purpose}.keys.{} is too short: secrets must be at least 32 bytes",
                entry.kid
            ));
        }
        if expect_private_pem {
            crate::auth_secrets_runtime::validate_token_signing_private_key(
                &entry.kid,
                entry.algorithm.as_deref(),
                &value,
            )?;
        } else if production {
            validate_production_secret(purpose, &entry.kid, &value)?;
        }
        resolved.push((entry.kid.clone(), value));
    }
    Ok(resolved)
}

impl SecretRingConfig {
    /// 校验引用完整性并加载一次密钥值，确认长度、强度与格式。
    pub fn validate(&self, purpose: &str, expect_private_pem: bool) -> Result<(), String> {
        let production = is_production_env();
        validate_key_ring(purpose, &self.active_kid, &self.keys, expect_private_pem, production, production).map(|_| ())
    }
}

/// 可选密码 pepper 配置；`enabled=false` 时不要求引用可解析。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PasswordPepperConfig {
    /// 是否启用 pepper；默认关闭。
    pub enabled: bool,
    /// 当前激活 `kid`。
    pub active_kid: Option<String>,
    /// 密钥引用列表。
    pub keys: Option<Vec<SecretKeyEntry>>,
}

impl PasswordPepperConfig {
    /// 校验启用状态下的密钥引用。
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let active_kid = self.active_kid.as_deref().unwrap_or_default();
        let keys =
            self.keys.as_deref().ok_or_else(|| "auth_secrets.password_pepper.keys must not be empty".to_string())?;
        let production = is_production_env();
        validate_key_ring("password_pepper", active_kid, keys, false, production, production).map(|_| ())
    }
}

/// `auth_secrets:` 配置段。
///
/// 所有字段可选；未配置时沿用现有安全配置（`security.secret` 等）。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthSecretsConfig {
    /// 服务端会话/设备绑定票据签名密钥（ES256/EdDSA）。
    pub token_signing: Option<SecretRingConfig>,
    /// 邮箱验证 token 的服务端 HMAC 密钥。
    pub email_token_hmac: Option<SecretRingConfig>,
    /// 旧无前缀邮箱 token 哈希的最后可校验时间（RFC3339，UTC）。
    ///
    /// 配置 `email_token_hmac` 时必填；超过该时间后不再接受/查询 legacy 无前缀哈希。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_email_hash_valid_until: Option<String>,
    /// 可选密码 pepper 密钥。
    pub password_pepper: Option<PasswordPepperConfig>,
    /// SMTP 认证口令引用（可选）。
    pub smtp_password: Option<SecretRef>,
    /// 是否允许在启用 `token_signing` 后继续接受 legacy HS256 共享密钥令牌。
    ///
    /// 默认 `false`：一旦配置 `token_signing`，签发/校验都只接受 ES256/EdDSA，
    /// 防止服务端共享密钥被降级伪造。仅在滚动迁移窗口显式设为 `true`。
    /// 未配置 `token_signing` 时 HS256 仍是唯一签发路径，本开关不生效。
    #[serde(default)]
    pub allow_legacy_hs256: bool,
    /// 是否允许生产环境使用 `env:`/`file:` 本地密钥来源。
    ///
    /// 默认 `false`：生产必须通过 `kms:`/`hsm:` 外部信任根解析密钥。仅在本地/测试
    /// 或明确的迁移窗口由部署环境变量显式打开；打开期间启动日志会记录告警。
    #[serde(default)]
    pub allow_local_secret_refs: bool,
}

impl AuthSecretsConfig {
    /// 启动校验：所有密钥引用一次性解析校验，不把结果写入配置结构。
    pub fn validate(&self) -> Result<(), String> {
        self.validate_with_production(is_production_env())
    }

    fn validate_with_production(&self, production: bool) -> Result<(), String> {
        let require_external_provider = production && !self.allow_local_secret_refs;
        if production && self.allow_local_secret_refs {
            tracing::warn!(
                "auth_secrets.allow_local_secret_refs=true is enabled in production; \
                 env:/file: key material is a transitional exception, migrate to kms:/hsm:"
            );
        }
        if require_external_provider {
            if let Some(smtp) = &self.smtp_password {
                if !smtp.is_external_provider() {
                    return Err(format!(
                        "auth_secrets.smtp_password uses local source '{}' which is rejected in production; \
                         configure kms:/hsm: (or set allow_local_secret_refs=true only for transitional local deployments)",
                        smtp.source_kind()
                    ));
                }
            }
        }
        let mut resolved = crate::auth_secrets_runtime::ResolvedSecretValues::default();
        if let Some(ring) = &self.token_signing {
            resolved.token_signing = validate_key_ring(
                "token_signing",
                &ring.active_kid,
                &ring.keys,
                true,
                production,
                require_external_provider,
            )?;
        }
        if let Some(ring) = &self.email_token_hmac {
            resolved.email_token_hmac = validate_key_ring(
                "email_token_hmac",
                &ring.active_kid,
                &ring.keys,
                false,
                production,
                require_external_provider,
            )?;
            let deadline = self.legacy_email_hash_valid_until.as_deref().ok_or_else(|| {
                "auth_secrets.legacy_email_hash_valid_until is required when email_token_hmac is configured".to_string()
            })?;
            parse_email_hash_deadline(deadline)?;
        } else if let Some(deadline) = &self.legacy_email_hash_valid_until {
            parse_email_hash_deadline(deadline)?;
        }
        if let Some(pepper) = &self.password_pepper {
            if pepper.enabled {
                let active_kid = pepper.active_kid.as_deref().unwrap_or("");
                let keys = pepper
                    .keys
                    .as_deref()
                    .ok_or_else(|| "auth_secrets.password_pepper.keys must not be empty".to_string())?;
                resolved.password_pepper = validate_key_ring(
                    "password_pepper",
                    active_kid,
                    keys,
                    false,
                    production,
                    require_external_provider,
                )?;
            }
        }
        // smtp_password 已由配置加载阶段解析进 smtp.password，这里不再重复解析同一 SecretRef。
        crate::auth_secrets_runtime::prepare_runtime_from_validated(self, &resolved)
    }
}

#[cfg(test)]
mod tests;
