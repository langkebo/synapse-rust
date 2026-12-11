use crate::crypto::CryptoError;
use rand::RngCore;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::nonce::Aes256GcmNonce;
#[cfg(test)]
use super::nonce::XChaCha20Poly1305Nonce;
use super::tracker::NonceTracker;
#[cfg(test)]
use super::tracker::NONCE_COUNTER_MAX;

/// Generates AES-GCM nonces from a CSPRNG, with reuse detection as backstop.
///
/// AES-GCM nonces are 96 bits drawn entirely from the CSPRNG, per NIST
/// SP 800-38D. The `NonceTracker` is defense-in-depth, not the primary
/// guarantee.
///
/// The previous scheme used a 4-byte random prefix plus an 8-byte counter
/// starting at zero. Uniqueness within one generator instance came from the
/// counter, so it collapsed to the 32-bit random prefix whenever the counter
/// restarted — and it restarts on every service rebuild, while the encryption
/// key is a long-lived configured secret. Reusing a nonce under the same key
/// is catastrophic for GCM (it leaks the authentication subkey and permits
/// forgery). Drawing all 96 bits at random removes the dependency on any
/// cross-restart state (audit #2).
#[derive(Debug)]
pub struct SecureNonceGenerator {
    /// Observability only: how many nonces this generator has produced.
    /// Deliberately not part of the nonce.
    counter: AtomicU64,
    tracker: Arc<NonceTracker>,
}

/// Implementation of [`SecureNonceGenerator`] methods.
impl SecureNonceGenerator {
    /// See [`new`].
    pub fn new(tracker: Arc<NonceTracker>) -> Self {
        Self { counter: AtomicU64::new(0), tracker }
    }

    /// See [`generate_aes_gcm_nonce`].
    pub fn generate_aes_gcm_nonce(&self) -> Result<Aes256GcmNonce, CryptoError> {
        let mut nonce_bytes = [0u8; 12];
        rand::rng().fill_bytes(&mut nonce_bytes);

        self.tracker.check_and_record(&nonce_bytes)?;

        self.counter.fetch_add(1, Ordering::SeqCst);

        Ok(Aes256GcmNonce { bytes: nonce_bytes })
    }

    #[cfg(test)]
    /// See [`generate_xchacha_nonce`].
    pub fn generate_xchacha_nonce(&self) -> Result<XChaCha20Poly1305Nonce, CryptoError> {
        let counter = self.counter.fetch_add(1, Ordering::SeqCst);
        if counter >= NONCE_COUNTER_MAX {
            return Err(CryptoError::NonceCounterOverflow);
        }

        let mut nonce_bytes = [0u8; 24];
        rand::rng().fill_bytes(&mut nonce_bytes[0..16]);

        nonce_bytes[16..24].copy_from_slice(&counter.to_be_bytes());

        self.tracker.check_and_record(&nonce_bytes)?;

        Ok(XChaCha20Poly1305Nonce { bytes: nonce_bytes })
    }

    #[cfg(test)]
    /// See [`counter`].
    pub fn counter(&self) -> u64 {
        self.counter.load(Ordering::SeqCst)
    }

    /// Borrow the underlying `NonceTracker` for inspection.
    pub fn tracker(&self) -> &NonceTracker {
        &self.tracker
    }
}
