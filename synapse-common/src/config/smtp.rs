use std::fmt;

use serde::Deserialize;

/// SMTP邮件服务配置。
///
/// 配置用于发送验证邮件的SMTP服务器参数。
#[derive(Clone, Deserialize, Default)]
pub struct SmtpConfig {
    /// 是否启用SMTP功能
    #[serde(default = "default_smtp_enabled")]
    pub enabled: bool,
    /// SMTP服务器地址
    #[serde(default)]
    pub host: String,
    /// SMTP服务器端口
    #[serde(default = "default_smtp_port")]
    pub port: u16,
    /// SMTP用户名
    #[serde(default)]
    pub username: String,
    /// SMTP密码
    #[serde(default)]
    pub password: String,
    /// 发件人地址
    #[serde(default)]
    pub from: String,
    /// 是否使用TLS
    #[serde(default = "default_true")]
    pub tls: bool,
    /// 隐式 TLS（Implicit TLS / SMTPS），对齐上游 Synapse 的 `email.force_tls`。
    ///
    /// 两种 TLS 的区别：
    /// - `tls: true, force_tls: false`（默认）—— **STARTTLS**：先明文连接，再用
    ///   `STARTTLS` 升级（587 端口的常见形态）。
    /// - `tls: true, force_tls: true` —— **隐式 TLS**：TCP 建连后立刻握手，没有明文
    ///   阶段（465 端口）。部分服务商只开 465，或在内网要求不许出现任何明文往返。
    /// - `tls: false` —— 完全不加密。此时 `force_tls` 被忽略（与上游语义一致：
    ///   上游 `enable_tls: false` 也让 `force_tls` 失去意义）。
    ///
    /// 上游把 `smtp_port` 的默认值做成随 `force_tls` 变化（465 / 25）；本仓 `port`
    /// 已是必填字面量（默认 587），不再跟随，避免"改了开关但端口悄悄变了"。
    #[serde(default)]
    pub force_tls: bool,
}

impl fmt::Debug for SmtpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpConfig")
            .field("enabled", &self.enabled)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"***REDACTED***")
            .field("from", &self.from)
            .field("tls", &self.tls)
            .field("force_tls", &self.force_tls)
            .finish()
    }
}

fn default_smtp_enabled() -> bool {
    false
}

fn default_smtp_port() -> u16 {
    587
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_smtp_password() {
        let config = SmtpConfig {
            enabled: true,
            host: "smtp.example.com".to_string(),
            password: "super-secret-smtp-password".to_string(),
            ..SmtpConfig::default()
        };
        let rendered = format!("{config:?}");
        assert!(rendered.contains("***REDACTED***"));
        assert!(!rendered.contains("super-secret-smtp-password"));
    }

    #[test]
    fn test_smtp_config_default() {
        let config = SmtpConfig::default();
        assert!(!config.enabled);
        assert!(config.host.is_empty());
        // Note: Default derive gives u16 default of 0, not 587
        // The serde default only applies during deserialization
        assert_eq!(config.port, 0);
        assert!(config.username.is_empty());
        assert!(config.password.is_empty());
        assert!(config.from.is_empty());
        // Default derive gives bool default of false, not true
        assert!(!config.tls);
        // 隐式 TLS 默认关闭 ⇒ 默认行为仍是 STARTTLS，与引入该字段前一致。
        assert!(!config.force_tls);
    }

    /// `force_tls` 与 `tls` 的组合语义（对齐上游 `enable_tls` / `force_tls`）。
    ///
    /// 注意 `SmtpConfig::default()` 走 `derive(Default)`，`tls` 为 `false`；
    /// serde 的 `default_true` 只在**反序列化时**（yaml 缺该键）生效。两者刻意
    /// 不一致是既有设计（见上面 `test_smtp_config_default` 的注释）。
    #[test]
    fn test_force_tls_semantics() {
        // 反序列化路径的默认值：tls=true, force_tls=false ⇒ STARTTLS
        let from_yaml: SmtpConfig = serde_json::from_value(serde_json::json!({})).expect("空对象应可反序列化");
        assert!(from_yaml.tls, "yaml 未写 tls 时应按 default_true 为 true");
        assert!(!from_yaml.force_tls, "force_tls 默认关闭 ⇒ 默认仍是 STARTTLS");

        // 隐式 TLS：两者都 true
        let implicit: SmtpConfig = serde_json::from_value(serde_json::json!({
            "enabled": true, "host": "smtp.example.com", "port": 465, "force_tls": true
        }))
        .expect("force_tls 应可反序列化");
        assert!(implicit.tls && implicit.force_tls);

        // 显式 tls=false 时 force_tls 应被发送层忽略（不加密优先）
        let plain: SmtpConfig = serde_json::from_value(serde_json::json!({
            "tls": false, "force_tls": true
        }))
        .expect("应可反序列化");
        assert!(!plain.tls, "tls=false 优先，发送层不应因此启用 TLS");
    }

    #[test]
    fn test_default_values() {
        assert!(!default_smtp_enabled());
        assert_eq!(default_smtp_port(), 587);
        assert!(default_true());
    }
}
