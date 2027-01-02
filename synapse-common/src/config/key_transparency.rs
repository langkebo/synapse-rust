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

fn default_witness_quorum() -> usize {
    1
}

fn default_notary_timeout_secs() -> u64 {
    10
}

fn default_notary_report_cooldown_secs() -> u64 {
    300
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
    /// Number of distinct witnesses that must agree on the same conflicting
    /// root before split-view evidence is reported as quorum-confirmed.
    pub witness_quorum: usize,
    /// Per-request timeout for witness polls, in seconds.
    pub gossip_timeout_secs: u64,
    /// Full HTTPS URLs of external notaries that receive split-view evidence
    /// reports after witness quorum arbitration. Empty disables reporting.
    pub notary_report_urls: Vec<String>,
    /// Per-request timeout for notary reports, in seconds.
    pub notary_timeout_secs: u64,
    /// Minimum delay before the same split-view conflict is reported to the
    /// configured notaries again, in seconds.
    pub notary_report_cooldown_secs: u64,
}

impl Default for KeyTransparencyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            log_id: default_log_id(),
            signing_key_base64: String::new(),
            gossip_interval_secs: default_gossip_interval_secs(),
            witness_urls: Vec::new(),
            witness_quorum: default_witness_quorum(),
            gossip_timeout_secs: default_gossip_timeout_secs(),
            notary_report_urls: Vec::new(),
            notary_timeout_secs: default_notary_timeout_secs(),
            notary_report_cooldown_secs: default_notary_report_cooldown_secs(),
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
        if self.witness_quorum == 0 {
            return Err("key_transparency.witness_quorum must be greater than 0".to_string());
        }
        let mut unique_witnesses = std::collections::BTreeSet::new();
        for witness in &self.witness_urls {
            validate_witness_url(witness)?;
            if !unique_witnesses.insert(witness.as_str()) {
                return Err(format!("key_transparency.witness_urls contains duplicate entry {witness:?}"));
            }
        }
        if !self.witness_urls.is_empty() && self.witness_quorum > self.witness_urls.len() {
            return Err(format!(
                "key_transparency.witness_quorum ({}) exceeds configured witness_urls count ({})",
                self.witness_quorum,
                self.witness_urls.len()
            ));
        }
        if self.notary_timeout_secs == 0 {
            return Err("key_transparency.notary_timeout_secs must be greater than 0".to_string());
        }
        if self.notary_report_cooldown_secs == 0 {
            return Err("key_transparency.notary_report_cooldown_secs must be greater than 0".to_string());
        }
        let mut unique_notaries = std::collections::BTreeSet::new();
        for url in &self.notary_report_urls {
            validate_notary_report_url(url)?;
            if !unique_notaries.insert(url.as_str()) {
                return Err(format!("key_transparency.notary_report_urls contains duplicate entry {url:?}"));
            }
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

/// Notary report targets are full operator-configured endpoints; only HTTPS
/// (or loopback HTTP for local drills) is accepted so split-view evidence is
/// never shipped over plaintext to a remote host.
fn validate_notary_report_url(url: &str) -> Result<(), String> {
    if url.is_empty() || url.len() > 2048 {
        return Err("key_transparency.notary_report_urls entries must be 1..=2048 bytes".to_string());
    }
    if url.trim() != url || url.chars().any(char::is_whitespace) {
        return Err(format!("key_transparency.notary_report_urls entry {url:?} must not contain whitespace"));
    }
    let allowed =
        url.starts_with("https://") || url.starts_with("http://localhost:") || url.starts_with("http://127.0.0.1:");
    if !allowed {
        return Err(format!(
            "key_transparency.notary_report_urls entry {url:?} must use https:// (http is only allowed for localhost)"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_config(witness_urls: &[&str], witness_quorum: usize) -> KeyTransparencyConfig {
        KeyTransparencyConfig {
            enabled: true,
            signing_key_base64: BASE64.encode([5u8; 32]),
            witness_urls: witness_urls.iter().map(|value| (*value).to_string()).collect(),
            witness_quorum,
            ..KeyTransparencyConfig::default()
        }
    }

    #[test]
    fn witness_quorum_must_fit_configured_distinct_witnesses() {
        let ok = enabled_config(&["https://w1.example", "https://w2.example"], 2);
        assert!(ok.signing_key_bytes().unwrap().is_some());

        let too_high = enabled_config(&["https://w1.example"], 2);
        assert!(too_high.signing_key_bytes().unwrap_err().contains("exceeds configured witness_urls count"));

        let zero = enabled_config(&["https://w1.example"], 0);
        assert!(zero.signing_key_bytes().unwrap_err().contains("must be greater than 0"));

        let duplicate = enabled_config(&["https://w1.example", "https://w1.example"], 2);
        assert!(duplicate.signing_key_bytes().unwrap_err().contains("duplicate entry"));
    }

    #[test]
    fn notary_report_targets_are_validated_when_enabled() {
        let mut ok = enabled_config(&["https://w1.example"], 1);
        ok.notary_report_urls = vec!["https://notary.example/kt/report".to_string()];
        assert!(ok.signing_key_bytes().unwrap().is_some());

        let mut plaintext = enabled_config(&["https://w1.example"], 1);
        plaintext.notary_report_urls = vec!["http://notary.example/report".to_string()];
        assert!(plaintext.signing_key_bytes().unwrap_err().contains("must use https://"));

        let mut duplicate = enabled_config(&["https://w1.example"], 1);
        duplicate.notary_report_urls =
            vec!["https://n1.example/report".to_string(), "https://n1.example/report".to_string()];
        assert!(duplicate.signing_key_bytes().unwrap_err().contains("duplicate entry"));

        let mut zero_timeout = enabled_config(&["https://w1.example"], 1);
        zero_timeout.notary_timeout_secs = 0;
        assert!(zero_timeout.signing_key_bytes().unwrap_err().contains("notary_timeout_secs"));

        let mut zero_cooldown = enabled_config(&["https://w1.example"], 1);
        zero_cooldown.notary_report_cooldown_secs = 0;
        assert!(zero_cooldown.signing_key_bytes().unwrap_err().contains("notary_report_cooldown_secs"));
    }
}
