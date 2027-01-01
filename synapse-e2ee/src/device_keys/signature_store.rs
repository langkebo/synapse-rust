//! Loading persisted `key_signatures` rows for `/keys/query` signature overlays.

use super::storage::DeviceKeyStorage;
#[cfg(any(test, feature = "test-utils"))]
use std::{collections::HashMap, sync::Arc};
use synapse_common::map_database;
use synapse_common::ApiError;

/// Persisted signature attached to a device key (`target_key_id` is the device ID)
/// or cross-signing key (`target_key_id` is the public key without `ed25519:`).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct KeySignatureRow {
    /// The `target_user_id` field.
    pub target_user_id: String,
    /// The `target_key_id` field.
    pub target_key_id: String,
    /// The `signing_user_id` field.
    pub signing_user_id: String,
    /// The `signing_key_id` field.
    pub signing_key_id: String,
    /// The `signature` field.
    pub signature: String,
}

impl DeviceKeyStorage {
    /// Load every persisted signature targeting any of `user_ids`.
    pub async fn load_signatures_for_users(&self, user_ids: &[String]) -> Result<Vec<KeySignatureRow>, ApiError> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }

        sqlx::query_as!(
            KeySignatureRow,
            r"
            SELECT target_user_id, target_key_id, signing_user_id, signing_key_id, signature
            FROM key_signatures
            WHERE target_user_id = ANY($1::TEXT[])
            ORDER BY id
            ",
            user_ids
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(map_database!("Failed to load key signatures"))
    }
}

#[cfg(any(test, feature = "test-utils"))]
type SignatureMap = HashMap<(String, String, String, String), String>;

#[cfg(any(test, feature = "test-utils"))]
pub(crate) async fn mock_signatures_for_users(
    signatures: &Arc<tokio::sync::RwLock<SignatureMap>>,
    user_ids: &[String],
) -> Vec<KeySignatureRow> {
    let signatures = signatures.read().await;
    signatures
        .iter()
        .filter(|((target_user_id, _, _, _), _)| user_ids.contains(target_user_id))
        .map(|((target_user_id, target_key_id, signing_user_id, signing_key_id), signature)| KeySignatureRow {
            target_user_id: target_user_id.clone(),
            target_key_id: target_key_id.clone(),
            signing_user_id: signing_user_id.clone(),
            signing_key_id: signing_key_id.clone(),
            signature: signature.clone(),
        })
        .collect()
}
