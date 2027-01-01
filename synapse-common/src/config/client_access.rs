//! 客户端接入策略配置（`client_access:`）。
//!
//! `mode: matrix_open`（默认）保持历史行为且不挂载客户端 Proof 中间件；
//! `audit` 仅观测不拦截；`app_only` 强制官方桌面端/移动端 Proof。
//! 该配置段是访问策略的唯一入口，非法组合在启动期校验失败。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::auth_secrets::SecretRef;

mod modes;
mod validate;

pub use modes::{AttestationVerifierMode, MtlsMode};

/// 应用证明按平台/客户端类型的执行策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AttestationPlatformMode {
    /// 豁免：即使客户端提供凭证也不调用验证服务。
    Exempt,
    /// 可选：提供凭证时校验，未提供时放行。
    #[default]
    Optional,
    /// 强制：必须提供并通过应用证明校验。
    Required,
}

/// 将 `X-Tjg-Platform`（android/ios/windows/macos/linux/desktop 等）归一化为策略分组；未知值归入 `unknown`。
pub fn attestation_platform_group(platform: Option<&str>) -> &'static str {
    match platform.map(|value| value.trim().to_ascii_lowercase()) {
        Some(value) if value == "android" => "android",
        Some(value) if matches!(value.as_str(), "ios" | "iphone" | "ipad") => "ios",
        Some(value) if matches!(value.as_str(), "windows" | "macos" | "linux" | "desktop") => "desktop",
        _ => "unknown",
    }
}

/// 客户端接入模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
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

impl<'de> Deserialize<'de> for ClientAccessMode {
    /// 反序列化时先解析 `${ENV:-default}` 占位符。
    ///
    /// `Config::load` 先反序列化再统一做字符串字段插值；若 YAML 中 `mode` 写
    /// 占位符，默认派生会把它当未知枚举值直接报错。这里在枚举解析前求值，
    /// 保持 `mode: "${CLIENT_ACCESS_MODE:-matrix_open}"` 与
    /// `SYNAPSE__CLIENT_ACCESS__MODE` 环境变量覆盖都可用。
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        let resolved = if raw.contains("${") {
            super::loader::resolve_env_in_string(&raw).map_err(serde::de::Error::custom)?
        } else {
            raw
        };
        match resolved.trim().to_ascii_lowercase().as_str() {
            "matrix_open" => Ok(Self::MatrixOpen),
            "audit" => Ok(Self::Audit),
            "app_only" => Ok(Self::AppOnly),
            other => Err(serde::de::Error::custom(format!(
                "unknown client_access.mode `{other}`, expected one of `matrix_open`, `audit`, `app_only`"
            ))),
        }
    }
}

