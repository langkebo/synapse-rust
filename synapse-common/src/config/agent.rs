//! AI agent capability and provenance transport settings (Top 10 #10).
//!
//! Disabled by default. When enabled the vendor HTTP surface stores
//! user-signed capability tokens and agent-signed digest-only provenance
//! statements; it never accepts prompt/context/output plaintext.

use serde::{Deserialize, Serialize};

/// Configuration for the AI agent capability/provenance routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    /// Enable the agent capability and provenance vendor routes.
    pub enabled: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_disabled() {
        assert!(!AgentConfig::default().enabled);
    }
}
