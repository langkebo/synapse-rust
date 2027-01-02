//! Prototype append-only Merkle key-transparency log (Top 10 #5).
//!
//! This module is transport-agnostic: it provides the verifiable log and
//! proof primitives that a homeserver notary endpoint and Matrix clients can
//! consume. It implements RFC 6962-style domain-separated Merkle hashing,
//! Ed25519 signed tree heads, inclusion proofs, consistency proofs and
//! split-view (equivocation) detection. Storage, gossip and HTTP wiring are
//! intentionally outside this prototype.

use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, Verifier};
pub use ed25519_dalek::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// RFC 6962 leaf hash domain-separation prefix.
const LEAF_PREFIX: u8 = 0x00;
/// RFC 6962 internal-node hash domain-separation prefix.
const NODE_PREFIX: u8 = 0x01;
/// Domain-separation tag for signed tree heads.
const STH_DOMAIN: &[u8] = b"synapse.keytransparency.sth.v1";

/// Base64 codec used for hashes and signatures (accepts padded or unpadded).
const HASH_BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Errors produced by the key-transparency prototype.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum KeyTransparencyError {
    /// The leaf payload could not be serialised.
    #[error("failed to serialise key binding: {0}")]
    Serialize(String),
    /// A leaf index referenced outside the current tree.
    #[error("leaf index {index} out of bounds for tree size {tree_size}")]
    IndexOutOfBounds {
        /// Requested leaf index.
        index: u64,
        /// Current tree size.
        tree_size: u64,
    },
    /// A proof could not be verified against the supplied tree head.
    #[error("proof verification failed: {0}")]
    InvalidProof(&'static str),
    /// A hash field was malformed or had the wrong length.
    #[error("invalid hash field: {0}")]
    InvalidHash(&'static str),
    /// A base64 signature field was malformed.
    #[error("invalid base64 field: {0}")]
    InvalidBase64(&'static str),
    /// A signature failed verification.
    #[error("invalid tree head signature")]
    InvalidSignature,
    /// A consistency proof requested an impossible pair of tree sizes.
    #[error("invalid consistency range: first_size={first_size}, second_size={second_size}")]
    InvalidRange {
        /// Earlier tree size.
        first_size: u64,
        /// Current tree size.
        second_size: u64,
    },
}

/// A key binding committed to the transparency log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBinding {
    /// Matrix user ID owning the device key.
    pub user_id: String,
    /// Matrix device ID.
    pub device_id: String,
    /// Matrix key ID (for example `ed25519:DEVICE`).
    pub key_id: String,
    /// Base64 public key material.
    pub public_key: String,
}

impl KeyBinding {
    /// Hash the JSON encoding of this binding into a Merkle leaf hash.
    pub fn leaf_hash(&self) -> Result<[u8; 32], KeyTransparencyError> {
        let encoded = serde_json::to_vec(self).map_err(|err| KeyTransparencyError::Serialize(err.to_string()))?;
        Ok(hash_leaf(&encoded))
    }
}

/// A signed tree head published by the transparency log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedTreeHead {
    /// Stable identifier of the log instance.
    pub log_id: String,
    /// Number of leaves covered by this head.
    pub tree_size: u64,
    /// Base64-encoded Merkle root hash.
    pub root_hash: String,
    /// Unix timestamp in milliseconds when the head was signed.
    pub timestamp_ms: i64,
    /// Base64-encoded Ed25519 signature over the domain-separated payload.
    pub signature: String,
}

/// An inclusion proof for one leaf in a Merkle log of `tree_size` entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InclusionProof {
    /// Leaf index (0-based append order).
    pub leaf_index: u64,
    /// Log size covered by the proof.
    pub tree_size: u64,
    /// Base64-encoded leaf hash.
    pub leaf_hash: String,
    /// Bottom-up sibling hashes (base64-encoded).
    pub audit_path: Vec<String>,
}

/// A consistency proof that a larger tree extends an earlier tree head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsistencyProof {
    /// Earlier tree size.
    pub first_size: u64,
    /// Current (larger or equal) tree size.
    pub second_size: u64,
    /// Base64-encoded root hash of the earlier tree.
    pub first_root: String,
    /// Base64-encoded root hash of the current tree.
    pub second_root: String,
    /// RFC 6962 consistency audit path (base64-encoded).
    pub proof: Vec<String>,
}

