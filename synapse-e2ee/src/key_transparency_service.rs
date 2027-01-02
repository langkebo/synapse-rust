//! Database-backed Key Transparency service (Top 10 #5).
//!
//! Bridges the in-memory proof prototype in [`crate::key_transparency`] with
//! the append-only storage tables in `synapse-storage::key_transparency`. The
//! service owns the STH signing key; every read rebuilds the Merkle tree from
//! the persisted leaf hashes, so proofs are verifiable against a head that is
//! itself persisted (and therefore cannot silently change after a restart).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{SigningKey, VerifyingKey};
use sqlx::PgPool;
use synapse_storage::key_transparency::{
    KeyTransparencyEntryRow, KeyTransparencyStorage, NewKeyTransparencyEntry, NewKeyTransparencyGossipObservation,
    NewKeyTransparencyHead,
};
use thiserror::Error;

use crate::key_transparency::{
    verify_signed_tree_head, ConsistencyProof, InclusionProof, KeyBinding, KeyTransparencyError, KeyTransparencyLog,
    SignedTreeHead,
};

/// Errors returned by [`KeyTransparencyService`].
#[derive(Debug, Error)]
pub enum KeyTransparencyServiceError {
    /// A database operation failed.
    #[error("key transparency storage error: {0}")]
    Storage(String),
    /// The underlying Merkle log rejected an operation.
    #[error(transparent)]
    Log(#[from] KeyTransparencyError),
    /// No entry exists for the requested device key.
    #[error("key transparency entry not found")]
    EntryNotFound,
    /// The persisted head is larger than the leaf set (storage rolled back).
    #[error("key transparency log shrank: persisted tree_size={persisted}, leaves={leaves}")]
    LogShrank {
        /// Persisted tree size.
        persisted: u64,
        /// Current leaf count.
        leaves: u64,
    },
    /// Two signed heads of the same size carry different roots.
    #[error("key transparency split view detected at tree_size={tree_size}: {first_root} != {second_root}")]
    SplitView {
        /// Tree size where the two views diverge.
        tree_size: u64,
        /// Root of the first view.
        first_root: String,
        /// Root of the second view.
        second_root: String,
    },
    /// A signed tree head failed signature or shape validation.
    #[error("invalid signed tree head: {0}")]
    InvalidHead(String),
    /// Witness quorum must be at least one distinct witness.
    #[error("witness quorum must be greater than 0")]
    InvalidQuorum,
}

impl From<sqlx::Error> for KeyTransparencyServiceError {
    fn from(err: sqlx::Error) -> Self {
        Self::Storage(err.to_string())
    }
}

/// Result of comparing a witness STH with the local log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GossipVerdict {
    /// Witness reports the same tree size and root as the local log.
    Matches,
    /// Witness is behind the local log but agrees on every size we know.
    RemoteBehind,
    /// Witness is ahead of the local log.
    RemoteAhead,
}

/// Verifying key advertised to clients.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyTransparencyVerificationKey {
    /// Log identifier the key signs for.
    pub log_id: String,
    /// Always `ed25519`.
    pub algorithm: String,
    /// Base64-encoded Ed25519 public key.
    pub public_key: String,
}

/// Inclusion proof bundle returned by the query endpoints.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InclusionBundle {
    /// Signed tree head the proof verifies against.
    pub head: SignedTreeHead,
    /// Inclusion proof for the requested leaf.
    pub proof: InclusionProof,
}

/// Consistency proof bundle returned by the query endpoint.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ConsistencyBundle {
    /// Signed tree head the proof extends to.
    pub head: SignedTreeHead,
    /// Consistency proof from the requested earlier size.
    pub proof: ConsistencyProof,
}

/// Entry lookup bundle: the stored binding plus its inclusion proof.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EntryBundle {
    /// Stored binding metadata.
    pub entry: KeyTransparencyEntryView,
    /// Signed tree head the proof verifies against.
    pub head: SignedTreeHead,
    /// Inclusion proof for `entry.leaf_index`.
    pub inclusion_proof: InclusionProof,
}

