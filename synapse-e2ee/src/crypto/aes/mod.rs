//! AES-256-GCM / XChaCha20-Poly1305 primitives with nonce-reuse detection.
//!
//! The module is split by responsibility: key material ([`key`]), nonce types
//! ([`nonce`]), the bounded reuse tracker ([`tracker`]), the CSPRNG-backed
//! nonce generator ([`generator`]), and the cipher facades ([`cipher`] and
//! `xchacha`, the latter being test-only).

mod cipher;
mod generator;
mod key;
mod nonce;
mod tracker;

#[cfg(test)]
mod ciphertext;
#[cfg(test)]
mod xchacha;

#[cfg(test)]
mod tests;

pub use cipher::Aes256GcmCipher;
pub use key::Aes256GcmKey;
pub use nonce::Aes256GcmNonce;
pub use tracker::NonceTracker;

#[cfg(test)]
pub(crate) use ciphertext::Aes256GcmCiphertext;
#[cfg(test)]
pub(crate) use generator::SecureNonceGenerator;
#[cfg(test)]
pub(crate) use nonce::XChaCha20Poly1305Nonce;
#[cfg(test)]
pub(crate) use xchacha::{E2eeCryptoProvider, XChaCha20Poly1305Cipher};
