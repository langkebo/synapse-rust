//! Client-side monitor for Key Transparency signed tree heads (Top 10 #5).
//!
//! The monitor pins the latest trusted tree head for one log and checks every
//! new head for signature validity, rollback, split views and consistency.
//! It is transport-agnostic: callers feed heads fetched from gossip or notary
//! endpoints and surface [`MonitorOutcome::Alert`] to the user.

use crate::key_transparency::{
    detect_split_view, verify_consistency, verify_signed_tree_head, ConsistencyProof, EquivocationEvidence,
    KeyTransparencyError, SignedTreeHead,
};
use ed25519_dalek::VerifyingKey;
use thiserror::Error;

/// Errors that prevent a tree head from being considered at all.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum MonitorError {
    /// The tree head signature or encoding did not verify.
    #[error("signed tree head verification failed: {0}")]
    InvalidHead(KeyTransparencyError),
    /// The tree head belongs to a different log than the one being monitored.
    #[error("signed tree head log_id mismatch: expected {expected}, got {actual}")]
    LogIdMismatch {
        /// Log identifier configured in the monitor.
        expected: String,
        /// Log identifier claimed by the received head.
        actual: String,
    },
}

/// Actionable alerts produced when a validly signed head conflicts with trust state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyTransparencyAlert {
    /// Two heads of the same size carry different roots (split view).
    SplitView(EquivocationEvidence),
    /// A smaller tree size was observed after a larger one (rollback).
    Rollback {
        /// Largest tree size trusted so far.
        trusted_size: u64,
        /// Smaller tree size observed.
        observed_size: u64,
    },
    /// An advancing head failed consistency verification.
    Inconsistent {
        /// Trusted tree size.
        trusted_size: u64,
        /// Observed larger tree size.
        observed_size: u64,
        /// Underlying proof failure.
        reason: KeyTransparencyError,
    },
}

/// Result of feeding one signed tree head into [`KeyTransparencyMonitor::observe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorOutcome {
    /// No prior head was pinned; the head is now trusted (TOFU).
    FirstContact {
        /// Tree size of the pinned head.
        tree_size: u64,
        /// Root hash of the pinned head.
        root_hash: String,
    },
    /// The observed head matches the trusted head exactly.
    NoChange,
    /// The tree advanced with a valid consistency proof; the new head is pinned.
    Advanced {
        /// Previously trusted tree size.
        previous_size: u64,
        /// Newly trusted tree size.
        new_size: u64,
    },
    /// A validly signed head conflicts with the trusted state.
    Alert(KeyTransparencyAlert),
}

/// Tracks the latest trusted [`SignedTreeHead`] for one log.
pub struct KeyTransparencyMonitor {
    log_id: String,
    verifying_key: VerifyingKey,
    trusted_head: Option<SignedTreeHead>,
}

impl KeyTransparencyMonitor {
    /// Create a monitor for `log_id` with the log's Ed25519 public key.
    pub fn new(log_id: impl Into<String>, verifying_key: VerifyingKey) -> Self {
        Self { log_id: log_id.into(), verifying_key, trusted_head: None }
    }

    /// Currently pinned tree head, if any.
    pub fn trusted_head(&self) -> Option<&SignedTreeHead> {
        self.trusted_head.as_ref()
    }