/// Public gossip arbitration state for the current signed tree head.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GossipStatus {
    /// Current local signed tree head.
    pub head: SignedTreeHead,
    /// Distinct witnesses required to confirm equivocation.
    pub quorum_required: usize,
    /// Conflicting roots grouped by distinct witnesses, strongest first.
    pub conflicts: Vec<WitnessQuorumStatus>,
}

/// Quorum arbitration result for one conflicting root observed at a tree size.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WitnessQuorumStatus {
    /// Tree size where witnesses disagree with the local root.
    pub tree_size: u64,
    /// Root published by the local log.
    pub local_root: String,
    /// Conflicting root reported by one or more witnesses.
    pub conflicting_root: String,
    /// Distinct witness origins that reported `conflicting_root`.
    pub witnesses: Vec<String>,
    /// Distinct witnesses required to confirm equivocation.
    pub quorum_required: usize,
    /// Whether `witnesses.len() >= quorum_required`.
    pub confirmed: bool,
}

/// JSON view of a stored binding (matches the leaf serialisation).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyTransparencyEntryView {
    /// Log identifier.
    pub log_id: String,
    /// Zero-based leaf index.
    pub leaf_index: u64,
    /// Matrix user ID.
    pub user_id: String,
    /// Matrix device ID.
    pub device_id: String,
    /// Matrix key ID.
    pub key_id: String,
    /// Base64 public key material.
    pub public_key: String,
}

/// Database-backed transparency log service.
#[derive(Clone)]
pub struct KeyTransparencyService {
    storage: KeyTransparencyStorage,
    log_id: String,
    signing_key: SigningKey,
}

impl KeyTransparencyService {
    /// Create a service bound to a log id and a 32-byte Ed25519 seed.
    pub fn new(pool: &Arc<PgPool>, log_id: impl Into<String>, signing_key_seed: [u8; 32]) -> Self {
        Self {
            storage: KeyTransparencyStorage::new(pool),
            log_id: log_id.into(),
            signing_key: SigningKey::from_bytes(&signing_key_seed),
        }
    }

    /// Log identifier this service signs for.
    pub fn log_id(&self) -> &str {
        &self.log_id
    }

    /// Public key clients use to verify signed tree heads.
    pub fn verification_key(&self) -> KeyTransparencyVerificationKey {
        KeyTransparencyVerificationKey {
            log_id: self.log_id.clone(),
            algorithm: "ed25519".to_string(),
            public_key: STANDARD.encode(self.signing_key.verifying_key().to_bytes()),
        }
    }

    fn verifying_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    async fn load_log(&self) -> Result<KeyTransparencyLog, KeyTransparencyServiceError> {
        let raw = self.storage.leaf_hashes(&self.log_id).await?;
        let mut leaves = Vec::with_capacity(raw.len());
        for hash in raw {
            let fixed: [u8; 32] = hash
                .as_slice()
                .try_into()
                .map_err(|_| KeyTransparencyServiceError::Storage("stored leaf hash is not 32 bytes".to_string()))?;
            leaves.push(fixed);
        }
        Ok(KeyTransparencyLog::from_leaf_hashes(self.log_id.clone(), self.signing_key.clone(), leaves))
    }

    fn head_from_row(
        row: &synapse_storage::key_transparency::KeyTransparencyHeadRow,
    ) -> Result<SignedTreeHead, KeyTransparencyServiceError> {
        let root: [u8; 32] = row
            .root_hash
            .as_slice()
            .try_into()
            .map_err(|_| KeyTransparencyServiceError::Storage("stored root hash is not 32 bytes".to_string()))?;
        Ok(SignedTreeHead {
            log_id: row.log_id.clone(),
            tree_size: row.tree_size as u64,
            root_hash: STANDARD.encode(root),
            timestamp_ms: row.signed_ts,
            signature: row.signature.clone(),
        })
    }

