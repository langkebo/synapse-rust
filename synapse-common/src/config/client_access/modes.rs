//! `client_access` 的枚举模式：应用证明验证器模式与 mTLS 证书模式。

use serde::{Deserialize, Serialize};

/// 应用证明验证服务运行模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AttestationVerifierMode {
    /// 开发/契约 stub 验证器：仅用于本地或显式测试环境，不做平台签名校验。
    Development,
    /// 生产真实验证器：要求 HTTPS 非回环服务、Bearer Token 与平台包名映射，
    /// 并严格校验返回的 `nonce`/`challenge`/`package_name` 绑定。
    #[default]
    Production,
}

impl<'de> Deserialize<'de> for AttestationVerifierMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let resolved = resolve_mode_string(deserializer)?;
        match resolved.as_str() {
            "development" | "dev" | "dev_stub" => Ok(Self::Development),
            "production" | "prod" => Ok(Self::Production),
            other => Err(serde::de::Error::custom(format!(
                "unknown client_access.attestation_verifier_mode `{other}`, expected one of `development` (`dev`, `dev_stub`), `production`"
            ))),
        }
    }
}

/// mTLS 客户端证书模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MtlsMode {
    /// 不校验客户端证书。
    #[default]
    Off,
    /// 未携带证书放行；携带证书且来自可信网关时必须校验通过。
    Optional,
    /// 必须携带并通过校验的客户端证书。
    Required,
}

impl<'de> Deserialize<'de> for MtlsMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let resolved = resolve_mode_string(deserializer)?;
        match resolved.as_str() {
            "off" | "disabled" | "false" => Ok(Self::Off),
            "optional" => Ok(Self::Optional),
            "required" | "true" => Ok(Self::Required),
            other => Err(serde::de::Error::custom(format!(
                "unknown client_access.mtls_mode `{other}`, expected one of `off`, `optional`, `required`"
            ))),
        }
    }
}

fn resolve_mode_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    let resolved = if raw.contains("${") {
        super::super::loader::resolve_env_in_string(&raw).map_err(serde::de::Error::custom)?
    } else {
        raw
    };
    Ok(resolved.trim().to_ascii_lowercase())
}
