use base64::Engine;
use serde::{Deserialize, Serialize};

use super::nonce::Aes256GcmNonce;

#[derive(Debug, Clone)]
/// The `Aes256GcmCiphertext` type.
pub struct Aes256GcmCiphertext {
    nonce: Aes256GcmNonce,
    ciphertext: Vec<u8>,
}

/// Serialization for [`Aes256GcmCiphertext`].
impl Serialize for Aes256GcmCiphertext {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("Aes256GcmCiphertext", 2)?;
        state.serialize_field("nonce", &self.nonce)?;
        state.serialize_field("ciphertext", &base64::engine::general_purpose::STANDARD.encode(&self.ciphertext))?;
        state.end()
    }
}

/// Deserialization for [`Aes256GcmCiphertext`].
impl<'de> Deserialize<'de> for Aes256GcmCiphertext {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let nonce: Aes256GcmNonce =
            serde_json::from_value(value.get("nonce").ok_or_else(|| serde::de::Error::missing_field("nonce"))?.clone())
                .map_err(serde::de::Error::custom)?;
        let ct_str = value
            .get("ciphertext")
            .and_then(|v| v.as_str())
            .ok_or_else(|| serde::de::Error::missing_field("ciphertext"))?;
        let ciphertext = base64::engine::general_purpose::STANDARD.decode(ct_str).map_err(serde::de::Error::custom)?;
        Ok(Self::new(nonce, ciphertext))
    }
}

/// Implementation of [`Aes256GcmCiphertext`] methods.
impl Aes256GcmCiphertext {
    /// See [`new`].
    pub fn new(nonce: Aes256GcmNonce, ciphertext: Vec<u8>) -> Self {
        Self { nonce, ciphertext }
    }

    /// See [`nonce`].
    pub fn nonce(&self) -> &Aes256GcmNonce {
        &self.nonce
    }

    /// See [`ciphertext`].
    pub fn ciphertext(&self) -> &[u8] {
        &self.ciphertext
    }
}

/// Implementation of [`AsRef`] methods.
impl AsRef<[u8]> for Aes256GcmCiphertext {
    fn as_ref(&self) -> &[u8] {
        &self.ciphertext
    }
}
