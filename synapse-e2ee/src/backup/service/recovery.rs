//! `KeyBackupService` 恢复与校验方法。

use super::*;

impl KeyBackupService {
    /// See [`recover_keys`].
    pub async fn recover_keys(
        &self,
        user_id: &str,
        version: &str,
        rooms: Option<Vec<String>>,
    ) -> Result<RecoveryResponse, ApiError> {
        let backup = self
            .storage
            .get_backup_version(user_id, version)
            .await?
            .ok_or_else(|| ApiError::not_found("Backup not found".to_string()))?;

        // Rollback protection: refuse to recover from a non-current backup
        // version. Restoring a superseded version could reintroduce keys the
        // user has since rotated away, or mask a malicious version downgrade.
        let current = self
            .storage
            .get_backup(user_id)
            .await?
            .ok_or_else(|| ApiError::not_found("No backup version".to_string()))?;
        if backup.version != current.version {
            return Err(ApiError::invalid_param(format!(
                "Refusing to recover non-current backup version {} (current: {})",
                backup.version, current.version
            )));
        }

        let total_keys = self.get_backup_key_count(user_id).await?;

        let all_keys = if let Some(ref room_list) = rooms {
            let mut keys = Vec::new();
            for room_id in room_list {
                let room_keys =
                    self.key_storage.get_room_backup_keys_by_backup_id(user_id, &backup.backup_id, room_id).await?;
                keys.extend(room_keys);
            }
            keys
        } else {
            self.get_all_backup_keys(user_id).await?
        };

        let mut rooms_map: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        for key in &all_keys {
            if !rooms_map.contains_key(&key.room_id) {
                rooms_map.insert(key.room_id.clone(), serde_json::json!({}));
            }
            if let Some(room_obj) = rooms_map.get_mut(&key.room_id) {
                if let Some(sessions) = room_obj.as_object_mut() {
                    sessions.insert(
                        key.session_id.clone(),
                        serde_json::json!({
                            "first_message_index": key.first_message_index,
                            "forwarded_count": key.forwarded_count,
                            "is_verified": key.is_verified,
                            "session_data": key.session_data,
                        }),
                    );
                }
            }
        }

        Ok(RecoveryResponse {
            rooms: serde_json::Value::Object(rooms_map),
            total_keys,
            recovered_keys: all_keys.len() as i64,
        })
    }

    /// See [`get_recovery_progress`].
    pub async fn get_recovery_progress(&self, user_id: &str, version: &str) -> Result<RecoveryProgress, ApiError> {
        let backup = self
            .storage
            .get_backup_version(user_id, version)
            .await?
            .ok_or_else(|| ApiError::not_found("Backup not found".to_string()))?;

        let total_keys = self.get_backup_key_count(user_id).await?;
        let now = current_timestamp_millis();

        Ok(RecoveryProgress {
            user_id: user_id.to_string(),
            version: version.to_string(),
            total_keys,
            recovered_keys: total_keys,
            status: if total_keys > 0 { "completed".to_string() } else { "empty".to_string() },
            started_ts: backup.version * 1000,
            updated_ts: now,
        })
    }

    /// Pure helper for E-03: decides `signature_valid` when the device key
    /// store is *not* available. The async verification path (with
    /// `device_key_storage`) is exercised in integration tests.
    ///
    /// Invariant: without device_key_storage we can only inspect the
    /// signatures block. The conservative policy is to **reject** any
    /// non-empty signatures block (signature_valid = false), since we
    /// cannot cryptographically confirm them. An empty signatures block
    /// means the backup is unsigned — fall through and let the rest of
    /// `verify_backup` decide.
    pub fn compute_signature_validity_without_device_keys(signatures: &serde_json::Value) -> bool {
        let has_signatures = signatures.as_object().is_some_and(|m| !m.is_empty());
        // E-03 fix: refuse to accept non-empty signatures without crypto
        // verification. This closes the confused-deputy attack where a
        // caller can plant a `signatures` block the server cannot check.
        !has_signatures
    }

