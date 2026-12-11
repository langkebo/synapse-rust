use super::models::*;
use super::storage::{BackupKeyInsertParams, BackupKeyStorage, KeyBackupStorage};
use crate::device_keys::DeviceKeyStoreApi;
use crate::signed_json::verify_signed_json;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;

/// Maximum byte length accepted for a single `session_data` value.
pub(crate) const MAX_BACKUP_SESSION_DATA_BYTES: usize = 64 * 1024;
/// Maximum serialized byte size accepted for one uploaded `KeyBackupData` object.
pub(crate) const MAX_BACKUP_KEY_DATA_BYTES: usize = 128 * 1024;
/// Maximum number of session keys stored under one backup version.
pub(crate) const MAX_BACKUP_KEYS_PER_VERSION: i64 = 100_000;
/// Maximum byte length accepted for a `room_id` or `session_id`.
pub(crate) const MAX_BACKUP_ID_BYTES: usize = 255;

#[cfg(test)]
mod update_validation_tests;

#[derive(Debug, Clone)]
/// The `BackupKeyUploadParams` type.
pub struct BackupKeyUploadParams {
    /// The `user_id` field.
    pub user_id: String,
    /// The `version` field.
    pub version: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `session_id` field.
    pub session_id: String,
    /// The `first_message_index` field.
    pub first_message_index: i64,
    /// The `forwarded_count` field.
    pub forwarded_count: i64,
    /// The `is_verified` field.
    pub is_verified: bool,
    /// The `session_data` field.
    pub session_data: String,
}

#[derive(Clone)]
/// The `KeyBackupService` type.
pub struct KeyBackupService {
    storage: KeyBackupStorage,
    key_storage: BackupKeyStorage,
    device_key_storage: Option<Arc<dyn DeviceKeyStoreApi>>,
}

mod read;
mod recovery;
mod upload;

/// `KeyBackupService` 读路径在**真 baseline** 上的往返。
///
/// C44 把本文件的 4 处字面量动态 SQL 宏化（两条 `COUNT(*)` + 两条 8 列投影）。
/// 本文件此前的 17 个用例全是纯构造，唯一的 DB 覆盖是同目录 `storage.rs` 的
/// `db_tests`（只到 storage 层，不经过 service 的这四个方法），而
/// `tests/integration/key_backup_storage_tests_migrated.rs` 用的是**手搭的简化
/// schema**（`version` 没有 `NOT NULL`、`first_message_index` 可空）—— 那正是
/// D-36 允许 D-46 藏身的形态。因此这里跑**真 v12 基线**，让宏化的列清单/可空性
/// 断言（`COALESCE(...) AS "backup_id!"`、`COUNT(*) AS "count!"`）在第一次往返就
/// 被真 catalog 证伪。
#[cfg(test)]
mod db_tests;

#[cfg(test)]
mod tests;

impl KeyBackupService {
    /// See [`new`].
    pub fn new(storage: &KeyBackupStorage) -> Self {
        Self { storage: storage.clone(), key_storage: BackupKeyStorage::new(&storage.pool), device_key_storage: None }
    }

    /// See [`with_device_key_storage`].
    pub fn with_device_key_storage(mut self, storage: Arc<dyn DeviceKeyStoreApi>) -> Self {
        self.device_key_storage = Some(storage);
        self
    }

