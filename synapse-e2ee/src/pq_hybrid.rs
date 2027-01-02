//! Post-quantum hybrid KEM and dual-signature PoC (Top 10 #6).
//!
//! Implements the ADR-006 building blocks using RustCrypto/well-known crates:
//! - key exchange: X25519 + ML-KEM-768, shared secrets combined with HKDF-SHA256
//!   over a transcript binding both public keys and both ciphertexts;
//! - signatures: Ed25519 + ML-DSA-65, both signatures are mandatory;
//! - capability negotiation: suites missing either post-quantum algorithm are
//!   rejected instead of silently downgrading to classical-only.
//!
//! This module is a standalone PoC: it is not wired into any HTTP endpoint or
//! device-key upload path, and the server never performs client key exchange or
//! signing on behalf of users.

use ed25519_dalek::{
    Signature as Ed25519Signature, Signer as _, SigningKey as Ed25519SigningKey, Verifier as _,
    VerifyingKey as Ed25519VerifyKey,
};
use hkdf::Hkdf;
use ml_dsa::{KeyInit as _, Keypair as _, MlDsa65, Signature as MlDsaSignature};
use ml_kem::kem::{Decapsulate as _, Encapsulate as _, Kem as _};
use ml_kem::ml_kem_768::{DecapsulationKey as MlKem768DecapsulationKey, EncapsulationKey as MlKem768EncapsulationKey};
use ml_kem::{KeyExport as _, MlKem768};
use rand::rngs::OsRng;
use rand::TryRngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use thiserror::Error;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};
use zeroize::Zeroize as _;

/// Hybrid KEM suite identifier advertised in capability negotiation.
pub const HYBRID_KEM_ALGORITHM: &str = "m.pq_hybrid.v1.x25519-ml-kem-768";
/// Hybrid signature suite identifier advertised in capability negotiation.
pub const HYBRID_SIGNATURE_ALGORITHM: &str = "m.pq_hybrid.v1.ed25519-ml-dsa-65";

/// Encoded ML-KEM-768 encapsulation (public) key length in bytes.
pub const ML_KEM_768_EK_LEN: usize = 1184;
/// Encoded ML-KEM-768 ciphertext length in bytes.
pub const ML_KEM_768_CT_LEN: usize = 1088;
/// Encoded ML-KEM-768 decapsulation (private) key seed length in bytes (FIPS 203 seed form).
pub const ML_KEM_768_DK_LEN: usize = 64;

/// Encoded ML-DSA-65 verifying key length in bytes.
pub const ML_DSA_65_VK_LEN: usize = 1952;
/// Encoded hybrid verify key length in bytes (`ed25519 (32) || ml_dsa_vk`).
pub const HYBRID_VERIFY_KEY_LEN: usize = ED25519_KEY_LEN + ML_DSA_65_VK_LEN;

const ED25519_KEY_LEN: usize = 32;
const ED25519_SIG_LEN: usize = 64;
const HYBRID_KEM_PUBLIC_KEY_LEN: usize = 32 + ML_KEM_768_EK_LEN;
const HYBRID_KEM_CIPHERTEXT_LEN: usize = 32 + ML_KEM_768_CT_LEN;
const HYBRID_SIGNATURE_LEN: usize = ED25519_SIG_LEN + 3309;