    /// See [`verify_backup`].
    pub async fn verify_backup(&self, user_id: &str, version: &str) -> Result<BackupVerificationResponse, ApiError> {
        let backup = self
            .storage
            .get_backup_version(user_id, version)
            .await?
            .ok_or_else(|| ApiError::not_found("Backup not found".to_string()))?;

        let key_count = self.get_backup_key_count(user_id).await?;

        let signatures = backup.backup_data.get("signatures").cloned().unwrap_or(serde_json::json!({}));

        let mut signature_valid = false;

        if let Some(device_key_storage) = &self.device_key_storage {
            if let Some(sig_map) = signatures.as_object() {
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
                            match verify_signed_json(
                                user_id,
                                signing_key_id,
                                &device_key.public_key,
                                signature,
                                &backup.backup_data,
                            ) {
                                Ok(true) => {
                                    signature_valid = true;
                                    break;
                                }
                                Ok(false) => {
                                    tracing::warn!("Backup signature verification failed for key {}", signing_key_id);
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        "Backup signature verification error for key {}: {}",
                                        signing_key_id,
                                        e
                                    );
                                }
                            }
                        }
                    }
                }
            }
        } else {
            // E-03: Without device_key_storage we cannot perform cryptographic
            // signature verification. Delegate to the pure helper which
            // returns `signature_valid = true` only when the signatures
            // block is empty (unsigned backup). Any non-empty block is
            // refused (returns `false`).
            signature_valid = Self::compute_signature_validity_without_device_keys(&signatures);
        }

        let valid = !backup.algorithm.is_empty() && backup.backup_data.get("public_key").is_some() && signature_valid;

        Ok(BackupVerificationResponse {
            valid,
            algorithm: backup.algorithm,
            auth_data: backup.backup_data,
            key_count,
            signatures,
        })
    }

    /// See [`batch_recover_keys`].
    pub async fn batch_recover_keys(
        &self,
        user_id: &str,
        request: BatchRecoveryRequest,
    ) -> Result<BatchRecoveryResponse, ApiError> {
        let backup = self
            .storage
            .get_backup_version(user_id, &request.version)
            .await?
            .ok_or_else(|| ApiError::not_found("Backup not found".to_string()))?;

        let session_limit = request.session_limit.unwrap_or(100) as usize;
        let mut rooms_map: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        let mut total_sessions = 0i64;
        let mut has_more = false;

        let batch_keys =
            self.key_storage.get_backup_keys_by_rooms(user_id, &backup.backup_id, &request.room_ids).await?;

        for room_id in &request.room_ids {
            let keys = match batch_keys.get(room_id) {
                Some(k) => k,
                None => continue,
            };

            let mut sessions: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
            for key in keys.iter().take(session_limit - total_sessions as usize) {
                sessions.insert(
                    key.session_id.clone(),
                    serde_json::json!({
                        "first_message_index": key.first_message_index,
                        "forwarded_count": key.forwarded_count,
                        "is_verified": key.is_verified,
                        "session_data": key.session_data,
                    }),
                );
                total_sessions += 1;
            }

            if !sessions.is_empty() {
                rooms_map.insert(room_id.clone(), serde_json::Value::Object(sessions));
            }

            if total_sessions >= session_limit as i64 {
                has_more = keys.len() > session_limit;
                break;
            }
        }

        Ok(BatchRecoveryResponse {
            rooms: rooms_map,
            total_sessions,
            has_more,
            next_batch: if has_more { Some(format!("batch_{}", chrono::Utc::now().timestamp())) } else { None },
        })
    }

    /// See [`recover_room_keys`].
    pub async fn recover_room_keys(
        &self,
        user_id: &str,
        version: &str,
        room_id: &str,
    ) -> Result<serde_json::Value, ApiError> {
        let backup = self
            .storage
            .get_backup_version(user_id, version)
            .await?
            .ok_or_else(|| ApiError::not_found("Backup not found".to_string()))?;

        let keys = self.key_storage.get_room_backup_keys_by_backup_id(user_id, &backup.backup_id, room_id).await?;

        let mut sessions: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        for key in keys {
            sessions.insert(
                key.session_id.clone(),
                serde_json::json!({
                    "first_message_index": key.first_message_index,
                    "forwarded_count": key.forwarded_count,
                    "is_verified": key.is_verified,
                    "session_data": key.session_data,
                }),
            );
        }

        Ok(serde_json::Value::Object(sessions))
    }

    /// See [`recover_session_key`].
    pub async fn recover_session_key(
        &self,
        user_id: &str,
        version: &str,
        room_id: &str,
        session_id: &str,
    ) -> Result<Option<serde_json::Value>, ApiError> {
        let key = self.get_backup_key(user_id, room_id, session_id, version).await?;

        Ok(key.map(|k| {
            serde_json::json!({
                "first_message_index": k.first_message_index,
                "forwarded_count": k.forwarded_count,
                "is_verified": k.is_verified,
                "session_data": k.session_data,
            })
        }))
    }
}