/// Evidence that a log presented two incompatible views to a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EquivocationEvidence {
    /// Two signed heads of the same size carry different root hashes.
    SplitView {
        /// Log identifier the two heads claim to belong to.
        log_id: String,
        /// Tree size both heads claim to cover.
        tree_size: u64,
        /// Root hash from the first head.
        first_root: String,
        /// Root hash from the second head.
        second_root: String,
    },
}

/// In-memory append-only key-transparency log with Ed25519 signed heads.
pub struct KeyTransparencyLog {
    log_id: String,
    signing_key: SigningKey,
    leaves: Vec<[u8; 32]>,
}

impl KeyTransparencyLog {
    /// Create an empty log with a stable identifier and signing key.
    pub fn new(log_id: impl Into<String>, signing_key: SigningKey) -> Self {
        Self { log_id: log_id.into(), signing_key, leaves: Vec::new() }
    }

    /// Identifier embedded in every signed tree head.
    pub fn log_id(&self) -> &str {
        &self.log_id
    }

    /// Number of appended bindings.
    pub fn tree_size(&self) -> u64 {
        self.leaves.len() as u64
    }

    /// Current root hash of the tree.
    pub fn root_hash(&self) -> [u8; 32] {
        subtree_hash(&self.leaves)
    }

    /// Append a key binding and return its 0-based leaf index.
    pub fn append(&mut self, binding: &KeyBinding) -> Result<u64, KeyTransparencyError> {
        let leaf_hash = binding.leaf_hash()?;
        let index = self.leaves.len() as u64;
        self.leaves.push(leaf_hash);
        Ok(index)
    }

    /// Sign the current tree head at `timestamp_ms`.
    pub fn signed_tree_head(&self, timestamp_ms: i64) -> SignedTreeHead {
        let tree_size = self.tree_size();
        let root_hash = self.root_hash();
        let payload = tree_head_payload(&self.log_id, tree_size, &root_hash, timestamp_ms);
        let signature = self.signing_key.sign(&payload);
        SignedTreeHead {
            log_id: self.log_id.clone(),
            tree_size,
            root_hash: HASH_BASE64.encode(root_hash),
            timestamp_ms,
            signature: HASH_BASE64.encode(signature.to_bytes()),
        }
    }

    /// Build an inclusion proof for the binding at `index`.
    pub fn inclusion_proof(&self, index: u64) -> Result<InclusionProof, KeyTransparencyError> {
        let tree_size = self.tree_size();
        if index >= tree_size {
            return Err(KeyTransparencyError::IndexOutOfBounds { index, tree_size });
        }
        let index_usize =
            usize::try_from(index).map_err(|_| KeyTransparencyError::IndexOutOfBounds { index, tree_size })?;
        let mut audit_path = Vec::new();
        collect_inclusion_path(&self.leaves, index_usize, &mut audit_path);
        Ok(InclusionProof {
            leaf_index: index,
            tree_size,
            leaf_hash: HASH_BASE64.encode(self.leaves[index_usize]),
            audit_path: audit_path.iter().map(|hash| HASH_BASE64.encode(hash)).collect(),
        })
    }

    /// Build a consistency proof showing the current tree extends `first_size`.
    pub fn consistency_proof(&self, first_size: u64) -> Result<ConsistencyProof, KeyTransparencyError> {
        let second_size = self.tree_size();
        if first_size == 0 || first_size > second_size {
            return Err(KeyTransparencyError::InvalidRange { first_size, second_size });
        }
        let first_usize =
            usize::try_from(first_size).map_err(|_| KeyTransparencyError::InvalidRange { first_size, second_size })?;
        let mut proof = Vec::new();
        if first_size < second_size {
            collect_consistency_subproof(first_usize, &self.leaves, true, &mut proof);
        }
        Ok(ConsistencyProof {
            first_size,
            second_size,
            first_root: HASH_BASE64.encode(subtree_hash(&self.leaves[..first_usize])),
            second_root: HASH_BASE64.encode(self.root_hash()),
            proof: proof.iter().map(|hash| HASH_BASE64.encode(hash)).collect(),
        })
    }