    /// Verify `head` and compare it with the pinned state.
    ///
    /// `consistency` is required when `head.tree_size` is larger than the
    /// pinned size; for first contact, equal-size heads and rollbacks it is
    /// ignored.
    pub fn observe(
        &mut self,
        head: &SignedTreeHead,
        consistency: Option<&ConsistencyProof>,
    ) -> Result<MonitorOutcome, MonitorError> {
        verify_signed_tree_head(head, &self.verifying_key).map_err(MonitorError::InvalidHead)?;
        if head.log_id != self.log_id {
            return Err(MonitorError::LogIdMismatch { expected: self.log_id.clone(), actual: head.log_id.clone() });
        }

        let Some(trusted) = &self.trusted_head else {
            self.trusted_head = Some(head.clone());
            return Ok(MonitorOutcome::FirstContact { tree_size: head.tree_size, root_hash: head.root_hash.clone() });
        };

        if let Some(evidence) = detect_split_view(trusted, head) {
            return Ok(MonitorOutcome::Alert(KeyTransparencyAlert::SplitView(evidence)));
        }

        if head.tree_size < trusted.tree_size {
            return Ok(MonitorOutcome::Alert(KeyTransparencyAlert::Rollback {
                trusted_size: trusted.tree_size,
                observed_size: head.tree_size,
            }));
        }

        if head.tree_size == trusted.tree_size {
            return Ok(MonitorOutcome::NoChange);
        }

        let Some(proof) = consistency else {
            return Ok(MonitorOutcome::Alert(KeyTransparencyAlert::Inconsistent {
                trusted_size: trusted.tree_size,
                observed_size: head.tree_size,
                reason: KeyTransparencyError::InvalidProof("missing consistency proof"),
            }));
        };
        if proof.first_size != trusted.tree_size
            || proof.second_size != head.tree_size
            || proof.first_root != trusted.root_hash
            || proof.second_root != head.root_hash
        {
            return Ok(MonitorOutcome::Alert(KeyTransparencyAlert::Inconsistent {
                trusted_size: trusted.tree_size,
                observed_size: head.tree_size,
                reason: KeyTransparencyError::InvalidProof("consistency proof does not bind trusted heads"),
            }));
        }
        if let Err(reason) = verify_consistency(proof) {
            return Ok(MonitorOutcome::Alert(KeyTransparencyAlert::Inconsistent {
                trusted_size: trusted.tree_size,
                observed_size: head.tree_size,
                reason,
            }));
        }

        let previous_size = trusted.tree_size;
        self.trusted_head = Some(head.clone());
        Ok(MonitorOutcome::Advanced { previous_size, new_size: head.tree_size })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_transparency::{KeyBinding, KeyTransparencyLog};
    use ed25519_dalek::SigningKey;

    fn signing_key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn binding(index: usize) -> KeyBinding {
        KeyBinding {
            user_id: format!("@user{index}:example.org"),
            device_id: format!("DEVICE{index}"),
            key_id: format!("ed25519:DEVICE{index}"),
            public_key: format!("pubkey-{index}"),
        }
    }

    fn log_with(size: usize) -> KeyTransparencyLog {
        let mut log = KeyTransparencyLog::new("log.example.org", signing_key());
        for index in 0..size {
            log.append(&binding(index)).unwrap();
        }
        log
    }

    fn monitor() -> KeyTransparencyMonitor {
        KeyTransparencyMonitor::new("log.example.org", signing_key().verifying_key())
    }

    #[test]
    fn first_contact_pins_and_equal_head_is_no_change() {
        let mut monitor = monitor();
        let head = log_with(3).signed_tree_head(1_000);
        assert_eq!(
            monitor.observe(&head, None).unwrap(),
            MonitorOutcome::FirstContact { tree_size: 3, root_hash: head.root_hash.clone() }
        );
        assert_eq!(monitor.observe(&head, None).unwrap(), MonitorOutcome::NoChange);
        assert_eq!(monitor.trusted_head(), Some(&head));
    }

    #[test]
    fn valid_advance_updates_trusted_head() {
        let mut monitor = monitor();
        let first = log_with(3);
        let head_one = first.signed_tree_head(1_000);
        monitor.observe(&head_one, None).unwrap();

        let mut advanced = log_with(3);
        advanced.append(&binding(3)).unwrap();
        advanced.append(&binding(4)).unwrap();
        let head_two = advanced.signed_tree_head(2_000);
        let proof = advanced.consistency_proof(3).unwrap();

        assert_eq!(
            monitor.observe(&head_two, Some(&proof)).unwrap(),
            MonitorOutcome::Advanced { previous_size: 3, new_size: 5 }
        );
        assert_eq!(monitor.trusted_head(), Some(&head_two));
    }

    #[test]
    fn split_view_alerts_and_keeps_trusted_head() {
        let mut monitor = monitor();
        let head_one = log_with(4).signed_tree_head(1_000);
        monitor.observe(&head_one, None).unwrap();

        let mut other = log_with(3);
        other.append(&binding(99)).unwrap();
        let head_two = other.signed_tree_head(1_000);

        match monitor.observe(&head_two, None).unwrap() {
            MonitorOutcome::Alert(KeyTransparencyAlert::SplitView(EquivocationEvidence::SplitView {
                tree_size: 4,
                ..
            })) => {}
            other => panic!("expected split view alert, got {other:?}"),
        }
        assert_eq!(monitor.trusted_head(), Some(&head_one));
    }

    #[test]
    fn rollback_alerts_without_rewriting_trust_state() {
        let mut monitor = monitor();
        let large = log_with(4).signed_tree_head(1_000);
        monitor.observe(&large, None).unwrap();
        let small = log_with(3).signed_tree_head(1_000);
        assert_eq!(
            monitor.observe(&small, None).unwrap(),
            MonitorOutcome::Alert(KeyTransparencyAlert::Rollback { trusted_size: 4, observed_size: 3 })
        );
        assert_eq!(monitor.trusted_head(), Some(&large));
    }

    #[test]
    fn missing_or_mismatched_consistency_alerts() {
        let mut monitor = monitor();
        monitor.observe(&log_with(2).signed_tree_head(1_000), None).unwrap();
        let head = log_with(4).signed_tree_head(2_000);
        assert!(matches!(
            monitor.observe(&head, None).unwrap(),
            MonitorOutcome::Alert(KeyTransparencyAlert::Inconsistent { .. })
        ));

        let wrong_proof = log_with(4).consistency_proof(1).unwrap();
        assert!(matches!(
            monitor.observe(&head, Some(&wrong_proof)).unwrap(),
            MonitorOutcome::Alert(KeyTransparencyAlert::Inconsistent { .. })
        ));
        assert_eq!(monitor.trusted_head().unwrap().tree_size, 2);
    }

    #[test]
    fn tampered_consistency_proof_is_an_alert() {
        let mut monitor = monitor();
        monitor.observe(&log_with(3).signed_tree_head(1_000), None).unwrap();
        let log = log_with(6);
        let head = log.signed_tree_head(2_000);
        let mut proof = log.consistency_proof(3).unwrap();
        proof.proof[0] = "AAAA".to_string();
        assert!(matches!(
            monitor.observe(&head, Some(&proof)).unwrap(),
            MonitorOutcome::Alert(KeyTransparencyAlert::Inconsistent { .. })
        ));
        assert_eq!(monitor.trusted_head().unwrap().tree_size, 3);
    }

    #[test]
    fn bad_signature_or_log_id_is_rejected() {
        let mut monitor = monitor();
        let mut head = log_with(2).signed_tree_head(1_000);
        head.signature = "AAAA".to_string();
        assert!(matches!(monitor.observe(&head, None), Err(MonitorError::InvalidHead(_))));
        assert!(monitor.trusted_head().is_none());

        let mut other_log = KeyTransparencyLog::new("other.example.org", signing_key());
        other_log.append(&binding(0)).unwrap();
        let other_head = other_log.signed_tree_head(1_000);
        assert!(matches!(monitor.observe(&other_head, None), Err(MonitorError::LogIdMismatch { .. })));
    }
}