    /// Load the persisted head for the current tree size, or sign and persist
    /// a new one when new leaves were appended since the last head.
    async fn ensure_head(&self, log: &KeyTransparencyLog) -> Result<SignedTreeHead, KeyTransparencyServiceError> {
        let tree_size = log.tree_size();
        if let Some(existing) = self.storage.latest_head(&self.log_id).await? {
            let head = Self::head_from_row(&existing)?;
            if head.tree_size > tree_size {
                return Err(KeyTransparencyServiceError::LogShrank { persisted: head.tree_size, leaves: tree_size });
            }
            if head.tree_size == tree_size {
                let expected = STANDARD.encode(log.root_hash());
                if head.root_hash != expected {
                    return Err(KeyTransparencyServiceError::SplitView {
                        tree_size,
                        first_root: head.root_hash,
                        second_root: expected,
                    });
                }
                return Ok(head);
            }
        }
        let head = log.signed_tree_head(synapse_common::current_timestamp_millis());
        let root = decode_root(&head.root_hash)?;
        let inserted = self
            .storage
            .insert_head(&NewKeyTransparencyHead {
                log_id: &self.log_id,
                tree_size: tree_size as i64,
                root_hash: &root,
                signed_ts: head.timestamp_ms,
                signature: &head.signature,
            })
            .await?;
        if !inserted {
            // Another worker raced us to publish this size. Re-read and require
            // the roots to match; a mismatch is a split view, never ignored.
            if let Some(existing) = self.storage.get_head(&self.log_id, tree_size as i64).await? {
                let persisted = Self::head_from_row(&existing)?;
                if persisted.root_hash != head.root_hash {
                    return Err(KeyTransparencyServiceError::SplitView {
                        tree_size,
                        first_root: persisted.root_hash,
                        second_root: head.root_hash,
                    });
                }
                return Ok(persisted);
            }
        }
        Ok(head)
    }

    /// Append a device-key binding; idempotent on the same binding.
    pub async fn append_binding(&self, binding: &KeyBinding) -> Result<u64, KeyTransparencyServiceError> {
        let leaf_hash = binding.leaf_hash()?;
        let index = self
            .storage
            .append_entry(&NewKeyTransparencyEntry {
                log_id: &self.log_id,
                user_id: &binding.user_id,
                device_id: &binding.device_id,
                key_id: &binding.key_id,
                public_key: &binding.public_key,
                leaf_hash: &leaf_hash,
            })
            .await?;
        Ok(index)
    }

    /// Current signed tree head.
    pub async fn current_head(&self) -> Result<SignedTreeHead, KeyTransparencyServiceError> {
        let log = self.load_log().await?;
        self.ensure_head(&log).await
    }

    /// Inclusion proof for `leaf_index` together with the head it verifies against.
    pub async fn inclusion_proof(&self, leaf_index: u64) -> Result<InclusionBundle, KeyTransparencyServiceError> {
        let log = self.load_log().await?;
        let head = self.ensure_head(&log).await?;
        let proof = log.inclusion_proof(leaf_index)?;
        Ok(InclusionBundle { head, proof })
    }

    /// Consistency proof from `first_size` to the current tree.
    pub async fn consistency_proof(&self, first_size: u64) -> Result<ConsistencyBundle, KeyTransparencyServiceError> {
        let log = self.load_log().await?;
        let head = self.ensure_head(&log).await?;
        let proof = log.consistency_proof(first_size)?;
        Ok(ConsistencyBundle { head, proof })
    }

    /// Look up the newest binding for `(user_id, device_id)` and prove inclusion.
    ///
    /// When `key_id` is `None` the newest key for the device (any key id) is
    /// used; when provided, only that exact key id matches.
    pub async fn entry_bundle(
        &self,
        user_id: &str,
        device_id: &str,
        key_id: Option<&str>,
    ) -> Result<EntryBundle, KeyTransparencyServiceError> {
        let entries = self.storage.entries_for_user(&self.log_id, user_id).await?;
        let entry = entries
            .into_iter()
            .rev()
            .find(|row| row.device_id == device_id && key_id.is_none_or(|wanted| row.key_id == wanted))
            .ok_or(KeyTransparencyServiceError::EntryNotFound)?;
        let log = self.load_log().await?;
        let head = self.ensure_head(&log).await?;
        let inclusion_proof = log.inclusion_proof(entry.leaf_index as u64)?;
        Ok(EntryBundle { entry: Self::entry_view(&entry), head, inclusion_proof })
    }