    /// Rebuild a log from immutable leaf hashes loaded out of persisted storage.
    ///
    /// This is the bridge between the in-memory proof prototype and the
    /// database-backed service: the caller passes the stored leaf hashes in
    /// `leaf_index` order so proofs stay byte-for-byte compatible with the
    /// append path.
    pub fn from_leaf_hashes(log_id: impl Into<String>, signing_key: SigningKey, leaves: Vec<[u8; 32]>) -> Self {
        Self { log_id: log_id.into(), signing_key, leaves }
    }

    /// Borrow the leaf hashes in append order.
    pub fn leaf_hashes(&self) -> &[[u8; 32]] {
        &self.leaves
    }
}

/// Compute an RFC 6962 leaf hash for `data`.
pub fn hash_leaf(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update([LEAF_PREFIX]);
    hasher.update(data);
    hasher.finalize().into()
}

/// Compute the root hash of an empty Merkle tree (`SHA256("")`).
pub fn hash_empty_tree() -> [u8; 32] {
    Sha256::digest([]).into()
}

fn hash_children(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update([NODE_PREFIX]);
    hasher.update(left);
    hasher.update(right);
    hasher.finalize().into()
}

fn largest_power_of_two_less_than(n: usize) -> usize {
    let mut k = 1;
    while (k << 1) < n {
        k <<= 1;
    }
    k
}

fn subtree_hash(leaves: &[[u8; 32]]) -> [u8; 32] {
    match leaves.len() {
        0 => hash_empty_tree(),
        1 => leaves[0],
        n => {
            let k = largest_power_of_two_less_than(n);
            hash_children(&subtree_hash(&leaves[..k]), &subtree_hash(&leaves[k..]))
        }
    }
}

fn collect_inclusion_path(leaves: &[[u8; 32]], index: usize, out: &mut Vec<[u8; 32]>) {
    if leaves.len() <= 1 {
        return;
    }
    let k = largest_power_of_two_less_than(leaves.len());
    if index < k {
        collect_inclusion_path(&leaves[..k], index, out);
        out.push(subtree_hash(&leaves[k..]));
    } else {
        collect_inclusion_path(&leaves[k..], index - k, out);
        out.push(subtree_hash(&leaves[..k]));
    }
}

fn collect_consistency_subproof(first_size: usize, leaves: &[[u8; 32]], complete: bool, out: &mut Vec<[u8; 32]>) {
    if first_size == leaves.len() {
        if !complete {
            out.push(subtree_hash(leaves));
        }
        return;
    }
    let k = largest_power_of_two_less_than(leaves.len());
    if first_size <= k {
        collect_consistency_subproof(first_size, &leaves[..k], complete, out);
        out.push(subtree_hash(&leaves[k..]));
    } else {
        collect_consistency_subproof(first_size - k, &leaves[k..], false, out);
        out.push(subtree_hash(&leaves[..k]));
    }
}

fn tree_head_payload(log_id: &str, tree_size: u64, root_hash: &[u8; 32], timestamp_ms: i64) -> Vec<u8> {
    let mut payload = Vec::with_capacity(STH_DOMAIN.len() + 1 + 8 + log_id.len() + 8 + 32 + 8);
    payload.extend_from_slice(STH_DOMAIN);
    payload.push(0);
    payload.extend_from_slice(&(log_id.len() as u64).to_be_bytes());
    payload.extend_from_slice(log_id.as_bytes());
    payload.extend_from_slice(&tree_size.to_be_bytes());
    payload.extend_from_slice(root_hash);
    payload.extend_from_slice(&timestamp_ms.to_be_bytes());
    payload
}

fn decode_hash(encoded: &str, field: &'static str) -> Result<[u8; 32], KeyTransparencyError> {
    let bytes = HASH_BASE64.decode(encoded).map_err(|_| KeyTransparencyError::InvalidHash(field))?;
    let hash: [u8; 32] = bytes.try_into().map_err(|_| KeyTransparencyError::InvalidHash(field))?;
    Ok(hash)
}

