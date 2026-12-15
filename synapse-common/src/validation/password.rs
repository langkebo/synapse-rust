//! 本地密码策略校验（`password_config.policy` 单一事实来源）。

use super::{ValidationError, ValidationResult, Validator};
use crate::constants::MAX_PASSWORD_LENGTH;

impl Validator {
    /// Replaces the local password policy (`password_config.policy`).
    ///
    /// 默认值保持既有硬编码行为（min 8，需大小写/数字/特殊字符）。
    pub fn with_password_policy(mut self, policy: crate::config::PasswordPolicyConfig) -> Self {
        self.password_policy = policy;
        self
    }

    /// Validates the password.
    pub fn validate_password(&self, password: &str) -> ValidationResult {
        if password.is_empty() {
            return Err(ValidationError::new("password", "Password cannot be empty", "EMPTY"));
        }

        let policy = &self.password_policy;
        if !policy.enabled {
            return Ok(());
        }

        let min_length = policy.minimum_length;
        if password.len() < min_length {
            return Err(ValidationError::new(
                "password",
                &format!("Password must be at least {min_length} characters"),
                "TOO_SHORT",
            ));
        }

        if password.len() > MAX_PASSWORD_LENGTH {
            return Err(ValidationError::new(
                "password",
                &format!("Password must be at most {MAX_PASSWORD_LENGTH} characters"),
                "TOO_LONG",
            ));
        }

        let has_upper = password.chars().any(|c| c.is_uppercase());
        let has_lower = password.chars().any(|c| c.is_lowercase());
        let has_digit = password.chars().any(|c| c.is_ascii_digit());
        let has_special = password.chars().any(|c| "!@#$%^&*()_+-=[]{}|;:,.<>?".contains(c));

        if policy.require_uppercase && !has_upper {
            return Err(ValidationError::new(
                "password",
                "Password must contain at least one uppercase letter",
                "NO_UPPERCASE",
            ));
        }

        if policy.require_lowercase && !has_lower {
            return Err(ValidationError::new(
                "password",
                "Password must contain at least one lowercase letter",
                "NO_LOWERCASE",
            ));
        }

        if policy.require_digit && !has_digit {
            return Err(ValidationError::new("password", "Password must contain at least one digit", "NO_DIGIT"));
        }

        if policy.require_symbol && !has_special {
            return Err(ValidationError::new(
                "password",
                "Password must contain at least one special character",
                "NO_SPECIAL",
            ));
        }

        Ok(())
    }
}
