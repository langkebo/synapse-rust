//! Upstream-compatible `password_config` section.
//!
//! 上游 Synapse 用 `password_config.enabled` 控制是否允许本地密码认证/注册，
//! 用 `password_config.policy` 控制本地密码强度策略。此前本仓的密码策略只能
//! 走自定义 `security:` 段且实际校验为硬编码常量（审计 #9），这里把开关与
//! 策略提升为唯一事实来源，并保持默认值与既有行为一致。

use serde::{Deserialize, Serialize};

use crate::constants::MIN_PASSWORD_LENGTH;

/// 上游 `password_config:`。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PasswordConfig {
    /// 是否允许本地密码登录与密码注册（上游 `password_config.enabled`，默认 true）。
    /// 为 false 时 `/login` 不公布 `m.login.password`，密码登录与密码注册均返回
    /// `M_FORBIDDEN`；SSO/MAS 等非密码流程不受影响。
    pub enabled: bool,
    /// 本地密码策略（上游 `password_config.policy`）。
    pub policy: PasswordPolicyConfig,
}

impl Default for PasswordConfig {
    fn default() -> Self {
        Self { enabled: true, policy: PasswordPolicyConfig::default() }
    }
}

/// 上游 `password_config.policy:`。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PasswordPolicyConfig {
    /// 为 false 时跳过长度与字符类检查（仍拒绝空密码）。
    pub enabled: bool,
    /// 最小长度；默认与既有硬编码策略一致（8）。
    pub minimum_length: usize,
    /// 是否要求至少一个小写字母。
    pub require_lowercase: bool,
    /// 是否要求至少一个大写字母。
    pub require_uppercase: bool,
    /// 是否要求至少一个数字。
    pub require_digit: bool,
    /// 是否要求至少一个特殊字符。
    pub require_symbol: bool,
}

impl Default for PasswordPolicyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            minimum_length: MIN_PASSWORD_LENGTH,
            require_lowercase: true,
            require_uppercase: true,
            require_digit: true,
            require_symbol: true,
        }
    }
}
