//! Merges persisted `key_signatures` rows into `/keys/query` responses.

use super::models::KeyQueryResponse;
use super::signature_store::KeySignatureRow;
use super::storage::DeviceKeyStoreApi;
use serde_json::{Map, Value};
use std::sync::Arc;
use synapse_common::ApiError;

/// Load persisted signatures for the queried users and merge them into `response`.
pub(super) async fn overlay_persisted_signatures(
    storage: &Arc<dyn DeviceKeyStoreApi>,
    response: &mut KeyQueryResponse,
) -> Result<(), ApiError> {
    let queried_users: Vec<String> = match response.device_keys.as_object() {
        Some(keys) => keys.keys().cloned().collect(),
        None => Vec::new(),
    };
    let rows =
        if queried_users.is_empty() { Vec::new() } else { storage.get_signatures_for_users(&queried_users).await? };
    if let (Some(device_keys), Some(master_keys), Some(self_signing_keys), Some(user_signing_keys)) = (
        response.device_keys.as_object_mut(),
        response.master_keys.as_object_mut(),
        response.self_signing_keys.as_object_mut(),
        response.user_signing_keys.as_object_mut(),
    ) {
        merge_persisted_signatures(device_keys, master_keys, self_signing_keys, user_signing_keys, &rows);
    }
    Ok(())
}

/// Overlay stored cross-signing attestations onto device keys and cross-signing keys.
///
/// `/keys/query` may serve device keys from the bulk cache, so this overlay runs on the
/// response after cache retrieval to keep newly uploaded signatures immediately visible.
pub(super) fn merge_persisted_signatures(
    device_keys: &mut Map<String, Value>,
    master_keys: &mut Map<String, Value>,
    self_signing_keys: &mut Map<String, Value>,
    user_signing_keys: &mut Map<String, Value>,
    rows: &[KeySignatureRow],
) {
    for row in rows {
        if let Some(target) = device_keys
            .get_mut(&row.target_user_id)
            .and_then(Value::as_object_mut)
            .and_then(|devices| devices.get_mut(&row.target_key_id))
        {
            insert_signature(target, row);
        }

        for keys in [&mut *master_keys, &mut *self_signing_keys, &mut *user_signing_keys] {
            if let Some(target) = keys.get_mut(&row.target_user_id) {
                if cross_signing_key_matches(target, &row.target_key_id) {
                    insert_signature(target, row);
                }
            }
        }
    }
}

fn insert_signature(target: &mut Value, row: &KeySignatureRow) {
    let Some(object) = target.as_object_mut() else {
        return;
    };
    if !object.get("signatures").is_some_and(Value::is_object) {
        object.insert("signatures".to_string(), Value::Object(Map::new()));
    }
    let Some(signatures) = object.get_mut("signatures").and_then(Value::as_object_mut) else {
        return;
    };
    let signer = signatures.entry(row.signing_user_id.clone()).or_insert_with(|| Value::Object(Map::new()));
    if !signer.is_object() {
        *signer = Value::Object(Map::new());
    }
    if let Some(signer_object) = signer.as_object_mut() {
        signer_object.insert(row.signing_key_id.clone(), Value::String(row.signature.clone()));
    }
}

fn cross_signing_key_matches(key_value: &Value, target_key_id: &str) -> bool {
    let Some(keys) = key_value.get("keys").and_then(Value::as_object) else {
        return false;
    };
    keys.values()
        .filter_map(Value::as_str)
        .any(|public_key| public_key == target_key_id || format!("ed25519:{public_key}") == target_key_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_keys::models::{DeviceKey, KeyQueryRequest};
    use crate::device_keys::service::DeviceKeyService;
    use crate::device_keys::storage::DeviceKeyStoreApi;
    use crate::test_mocks::InMemoryDeviceKeyStore;
    use chrono::Utc;
    use std::sync::Arc;
    use synapse_cache::{CacheConfig, CacheManager};

    fn signature_row(
        target_user: &str,
        target_key: &str,
        signer: &str,
        signing_key: &str,
        sig: &str,
    ) -> KeySignatureRow {
        KeySignatureRow {
            target_user_id: target_user.to_string(),
            target_key_id: target_key.to_string(),
            signing_user_id: signer.to_string(),
            signing_key_id: signing_key.to_string(),
            signature: sig.to_string(),
        }
    }

    #[test]
    fn merges_device_and_cross_signing_signatures_preserving_existing() {
        let mut device_keys = serde_json::json!({
            "@alice:example.com": {
                "DEVICE_A": { "signatures": { "@alice:example.com": { "ed25519:DEVICE_A": "self" } } }
            }
        })
        .as_object()
        .unwrap()
        .clone();
        let mut master_keys =
            serde_json::json!({ "@alice:example.com": { "keys": { "ed25519:MASTER": "MASTER" }, "signatures": {} } })
                .as_object()
                .unwrap()
                .clone();
        let mut self_signing_keys = Map::new();
        let mut user_signing_keys = Map::new();
        let rows = vec![
            signature_row("@alice:example.com", "DEVICE_A", "@alice:example.com", "ed25519:SSK", "ssk-sig"),
            signature_row("@alice:example.com", "MASTER", "@bob:example.com", "ed25519:USK", "usk-sig"),
            signature_row("@carol:example.com", "DEVICE_C", "@bob:example.com", "ed25519:USK", "ignored"),
        ];

        merge_persisted_signatures(
            &mut device_keys,
            &mut master_keys,
            &mut self_signing_keys,
            &mut user_signing_keys,
            &rows,
        );

        let device_sigs = &device_keys["@alice:example.com"]["DEVICE_A"]["signatures"];
        assert_eq!(device_sigs["@alice:example.com"]["ed25519:DEVICE_A"], "self");
        assert_eq!(device_sigs["@alice:example.com"]["ed25519:SSK"], "ssk-sig");
        assert_eq!(master_keys["@alice:example.com"]["signatures"]["@bob:example.com"]["ed25519:USK"], "usk-sig");
        assert!(device_sigs.get("@carol:example.com").is_none());
    }

    #[tokio::test]
    async fn query_keys_merges_signatures_written_after_cache_warm() {
        let store = InMemoryDeviceKeyStore::new();
        let now = Utc::now();
        store
            .seed_key(DeviceKey {
                user_id: "@alice:example.com".to_string(),
                device_id: "DEVICE_A".to_string(),
                display_name: None,
                algorithm: "ed25519".to_string(),
                key_id: "ed25519:DEVICE_A".to_string(),
                public_key: "pk-ed25519-DEVICE_A".to_string(),
                signatures: serde_json::json!({}),
                created_ts: now,
                updated_ts: now,
            })
            .await;
        let storage: Arc<dyn DeviceKeyStoreApi> = Arc::new(store.clone());
        let service = DeviceKeyService::new(storage, Arc::new(CacheManager::new(&CacheConfig::default())));
        let request = || KeyQueryRequest {
            timeout: None,
            device_keys: serde_json::json!({ "@alice:example.com": [] }),
            token: None,
        };

        let first = service.query_keys(request()).await.expect("first query warms the bulk cache");
        assert!(first.device_keys["@alice:example.com"]["DEVICE_A"]["signatures"].get("@bob:example.com").is_none());

        store
            .store_signature("@alice:example.com", "DEVICE_A", "@bob:example.com", "ed25519:USK", "sig-1")
            .await
            .expect("store signature");
        let second = service.query_keys(request()).await.expect("second query reads cached keys");
        assert_eq!(
            second.device_keys["@alice:example.com"]["DEVICE_A"]["signatures"]["@bob:example.com"]["ed25519:USK"],
            "sig-1"
        );
    }
}
