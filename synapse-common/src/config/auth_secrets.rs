//! 后端专用密钥引用配置（`auth_secrets:`）。
//!
//! 密钥值只通过服务器侧 `env:`/`file:` 引用加载，不进入配置转储与日志；
//! 所有类型 `Debug` 输出均已脱敏。启动校验会检查引用是否存在、长度是否
//! 达标以及 `active_kid` 是否有效，避免带病启动。

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize};

/// 敏感值引用：`env:VAR` 或 `file:/path/to/secret`。
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SecretRef(String);

impl SecretRef {
    /// 原始引用字符串（不要写入日志）。
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 来源类别（`env`/`file`/`unsupported`），用于脱敏日志。
    pub fn source_kind(&self) -> &'static str {
        if self.0.starts_with("env:") {
            "env"
        } else if self.0.starts_with("file:") {
            "file"
        } else if self.0.starts_with("kms:") || self.0.starts_with("hsm:") {
            "kms_or_hsm"
        } else {
            "unsupported"
        }
    }

    /// 解析引用并返回真实密钥值。
    pub fn resolve(&self) -> Result<String, String> {
        if let Some(var) = self.0.strip_prefix("env:") {
            let name = var.trim();
            if name.is_empty() {
                return Err("auth_secrets env reference is empty".to_string());
            }
            std::env::var(name).map_err(|_| format!("auth_secrets environment variable not found: {name}"))
        } else if let Some(path) = self.0.strip_prefix("file:") {
            let path = path.trim();
            if path.is_empty() {
                return Err("auth_secrets file reference is empty".to_string());
            }
            let content = std::fs::read_to_string(Path::new(path))
                .map_err(|e| format!("auth_secrets file cannot be read: {path}: {e}"))?;
            Ok(content.trim_end_matches(['\r', '\n']).to_string())
        } else {
            Err(format!(
                "auth_secrets reference must use env:<VAR> or file:<PATH> (got source kind {})",
                self.source_kind()
            ))
        }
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

fn validate_private_key_pem(value: &str) -> bool {
    value.contains("-----BEGIN") && value.contains("PRIVATE KEY-----") && value.contains("-----END")
}

fn validate_key_ring(
    purpose: &str,
    active_kid: &str,
    keys: &[SecretKeyEntry],
    expect_private_pem: bool,
) -> Result<(), String> {
    if active_kid.trim().is_empty() {
        return Err(format!("auth_secrets.{purpose}.active_kid must not be empty"));
    }
    if keys.is_empty() {
        return Err(format!("auth_secrets.{purpose}.keys must not be empty"));
    }
    let mut seen = HashSet::new();
    for entry in keys {
        if entry.kid.trim().is_empty() {
            return Err(format!("auth_secrets.{purpose}.keys contains an empty kid"));
        }
        if !seen.insert(entry.kid.as_str()) {
            return Err(format!("auth_secrets.{purpose}.keys contains duplicate kid '{}'", entry.kid));
        }
    }
    if !seen.contains(active_kid) {
        return Err(format!("auth_secrets.{purpose}.active_kid '{}' does not exist in keys", active_kid));
    }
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
        let value = entry.key.resolve().map_err(|e| format!("auth_secrets.{purpose}.keys.{}: {e}", entry.kid))?;
        if value.len() < 32 {
            return Err(format!(
                "auth_secrets.{purpose}.keys.{} is too short: secrets must be at least 32 bytes",
                entry.kid
            ));
        }
        if expect_private_pem && !validate_private_key_pem(&value) {
            return Err(format!("auth_secrets.{purpose}.keys.{} does not contain a valid PEM private key", entry.kid));
        }
    }
    Ok(())
}

