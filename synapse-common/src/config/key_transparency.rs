//! Key Transparency log configuration (Top 10 #5).
//!
//! The transparency log is opt-in: when `enabled = false` (the default) no
//! signing key is required and the device-key upload path behaves exactly as
//! before. When enabled, a 32-byte Ed25519 seed must be supplied explicitly;
//! an empty or malformed seed fails startup instead of silently falling back
//! to an ephemeral key (which would make every restart equivocate).

use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

fn default_log_id() -> String {
    "synapse.keytransparency.local".to_string()
}

fn default_gossip_interval_secs() -> u64 {
    300
}

fn default_gossip_timeout_secs() -> u64 {
    10
}

/// Configuration for the append-only device-key transparency log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KeyTransparencyConfig {
    /// Enable the transparency log HTTP surface and the device-key append hook.
    pub enabled: bool,
    /// Stable log identifier embedded in every signed tree head.
    pub log_id: String,
    /// Standard base64-encoded 32-byte Ed25519 seed used to sign tree heads.
    /// Required when `enabled = true`; must stay stable across restarts.
    pub signing_key_base64: String,
    /// Interval between witness STH polls, in seconds.
    pub gossip_interval_secs: u64,
    /// Witness base URLs polled for STH gossip.
    pub witness_urls: Vec<String>,
    /// Per-request timeout for witness polls, in seconds.
    pub gossip_timeout_secs: u64,
}

impl Default for KeyTransparencyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            log_id: default_log_id(),
            signing_key_base64: String::new(),
            gossip_interval_secs: default_gossip_interval_secs(),
            witness_urls: Vec::new(),
            gossip_timeout_secs: default_gossip_timeout_secs(),
        }
    }
}

impl KeyTransparencyConfig {
    /// Validate the configuration and decode the STH signing key when enabled.
    ///
    /// Returns `Ok(None)` when the log is disabled. Any enabled configuration
    /// problem is an error so startup fails closed instead of serving a log
    /// with an unpredictable key.
    pub fn signing_key_bytes(&self) -> Result<Option<[u8; 32]>, String> {
        if !self.enabled {
            return Ok(None);
        }
        if self.log_id.is_empty() || self.log_id.len() > 128 {
            return Err("key_transparency.log_id must be 1..=128 bytes when enabled".to_string());
        }
        if self.gossip_interval_secs == 0 {
            return Err("key_transparency.gossip_interval_secs must be greater than 0".to_string());
        }
        if self.gossip_timeout_secs == 0 {
            return Err("key_transparency.gossip_timeout_secs must be greater than 0".to_string());
        }
        for witness in &self.witness_urls {
            validate_witness_url(witness)?;
        }
        if self.signing_key_base64.is_empty() {
            return Err("key_transparency.signing_key_base64 is required when enabled".to_string());
        }
        let decoded = BASE64
            .decode(self.signing_key_base64.as_bytes())
            .map_err(|_| "key_transparency.signing_key_base64 is not valid base64".to_string())?;
        let seed: [u8; 32] = decoded
            .try_into()
            .map_err(|_| "key_transparency.signing_key_base64 must decode to 32 bytes".to_string())?;
        Ok(Some(seed))
    }
}

/// Witness URLs are operator-configured outbound targets; only HTTPS (or
/// loopback HTTP for local drills) is accepted so a typo cannot ship STH
/// observations over plaintext to a remote host.
fn validate_witness_url(witness: &str) -> Result<(), String> {
    let trimmed = witness.trim();
    if trimmed != witness || witness.ends_with('/') {
        return Err(format!(
            "key_transparency.witness_urls entry {witness:?} must be a bare origin without trailing slash"
        ));
    }
    let allowed = witness.starts_with("https://")
        || witness.starts_with("http://localhost:")
        || witness.starts_with("http://127.0.0.1:");
    if !allowed {
        return Err(format!(
            "key_transparency.witness_urls entry {witness:?} must use https:// (http is only allowed for localhost)"
        ));
    }
    Ok(())
}