/// Errors produced by the hybrid KEM/signature PoC. Every failure is
/// fail-closed: no partially verified result is ever returned.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PqHybridError {
    /// OS randomness could not be obtained.
    #[error("hybrid PQ randomness unavailable")]
    RandomnessUnavailable,
    /// A hybrid key or ciphertext had an unexpected length.
    #[error("invalid length: expected {expected} bytes, got {actual}")]
    InvalidLength {
        /// Expected byte length.
        expected: usize,
        /// Actual byte length.
        actual: usize,
    },
    /// An encoded public key was structurally invalid.
    #[error("invalid hybrid public key: {0}")]
    InvalidPublicKey(&'static str),
    /// ML-KEM encapsulation failed.
    #[error("ML-KEM-768 encapsulation failed")]
    EncapsulationFailed,
    /// ML-KEM decapsulation failed.
    #[error("ML-KEM-768 decapsulation failed")]
    DecapsulationFailed,
    /// One of the shared secrets was the all-zero / low-order output.
    #[error("hybrid key exchange produced a non-contributory shared secret")]
    NonContributorySharedSecret,
    /// HKDF expansion failed unexpectedly.
    #[error("hybrid KDF expansion failed")]
    KdfFailed,
    /// HKDF expansion failed unexpectedly.
    #[error("hybrid PQ algorithm is missing: {0}")]
    DowngradeNotPermitted(&'static str),
    /// The Ed25519 half of a hybrid signature did not verify.
    #[error("hybrid Ed25519 signature verification failed")]
    InvalidEd25519Signature,
    /// The ML-DSA half of a hybrid signature did not verify.
    #[error("hybrid ML-DSA signature verification failed")]
    InvalidMlDsaSignature,
    /// A decoded ML-DSA signature was malformed.
    #[error("malformed ML-DSA signature")]
    MalformedMlDsaSignature,
}

/// Public half of a hybrid KEM key pair (X25519 || ML-KEM-768 encapsulation key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HybridKemPublicKey {
    /// X25519 public key bytes.
    pub x25519: [u8; 32],
    /// ML-KEM-768 encapsulation key bytes (1184 bytes).
    pub ml_kem: Vec<u8>,
}

impl HybridKemPublicKey {
    /// Encode as fixed-size bytes: `x25519 (32) || ml_kem (1184)`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HYBRID_KEM_PUBLIC_KEY_LEN);
        out.extend_from_slice(&self.x25519);
        out.extend_from_slice(&self.ml_kem);
        out
    }

    /// Decode from fixed-size bytes, rejecting any missing post-quantum half.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PqHybridError> {
        if bytes.len() != HYBRID_KEM_PUBLIC_KEY_LEN {
            return Err(PqHybridError::InvalidLength { expected: HYBRID_KEM_PUBLIC_KEY_LEN, actual: bytes.len() });
        }
        let ml_kem = &bytes[32..];
        let encoded: ml_kem::Key<MlKem768EncapsulationKey> =
            ml_kem.try_into().map_err(|_| PqHybridError::InvalidPublicKey("bad ML-KEM key"))?;
        let _validated =
            MlKem768EncapsulationKey::new(&encoded).map_err(|_| PqHybridError::InvalidPublicKey("bad ML-KEM key"))?;
        let mut x25519 = [0u8; 32];
        x25519.copy_from_slice(&bytes[..32]);
        if x25519.iter().all(|b| *b == 0) {
            return Err(PqHybridError::InvalidPublicKey("all-zero X25519 key"));
        }
        Ok(Self { x25519, ml_kem: ml_kem.to_vec() })
    }
}

/// Hybrid KEM key pair. Secret material is zeroized on drop by its crates.
pub struct HybridKemKeypair {
    x25519: X25519StaticSecret,
    ml_kem: MlKem768DecapsulationKey,
}

impl std::fmt::Debug for HybridKemKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HybridKemKeypair").finish_non_exhaustive()
    }
}

impl HybridKemKeypair {
    /// Generate a fresh X25519 + ML-KEM-768 key pair from OS randomness.
    pub fn generate() -> Result<Self, PqHybridError> {
        let mut x_seed = random_bytes::<32>()?;
        let x25519 = X25519StaticSecret::from(x_seed);
        x_seed.zeroize();
        let ml_kem = MlKem768::generate_keypair().0;
        Ok(Self { x25519, ml_kem })
    }

    /// Derive the X25519 half from a 32-byte seed (test vectors / recovery) and
    /// generate the ML-KEM half from OS randomness.
    pub fn from_x25519_seed(seed: [u8; 32]) -> Result<Self, PqHybridError> {
        let x25519 = X25519StaticSecret::from(seed);
        let ml_kem = MlKem768::generate_keypair().0;
        Ok(Self { x25519, ml_kem })
    }

    /// Export the public key.
    pub fn public_key(&self) -> HybridKemPublicKey {
        let x_public = X25519PublicKey::from(&self.x25519);
        let ml_kem = self.ml_kem.encapsulation_key().to_bytes().as_slice().to_vec();
        HybridKemPublicKey { x25519: x_public.to_bytes(), ml_kem }
    }

    /// Encode the ML-KEM decapsulation key seed for persistence. Callers must keep
    /// this plaintext material inside an encrypted key store.
    pub fn encode_secret(&self) -> Vec<u8> {
        self.ml_kem.to_bytes().as_slice().to_vec()
    }

