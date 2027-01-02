//! Device-key store decorator that appends Ed25519 device keys to the Key
//! Transparency log (Top 10 #5).
//!
//! The decorator wraps the existing [`DeviceKeyStoreApi`] implementation in the
//! service wiring layer, so the 900+ line `DeviceKeyService` and its storage
//! trait stay untouched. Only identity keys (`algorithm == "ed25519"`) are
//! logged: one-time keys rotate constantly and would bloat the log without
//! adding accountability for identity continuity.
//!
//! Append failures are surfaced to the caller (fail-closed): the upload
//! endpoint returns an error instead of silently accepting a device key that
//! never reached the transparency log. Appends are idempotent, so retrying the
//! upload after a transient database error converges.

use std::collections::HashMap;
use std::sync::Arc;

use synapse_common::ApiError;

use crate::device_keys::models::DeviceKey;
use crate::device_keys::signature_store::KeySignatureRow;
use crate::device_keys::DeviceKeyStoreApi;
use crate::key_transparency_service::{binding_for_device_key, KeyTransparencyService};

/// Wraps a device-key store and mirrors Ed25519 identity keys into the
/// transparency log.
pub struct KeyTransparencyDeviceStore {
    inner: Arc<dyn DeviceKeyStoreApi>,
    key_transparency: KeyTransparencyService,
}

impl KeyTransparencyDeviceStore {
    /// Create a decorator over `inner` writing to `key_transparency`.
    pub fn new(inner: Arc<dyn DeviceKeyStoreApi>, key_transparency: KeyTransparencyService) -> Self {
        Self { inner, key_transparency }
    }
}

#[async_trait::async_trait]
impl DeviceKeyStoreApi for KeyTransparencyDeviceStore {
    async fn record_device_list_change(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        change_type: &str,
    ) -> Result<(), ApiError> {
        self.inner.record_device_list_change(user_id, device_id, change_type).await
    }

    async fn create_device_key(&self, key: &DeviceKey) -> Result<(), ApiError> {
        self.inner.create_device_key(key).await?;
        if key.algorithm == "ed25519" && key.key_id.starts_with("ed25519:") {
            let binding = binding_for_device_key(&key.user_id, &key.device_id, &key.key_id, &key.public_key);
            self.key_transparency
                .append_binding(&binding)
                .await
                .map_err(|err| ApiError::internal_with_context("Failed to append key to transparency log", &err))?;
        }
        Ok(())
    }

    async fn create_fallback_key(&self, key: &DeviceKey) -> Result<(), ApiError> {
        self.inner.create_fallback_key(key).await
    }

    async fn delete_fallback_keys(&self, user_id: &str, device_id: &str) -> Result<(), ApiError> {
        self.inner.delete_fallback_keys(user_id, device_id).await
    }

    async fn get_unused_fallback_key_types(&self, user_id: &str, device_id: &str) -> Result<Vec<String>, ApiError> {
        self.inner.get_unused_fallback_key_types(user_id, device_id).await
    }

    async fn get_device_key(
        &self,
        user_id: &str,
        device_id: &str,
        algorithm: &str,
    ) -> Result<Option<DeviceKey>, ApiError> {
        self.inner.get_device_key(user_id, device_id, algorithm).await
    }

    async fn get_device_keys(&self, user_id: &str, device_ids: &[String]) -> Result<Vec<DeviceKey>, ApiError> {
        self.inner.get_device_keys(user_id, device_ids).await
    }

    async fn get_all_device_keys(&self, user_id: &str) -> Result<Vec<DeviceKey>, ApiError> {
        self.inner.get_all_device_keys(user_id).await
    }

    async fn list_device_ids(&self, user_id: &str) -> Result<Vec<String>, ApiError> {
        self.inner.list_device_ids(user_id).await
    }

    async fn get_all_device_keys_batch(
        &self,
        user_ids: &[String],
    ) -> Result<HashMap<String, Vec<DeviceKey>>, ApiError> {
        self.inner.get_all_device_keys_batch(user_ids).await
    }

    async fn delete_device_key(&self, user_id: &str, device_id: &str, algorithm: &str) -> Result<(), ApiError> {
        self.inner.delete_device_key(user_id, device_id, algorithm).await
    }

    async fn get_device_count(&self, user_id: &str) -> Result<i64, ApiError> {
        self.inner.get_device_count(user_id).await
    }

    async fn get_device_counts_batch(&self, user_ids: &[String]) -> Result<HashMap<String, i64>, sqlx::Error> {
        self.inner.get_device_counts_batch(user_ids).await
    }

    async fn delete_device_keys(&self, user_id: &str, device_id: &str) -> Result<(), ApiError> {
        self.inner.delete_device_keys(user_id, device_id).await
    }

    async fn get_one_time_keys_count(&self, user_id: &str, device_id: &str) -> Result<i64, ApiError> {
        self.inner.get_one_time_keys_count(user_id, device_id).await
    }

    async fn get_one_time_keys_count_by_algorithm(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> Result<HashMap<String, i64>, ApiError> {
        self.inner.get_one_time_keys_count_by_algorithm(user_id, device_id).await
    }

    async fn claim_one_time_key(
        &self,
        user_id: &str,
        device_id: &str,
        algorithm: &str,
    ) -> Result<Option<DeviceKey>, ApiError> {
        self.inner.claim_one_time_key(user_id, device_id, algorithm).await
    }

    async fn get_key_changes(&self, from_ts: i64, to_ts: i64) -> Result<Vec<String>, ApiError> {
        self.inner.get_key_changes(from_ts, to_ts).await
    }

    async fn get_key_changes_with_left(
        &self,
        from_ts: i64,
        to_ts: i64,
        current_user_id: &str,
    ) -> Result<(Vec<String>, Vec<String>), ApiError> {
        self.inner.get_key_changes_with_left(from_ts, to_ts, current_user_id).await
    }

    async fn store_signature(
        &self,
        target_user_id: &str,
        target_key_id: &str,
        signing_user_id: &str,
        signing_key_id: &str,
        signature: &str,
    ) -> Result<(), ApiError> {
        self.inner.store_signature(target_user_id, target_key_id, signing_user_id, signing_key_id, signature).await
    }

    async fn get_signatures_for_users(&self, user_ids: &[String]) -> Result<Vec<KeySignatureRow>, ApiError> {
        self.inner.get_signatures_for_users(user_ids).await
    }
}
