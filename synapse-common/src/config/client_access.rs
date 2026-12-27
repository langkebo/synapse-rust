//! 客户端接入策略配置（`client_access:`）。
//!
//! `mode: matrix_open`（默认）保持历史行为且不挂载客户端 Proof 中间件；
//! `audit` 仅观测不拦截；`app_only` 强制官方桌面端/移动端 Proof。
//! 该配置段是访问策略的唯一入口，非法组合在启动期校验失败。

use serde::{Deserialize, Serialize};

/// 客户端接入模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ClientAccessMode {
    /// 默认开放模式：不挂载 Proof 中间件，行为与历史版本一致。
    #[default]
    MatrixOpen,
    /// 审计模式：校验并记录拒绝原因，但不拦截请求。
    Audit,
    /// 仅允许携带有效 TJG-Client-Proof 的官方客户端。
    AppOnly,
}

/// `client_access:` 配置段。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClientAccessConfig {
    /// 接入模式，默认 `matrix_open`。
    pub mode: ClientAccessMode,
    /// 允许的客户端 Origin；`app_only` 下必须非空且不允许通配符。
    pub allowed_client_origins: Vec<String>,
    /// 支持的 Proof 协议版本，当前仅支持 1。
    pub proof_version: u8,
    /// 时间戳允许的最大时钟偏差（秒），默认 60。
    pub proof_max_clock_skew_seconds: i64,
    /// nonce 防重放保留时长（秒），默认 120。
    pub proof_nonce_ttl_seconds: u64,
    /// 是否要求应用证明（高风险场景开关；未接入证明实现时按拒绝处理）。
    pub require_attestation: bool,
    /// 是否要求客户端证书（mTLS）。
    pub require_mtls: bool,
}

impl Default for ClientAccessConfig {
    fn default() -> Self {
        Self {
            mode: ClientAccessMode::MatrixOpen,
            allowed_client_origins: vec![
                "tauri://localhost".to_string(),
                "http://tauri.localhost".to_string(),
                "https://tauri.localhost".to_string(),
            ],
            proof_version: 1,
            proof_max_clock_skew_seconds: 60,
            proof_nonce_ttl_seconds: 120,
            require_attestation: false,
            require_mtls: false,
        }
    }
}

impl ClientAccessConfig {
    /// 校验配置组合；错误信息在启动阶段直接上抛。
    pub fn validate(&self) -> Result<(), String> {
        if self.proof_version != 1 {
            return Err(format!(
                "client_access.proof_version must be 1 (TJG-Client-Proof v1), got {}",
                self.proof_version
            ));
        }
        if !(10..=600).contains(&self.proof_max_clock_skew_seconds) {
            return Err("client_access.proof_max_clock_skew_seconds must be between 10 and 600".to_string());
        }
        if self.proof_nonce_ttl_seconds < self.proof_max_clock_skew_seconds as u64 {
            return Err(
                "client_access.proof_nonce_ttl_seconds must be greater than or equal to proof_max_clock_skew_seconds"
                    .to_string(),
            );
        }
        for origin in &self.allowed_client_origins {
            let trimmed = origin.trim();
            if trimmed.is_empty() {
                return Err("client_access.allowed_client_origins must not contain empty entries".to_string());
            }
            if trimmed == "*" || trimmed.contains('*') {
                return Err(format!("client_access.allowed_client_origins must not contain wildcards: {trimmed}"));
            }
            if !(trimmed.starts_with("https://") || trimmed.starts_with("http://") || trimmed.starts_with("tauri://")) {
                return Err(format!(
                    "client_access.allowed_client_origins entry must use http://, https:// or tauri://: {trimmed}"
                ));
            }
        }
        if self.mode != ClientAccessMode::MatrixOpen && self.allowed_client_origins.is_empty() {
            return Err(
                "client_access.allowed_client_origins must not be empty when client_access.mode is not matrix_open"
                    .to_string(),
            );
        }
        if self.require_mtls {
            return Err(
                "client_access.require_mtls is not implemented yet; terminate mTLS at the ingress proxy and keep require_mtls=false"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// 是否需要在路由层挂载客户端 Proof 中间件。
    pub fn middleware_enabled(&self) -> bool {
        self.mode != ClientAccessMode::MatrixOpen
    }

    /// 当前模式是否强制拒绝未通过校验的请求。
    pub fn enforce(&self) -> bool {
        self.mode == ClientAccessMode::AppOnly
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_only_requires_origins_and_rejects_unsupported_mtls() {
        let mut config = ClientAccessConfig { mode: ClientAccessMode::AppOnly, ..ClientAccessConfig::default() };
        config.allowed_client_origins = vec!["tauri://localhost".to_string()];
        config.validate().expect("valid app_only config");

        let mut mtls = config;
        mtls.require_mtls = true;
        assert!(mtls.validate().expect_err("require_mtls must fail fast").contains("require_mtls"));
    }

    #[test]
    fn rejects_wildcard_origin_and_bad_skew() {
        let mut config = ClientAccessConfig { mode: ClientAccessMode::Audit, ..ClientAccessConfig::default() };
        config.allowed_client_origins = vec!["*".to_string()];
        assert!(config.validate().expect_err("wildcard origin").contains("wildcards"));

        let skew = ClientAccessConfig { proof_max_clock_skew_seconds: 1, ..ClientAccessConfig::default() };
        assert!(skew.validate().expect_err("bad skew").contains("between 10 and 600"));
    }
}
