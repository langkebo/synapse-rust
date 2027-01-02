//! In-memory service for PQ hybrid device key upload and lookup (Top 10 #6).
//!
//! The service verifies the dual Ed25519 + ML-DSA-65 self-signature and the
//! mandatory post-quantum algorithm advertisement on every upload, and binds the
//! hybrid signing key's Ed25519 half to the device's existing Matrix Ed25519
//! identity key. Only public key material is stored; the server never generates
//! or holds private keys. State is single-process PoC state and is lost on
//! restart or when multiple workers are deployed.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use thiserror::Error;

use crate::pq_hybrid::{
    negotiate_hybrid_suite, pq_key_upload_message, HybridKemPublicKey, HybridSignature, HybridVerifyKey, PqHybridError,
};

/// Errors returned by [`PqHybridService`]. Every failure is fail-closed.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PqHybridServiceError {
    /// A required request field was empty.
    #[error("missing required field: {0}")]
    EmptyField(&'static str),
    /// A base64-encoded field could not be decoded.
    #[error("invalid base64 in {0}")]
    InvalidBase64(&'static str),
    /// The upload omitted one of the mandatory post-quantum algorithms.
    #[error("post-quantum downgrade rejected: missing {0}")]
    DowngradeRejected(&'static str),
    /// A hybrid public key was malformed or had the wrong length.
    #[error("invalid hybrid public key: {0}")]
    InvalidPublicKey(&'static str),
    /// The hybrid signing key's Ed25519 half does not match the device identity.
    #[error("hybrid signing key does not match the device Ed25519 identity")]
    IdentityMismatch,
    /// The dual signature did not verify or was malformed.
    #[error("invalid hybrid signature: {0}")]
    InvalidSignature(&'static str),
    /// No PQ hybrid keys are stored for the requested device.
    #[error("PQ hybrid keys not found for device")]
    NotFound,
    /// The in-memory store lock was poisoned.
    #[error("PQ hybrid service state unavailable")]
    StateUnavailable,
}

/// Request body for uploading a device's PQ hybrid public keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PqHybridUpload {
    /// Device the keys belong to; must match the access-token device.
    pub device_id: String,
    /// Advertised algorithm identifiers; must include both hybrid algorithms.
    pub algorithms: Vec<String>,
    /// Base64 of `X25519 (32) || ML-KEM-768 encapsulation key (1184)`.
    pub kem_key: String,
    /// Base64 of `Ed25519 verify key (32) || ML-DSA-65 verify key (1952)`.
    pub signing_key: String,
    /// Base64 of `Ed25519 signature (64) || ML-DSA-65 signature (3309)` over
    /// [`pq_key_upload_message`].
    pub signature: String,
}

/// Stored PQ hybrid public key bundle for one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PqHybridDeviceKey {
    /// Matrix user id owning the device.
    pub user_id: String,
    /// Matrix device id owning the keys.
    pub device_id: String,
    /// Advertised algorithm identifiers that were signed with the bundle.
    pub algorithms: Vec<String>,
    /// Encoded hybrid KEM public key (`x25519 || ml_kem`).
    pub kem_key: Vec<u8>,
    /// Encoded hybrid verify key (`ed25519 || ml_dsa`).
    pub signing_key: Vec<u8>,
    /// Server receive timestamp in milliseconds.
    pub uploaded_at_ms: i64,
}

type DeviceKeyMap = HashMap<(String, String), PqHybridDeviceKey>;

/// Shared in-memory PQ hybrid key store attached to `E2eeServices`.
#[derive(Default)]
pub struct PqHybridService {
    keys: Mutex<DeviceKeyMap>,
}

impl std::fmt::Debug for PqHybridService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PqHybridService").finish_non_exhaustive()
    }
}