    /// Restore a key pair from `x25519_seed (32) || ml_kem_dk_seed (64)`.
    pub fn from_secret_bytes(bytes: &[u8]) -> Result<Self, PqHybridError> {
        if bytes.len() != 32 + ML_KEM_768_DK_LEN {
            return Err(PqHybridError::InvalidLength { expected: 32 + ML_KEM_768_DK_LEN, actual: bytes.len() });
        }
        let mut x_seed = [0u8; 32];
        x_seed.copy_from_slice(&bytes[..32]);
        let x25519 = X25519StaticSecret::from(x_seed);
        let seed: ml_kem::Seed =
            (&bytes[32..]).try_into().map_err(|_| PqHybridError::InvalidPublicKey("bad ML-KEM secret"))?;
        let ml_kem = MlKem768DecapsulationKey::from_seed(seed);
        Ok(Self { x25519, ml_kem })
    }

    /// Decapsulate a hybrid ciphertext and re-derive the bound shared secret.
    pub fn decapsulate(&self, ciphertext: &HybridKemCiphertext) -> Result<[u8; 32], PqHybridError> {
        if ciphertext.ml_kem.len() != ML_KEM_768_CT_LEN {
            return Err(PqHybridError::InvalidLength { expected: ML_KEM_768_CT_LEN, actual: ciphertext.ml_kem.len() });
        }
        let ss_pq =
            self.ml_kem.decapsulate_slice(&ciphertext.ml_kem).map_err(|_| PqHybridError::DecapsulationFailed)?;
        let peer = X25519PublicKey::from(ciphertext.x25519_ephemeral);
        let ss_x = self.x25519.diffie_hellman(&peer).to_bytes();
        let public = self.public_key();
        let transcript = kem_transcript(&public, ciphertext);
        combine_shared_secrets(&ss_x, ss_pq.as_slice(), &transcript)
    }
}

/// Hybrid KEM ciphertext: ephemeral X25519 public key plus ML-KEM-768 ciphertext.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HybridKemCiphertext {
    /// Ephemeral X25519 public key bytes.
    pub x25519_ephemeral: [u8; 32],
    /// ML-KEM-768 ciphertext bytes (1088 bytes).
    pub ml_kem: Vec<u8>,
}

impl HybridKemCiphertext {
    /// Encode as fixed-size bytes: `ephemeral (32) || ml_kem_ct (1088)`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HYBRID_KEM_CIPHERTEXT_LEN);
        out.extend_from_slice(&self.x25519_ephemeral);
        out.extend_from_slice(&self.ml_kem);
        out
    }

    /// Decode from fixed-size bytes, rejecting missing post-quantum ciphertexts.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PqHybridError> {
        if bytes.len() != HYBRID_KEM_CIPHERTEXT_LEN {
            return Err(PqHybridError::InvalidLength { expected: HYBRID_KEM_CIPHERTEXT_LEN, actual: bytes.len() });
        }
        let mut x25519_ephemeral = [0u8; 32];
        x25519_ephemeral.copy_from_slice(&bytes[..32]);
        Ok(Self { x25519_ephemeral, ml_kem: bytes[32..].to_vec() })
    }
}

/// Encapsulate against a hybrid public key, returning the hybrid ciphertext and
/// the transcript-bound 32-byte shared secret.
pub fn encapsulate(recipient: &HybridKemPublicKey) -> Result<(HybridKemCiphertext, [u8; 32]), PqHybridError> {
    if recipient.ml_kem.len() != ML_KEM_768_EK_LEN {
        return Err(PqHybridError::InvalidLength { expected: ML_KEM_768_EK_LEN, actual: recipient.ml_kem.len() });
    }
    if recipient.x25519.iter().all(|b| *b == 0) {
        return Err(PqHybridError::InvalidPublicKey("all-zero X25519 key"));
    }
    let ek_array: ml_kem::Key<MlKem768EncapsulationKey> =
        recipient.ml_kem.as_slice().try_into().map_err(|_| PqHybridError::InvalidPublicKey("bad ML-KEM key"))?;
    let ek = MlKem768EncapsulationKey::new(&ek_array).map_err(|_| PqHybridError::InvalidPublicKey("bad ML-KEM key"))?;
    let (ct, ss_pq) = ek.encapsulate();

    let mut eph_seed = random_bytes::<32>()?;
    let ephemeral = X25519StaticSecret::from(eph_seed);
    eph_seed.zeroize();
    let ephemeral_public = X25519PublicKey::from(&ephemeral);
    let peer = X25519PublicKey::from(recipient.x25519);
    let ss_x = ephemeral.diffie_hellman(&peer).to_bytes();

    let ciphertext =
        HybridKemCiphertext { x25519_ephemeral: ephemeral_public.to_bytes(), ml_kem: ct.as_slice().to_vec() };
    let transcript = kem_transcript(recipient, &ciphertext);
    let shared = combine_shared_secrets(&ss_x, ss_pq.as_slice(), &transcript)?;
    Ok((ciphertext, shared))
}

