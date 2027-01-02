//! Post-quantum hybrid device key settings (Top 10 #6).
//!
//! Disabled by default. When enabled the vendor HTTP surface accepts
//! Ed25519 + ML-DSA-65 signed PQ hybrid public key bundles.

use serde::{Deserialize, Serialize};

/// Configuration for the PQ hybrid device key routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct PqHybridConfig {
    /// Enable the PQ hybrid key upload/query vendor routes.
    pub enabled: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_disabled() {
        assert!(!PqHybridConfig::default().enabled);
    }
}