/// Verify the Ed25519 signature and encoding of a signed tree head.
pub fn verify_signed_tree_head(head: &SignedTreeHead, public_key: &VerifyingKey) -> Result<(), KeyTransparencyError> {
    let root_hash = decode_hash(&head.root_hash, "root_hash")?;
    let signature_bytes =
        HASH_BASE64.decode(&head.signature).map_err(|_| KeyTransparencyError::InvalidBase64("signature"))?;
    let signature = Signature::from_slice(&signature_bytes).map_err(|_| KeyTransparencyError::InvalidSignature)?;
    let payload = tree_head_payload(&head.log_id, head.tree_size, &root_hash, head.timestamp_ms);
    public_key.verify(&payload, &signature).map_err(|_| KeyTransparencyError::InvalidSignature)
}

/// Verify an inclusion proof against a base64-encoded root hash.
pub fn verify_inclusion(proof: &InclusionProof, root_hash_base64: &str) -> Result<(), KeyTransparencyError> {
    let root = decode_hash(root_hash_base64, "root_hash")?;
    let leaf = decode_hash(&proof.leaf_hash, "leaf_hash")?;
    if proof.tree_size == 0 || proof.leaf_index >= proof.tree_size {
        return Err(KeyTransparencyError::InvalidProof("leaf index out of range"));
    }
    let mut fn_idx = proof.leaf_index;
    let mut sn_idx = proof.tree_size - 1;
    let mut running = leaf;
    for encoded in &proof.audit_path {
        let sibling = decode_hash(encoded, "audit_path")?;
        if sn_idx == 0 {
            return Err(KeyTransparencyError::InvalidProof("audit path too long"));
        }
        if (fn_idx & 1) == 1 || fn_idx == sn_idx {
            running = hash_children(&sibling, &running);
            while fn_idx != 0 && (fn_idx & 1) == 0 {
                fn_idx >>= 1;
                sn_idx >>= 1;
            }
        } else {
            running = hash_children(&running, &sibling);
        }
        fn_idx >>= 1;
        sn_idx >>= 1;
    }
    if sn_idx == 0 && running == root {
        Ok(())
    } else {
        Err(KeyTransparencyError::InvalidProof("root hash mismatch"))
    }
}

/// Verify that the `second` tree extends the `first` tree without rewriting history.
pub fn verify_consistency(proof: &ConsistencyProof) -> Result<(), KeyTransparencyError> {
    let first_root = decode_hash(&proof.first_root, "first_root")?;
    let second_root = decode_hash(&proof.second_root, "second_root")?;
    if proof.first_size == 0 {
        return if proof.proof.is_empty() && first_root == hash_empty_tree() {
            Ok(())
        } else {
            Err(KeyTransparencyError::InvalidProof("invalid empty tree proof"))
        };
    }
    if proof.first_size > proof.second_size {
        return Err(KeyTransparencyError::InvalidRange {
            first_size: proof.first_size,
            second_size: proof.second_size,
        });
    }
    if proof.first_size == proof.second_size {
        return if proof.proof.is_empty() && first_root == second_root {
            Ok(())
        } else {
            Err(KeyTransparencyError::InvalidProof("equal-size roots differ"))
        };
    }
    let mut path = Vec::with_capacity(proof.proof.len());
    for encoded in &proof.proof {
        path.push(decode_hash(encoded, "consistency_proof")?);
    }
    if proof.first_size.is_power_of_two() {
        path.insert(0, first_root);
    }
    if path.is_empty() {
        return Err(KeyTransparencyError::InvalidProof("empty consistency proof"));
    }
    let mut fn_idx = proof.first_size - 1;
    let mut sn_idx = proof.second_size - 1;
    while (fn_idx & 1) == 1 {
        fn_idx >>= 1;
        sn_idx >>= 1;
    }
    let mut first_running = path[0];
    let mut second_running = path[0];
    for &node in &path[1..] {
        if sn_idx == 0 {
            return Err(KeyTransparencyError::InvalidProof("consistency proof too long"));
        }
        if (fn_idx & 1) == 1 || fn_idx == sn_idx {
            first_running = hash_children(&node, &first_running);
            second_running = hash_children(&node, &second_running);
            while fn_idx != 0 && (fn_idx & 1) == 0 {
                fn_idx >>= 1;
                sn_idx >>= 1;
            }
        } else {
            second_running = hash_children(&second_running, &node);
        }
        fn_idx >>= 1;
        sn_idx >>= 1;
    }
    if sn_idx == 0 && first_running == first_root && second_running == second_root {
        Ok(())
    } else {
        Err(KeyTransparencyError::InvalidProof("consistency root mismatch"))
    }
}