fn kem_transcript(recipient: &HybridKemPublicKey, ciphertext: &HybridKemCiphertext) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"synapse.pq_hybrid.v1 kem transcript");
    hasher.update(recipient.x25519);
    hasher.update(&recipient.ml_kem);
    hasher.update(ciphertext.x25519_ephemeral);
    hasher.update(&ciphertext.ml_kem);
    hasher.finalize().into()
}

fn combine_shared_secrets(ss_x: &[u8; 32], ss_pq: &[u8], transcript: &[u8; 32]) -> Result<[u8; 32], PqHybridError> {
    if ss_x.iter().all(|b| *b == 0) || ss_pq.is_empty() || ss_pq.iter().all(|b| *b == 0) {
        return Err(PqHybridError::NonContributorySharedSecret);
    }
    let mut ikm = Vec::with_capacity(32 + ss_pq.len());
    ikm.extend_from_slice(ss_x);
    ikm.extend_from_slice(ss_pq);
    let hk = Hkdf::<Sha256>::new(Some(transcript), &ikm);
    let mut out = [0u8; 32];
    let result = hk.expand(b"synapse.pq_hybrid.v1 shared secret", &mut out).map_err(|_| PqHybridError::KdfFailed);
    ikm.zeroize();
    result.map(|()| out)
}

fn random_bytes<const N: usize>() -> Result<[u8; N], PqHybridError> {
    let mut buf = [0u8; N];
    OsRng.try_fill_bytes(&mut buf).map_err(|_| PqHybridError::RandomnessUnavailable)?;
    Ok(buf)
}

/// Public half of a hybrid signature key pair.
#[derive(Debug, Clone, PartialEq)]
pub struct HybridVerifyKey {
    /// Ed25519 verifying key.
    pub ed25519: Ed25519VerifyKey,
    /// ML-DSA-65 verifying key.
    pub ml_dsa: ml_dsa::VerifyingKey<MlDsa65>,
}

/// Hybrid signature key pair (Ed25519 + ML-DSA-65).
pub struct HybridSigningKey {
    ed25519: Ed25519SigningKey,
    ml_dsa: ml_dsa::SigningKey<MlDsa65>,
}

impl std::fmt::Debug for HybridSigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HybridSigningKey").finish_non_exhaustive()
    }
}

/// Hybrid signature: both Ed25519 and ML-DSA-65 signatures are mandatory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HybridSignature {
    /// Ed25519 signature bytes (64 bytes).
    pub ed25519: [u8; ED25519_SIG_LEN],
    /// ML-DSA-65 signature bytes (3309 bytes).
    pub ml_dsa: Vec<u8>,
}

impl HybridSignature {
    /// Encode as `ed25519 (64) || ml_dsa (3309)`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HYBRID_SIGNATURE_LEN);
        out.extend_from_slice(&self.ed25519);
        out.extend_from_slice(&self.ml_dsa);
        out
    }

    /// Decode from fixed-size bytes, rejecting classical-only signatures.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PqHybridError> {
        if bytes.len() != HYBRID_SIGNATURE_LEN {
            return Err(PqHybridError::InvalidLength { expected: HYBRID_SIGNATURE_LEN, actual: bytes.len() });
        }
        let mut ed25519 = [0u8; ED25519_SIG_LEN];
        ed25519.copy_from_slice(&bytes[..ED25519_SIG_LEN]);
        Ok(Self { ed25519, ml_dsa: bytes[ED25519_SIG_LEN..].to_vec() })
    }
}

