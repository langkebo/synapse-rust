//! Sealed sender delivery settings (Top 10 #8).
//!
//! Disabled by default. When enabled the vendor HTTP surface accepts opaque
//! relay tokens and queues sealed envelopes in bounded in-memory inboxes.

use serde::{Deserialize, Serialize};

fn default_token_ttl_secs() -> u64 {
    600
}

fn default_token_max_uses() -> u32 {
    1
}

fn default_tokens_per_window() -> u32 {
    60
}

fn default_token_window_secs() -> u64 {
    60
}

fn default_max_pending_per_recipient() -> usize {
    256
}

fn default_max_delivery_logs() -> usize {
    1024
}

fn default_max_abuse_reports() -> usize {
    1024
}

/// Configuration for the sealed sender delivery routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SealedSenderConfig {
    /// Enable the sealed sender vendor routes.
    pub enabled: bool,
    /// Lifetime of issued relay tokens, in seconds.
    pub token_ttl_secs: u64,
    /// Maximum redemptions per relay token.
    pub token_max_uses: u32,
    /// Maximum token issuances per room per window.
    pub tokens_per_window: u32,
    /// Token issuance rate-limit window, in seconds.
    pub token_window_secs: u64,
    /// Maximum pending sealed envelopes retained per recipient.
    pub max_pending_per_recipient: usize,
    /// Maximum metadata-minimized delivery log entries retained.
    pub max_delivery_logs: usize,
    /// Maximum metadata-minimized abuse report entries retained.
    pub max_abuse_reports: usize,
}

impl Default for SealedSenderConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            token_ttl_secs: default_token_ttl_secs(),
            token_max_uses: default_token_max_uses(),
            tokens_per_window: default_tokens_per_window(),
            token_window_secs: default_token_window_secs(),
            max_pending_per_recipient: default_max_pending_per_recipient(),
            max_delivery_logs: default_max_delivery_logs(),
            max_abuse_reports: default_max_abuse_reports(),
        }
    }
}

impl SealedSenderConfig {
    /// Validate every bound so misconfiguration fails startup instead of
    /// silently degrading rate limits or inbox bounds.
    pub fn validate(&self) -> Result<(), String> {
        if self.token_ttl_secs == 0 {
            return Err("sealed_sender.token_ttl_secs must be positive".to_string());
        }
        if self.token_max_uses == 0 {
            return Err("sealed_sender.token_max_uses must be positive".to_string());
        }
        if self.tokens_per_window == 0 {
            return Err("sealed_sender.tokens_per_window must be positive".to_string());
        }
        if self.token_window_secs == 0 {
            return Err("sealed_sender.token_window_secs must be positive".to_string());
        }
        if self.max_pending_per_recipient == 0 {
            return Err("sealed_sender.max_pending_per_recipient must be positive".to_string());
        }
        if self.max_delivery_logs == 0 {
            return Err("sealed_sender.max_delivery_logs must be positive".to_string());
        }
        if self.max_abuse_reports == 0 {
            return Err("sealed_sender.max_abuse_reports must be positive".to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_disabled_and_valid() {
        let config = SealedSenderConfig::default();
        assert!(!config.enabled);
        assert!(config.validate().is_ok());
        assert_eq!(config.token_max_uses, 1);
    }

    #[test]
    fn zero_bounds_are_rejected() {
        let mut config = SealedSenderConfig { token_ttl_secs: 0, ..SealedSenderConfig::default() };
        assert!(config.validate().is_err());
        config = SealedSenderConfig { token_max_uses: 0, ..SealedSenderConfig::default() };
        assert!(config.validate().is_err());
        config = SealedSenderConfig { tokens_per_window: 0, ..SealedSenderConfig::default() };
        assert!(config.validate().is_err());
        config = SealedSenderConfig { token_window_secs: 0, ..SealedSenderConfig::default() };
        assert!(config.validate().is_err());
        config = SealedSenderConfig { max_pending_per_recipient: 0, ..SealedSenderConfig::default() };
        assert!(config.validate().is_err());
        config = SealedSenderConfig { max_delivery_logs: 0, ..SealedSenderConfig::default() };
        assert!(config.validate().is_err());
        config = SealedSenderConfig { max_abuse_reports: 0, ..SealedSenderConfig::default() };
        assert!(config.validate().is_err());
    }
}
