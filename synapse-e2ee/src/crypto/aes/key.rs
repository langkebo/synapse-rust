use rand::RngCore;
use zeroize::{Zeroize, ZeroizeOnDrop};

// E2EE-03: 密钥材料在 Clone/Drop 时必须零化，与 Ed25519SecretKey 对齐
#[derive(Debug, Clone, Zeroize, ZeroizeOnDrop)]
/// The `Aes256GcmKey` type.
pub struct Aes256GcmKey {
    pub(super) bytes: [u8; 32],
}

/// Implementation of [`Aes256GcmKey`] methods.
impl Aes256GcmKey {
    /// See [`generate`].
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        Self { bytes }
    }

    /// See [`from_bytes`].
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self { bytes }
    }
}