    fn entry_view(row: &KeyTransparencyEntryRow) -> KeyTransparencyEntryView {
        KeyTransparencyEntryView {
            log_id: row.log_id.clone(),
            leaf_index: row.leaf_index as u64,
            user_id: row.user_id.clone(),
            device_id: row.device_id.clone(),
            key_id: row.key_id.clone(),
            public_key: row.public_key.clone(),
        }
    }

    /// Verify a witness STH, persist the observation and compare it with the
    /// local log. Returns [`KeyTransparencyServiceError::SplitView`] when the
    /// witness contradicts a root this server has already signed.
    pub async fn observe_remote_head(
        &self,
        remote: &SignedTreeHead,
        source: &str,
    ) -> Result<GossipVerdict, KeyTransparencyServiceError> {
        if remote.log_id != self.log_id {
            return Err(KeyTransparencyServiceError::InvalidHead(format!(
                "log_id mismatch: got {}, expected {}",
                remote.log_id, self.log_id
            )));
        }
        verify_signed_tree_head(remote, &self.verifying_key())
            .map_err(|err| KeyTransparencyServiceError::InvalidHead(err.to_string()))?;
        self.storage
            .record_gossip_observation(&NewKeyTransparencyGossipObservation {
                log_id: &self.log_id,
                tree_size: remote.tree_size as i64,
                root_hash: &remote.root_hash,
                source,
                signed_ts: remote.timestamp_ms,
                signature: &remote.signature,
            })
            .await?;

        let log = self.load_log().await?;
        let local_head = self.ensure_head(&log).await?;
        if let Some(existing) = self.storage.get_head(&self.log_id, remote.tree_size as i64).await? {
            let persisted = Self::head_from_row(&existing)?;
            if persisted.root_hash != remote.root_hash {
                return Err(KeyTransparencyServiceError::SplitView {
                    tree_size: remote.tree_size,
                    first_root: persisted.root_hash,
                    second_root: remote.root_hash.clone(),
                });
            }
        }
        if let Some(evidence) = crate::key_transparency::detect_split_view(&local_head, remote) {
            return match evidence {
                crate::key_transparency::EquivocationEvidence::SplitView {
                    tree_size, first_root, second_root, ..
                } => Err(KeyTransparencyServiceError::SplitView { tree_size, first_root, second_root }),
            };
        }
        if remote.tree_size < local_head.tree_size {
            Ok(GossipVerdict::RemoteBehind)
        } else if remote.tree_size > local_head.tree_size {
            Ok(GossipVerdict::RemoteAhead)
        } else {
            Ok(GossipVerdict::Matches)
        }
    }

    /// List observations contradicting `root_hash` for a given tree size.
    pub async fn conflicting_observations(
        &self,
        tree_size: u64,
        root_hash: &str,
    ) -> Result<Vec<synapse_storage::key_transparency::KeyTransparencyGossipRow>, KeyTransparencyServiceError> {
        Ok(self.storage.conflicting_observations(&self.log_id, tree_size as i64, root_hash).await?)
    }

    /// Group persisted witness conflicts by conflicting root and count distinct
    /// witness sources. A root is quorum-confirmed once at least `quorum`
    /// distinct witnesses report it for the same tree size.
    pub async fn arbitrate_witness_quorum(
        &self,
        tree_size: u64,
        local_root: &str,
        quorum: usize,
    ) -> Result<Vec<WitnessQuorumStatus>, KeyTransparencyServiceError> {
        if quorum == 0 {
            return Err(KeyTransparencyServiceError::InvalidQuorum);
        }
        let rows = self.conflicting_observations(tree_size, local_root).await?;
        Ok(build_witness_quorum_statuses(rows, tree_size, local_root, quorum))
    }