impl HybridVerifyKey {
    /// Encode as `ed25519_pk (32) || ml_dsa_vk (1952)`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HYBRID_VERIFY_KEY_LEN);
        out.extend_from_slice(self.ed25519.as_bytes());
        out.extend_from_slice(self.ml_dsa.encode().as_slice());
        out
    }

    /// Decode from fixed-size bytes. Missing or trailing post-quantum bytes are rejected.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PqHybridError> {
        if bytes.len() != HYBRID_VERIFY_KEY_LEN {
            return Err(PqHybridError::InvalidLength { expected: HYBRID_VERIFY_KEY_LEN, actual: bytes.len() });
        }
        let mut ed_bytes = [0u8; ED25519_KEY_LEN];
        ed_bytes.copy_from_slice(&bytes[..ED25519_KEY_LEN]);
        let ed25519 = ed25519_verify_key_from_bytes(&ed_bytes)?;
        let ml_dsa = ml_dsa::VerifyingKey::<MlDsa65>::new_from_slice(&bytes[ED25519_KEY_LEN..])
            .map_err(|_| PqHybridError::InvalidPublicKey("bad ML-DSA key"))?;
        Ok(Self { ed25519, ml_dsa })
    }

    /// Verify a hybrid signature; both halves must verify.
    pub fn verify(&self, message: &[u8], signature: &HybridSignature) -> Result<(), PqHybridError> {
        let ed_sig = Ed25519Signature::from_bytes(&signature.ed25519);
        self.ed25519.verify(message, &ed_sig).map_err(|_| PqHybridError::InvalidEd25519Signature)?;
        let ml_sig = MlDsaSignature::<MlDsa65>::try_from(signature.ml_dsa.as_slice())
            .map_err(|_| PqHybridError::MalformedMlDsaSignature)?;
        self.ml_dsa.verify(message, &ml_sig).map_err(|_| PqHybridError::InvalidMlDsaSignature)
    }
}

fn ed25519_verify_key_from_bytes(bytes: &[u8; 32]) -> Result<Ed25519VerifyKey, PqHybridError> {
    Ed25519VerifyKey::from_bytes(bytes).map_err(|_| PqHybridError::InvalidPublicKey("bad Ed25519 key"))
}

impl HybridSigningKey {
    /// Generate a fresh hybrid signing key pair from OS randomness.
    pub fn generate() -> Result<Self, PqHybridError> {
        let ed_seed = random_bytes::<32>()?;
        let ml_seed = random_bytes::<32>()?;
        Self::from_seeds(&ed_seed, &ml_seed)
    }

    /// Deterministic derivation from Ed25519 and ML-DSA seeds (test vectors).
    pub fn from_seeds(ed25519_seed: &[u8; 32], ml_dsa_seed: &[u8; 32]) -> Result<Self, PqHybridError> {
        let ed25519 = Ed25519SigningKey::from_bytes(ed25519_seed);
        let ml_dsa = ml_dsa::SigningKey::<MlDsa65>::new_from_slice(ml_dsa_seed)
            .map_err(|_| PqHybridError::InvalidPublicKey("bad ML-DSA seed"))?;
        Ok(Self { ed25519, ml_dsa })
    }

    /// Export the corresponding public verify key.
    pub fn verify_key(&self) -> HybridVerifyKey {
        HybridVerifyKey { ed25519: self.ed25519.verifying_key(), ml_dsa: self.ml_dsa.verifying_key() }
    }

    /// Sign a message with both algorithms.
    pub fn sign(&self, message: &[u8]) -> HybridSignature {
        let ed_signature = self.ed25519.sign(message).to_bytes();
        let mut ed25519 = [0u8; ED25519_SIG_LEN];
        ed25519.copy_from_slice(&ed_signature);
        let ml_signature = self.ml_dsa.sign(message);
        HybridSignature { ed25519, ml_dsa: ml_signature.encode().as_slice().to_vec() }
    }
}

/// Negotiated hybrid suite: both KEM and signature must support post-quantum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HybridSuite {
    /// Negotiated KEM algorithm identifier.
    pub kem: &'static str,
    /// Negotiated signature algorithm identifier.
    pub signature: &'static str,
}

impl HybridSuite {
    /// The only suite this PoC accepts.
    pub const V1: Self = Self { kem: HYBRID_KEM_ALGORITHM, signature: HYBRID_SIGNATURE_ALGORITHM };
}