impl SecretRingConfig {
    /// 校验引用完整性并加载一次密钥值，确认长度与格式。
    pub fn validate(&self, purpose: &str, expect_private_pem: bool) -> Result<(), String> {
        validate_key_ring(purpose, &self.active_kid, &self.keys, expect_private_pem)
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
        validate_key_ring("password_pepper", active_kid, keys, false)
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
    /// 可选密码 pepper 密钥。
    pub password_pepper: Option<PasswordPepperConfig>,
    /// SMTP 认证口令引用（可选）。
    pub smtp_password: Option<SecretRef>,
}

impl AuthSecretsConfig {
    /// 启动校验：所有密钥引用一次性解析校验，不把结果写入配置结构。
    pub fn validate(&self) -> Result<(), String> {
        if let Some(ring) = &self.token_signing {
            ring.validate("token_signing", true)?;
        }
        if let Some(ring) = &self.email_token_hmac {
            ring.validate("email_token_hmac", false)?;
        }
        if let Some(pepper) = &self.password_pepper {
            pepper.validate()?;
        }
        if let Some(smtp_password) = &self.smtp_password {
            let value = smtp_password.resolve().map_err(|e| format!("auth_secrets.smtp_password: {e}"))?;
            if value.is_empty() {
                return Err("auth_secrets.smtp_password must not be empty".to_string());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ENV_ID: AtomicU64 = AtomicU64::new(0);

    fn unique_env(prefix: &str) -> String {
        format!("{prefix}_{}_{}", std::process::id(), NEXT_ENV_ID.fetch_add(1, Ordering::Relaxed))
    }

    #[test]
    fn smtp_password_secret_overrides_smtp_password_on_config_load() {
        let var = unique_env("TEST_AUTH_SMTP_PASSWORD");
        crate::config::test_env::set(&var, "resolved-smtp-secret");
        let mut config = crate::config::Config::default();
        config.smtp.enabled = true;
        config.smtp.password = "yaml-plaintext".to_string();
        config.auth_secrets = serde_norway::from_str(&format!("smtp_password: \"env:{var}\"")).expect("yaml");
        config.resolve_env_variables().expect("resolve env variables");
        assert_eq!(config.smtp.password, "resolved-smtp-secret");
        crate::config::test_env::remove(&var);
    }

    fn parse_plan_yaml() -> AuthSecretsConfig {
        let email_var = unique_env("TEST_AUTH_EMAIL_HMAC");
        let pepper_var = unique_env("TEST_AUTH_PEPPER");
        let smtp_var = unique_env("TEST_SMTP_PASSWORD");
        let pem_var = unique_env("TEST_AUTH_SIGNING_PEM");
        std::env::set_var(&email_var, "email-hmac-secret-value-12345678901234567890");
        std::env::set_var(&pepper_var, "pepper-secret-value-123456789012345678901234");
        std::env::set_var(&smtp_var, "smtp-password-value");
        std::env::set_var(
            &pem_var,
            "-----BEGIN PRIVATE KEY-----\nMDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=\n-----END PRIVATE KEY-----",
        );
        let yaml = format!(
            r#"
token_signing:
  active_kid: "2026-12"
  keys:
    - kid: "2026-12"
      algorithm: "ES256"
      key: "env:{pem_var}"
email_token_hmac:
  active_kid: "2026-12"
  keys:
    - kid: "2026-12"
      key: "env:{email_var}"
password_pepper:
  enabled: false
  active_kid: "2026-12"
  keys:
    - kid: "2026-12"
      key: "env:{pepper_var}"
smtp_password: "env:{smtp_var}"
"#
        );
        serde_norway::from_str(&yaml).expect("auth_secrets yaml")
    }

    #[test]
    fn parses_plan_yaml_shape_and_redacts_debug() {
        let config = parse_plan_yaml();
        config.validate().expect("valid auth_secrets");
        let debug = format!("{config:?}");
        assert!(debug.contains("[REDACTED"));
        assert!(!debug.contains("email-hmac-secret-value"));
        assert!(!debug.contains("smtp-password-value"));
        assert!(debug.contains("2026-12"));
    }

    #[test]
    fn rejects_missing_active_kid_duplicate_and_short_secret() {
        let missing_active: AuthSecretsConfig = serde_norway::from_str(
            r#"
email_token_hmac:
  active_kid: "missing"
  keys:
    - kid: "other"
      key: "env:UNUSED"
"#,
        )
        .unwrap();
        assert!(missing_active.validate().unwrap_err().contains("does not exist in keys"));

        let duplicate: AuthSecretsConfig = serde_norway::from_str(
            r#"
email_token_hmac:
  active_kid: "a"
  keys:
    - kid: "a"
      key: "env:UNUSED"
    - kid: "a"
      key: "env:UNUSED"
"#,
        )
        .unwrap();
        assert!(duplicate.validate().unwrap_err().contains("duplicate kid"));

        let short_var = unique_env("TEST_AUTH_SHORT");
        std::env::set_var(&short_var, "too-short");
        let short: AuthSecretsConfig = serde_norway::from_str(&format!(
            r#"
email_token_hmac:
  active_kid: "a"
  keys:
    - kid: "a"
      key: "env:{short_var}"
"#
        ))
        .unwrap();
        assert!(short.validate().unwrap_err().contains("too short"));
    }

    #[test]
    fn password_pepper_disabled_skips_unresolved_reference_and_enabled_requires_it() {
        let disabled: AuthSecretsConfig = serde_norway::from_str(
            r#"
password_pepper:
  enabled: false
  active_kid: "2026-12"
  keys:
    - kid: "2026-12"
      key: "env:DEFINITELY_NOT_SET_AUTH_PEPPER_TEST"
"#,
        )
        .unwrap();
        disabled.validate().expect("disabled pepper ignored");

        let mut enabled = disabled;
        enabled.password_pepper.as_mut().unwrap().enabled = true;
        assert!(enabled.validate().unwrap_err().contains("environment variable not found"));
    }

    #[test]
    fn token_signing_requires_private_pem_and_supported_algorithm() {
        let var = unique_env("TEST_AUTH_PLAIN");
        std::env::set_var(&var, "plain-secret-value-123456789012345678901234567890");
        let config: AuthSecretsConfig = serde_norway::from_str(&format!(
            r#"
token_signing:
  active_kid: "k"
  keys:
    - kid: "k"
      algorithm: "ES256"
      key: "env:{var}"
"#
        ))
        .unwrap();
        assert!(config.validate().unwrap_err().contains("PEM private key"));

        let bad_alg: AuthSecretsConfig = serde_norway::from_str(
            r#"
token_signing:
  active_kid: "k"
  keys:
    - kid: "k"
      algorithm: "RS256"
      key: "env:UNUSED"
"#,
        )
        .unwrap();
        assert!(bad_alg.validate().unwrap_err().contains("unsupported algorithm"));
    }
}