    /// Return the current signed tree head together with quorum-ranked
    /// conflicting roots observed by gossip witnesses.
    pub async fn gossip_status(&self, quorum: usize) -> Result<GossipStatus, KeyTransparencyServiceError> {
        if quorum == 0 {
            return Err(KeyTransparencyServiceError::InvalidQuorum);
        }
        let head = self.current_head().await?;
        let conflicts = self.arbitrate_witness_quorum(head.tree_size, &head.root_hash, quorum).await?;
        Ok(GossipStatus { head, quorum_required: quorum, conflicts })
    }
}

/// Pure grouping logic for witness arbitration, kept separate from storage so
/// distinct-source deduplication and quorum thresholds are unit-testable.
fn build_witness_quorum_statuses(
    rows: Vec<synapse_storage::key_transparency::KeyTransparencyGossipRow>,
    tree_size: u64,
    local_root: &str,
    quorum: usize,
) -> Vec<WitnessQuorumStatus> {
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in rows {
        groups.entry(row.root_hash).or_default().insert(row.source);
    }
    let mut statuses: Vec<WitnessQuorumStatus> = groups
        .into_iter()
        .map(|(conflicting_root, sources)| {
            let witnesses: Vec<String> = sources.into_iter().collect();
            WitnessQuorumStatus {
                tree_size,
                local_root: local_root.to_string(),
                conflicting_root,
                confirmed: witnesses.len() >= quorum,
                witnesses,
                quorum_required: quorum,
            }
        })
        .collect();
    statuses.sort_by(|a, b| {
        b.witnesses.len().cmp(&a.witnesses.len()).then_with(|| a.conflicting_root.cmp(&b.conflicting_root))
    });
    statuses
}

fn decode_root(root_base64: &str) -> Result<[u8; 32], KeyTransparencyServiceError> {
    let decoded = STANDARD
        .decode(root_base64)
        .map_err(|_| KeyTransparencyServiceError::InvalidHead("root_hash is not base64".to_string()))?;
    decoded.try_into().map_err(|_| KeyTransparencyServiceError::InvalidHead("root_hash is not 32 bytes".to_string()))
}

/// Helper used by the device-key upload decorator to derive the leaf binding
/// for an Ed25519 device key. Kept here so the binding shape cannot drift from
/// the leaf hashing rule.
pub fn binding_for_device_key(user_id: &str, device_id: &str, key_id: &str, public_key: &str) -> KeyBinding {
    KeyBinding {
        user_id: user_id.to_string(),
        device_id: device_id.to_string(),
        key_id: key_id.to_string(),
        public_key: public_key.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synapse_storage::key_transparency::KeyTransparencyGossipRow;

    fn row(source: &str, root_hash: &str) -> KeyTransparencyGossipRow {
        KeyTransparencyGossipRow {
            source: source.to_string(),
            tree_size: 2,
            root_hash: root_hash.to_string(),
            signed_ts: 100,
            signature: "sig".to_string(),
            observed_ts: 200,
        }
    }

    #[test]
    fn witness_quorum_counts_distinct_sources_per_conflicting_root() {
        let statuses = build_witness_quorum_statuses(
            vec![
                row("https://w1.example", "evil-root"),
                row("https://w1.example", "evil-root"),
                row("https://w2.example", "evil-root"),
                row("https://w3.example", "other-root"),
            ],
            2,
            "local-root",
            2,
        );
        assert_eq!(statuses.len(), 2);
        assert_eq!(statuses[0].conflicting_root, "evil-root");
        assert_eq!(statuses[0].witnesses, vec!["https://w1.example", "https://w2.example"]);
        assert_eq!(statuses[0].quorum_required, 2);
        assert!(statuses[0].confirmed);
        assert_eq!(statuses[1].conflicting_root, "other-root");
        assert_eq!(statuses[1].witnesses, vec!["https://w3.example"]);
        assert!(!statuses[1].confirmed);
    }

    #[test]
    fn one_witness_cannot_reach_a_higher_quorum_by_repeating_observations() {
        let statuses = build_witness_quorum_statuses(
            vec![row("https://w1.example", "evil-root"), row("https://w1.example", "evil-root")],
            2,
            "local-root",
            2,
        );
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].witnesses, vec!["https://w1.example"]);
        assert!(!statuses[0].confirmed);
    }
}
