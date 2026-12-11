//! `KeyBackupService` 密钥/会话上传与删除方法。

use super::*;

impl KeyBackupService {
    /// See [`upload_backup_key`].
    pub async fn upload_backup_key(&self, params: BackupKeyUploadParams) -> Result<(), ApiError> {
        let backup = self.storage.get_backup_version(&params.user_id, &params.version).await?.ok_or_else(|| {
            ApiError::not_found(format!("Backup version '{}' not found for user '{}'", params.version, params.user_id))
        })?;

        self.key_storage
            .upload_backup_key(BackupKeyInsertParams {
                user_id: params.user_id,
                backup_id: backup.backup_id,
                room_id: params.room_id,
                session_id: params.session_id,
                first_message_index: params.first_message_index,
                forwarded_count: params.forwarded_count,
                is_verified: params.is_verified,
                backup_data: serde_json::json!({ "session_data": params.session_data }),
            })
            .await?;

        Ok(())
    }

    /// Spec-compliant upload: stores the full KeyBackupData JSON object verbatim.
    /// `key_backup_data` is the per-session object Element sends:
    /// `{first_message_index, forwarded_count, is_verified, session_data}`.
    pub async fn upload_session(
        &self,
        user_id: &str,
        version: &str,
        room_id: &str,
        session_id: &str,
        key_backup_data: serde_json::Value,
    ) -> Result<(), ApiError> {
        let backup = self
            .storage
            .get_backup_version(user_id, version)
            .await?
            .ok_or_else(|| ApiError::not_found("Backup not found".to_string()))?;

        Self::validate_key_backup_data(room_id, session_id, &key_backup_data)?;

        let current_count = self.get_backup_key_count_for_version(user_id, version).await?;
        if current_count >= MAX_BACKUP_KEYS_PER_VERSION {
            let existing =
                self.key_storage.get_room_backup_keys_by_backup_id(user_id, &backup.backup_id, room_id).await?;
            let key_already_exists = existing.iter().any(|key| key.session_id == session_id);
            Self::ensure_backup_key_capacity(current_count, key_already_exists)?;
        }

        let first_message_index = key_backup_data.get("first_message_index").and_then(|v| v.as_i64()).unwrap_or(0);
        let forwarded_count = key_backup_data.get("forwarded_count").and_then(|v| v.as_i64()).unwrap_or(0);
        let is_verified = key_backup_data.get("is_verified").and_then(|v| v.as_bool()).unwrap_or(false);

        self.key_storage
            .upload_backup_key(BackupKeyInsertParams {
                user_id: user_id.to_string(),
                backup_id: backup.backup_id,
                room_id: room_id.to_string(),
                session_id: session_id.to_string(),
                first_message_index,
                forwarded_count,
                is_verified,
                backup_data: key_backup_data,
            })
            .await?;

        Ok(())
    }

    /// Validate the shape and size of an uploaded `KeyBackupData` object.
    ///
    /// Required fields follow the Matrix spec (`first_message_index`,
    /// `forwarded_count`, `is_verified`, `session_data`). `session_data` is
    /// accepted as either a non-empty string (legacy) or a non-empty object
    /// (spec `CiphertextInfo`). Oversized inputs raise `M_TOO_LARGE`, malformed
    /// inputs raise `M_BAD_JSON`.
    pub(super) fn validate_key_backup_data(
        room_id: &str,
        session_id: &str,
        key_backup_data: &serde_json::Value,
    ) -> Result<(), ApiError> {
        if room_id.is_empty() || room_id.len() > MAX_BACKUP_ID_BYTES {
            return Err(ApiError::bad_request(format!("room_id must be between 1 and {MAX_BACKUP_ID_BYTES} bytes")));
        }
        if session_id.is_empty() || session_id.len() > MAX_BACKUP_ID_BYTES {
            return Err(ApiError::bad_request(format!("session_id must be between 1 and {MAX_BACKUP_ID_BYTES} bytes")));
        }

        let object = key_backup_data
            .as_object()
            .ok_or_else(|| ApiError::bad_request("KeyBackupData must be a JSON object".to_string()))?;

        let session_data =
            object.get("session_data").ok_or_else(|| ApiError::bad_request("session_data is required".to_string()))?;
        let session_data_ok = match session_data {
            serde_json::Value::String(value) => !value.is_empty(),
            serde_json::Value::Object(map) => !map.is_empty(),
            _ => false,
        };
        if !session_data_ok {
            return Err(ApiError::bad_request("session_data must be a non-empty string or object".to_string()));
        }
        let session_data_len = serde_json::to_vec(session_data)
            .map_err(|e| ApiError::bad_request(format!("Invalid session_data: {e}")))?
            .len();
        if session_data_len > MAX_BACKUP_SESSION_DATA_BYTES {
            return Err(ApiError::too_large(format!("session_data exceeds {MAX_BACKUP_SESSION_DATA_BYTES} bytes")));
        }

        for field in ["first_message_index", "forwarded_count"] {
            let value = object.get(field).ok_or_else(|| ApiError::bad_request(format!("{field} is required")))?;
            if value.as_i64().is_none_or(|n| n < 0) {
                return Err(ApiError::bad_request(format!("{field} must be a non-negative integer")));
            }
        }

        let is_verified =
            object.get("is_verified").ok_or_else(|| ApiError::bad_request("is_verified is required".to_string()))?;
        if !is_verified.is_boolean() {
            return Err(ApiError::bad_request("is_verified must be a boolean".to_string()));
        }

        let total_len = serde_json::to_vec(key_backup_data)
            .map_err(|e| ApiError::bad_request(format!("Invalid KeyBackupData: {e}")))?
            .len();
        if total_len > MAX_BACKUP_KEY_DATA_BYTES {
            return Err(ApiError::too_large(format!("KeyBackupData exceeds {MAX_BACKUP_KEY_DATA_BYTES} bytes")));
        }

        Ok(())
    }

    /// Enforce the per-version session key cap while still allowing updates of
    /// an existing key once the cap has been reached.
    pub(super) fn ensure_backup_key_capacity(current_count: i64, key_already_exists: bool) -> Result<(), ApiError> {
        if current_count < MAX_BACKUP_KEYS_PER_VERSION || key_already_exists {
            return Ok(());
        }
        Err(ApiError::too_large(format!("backup version key limit exceeded (max {MAX_BACKUP_KEYS_PER_VERSION})")))
    }

    /// See [`delete_backup_key`].
    pub async fn delete_backup_key(&self, user_id: &str, room_id: &str, session_id: &str) -> Result<(), ApiError> {
        self.key_storage.delete_backup_key(user_id, room_id, session_id).await?;

        Ok(())
    }

    /// Delete one session within a specific backup version. Returns deleted-row count.
    pub async fn delete_session_for_version(
        &self,
        user_id: &str,
        version: &str,
        room_id: &str,
        session_id: &str,
    ) -> Result<u64, ApiError> {
        self.key_storage.delete_session_for_version(user_id, version, room_id, session_id).await
    }

    /// Delete all sessions for a room within a specific backup version. Returns deleted-row count.
    pub async fn delete_room_for_version(&self, user_id: &str, version: &str, room_id: &str) -> Result<u64, ApiError> {
        self.key_storage.delete_room_for_version(user_id, version, room_id).await
    }

    /// Delete every session within a specific backup version. Returns deleted-row count.
    pub async fn delete_all_for_version(&self, user_id: &str, version: &str) -> Result<u64, ApiError> {
        self.key_storage.delete_all_for_version(user_id, version).await
    }
}