    /// See [`create_backup`].
    pub async fn create_backup(
        &self,
        user_id: &str,
        algorithm: &str,
        auth_data: Option<serde_json::Value>,
    ) -> Result<String, ApiError> {
        let version_i64 = chrono::Utc::now().timestamp();
        let version = version_i64.to_string();
        let auth_key =
            auth_data.as_ref().and_then(|v| v.get("auth_key")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mgmt_key =
            auth_data.as_ref().and_then(|v| v.get("mgmt_key")).and_then(|v| v.as_str()).unwrap_or("").to_string();

        // Spec: the backup auth_data must contain the server-side
        // `public_key` that the client will use to encrypt Megolm session
        // keys before uploading them. Without it, the backup is
        // irrecoverable — refuse to create it. This also closes a confused
        // deputy where a caller could later PUT a public_key they
        // themselves control via `update_backup_auth_data` (E-02).
        let public_key = auth_data.as_ref().and_then(|v| v.get("public_key")).and_then(|v| v.as_str()).unwrap_or("");
        if public_key.is_empty() {
            return Err(ApiError::invalid_param("Backup auth_data must contain a public_key"));
        }

        let backup = KeyBackup {
            user_id: user_id.to_string(),
            backup_id: version.clone(),
            version: version_i64,
            algorithm: algorithm.to_string(),
            auth_key,
            mgmt_key,
            backup_data: auth_data.unwrap_or(serde_json::json!({})),
            etag: Some(format!("{version_i64:x}")),
        };

        self.storage.create_backup(&backup).await?;

        Ok(version)
    }

    /// See [`get_backup`].
    pub async fn get_backup(&self, user_id: &str, version: &str) -> Result<Option<KeyBackup>, ApiError> {
        self.storage.get_backup_version(user_id, version).await
    }

    /// See [`update_backup_auth_data`].
    pub async fn update_backup_auth_data(
        &self,
        user_id: &str,
        version: &str,
        auth_data: Option<serde_json::Value>,
    ) -> Result<(), ApiError> {
        let backup =
            self.storage.get_backup_version(user_id, version).await?.ok_or_else(|| {
                ApiError::not_found(format!("Backup version '{version}' not found for user '{user_id}'"))
            })?;

        let mut updated_backup = backup;
        if let Some(data) = auth_data {
            // E-02: re-validate before persisting: stripped public_key, swapped
            // attacker key, rotated mgmt_key, or forged signatures are all rejected.
            // Perform the synchronous structural checks first.
            Self::validate_auth_data_update(&updated_backup, &data)?;

            // E-02: verify any non-empty `signatures` block against the device list;
            // without device_key_storage, reject conservatively (matches E-03).
            if let Some(sig_map) = data.get("signatures").and_then(|v| v.as_object()) {
                if !sig_map.is_empty() {
                    if let Some(device_key_storage) = &self.device_key_storage {
                        let mut signature_valid = false;
                        if let Some(user_sigs) = sig_map.get(user_id).and_then(|v| v.as_object()) {
                            for (signing_key_id, signature_value) in user_sigs {
                                let Some(signature) = signature_value.as_str() else {
                                    continue;
                                };
                                let parts: Vec<&str> = signing_key_id.splitn(2, ':').collect();
                                if parts.len() != 2 || parts[0] != "ed25519" {
                                    continue;
                                }
                                let device_id = parts[1];
                                if let Ok(Some(device_key)) =
                                    device_key_storage.get_device_key(user_id, device_id, "ed25519").await
                                {
                                    if let Ok(true) = verify_signed_json(
                                        user_id,
                                        signing_key_id,
                                        &device_key.public_key,
                                        signature,
                                        &data,
                                    ) {
                                        signature_valid = true;
                                        break;
                                    }
                                }
                            }
                        }
                        if !signature_valid {
                            return Err(ApiError::invalid_param("Backup auth_data signatures failed verification"));
                        }
                    } else {
                        // No device_key_storage: reject rather than persist unverifiable signatures.
                        return Err(ApiError::invalid_param(
                            "Cannot validate backup auth_data signatures without device key storage",
                        ));
                    }
                }
            }

            updated_backup.auth_key = data.get("auth_key").and_then(|v| v.as_str()).unwrap_or("").to_string();
            updated_backup.mgmt_key = data.get("mgmt_key").and_then(|v| v.as_str()).unwrap_or("").to_string();
            updated_backup.backup_data = data;
        }
        updated_backup.etag = Some(format!("{:x}", chrono::Utc::now().timestamp()));

        self.storage.create_backup(&updated_backup).await?;

        Ok(())
    }

    /// Pure structural validation for `update_backup_auth_data`, unit-testable without Postgres.
    pub fn validate_auth_data_update(current: &KeyBackup, new_auth_data: &serde_json::Value) -> Result<(), ApiError> {
        // The new auth_data must contain a non-empty public_key.
        let new_public_key = new_auth_data.get("public_key").and_then(|v| v.as_str());
        if new_public_key.is_none_or(str::is_empty) {
            return Err(ApiError::invalid_param("Backup auth_data must contain a non-empty public_key"));
        }

        // 4-R1: the public key is fixed at creation. Replacing it via PUT would
        // redirect future uploads to an attacker-controlled key.
        let current_public_key = current.backup_data.get("public_key").and_then(|v| v.as_str()).unwrap_or("");
        if !current_public_key.is_empty() && new_public_key != Some(current_public_key) {
            return Err(ApiError::invalid_param("Backup public_key cannot be changed via update"));
        }

        // The management key is meant to be stable for a given version —
        // rotating it via PUT would silently invalidate all existing
        // session_data. Reject any change.
        let new_mgmt_key = new_auth_data.get("mgmt_key").and_then(|v| v.as_str()).unwrap_or("");
        if !current.mgmt_key.is_empty() && new_mgmt_key != current.mgmt_key {
            return Err(ApiError::invalid_param("Backup management key cannot be changed via update"));
        }

        Ok(())
    }

    /// See [`delete_backup`].
    pub async fn delete_backup(&self, user_id: &str, version: &str) -> Result<(), ApiError> {
        self.storage.delete_backup(user_id, version).await?;

        Ok(())
    }

    /// See [`list_backups`].
    pub async fn list_backups(&self, user_id: &str) -> Result<Vec<KeyBackup>, ApiError> {
        self.storage.get_all_backup_versions(user_id).await
    }
}
