use crate::crypto::CryptoError;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
/// The `Aes256GcmNonce` type.
pub struct Aes256GcmNonce {
    pub(super) bytes: [u8; 12],
}

/// Serialization for [`Aes256GcmNonce`].
impl Serialize for Aes256GcmNonce {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&base64::engine::general_purpose::STANDARD.encode(self.bytes))
    }
}

/// Deserialization for [`Aes256GcmNonce`].
impl<'de> Deserialize<'de> for Aes256GcmNonce {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(&s).map_err(serde::de::Error::custom)?;
        Self::from_bytes(&bytes).map_err(serde::de::Error::custom)
    }
}

/// Implementation of [`Aes256GcmNonce`] methods.
impl Aes256GcmNonce {
    pub(super) fn generate() -> Self {
        let mut bytes = [0u8; 12];
        rand::rng().fill_bytes(&mut bytes);
        Self { bytes }
    }

    /// Create a nonce from raw bytes.
    pub fn from_bytes(bytes: impl AsRef<[u8]>) -> Result<Self, CryptoError> {
        let bytes = bytes.as_ref();
        if bytes.len() != 12 {
            return Err(CryptoError::InvalidNonceLength);
        }
        let mut arr = [0u8; 12];
        arr.copy_from_slice(bytes);
        Ok(Self { bytes: arr })
    }

    /// See [`as_bytes`].
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
/// The `XChaCha20Poly1305Nonce` type.
pub struct XChaCha20Poly1305Nonce {
    pub(super) bytes: [u8; 24],
}

#[cfg(test)]
/// Serialization for [`XChaCha20Poly1305Nonce`].
impl Serialize for XChaCha20Poly1305Nonce {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&base64::engine::general_purpose::STANDARD.encode(self.bytes))
    }
}

#[cfg(test)]
/// Deserialization for [`XChaCha20Poly1305Nonce`].
impl<'de> Deserialize<'de> for XChaCha20Poly1305Nonce {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(&s).map_err(serde::de::Error::custom)?;
        Self::from_bytes(&bytes).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
/// Implementation of [`XChaCha20Poly1305Nonce`] methods.
impl XChaCha20Poly1305Nonce {
    /// See [`generate`].
    pub fn generate() -> Self {
        let mut bytes = [0u8; 24];
        rand::rng().fill_bytes(&mut bytes);
        Self { bytes }
    }

    /// See [`from_bytes`].
    pub fn from_bytes(bytes: impl AsRef<[u8]>) -> Result<Self, CryptoError> {
        let bytes = bytes.as_ref();
        if bytes.len() != 24 {
            return Err(CryptoError::InvalidNonceLength);
        }
        let mut arr = [0u8; 24];
        arr.copy_from_slice(bytes);
        Ok(Self { bytes: arr })
    }

    /// See [`as_bytes`].
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}