/// Negotiate a hybrid suite from peer-advertised algorithms.
///
/// The negotiation is fail-closed: if either the hybrid KEM or the hybrid
/// signature algorithm is absent from the advertisement, the handshake is
/// rejected and never downgraded to classical-only X25519/Ed25519.
pub fn negotiate_hybrid_suite(offered: &[impl AsRef<str>]) -> Result<HybridSuite, PqHybridError> {
    let has_kem = offered.iter().any(|a| a.as_ref() == HYBRID_KEM_ALGORITHM);
    let has_sig = offered.iter().any(|a| a.as_ref() == HYBRID_SIGNATURE_ALGORITHM);
    match (has_kem, has_sig) {
        (true, true) => Ok(HybridSuite::V1),
        (false, _) => Err(PqHybridError::DowngradeNotPermitted("hybrid KEM")),
        (_, false) => Err(PqHybridError::DowngradeNotPermitted("hybrid signature")),
    }
}

/// Deterministic encapsulation for published interop test vectors.
///
/// Production callers must use [`encapsulate`] (OS randomness). This helper
/// only exists so the fixed KAT vectors can be regenerated/verified in tests.
#[cfg(test)]
pub(crate) fn encapsulate_deterministic_for_tests(
    recipient: &HybridKemPublicKey,
    ephemeral_seed: [u8; 32],
    ml_kem_m: [u8; 32],
) -> Result<(HybridKemCiphertext, [u8; 32]), PqHybridError> {
    if recipient.ml_kem.len() != ML_KEM_768_EK_LEN {
        return Err(PqHybridError::InvalidLength { expected: ML_KEM_768_EK_LEN, actual: recipient.ml_kem.len() });
    }
    if recipient.x25519.iter().all(|b| *b == 0) {
        return Err(PqHybridError::InvalidPublicKey("all-zero X25519 key"));
    }
    let ek_array: ml_kem::Key<MlKem768EncapsulationKey> =
        recipient.ml_kem.as_slice().try_into().map_err(|_| PqHybridError::InvalidPublicKey("bad ML-KEM key"))?;
    let ek = MlKem768EncapsulationKey::new(&ek_array).map_err(|_| PqHybridError::InvalidPublicKey("bad ML-KEM key"))?;
    let m = ml_kem::B32::try_from(ml_kem_m.as_slice()).map_err(|_| PqHybridError::EncapsulationFailed)?;
    let (ct, ss_pq) = ek.encapsulate_deterministic(&m);

    let ephemeral = X25519StaticSecret::from(ephemeral_seed);
    let ephemeral_public = X25519PublicKey::from(&ephemeral);
    let peer = X25519PublicKey::from(recipient.x25519);
    let ss_x = ephemeral.diffie_hellman(&peer).to_bytes();

    let ciphertext =
        HybridKemCiphertext { x25519_ephemeral: ephemeral_public.to_bytes(), ml_kem: ct.as_slice().to_vec() };
    let transcript = kem_transcript(recipient, &ciphertext);
    let shared = combine_shared_secrets(&ss_x, ss_pq.as_slice(), &transcript)?;
    Ok((ciphertext, shared))
}

/// Build the domain-separated, length-prefixed transcript that a client signs
/// with its hybrid signing key when uploading PQ hybrid device keys.
///
/// Binding the user id, device id, advertised algorithm list and both encoded
/// public keys prevents a valid bundle from being replayed to another device or
/// having its post-quantum algorithms stripped in transit.
pub fn pq_key_upload_message(
    user_id: &str,
    device_id: &str,
    algorithms: &[impl AsRef<str>],
    kem_public_key: &[u8],
    sign_verify_key: &[u8],
) -> Vec<u8> {
    fn push_field(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(bytes);
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"synapse.pq_hybrid.v1 key upload");
    push_field(&mut out, user_id.as_bytes());
    push_field(&mut out, device_id.as_bytes());
    out.extend_from_slice(&(algorithms.len() as u32).to_be_bytes());
    for algorithm in algorithms {
        push_field(&mut out, algorithm.as_ref().as_bytes());
    }
    push_field(&mut out, kem_public_key);
    push_field(&mut out, sign_verify_key);
    out
}

#[cfg(test)]
#[path = "pq_hybrid/tests.rs"]
mod tests;