/// 解析 bool 字段，同时兼容 `${ENV:-default}` 占位符字符串（YAML 原生 bool 无法插值）。
fn deserialize_bool_or_placeholder<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum BoolOrPlaceholder {
        Bool(bool),
        String(String),
    }

    match BoolOrPlaceholder::deserialize(deserializer)? {
        BoolOrPlaceholder::Bool(value) => Ok(value),
        BoolOrPlaceholder::String(raw) => {
            let resolved = if raw.contains("${") {
                super::loader::resolve_env_in_string(&raw).map_err(serde::de::Error::custom)?
            } else {
                raw
            };
            match resolved.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => Ok(true),
                "false" | "0" | "no" | "off" => Ok(false),
                other => Err(serde::de::Error::custom(format!(
                    "invalid client_access.allow_development_verifier `{other}`, expected a boolean"
                ))),
            }
        }
    }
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
    /// 是否要求应用证明（客户端在 `X-Tjg-Attestation` 提供 Play Integrity / App Attest 凭证，
    /// 由 `attestation_verification_url` 指定的验证服务校验）。
    ///
    /// 兼容开关：未配置 `attestation_platform_policy` 时对所有平台分组（含 desktop）
    /// 强制应用证明；确需豁免桌面端时必须显式配置 `attestation_platform_policy.desktop`。
    pub require_attestation: bool,
    /// 按平台分组的应用证明策略：key 支持 `android`/`ios`/`desktop`/`unknown`；
    /// 未显式配置时，desktop 默认 `optional`，其余按 `require_attestation` 决定。
    pub attestation_platform_policy: BTreeMap<String, AttestationPlatformMode>,
    /// 验证服务返回的包名/Bundle ID 必须与之匹配（可选，作为未按平台配置时的兼容回退）。
    pub attestation_expected_package_name: Option<String>,
    /// 按平台分组的期望包名/Bundle ID（android/ios），优先于全局 `attestation_expected_package_name`。
    pub attestation_expected_package_names: BTreeMap<String, String>,
    /// 应用证明验证服务模式：`development`（别名 `dev_stub`）仅用于本地/显式测试 stub；`production` 要求真实平台验证服务并严格校验绑定字段，默认 `production`。
    pub attestation_verifier_mode: AttestationVerifierMode,
    /// 显式测试环境开关：仅当 `mode=app_only` 且仍使用 `development` stub verifier 时需要设为 `true`，
    /// 否则启动校验直接拒绝，防止生产配置误用开发 stub；默认 `false`。
    #[serde(default, deserialize_with = "deserialize_bool_or_placeholder")]
    pub allow_development_verifier: bool,
    /// 应用证明验证服务地址：POST JSON `{attestation, install_id, key_id, nonce, challenge, platform,
    /// expected_package_name, timestamp_ms, method, path}`，返回 `{"valid": true}` 或
    /// `{"integrity_ok": true}` 视为通过；临时不可用返回 503 `M_CLIENT_ATTESTATION_UNAVAILABLE`。
    pub attestation_verification_url: Option<String>,
    /// 应用证明验证请求超时（秒），默认 5。
    pub attestation_timeout_seconds: u64,
    /// 应用证明验证服务的 Bearer Token 引用（`env:`/`file:`/`kms:`/`hsm:`），可选。
    pub attestation_verifier_auth_token: Option<SecretRef>,
    /// 应用证明验证成功结果缓存时长（秒），0 表示禁用缓存，默认 60。
    pub attestation_cache_ttl_seconds: u64,
    /// 是否要求客户端证书（mTLS）：由可信网关终止 mTLS 并透传已验证客户端证书头。
    /// 兼容旧开关；显式配置 `mtls_mode` 时以 `mtls_mode` 为准。
    pub require_mtls: bool,
    /// mTLS 客户端证书模式：`off` / `optional` / `required`；未设置时按 `require_mtls` 推导。
    pub mtls_mode: Option<MtlsMode>,
    /// 是否要求每个受保护请求都携带 `Origin`；默认 `false` 以兼容不发送 Origin
    /// 的原生客户端。Origin 仅作为浏览器来源辅助约束，不能替代 Proof。
    pub require_origin: bool,
    /// 可信网关透传的客户端证书头（支持 PEM / percent-encoded PEM / XFCC `Cert="..."`）。
    pub mtls_client_cert_header: String,
    /// 允许注入 `mtls_client_cert_header` 的网关 IP/CIDR 列表；`require_mtls=true` 时必须非空。
    pub mtls_trusted_proxies: Vec<String>,
    /// 可选客户端证书 SHA-256 白名单（证书 DER 的小写十六进制指纹）。
    pub mtls_allowed_cert_sha256: Vec<String>,
    /// 白名单为空时，必须显式设为 `true` 才允许仅依赖网关的证书链校验结果。
    pub mtls_trust_gateway_chain_validation: bool,
    /// 可信代理链总层数（包含直连 peer），默认 1；多级代理时设为实际可信网关层数。
    pub mtls_trusted_proxy_hops: u8,
    /// 代理链地址头（默认 `x-forwarded-for`），用于校验中间代理均命中可信列表。
    pub mtls_proxy_chain_header: String,
    /// 可选 XFCC `By` 转发者身份白名单；非空时要求 `By` 命中，用于确认证书由指定网关校验。
    pub mtls_allowed_forwarder_identities: Vec<String>,
    /// 过期 Token 绑定后台清理间隔（秒），默认 3600。
    pub binding_cleanup_interval_seconds: u64,
    /// 无关联 Token 行的 legacy 绑定记录宽限时长（秒），默认 604800（7 天）。
    pub binding_cleanup_legacy_grace_seconds: u64,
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
            attestation_platform_policy: BTreeMap::new(),
            attestation_expected_package_name: None,
            attestation_expected_package_names: BTreeMap::new(),
            attestation_verifier_mode: AttestationVerifierMode::Production,
            allow_development_verifier: false,
            attestation_verification_url: None,
            attestation_timeout_seconds: 5,
            attestation_verifier_auth_token: None,
            attestation_cache_ttl_seconds: 60,
            require_mtls: false,
            mtls_mode: None,
            require_origin: false,
            mtls_client_cert_header: "x-forwarded-client-cert".to_string(),
            mtls_trusted_proxies: Vec::new(),
            mtls_allowed_cert_sha256: Vec::new(),
            mtls_trust_gateway_chain_validation: false,
            mtls_trusted_proxy_hops: 1,
            mtls_proxy_chain_header: "x-forwarded-for".to_string(),
            mtls_allowed_forwarder_identities: Vec::new(),
            binding_cleanup_interval_seconds: 3600,
            binding_cleanup_legacy_grace_seconds: 604800,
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
        if !(60..=86400).contains(&self.binding_cleanup_interval_seconds) {
            return Err("client_access.binding_cleanup_interval_seconds must be between 60 and 86400".to_string());
        }
        if self.binding_cleanup_legacy_grace_seconds > 2_592_000 {
            return Err("client_access.binding_cleanup_legacy_grace_seconds must be between 0 and 2592000".to_string());
        }
        self.validate_mtls()?;
        self.validate_attestation()?;
        self.validate_deployment_lockdown()?;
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

    /// 按请求平台返回有效应用证明策略。
    pub fn attestation_mode_for(&self, platform: Option<&str>) -> AttestationPlatformMode {
        let group = attestation_platform_group(platform);
        if let Some(mode) = self.attestation_platform_policy.get(group) {
            return *mode;
        }
        // 未显式配置分组不能因自称 desktop 而默认放宽；全局或任一平台要求证明时未登记分组一律 Required。
        if self.require_attestation
            || self.attestation_platform_policy.values().any(|mode| *mode == AttestationPlatformMode::Required)
        {
            AttestationPlatformMode::Required
        } else {
            AttestationPlatformMode::Exempt
        }
    }

    /// 是否存在需要外部验证服务的应用证明策略（用于启动期要求 verifier URL）。
    pub fn any_attestation_required(&self) -> bool {
        self.require_attestation
            || ["android", "ios", "unknown"]
                .iter()
                .any(|platform| self.attestation_mode_for(Some(platform)) == AttestationPlatformMode::Required)
    }

    /// 解析有效的 mTLS 模式：显式 `mtls_mode` 优先，否则兼容 `require_mtls`。
    pub fn effective_mtls_mode(&self) -> MtlsMode {
        match self.mtls_mode {
            Some(mode) => mode,
            None if self.require_mtls => MtlsMode::Required,
            None => MtlsMode::Off,
        }
    }

    /// 按平台分组解析期望包名/Bundle ID：平台映射优先，其次兼容全局字段。
    pub fn expected_package_name_for(&self, platform: Option<&str>) -> Option<&str> {
        let group = attestation_platform_group(platform);
        if let Some(package_name) = self.attestation_expected_package_names.get(group) {
            return Some(package_name.as_str());
        }
        self.attestation_expected_package_name.as_deref()
    }

    /// 应用证明验证服务是否处于生产真实模式。
    pub fn attestation_verifier_production(&self) -> bool {
        self.attestation_verifier_mode == AttestationVerifierMode::Production
    }
}