impl PqHybridService {
    /// Create an empty PQ hybrid key store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<MutexGuard<'_, DeviceKeyMap>, PqHybridServiceError> {
        self.keys.lock().map_err(|_| PqHybridServiceError::StateUnavailable)
    }

    /// Validate, verify and store the caller device's PQ hybrid public keys.
    ///
    /// `expected_ed25519` is the device's already-uploaded Matrix Ed25519
    /// identity key; the hybrid verify key's Ed25519 half must equal it, so a
    /// stolen access token alone cannot introduce a fresh PQ identity.
    pub fn upload_keys(
        &self,
        user_id: &str,
        request: PqHybridUpload,
        expected_ed25519: &[u8; 32],
        now_ms: i64,
    ) -> Result<PqHybridDeviceKey, PqHybridServiceError> {
        if user_id.is_empty() {
            return Err(PqHybridServiceError::EmptyField("user_id"));
        }
        if request.device_id.is_empty() {
            return Err(PqHybridServiceError::EmptyField("device_id"));
        }
        if request.algorithms.is_empty() {
            return Err(PqHybridServiceError::EmptyField("algorithms"));
        }
        negotiate_hybrid_suite(&request.algorithms).map_err(|error| match error {
            PqHybridError::DowngradeNotPermitted(algorithm) => PqHybridServiceError::DowngradeRejected(algorithm),
            _ => PqHybridServiceError::DowngradeRejected("hybrid suite"),
        })?;

        let kem_bytes = decode_field("kem_key", &request.kem_key)?;
        let kem_key = HybridKemPublicKey::from_bytes(&kem_bytes).map_err(|error| map_public_key_error(&error))?;
        let signing_bytes = decode_field("signing_key", &request.signing_key)?;
        let verify_key = HybridVerifyKey::from_bytes(&signing_bytes).map_err(|error| map_public_key_error(&error))?;
        if verify_key.ed25519.to_bytes() != *expected_ed25519 {
            return Err(PqHybridServiceError::IdentityMismatch);
        }
        let signature_bytes = decode_field("signature", &request.signature)?;
        let signature = HybridSignature::from_bytes(&signature_bytes)
            .map_err(|_| PqHybridServiceError::InvalidSignature("length"))?;

        let kem_key_bytes = kem_key.to_bytes();
        let verify_key_bytes = verify_key.to_bytes();
        let message =
            pq_key_upload_message(user_id, &request.device_id, &request.algorithms, &kem_key_bytes, &verify_key_bytes);
        verify_key.verify(&message, &signature).map_err(|error| map_signature_error(&error))?;

        let record = PqHybridDeviceKey {
            user_id: user_id.to_string(),
            device_id: request.device_id.clone(),
            algorithms: request.algorithms,
            kem_key: kem_key_bytes,
            signing_key: verify_key_bytes,
            uploaded_at_ms: now_ms,
        };
        self.lock()?.insert((user_id.to_string(), request.device_id), record.clone());
        Ok(record)
    }

    /// Look up a device's stored PQ hybrid public keys.
    pub fn get_keys(&self, user_id: &str, device_id: &str) -> Result<PqHybridDeviceKey, PqHybridServiceError> {
        if user_id.is_empty() {
            return Err(PqHybridServiceError::EmptyField("user_id"));
        }
        if device_id.is_empty() {
            return Err(PqHybridServiceError::EmptyField("device_id"));
        }
        self.lock()?.get(&(user_id.to_string(), device_id.to_string())).cloned().ok_or(PqHybridServiceError::NotFound)
    }
}

fn decode_field(field: &'static str, value: &str) -> Result<Vec<u8>, PqHybridServiceError> {
    STANDARD.decode(value).map_err(|_| PqHybridServiceError::InvalidBase64(field))
}

fn map_public_key_error(error: &PqHybridError) -> PqHybridServiceError {
    match error {
        PqHybridError::InvalidPublicKey(reason) => PqHybridServiceError::InvalidPublicKey(reason),
        PqHybridError::InvalidLength { .. } => PqHybridServiceError::InvalidPublicKey("unexpected key length"),
        _ => PqHybridServiceError::InvalidPublicKey("malformed hybrid key"),
    }
}

fn map_signature_error(error: &PqHybridError) -> PqHybridServiceError {
    match error {
        PqHybridError::InvalidEd25519Signature => PqHybridServiceError::InvalidSignature("Ed25519 half rejected"),
        PqHybridError::InvalidMlDsaSignature => PqHybridServiceError::InvalidSignature("ML-DSA half rejected"),
        PqHybridError::MalformedMlDsaSignature => PqHybridServiceError::InvalidSignature("malformed ML-DSA half"),
        _ => PqHybridServiceError::InvalidSignature("verification failed"),
    }
}

#[cfg(test)]
#[path = "pq_hybrid_service/tests.rs"]
mod tests;