/// Compare two signed tree heads and report a split view when they disagree.
pub fn detect_split_view(first: &SignedTreeHead, second: &SignedTreeHead) -> Option<EquivocationEvidence> {
    if first.log_id == second.log_id && first.tree_size == second.tree_size && first.root_hash != second.root_hash {
        Some(EquivocationEvidence::SplitView {
            log_id: first.log_id.clone(),
            tree_size: first.tree_size,
            first_root: first.root_hash.clone(),
            second_root: second.root_hash.clone(),
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn inclusion_proofs_verify_for_all_shapes() {
        for size in 1..=9 {
            let log = log_with(size);
            let root = HASH_BASE64.encode(log.root_hash());
            for index in 0..size {
                let proof = log.inclusion_proof(index as u64).unwrap();
                assert!(verify_inclusion(&proof, &root).is_ok(), "size={size} index={index}");
            }
        }
    }

    #[test]
    fn tampered_inclusion_proof_is_rejected() {
        let log = log_with(5);
        let root = HASH_BASE64.encode(log.root_hash());
        let mut proof = log.inclusion_proof(2).unwrap();
        let sibling = HASH_BASE64.encode([9u8; 32]);
        proof.audit_path[0] = sibling;
        assert!(verify_inclusion(&proof, &root).is_err());

        let mut proof = log.inclusion_proof(2).unwrap();
        proof.leaf_hash = HASH_BASE64.encode(hash_leaf(b"other"));
        assert!(verify_inclusion(&proof, &root).is_err());
    }

    #[test]
    fn consistency_proofs_verify_for_all_pairs() {
        for second in 1..=12 {
            let log = log_with(second);
            for first in 1..=second {
                let proof = log.consistency_proof(first as u64).unwrap();
                assert!(verify_consistency(&proof).is_ok(), "first={first} second={second}");
            }
        }
    }

    #[test]
    fn tampered_consistency_proof_is_rejected() {
        let log = log_with(8);
        let mut proof = log.consistency_proof(3).unwrap();
        proof.proof[0] = HASH_BASE64.encode([3u8; 32]);
        assert!(verify_consistency(&proof).is_err());

        let mut proof = log.consistency_proof(4).unwrap();
        proof.first_root = HASH_BASE64.encode([4u8; 32]);
        assert!(verify_consistency(&proof).is_err());
    }

    #[test]
    fn signed_tree_head_roundtrip_and_tamper() {
        let log = log_with(4);
        let head = log.signed_tree_head(1_700_000_000_000);
        let verifying_key: VerifyingKey = signing_key().verifying_key();
        assert!(verify_signed_tree_head(&head, &verifying_key).is_ok());

        let mut tampered = head.clone();
        tampered.tree_size += 1;
        assert_eq!(verify_signed_tree_head(&tampered, &verifying_key), Err(KeyTransparencyError::InvalidSignature));

        let other_key = SigningKey::from_bytes(&[8u8; 32]).verifying_key();
        assert!(verify_signed_tree_head(&head, &other_key).is_err());
    }

    #[test]
    fn split_view_detection_flags_conflicting_roots() {
        let first = log_with(4).signed_tree_head(100);
        let mut log = log_with(3);
        log.append(&binding(99)).unwrap();
        let second = log.signed_tree_head(100);
        assert!(detect_split_view(&first, &first).is_none());
        let evidence = detect_split_view(&first, &second).expect("conflicting roots");
        assert!(matches!(evidence, EquivocationEvidence::SplitView { tree_size: 4, .. }));

        let smaller = log_with(3).signed_tree_head(100);
        assert!(detect_split_view(&first, &smaller).is_none());
    }

    #[test]
    fn out_of_bounds_and_invalid_ranges_error() {
        let log = log_with(2);
        assert!(matches!(log.inclusion_proof(2), Err(KeyTransparencyError::IndexOutOfBounds { .. })));
        assert!(matches!(log.consistency_proof(0), Err(KeyTransparencyError::InvalidRange { .. })));
        assert!(matches!(log.consistency_proof(3), Err(KeyTransparencyError::InvalidRange { .. })));
    }
}