/// 校验 `IP` 或 `CIDR` 字面量（IPv4/IPv6）。
fn valid_ip_or_cidr(entry: &str) -> bool {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return false;
    }
    match trimmed.split_once('/') {
        Some((ip, prefix)) => {
            let Ok(ip) = ip.parse::<std::net::IpAddr>() else {
                return false;
            };
            let Ok(prefix) = prefix.parse::<u8>() else {
                return false;
            };
            prefix <= if ip.is_ipv4() { 32 } else { 128 }
        }
        None => trimmed.parse::<std::net::IpAddr>().is_ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_only_requires_origins_and_mtls_requires_trusted_proxies() {
        let mut config = ClientAccessConfig { mode: ClientAccessMode::AppOnly, ..ClientAccessConfig::default() };
        config.allowed_client_origins = vec!["tauri://localhost".to_string()];
        config.validate().expect("valid app_only config");

        let mut mtls = config;
        mtls.require_mtls = true;
        assert!(mtls.validate().expect_err("require_mtls without proxies must fail").contains("mtls_trusted_proxies"));

        mtls.mtls_trusted_proxies = vec!["10.0.0.0/8".to_string(), "127.0.0.1".to_string()];
        assert!(mtls
            .validate()
            .expect_err("require_mtls without whitelist or explicit gateway trust must fail")
            .contains("mtls_trust_gateway_chain_validation"));
        mtls.mtls_allowed_cert_sha256 = vec!["a".repeat(64)];
        mtls.validate().expect("valid mtls config");
        mtls.mtls_allowed_cert_sha256 = vec!["abc".to_string()];
        assert!(mtls.validate().expect_err("bad fingerprint").contains("64-char hex"));
        mtls.mtls_allowed_cert_sha256.clear();
        mtls.mtls_trust_gateway_chain_validation = true;
        mtls.validate().expect("explicit gateway chain trust accepted");
        mtls.mtls_trusted_proxies = vec!["not-an-ip".to_string()];
        assert!(mtls.validate().expect_err("bad proxy").contains("IP or CIDR"));
        mtls.mtls_trusted_proxies = vec!["127.0.0.1".to_string()];
        mtls.mtls_trusted_proxy_hops = 0;
        assert!(mtls.validate().expect_err("bad hops").contains("between 1 and 8"));
        mtls.mtls_trusted_proxy_hops = 2;
        mtls.mtls_proxy_chain_header = "x-forwarded-client-cert".to_string();
        assert!(mtls.validate().expect_err("same header").contains("must differ"));
        mtls.mtls_proxy_chain_header = "x-forwarded-for".to_string();
        mtls.mtls_allowed_forwarder_identities = vec![" ".to_string()];
        assert!(mtls.validate().expect_err("empty forwarder").contains("must not contain empty entries"));
    }

    #[test]
    fn attestation_requires_verification_url_and_valid_timeout() {
        let mut config = ClientAccessConfig {
            require_attestation: true,
            attestation_verifier_mode: AttestationVerifierMode::Development,
            ..ClientAccessConfig::default()
        };
        assert!(config.validate().expect_err("missing verifier").contains("attestation_verification_url"));
        config.attestation_verification_url = Some("https://attestation.internal/verify".to_string());
        config.validate().expect("valid attestation config");
        config.attestation_verification_url = Some("http://127.0.0.1:18080/verify".to_string());
        config.validate().expect("loopback http verifier allowed for local testing");
        for bad_url in [
            "http://attestation.internal/verify",
            "https://user:pass@attestation.internal/verify",
            "https://",
            "not a url",
        ] {
            config.attestation_verification_url = Some(bad_url.to_string());
            config.validate().expect_err("unsafe verifier url must be rejected");
        }
        config.attestation_verification_url = Some("https://attestation.internal/verify".to_string());
        config.attestation_timeout_seconds = 0;
        assert!(config.validate().expect_err("bad timeout").contains("between 1 and 30"));
        config.attestation_timeout_seconds = 5;
        config.attestation_cache_ttl_seconds = 3601;
        assert!(config.validate().expect_err("bad cache ttl").contains("between 0 and 3600"));
        config.attestation_cache_ttl_seconds = 60;
        config.attestation_verifier_auth_token = Some(SecretRef::from("plain-token"));
        assert!(config.validate().expect_err("plain token source").contains("env:, file:, kms: or hsm:"));
        config.attestation_verifier_auth_token = Some(SecretRef::from("env:ATTESTATION_VERIFIER_TOKEN"));
        config.attestation_verification_url = Some("ftp://attestation.internal".to_string());
        assert!(config.validate().expect_err("bad scheme").contains("http:// or https://"));
    }

    #[test]
    fn platform_attestation_policy_keeps_desktop_usable_and_rejects_empty_global_policy() {
        let mut config = ClientAccessConfig {
            require_attestation: true,
            attestation_verifier_mode: AttestationVerifierMode::Development,
            attestation_verification_url: Some("https://attestation.internal/verify".to_string()),
            ..ClientAccessConfig::default()
        };
        // Global switch enforces every platform group, including desktop and unknown strings.
        assert_eq!(config.attestation_mode_for(Some("android")), AttestationPlatformMode::Required);
        assert_eq!(config.attestation_mode_for(Some("ios")), AttestationPlatformMode::Required);
        assert_eq!(config.attestation_mode_for(Some("windows")), AttestationPlatformMode::Required);
        assert_eq!(config.attestation_mode_for(Some("spoofed-platform")), AttestationPlatformMode::Required);
        config.attestation_platform_policy.insert("desktop".to_string(), AttestationPlatformMode::Exempt);
        config.attestation_platform_policy.insert("android".to_string(), AttestationPlatformMode::Required);
        config.validate().expect("valid per-platform policy");
        assert_eq!(config.attestation_mode_for(Some("windows")), AttestationPlatformMode::Exempt);

        config.attestation_platform_policy.insert("desktop".to_string(), AttestationPlatformMode::Required);
        config.validate().expect("explicit desktop required accepted");
        config.attestation_platform_policy.insert("desktop".to_string(), AttestationPlatformMode::Exempt);
        config.attestation_platform_policy.insert("android".to_string(), AttestationPlatformMode::Optional);
        config.attestation_platform_policy.insert("ios".to_string(), AttestationPlatformMode::Optional);
        config.attestation_platform_policy.insert("unknown".to_string(), AttestationPlatformMode::Optional);
        assert!(config
            .validate()
            .expect_err("global require without applicable platform")
            .contains("applicable platform"));
        config.attestation_platform_policy.insert("android".to_string(), AttestationPlatformMode::Required);
        config.attestation_platform_policy.insert("bogus".to_string(), AttestationPlatformMode::Required);
        assert!(config.validate().expect_err("unsupported platform").contains("unsupported platform"));
        config.attestation_platform_policy.remove("bogus");
        config.attestation_expected_package_name = Some("com.example.tjg".to_string());
        config.validate().expect("expected package name accepted");
    }

    #[test]
    fn production_attestation_requires_real_verifier_and_platform_package_names() {
        let mut config = ClientAccessConfig {
            require_attestation: true,
            attestation_verification_url: Some("https://attestation.internal/verify".to_string()),
            ..ClientAccessConfig::default()
        };
        assert_eq!(config.attestation_verifier_mode, AttestationVerifierMode::Production);
        assert!(config.validate().expect_err("missing token").contains("attestation_verifier_auth_token"));
        config.attestation_verifier_auth_token = Some(SecretRef::from("env:ATTESTATION_VERIFIER_TOKEN"));
        assert!(config.validate().expect_err("missing package names").contains("expected_package_names"));
        config.attestation_expected_package_names.insert("android".to_string(), "com.tjg.app".to_string());
        assert!(config.validate().expect_err("missing ios package").contains("`ios`"));
        config.attestation_expected_package_names.insert("ios".to_string(), "com.tjg.ios".to_string());
        config.validate().expect("valid production attestation config");
        assert_eq!(config.expected_package_name_for(Some("iphone")), Some("com.tjg.ios"));
        assert_eq!(config.expected_package_name_for(Some("android")), Some("com.tjg.app"));
        assert_eq!(config.expected_package_name_for(Some("windows")), None);

        config.attestation_expected_package_names.insert("bogus".to_string(), "x".to_string());
        assert!(config.validate().expect_err("unsupported package platform").contains("unsupported platform"));
        config.attestation_expected_package_names.remove("bogus");

        config.attestation_verification_url = Some("http://attestation.internal/verify".to_string());
        assert!(config.validate().expect_err("plain http production").contains("https://"));
        config.attestation_verification_url = Some("https://127.0.0.1:8443/verify".to_string());
        assert!(config.validate().expect_err("loopback production").contains("loopback"));
        config.attestation_verification_url = Some("http://127.0.0.1:8099/v1/client-attestation".to_string());
        config.attestation_verifier_mode = AttestationVerifierMode::Development;
        config.validate().expect("development verifier may use loopback stub");
    }

    #[test]
    fn app_only_rejects_development_verifier_without_explicit_opt_in() {
        let mut config = ClientAccessConfig {
            mode: ClientAccessMode::AppOnly,
            require_attestation: true,
            attestation_verifier_mode: AttestationVerifierMode::Development,
            attestation_verification_url: Some("http://127.0.0.1:8099/v1/client-attestation".to_string()),
            ..ClientAccessConfig::default()
        };
        let error = config.validate().expect_err("app_only must refuse dev stub by default");
        assert!(error.contains("allow_development_verifier"), "unexpected error: {error}");

        config.allow_development_verifier = true;
        config.validate().expect("explicit test opt-in allows development verifier");

        config.allow_development_verifier = false;
        config.attestation_verifier_mode = AttestationVerifierMode::Production;
        config.attestation_verification_url = Some("https://attestation.internal/verify".to_string());
        config.attestation_verifier_auth_token = Some(SecretRef::from("env:ATTESTATION_VERIFIER_TOKEN"));
        config.attestation_expected_package_names.insert("android".to_string(), "com.tjg.app".to_string());
        config.attestation_expected_package_names.insert("ios".to_string(), "com.tjg.ios".to_string());
        config.validate().expect("production verifier accepted in app_only");
    }

    #[test]
    fn allow_development_verifier_accepts_bool_and_placeholder() {
        let config: ClientAccessConfig =
            serde_json::from_str(r#"{"allow_development_verifier": true}"#).expect("bool true");
        assert!(config.allow_development_verifier);
        let config: ClientAccessConfig =
            serde_json::from_str(r#"{"allow_development_verifier": "false"}"#).expect("bool string");
        assert!(!config.allow_development_verifier);
        let config: ClientAccessConfig = serde_json::from_str(
            r#"{"allow_development_verifier": "${TJG_TEST_ALLOW_DEV_VERIFIER_PLACEHOLDER:-false}"}"#,
        )
        .expect("placeholder default false");
        assert!(!config.allow_development_verifier);
        let empty: ClientAccessConfig = serde_json::from_str("{}").expect("default");
        assert!(!empty.allow_development_verifier);
    }

    #[test]
    fn attestation_verifier_mode_accepts_dev_stub_alias() {
        let mode: AttestationVerifierMode = serde_json::from_str("\"dev_stub\"").expect("dev_stub alias");
        assert_eq!(mode, AttestationVerifierMode::Development);
        let mode: AttestationVerifierMode = serde_json::from_str("\"production\"").expect("production");
        assert_eq!(mode, AttestationVerifierMode::Production);
    }

    #[test]
    fn mtls_mode_optional_and_required_validation() {
        let mut config = ClientAccessConfig {
            mtls_mode: Some(MtlsMode::Optional),
            mtls_trusted_proxies: vec!["127.0.0.1".to_string()],
            mtls_trust_gateway_chain_validation: true,
            ..ClientAccessConfig::default()
        };
        assert_eq!(config.effective_mtls_mode(), MtlsMode::Optional);
        config.validate().expect("optional mtls config valid");

        config.mtls_mode = Some(MtlsMode::Required);
        config.mtls_trusted_proxies.clear();
        assert!(config.validate().expect_err("required needs proxies").contains("mtls_trusted_proxies"));
        config.mtls_trusted_proxies = vec!["127.0.0.1".to_string()];
        config.validate().expect("required mtls config valid");

        config.require_mtls = true;
        config.mtls_mode = Some(MtlsMode::Optional);
        assert!(config.validate().expect_err("conflicting legacy switch").contains("conflicts"));
        config.mtls_mode = None;
        assert_eq!(config.effective_mtls_mode(), MtlsMode::Required);
        config.require_mtls = false;
        assert_eq!(config.effective_mtls_mode(), MtlsMode::Off);
        config.mtls_mode = Some(MtlsMode::Off);
        config.validate().expect("off mode ignores proxy requirements");
    }

    #[test]
    fn rejects_wildcard_origin_and_bad_skew() {
        let mut config = ClientAccessConfig { mode: ClientAccessMode::Audit, ..ClientAccessConfig::default() };
        config.allowed_client_origins = vec!["*".to_string()];
        assert!(config.validate().expect_err("wildcard origin").contains("wildcards"));

        let skew = ClientAccessConfig { proof_max_clock_skew_seconds: 1, ..ClientAccessConfig::default() };
        assert!(skew.validate().expect_err("bad skew").contains("between 10 and 600"));
    }

    #[test]
    fn mode_placeholder_resolves_during_deserialization() {
        let var = format!("TEST_CLIENT_ACCESS_MODE_{}", std::process::id());
        crate::config::test_env::remove(&var);

        let defaulted: ClientAccessMode =
            serde_json::from_str(&format!("\"${{{var}:-audit}}\"")).expect("placeholder default");
        assert_eq!(defaulted, ClientAccessMode::Audit);

        crate::config::test_env::set(&var, "app_only");
        let from_env: ClientAccessMode =
            serde_json::from_str(&format!("\"${{{var}}}\"")).expect("placeholder env value");
        assert_eq!(from_env, ClientAccessMode::AppOnly);

        crate::config::test_env::remove(&var);
        let literal: ClientAccessMode = serde_json::from_str("\"matrix_open\"").expect("literal");
        assert_eq!(literal, ClientAccessMode::MatrixOpen);
        let invalid = serde_json::from_str::<ClientAccessMode>("\"bogus\"").expect_err("unknown mode");
        assert!(invalid.to_string().contains("unknown client_access.mode"));
    }
}
