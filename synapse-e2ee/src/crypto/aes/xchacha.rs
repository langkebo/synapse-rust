use crate::crypto::CryptoError;
use aes_gcm::{aead::Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use std::sync::Arc;

use super::cipher::Aes256GcmCipher;
use super::generator::SecureNonceGenerator;
use super::key::Aes256GcmKey;
use super::nonce::{Aes256GcmNonce, XChaCha20Poly1305Nonce};
use super::tracker::NonceTracker;

#[derive(Debug)]
/// The `XChaCha20Poly1305Cipher` type.
pub struct XChaCha20Poly1305Cipher {
    nonce_generator: Option<Arc<SecureNonceGenerator>>,
}

/// Implementation of [`XChaCha20Poly1305Cipher`] methods.
impl XChaCha20Poly1305Cipher {
    /// See [`new`].
    pub fn new() -> Self {
        Self { nonce_generator: None }
    }

    /// See [`with_nonce_tracker`].
    pub fn with_nonce_tracker(tracker: Arc<NonceTracker>) -> Self {
        let nonce_generator = Arc::new(SecureNonceGenerator::new(tracker));
        Self { nonce_generator: Some(nonce_generator) }
    }

    /// See [`encrypt`].
    pub fn encrypt(&self, key: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let nonce = if let Some(ref gen) = self.nonce_generator {
            gen.generate_xchacha_nonce()?
        } else {
            XChaCha20Poly1305Nonce::generate()
        };

        let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|e| CryptoError::EncryptionError(e.to_string()))?;
        let nonce_bytes = XNonce::try_from(nonce.as_bytes()).map_err(|_| CryptoError::InvalidNonceLength)?;

        let ciphertext = cipher
            .encrypt(&nonce_bytes, plaintext)
            .map_err(|e: chacha20poly1305::aead::Error| CryptoError::EncryptionError(e.to_string()))?;

        let mut result = Vec::with_capacity(nonce.as_bytes().len() + ciphertext.len());
        result.extend_from_slice(nonce.as_bytes());
        result.extend_from_slice(&ciphertext);
        Ok(result)
    }

    /// See [`decrypt`].
    pub fn decrypt(key: &[u8; 32], nonce: &XChaCha20Poly1305Nonce, encrypted: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|e| CryptoError::DecryptionError(e.to_string()))?;
        let nonce_bytes = XNonce::try_from(nonce.as_bytes()).map_err(|_| CryptoError::InvalidNonceLength)?;

        let plaintext =
            cipher.decrypt(&nonce_bytes, encrypted).map_err(|e| CryptoError::DecryptionError(e.to_string()))?;

        Ok(plaintext)
    }
}

/// Default implementation for [`XChaCha20Poly1305Cipher`].
impl Default for XChaCha20Poly1305Cipher {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
/// The `E2eeCryptoProvider` type.
pub struct E2eeCryptoProvider {
    aes_cipher: Aes256GcmCipher,
    xchacha_cipher: XChaCha20Poly1305Cipher,
    nonce_tracker: Arc<NonceTracker>,
}

#[allow(dead_code)] // Test-only provider; not every helper is exercised by the current tests.
/// Implementation of [`E2eeCryptoProvider`] methods.
impl E2eeCryptoProvider {
    /// See [`new`].
    pub fn new() -> Self {
        let nonce_tracker = Arc::new(NonceTracker::new());
        let aes_cipher = Aes256GcmCipher::with_nonce_tracker(Arc::clone(&nonce_tracker));
        let xchacha_cipher = XChaCha20Poly1305Cipher::with_nonce_tracker(Arc::clone(&nonce_tracker));

        Self { aes_cipher, xchacha_cipher, nonce_tracker }
    }

    /// See [`with_history_size`].
    pub fn with_history_size(max_history_size: usize) -> Self {
        let nonce_tracker = Arc::new(NonceTracker::with_history_size(max_history_size));
        let aes_cipher = Aes256GcmCipher::with_nonce_tracker(Arc::clone(&nonce_tracker));
        let xchacha_cipher = XChaCha20Poly1305Cipher::with_nonce_tracker(Arc::clone(&nonce_tracker));

        Self { aes_cipher, xchacha_cipher, nonce_tracker }
    }

    /// See [`encrypt_aes`].
    pub fn encrypt_aes(&self, key: &Aes256GcmKey, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        self.aes_cipher.encrypt_with_nonce(key, plaintext)
    }

    /// See [`decrypt_aes`].
    pub fn decrypt_aes(
        &self,
        key: &Aes256GcmKey,
        nonce: &Aes256GcmNonce,
        encrypted: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        Aes256GcmCipher::decrypt(key, nonce, encrypted)
    }

    /// See [`encrypt_xchacha`].
    pub fn encrypt_xchacha(&self, key: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        self.xchacha_cipher.encrypt(key, plaintext)
    }

    /// See [`decrypt_xchacha`].
    pub fn decrypt_xchacha(
        key: &[u8; 32],
        nonce: &XChaCha20Poly1305Nonce,
        encrypted: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        XChaCha20Poly1305Cipher::decrypt(key, nonce, encrypted)
    }

    /// See [`nonce_tracker`].
    pub fn nonce_tracker(&self) -> &NonceTracker {
        &self.nonce_tracker
    }

    /// See [`nonce_counter`].
    pub fn nonce_counter(&self) -> u64 {
        self.nonce_tracker.counter()
    }

    /// See [`is_nonce_used`].
    pub fn is_nonce_used(&self, nonce: &[u8]) -> bool {
        self.nonce_tracker.is_nonce_used(nonce)
    }
}

/// Default implementation for [`E2eeCryptoProvider`].
impl Default for E2eeCryptoProvider {
    fn default() -> Self {
        Self::new()
    }
}
