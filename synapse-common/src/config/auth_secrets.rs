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
        } else if self.0.starts_with("kms:") || self.0.starts_with("hsm:") {
            self.resolve_external()
        } else {
            Err(format!(
                "auth_secrets reference must use env:<VAR>, file:<PATH>, kms:<REF> or hsm:<REF> (got source kind {})",
                self.source_kind()
            ))
        }
    }

    /// 通过外部解析器命令接入云 KMS/HSM：命令接收完整引用作为唯一参数，stdout 输出密钥值。
    fn resolve_external(&self) -> Result<String, String> {
        let kind = self.source_kind();
        let reference = self.0.trim();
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

fn validate_key_ring(
    purpose: &str,
    active_kid: &str,
    keys: &[SecretKeyEntry],
    expect_private_pem: bool,
    production: bool,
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
        if expect_private_pem {
            crate::auth_secrets_runtime::validate_token_signing_private_key(
                &entry.kid,
                entry.algorithm.as_deref(),
                &value,
            )?;
        } else if production {
            validate_production_secret(purpose, &entry.kid, &value)?;
        }
    }
    Ok(())
}

impl SecretRingConfig {
    /// 校验引用完整性并加载一次密钥值，确认长度、强度与格式。
    pub fn validate(&self, purpose: &str, expect_private_pem: bool) -> Result<(), String> {
        validate_key_ring(purpose, &self.active_kid, &self.keys, expect_private_pem, is_production_env())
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
        validate_key_ring("password_pepper", active_kid, keys, false, is_production_env())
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
        self.validate_with_production(is_production_env())
    }

    fn validate_with_production(&self, production: bool) -> Result<(), String> {
        if let Some(ring) = &self.token_signing {
            validate_key_ring("token_signing", &ring.active_kid, &ring.keys, true, production)?;
        }
        if let Some(ring) = &self.email_token_hmac {
            validate_key_ring("email_token_hmac", &ring.active_kid, &ring.keys, false, production)?;
        }
        if let Some(pepper) = &self.password_pepper {
            if pepper.enabled {
                let active_kid = pepper.active_kid.as_deref().unwrap_or("");
                let keys = pepper
                    .keys
                    .as_deref()
                    .ok_or_else(|| "auth_secrets.password_pepper.keys must not be empty".to_string())?;
                validate_key_ring("password_pepper", active_kid, keys, false, production)?;
            }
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

    fn es256_pem() -> String {
        use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
        p256::SecretKey::from_slice(&[7u8; 32])
            .expect("secret key")
            .to_pkcs8_pem(LineEnding::LF)
            .expect("pem")
            .to_string()
    }

    fn eddsa_pem() -> String {
        use ed25519_dalek::pkcs8::EncodePrivateKey as _;
        ed25519_dalek::SigningKey::from_bytes(&[9u8; 32])
            .to_pkcs8_pem(p256::pkcs8::LineEnding::LF)
            .expect("pem")
            .to_string()
    }

    fn parse_plan_yaml() -> AuthSecretsConfig {
        let email_var = unique_env("TEST_AUTH_EMAIL_HMAC");
        let pepper_var = unique_env("TEST_AUTH_PEPPER");
        let smtp_var = unique_env("TEST_SMTP_PASSWORD");
        let pem_var = unique_env("TEST_AUTH_SIGNING_PEM");
        std::env::set_var(&email_var, "email-hmac-secret-value-12345678901234567890");
        std::env::set_var(&pepper_var, "pepper-secret-value-123456789012345678901234");
        std::env::set_var(&smtp_var, "smtp-password-value");
        std::env::set_var(&pem_var, es256_pem());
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
        assert!(config.validate().unwrap_err().contains("private key PEM"));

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

    #[test]
    fn token_signing_rejects_algorithm_mismatch_and_accepts_eddsa() {
        let var = unique_env("TEST_AUTH_EDDSA_PEM");
        std::env::set_var(&var, eddsa_pem());
        let mismatch: AuthSecretsConfig = serde_norway::from_str(&format!(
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
        assert!(mismatch.validate().unwrap_err().contains("not a valid ES256 private key PEM"));

        let matched: AuthSecretsConfig = serde_norway::from_str(&format!(
            r#"
token_signing:
  active_kid: "k"
  keys:
    - kid: "k"
      algorithm: "EdDSA"
      key: "env:{var}"
"#
        ))
        .unwrap();
        matched.validate().expect("EdDSA key matches declared algorithm");
    }

    #[test]
    fn production_rejects_sample_or_placeholder_symmetric_secrets() {
        let var = unique_env("TEST_AUTH_SAMPLE_SECRET");
        std::env::set_var(&var, "CHANGE_ME-example-sample-placeholder-0123456789abcdef");
        let config: AuthSecretsConfig = serde_norway::from_str(&format!(
            r#"
email_token_hmac:
  active_kid: "k"
  keys:
    - kid: "k"
      key: "env:{var}"
"#
        ))
        .unwrap();
        config.validate_with_production(false).expect("non-production keeps compatibility");
        let error = config.validate_with_production(true).unwrap_err();
        assert!(error.contains("sample/default secret"), "{error}");

        let weak_var = unique_env("TEST_AUTH_WEAK_SECRET");
        std::env::set_var(&weak_var, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let weak: AuthSecretsConfig = serde_norway::from_str(&format!(
            r#"
email_token_hmac:
  active_kid: "k"
  keys:
    - kid: "k"
      key: "env:{weak_var}"
"#
        ))
        .unwrap();
        assert!(weak.validate_with_production(true).unwrap_err().contains("too weak for production"));
    }

    #[cfg(unix)]
    #[test]
    fn kms_and_hsm_references_resolve_through_external_resolver() {
        use std::os::unix::fs::PermissionsExt;

        let resolver_path =
            std::env::temp_dir().join(format!("auth-secret-resolver-{}-{}.sh", std::process::id(), unique_env("R")));
        std::fs::write(
            &resolver_path,
            "#!/bin/sh\ncase \"$1\" in\n  kms:test:key) printf 'kms-resolved-secret-123456789012345678901234' ;;\n  hsm:test:key) printf 'hsm-resolved-secret-123456789012345678901234' ;;\n  *) exit 3 ;;\nesac\n",
        )
        .expect("write resolver");
        let mut permissions = std::fs::metadata(&resolver_path).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&resolver_path, permissions).expect("chmod");

        let previous = std::env::var("SYNAPSE_AUTH_SECRETS_RESOLVER").ok();
        std::env::set_var("SYNAPSE_AUTH_SECRETS_RESOLVER", &resolver_path);
        assert_eq!(
            SecretRef("kms:test:key".to_string()).resolve().unwrap(),
            "kms-resolved-secret-123456789012345678901234"
        );
        assert_eq!(
            SecretRef("hsm:test:key".to_string()).resolve().unwrap(),
            "hsm-resolved-secret-123456789012345678901234"
        );
        assert!(SecretRef("kms:test:missing".to_string()).resolve().unwrap_err().contains("exited with status"));
        assert!(SecretRef("kms:".to_string()).resolve().unwrap_err().contains("reference is empty"));

        std::env::remove_var("SYNAPSE_AUTH_SECRETS_RESOLVER");
        assert!(SecretRef("kms:test:key".to_string()).resolve().unwrap_err().contains("SYNAPSE_AUTH_SECRETS_RESOLVER"));
        if let Some(previous) = previous {
            std::env::set_var("SYNAPSE_AUTH_SECRETS_RESOLVER", previous);
        }
        let _ = std::fs::remove_file(&resolver_path);
    }
}
