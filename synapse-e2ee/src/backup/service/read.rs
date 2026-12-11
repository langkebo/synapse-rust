//! `KeyBackupService` 读取与查询方法。

use super::*;

impl KeyBackupService {
    /// See [`upload_room_keys_for_room`].
    pub async fn upload_room_keys_for_room(
        &self,
        user_id: &str,
        room_id: &str,
        version: &str,
        keys: Vec<serde_json::Value>,
    ) -> Result<(), ApiError> {
        let backup = self
            .storage
            .get_backup_version(user_id, version)
            .await?
            .ok_or_else(|| ApiError::not_found("Backup not found".to_string()))?;

        for key in keys {
            let session_id = key["session_id"].as_str().unwrap_or_default().to_string();
            let session_data = key["session_data"].clone();
            let first_message_index = key["first_message_index"].as_i64().unwrap_or(0);
            let forwarded_count = key["forwarded_count"].as_i64().unwrap_or(0);
            let is_verified = key["is_verified"].as_bool().unwrap_or(false);

            self.key_storage
                .upload_backup_key(BackupKeyInsertParams {
                    user_id: user_id.to_string(),
                    backup_id: backup.backup_id.clone(),
                    room_id: room_id.to_string(),
                    session_id,
                    first_message_index,
                    forwarded_count,
                    is_verified,
                    backup_data: session_data,
                })
                .await?;
        }

        Ok(())
    }

    /// See [`get_backup_version`].
    pub async fn get_backup_version(&self, user_id: &str) -> Result<Option<KeyBackup>, ApiError> {
        self.storage.get_backup(user_id).await
    }

    /// See [`get_all_backups`].
    pub async fn get_all_backups(&self, user_id: &str) -> Result<Vec<KeyBackup>, ApiError> {
        self.storage.get_all_backup_versions(user_id).await
    }

    /// See [`get_backup_key_count`].
    pub async fn get_backup_key_count(&self, user_id: &str) -> Result<i64, ApiError> {
        // `COUNT(*)` 无关系来源 ⇒ PG 的 Describe 不透传 NOT NULL（R4 ①）；
        // 聚合恒返回一行且计数永不为 NULL ⇒ 按 R4 断言。
        let count = sqlx::query_scalar!(
            r#"
            SELECT COALESCE(COUNT(*), 0) AS "count!"
            FROM backup_keys bk
            JOIN key_backups kb ON kb.backup_id = bk.backup_id
            WHERE kb.user_id = $1
            "#,
            user_id
        )
        .fetch_one(&*self.storage.pool)
        .await?;

        Ok(count)
    }

    /// See [`get_all_backup_keys`].
    pub async fn get_all_backup_keys(&self, user_id: &str) -> Result<Vec<BackupKeyInfo>, ApiError> {
        // `COALESCE(kb.backup_id_text, kb.version::text)`：`backup_id_text` 可空而
        // `version` 是 `NOT NULL`（迁移 `key_backups.version BIGINT NOT NULL DEFAULT 1`），
        // 故结果永不为 NULL，但 `COALESCE` 属无关系来源表达式、Describe 不透传（R4 ①）⇒ 断言。
        let rows = sqlx::query_as!(
            BackupKeyInfo,
            r#"
            SELECT
                kb.user_id,
                COALESCE(kb.backup_id_text, kb.version::text) AS "backup_id!",
                bk.room_id,
                bk.session_id,
                bk.first_message_index,
                bk.forwarded_count,
                bk.is_verified,
                bk.session_data
            FROM backup_keys bk
            JOIN key_backups kb ON kb.backup_id = bk.backup_id
            WHERE kb.user_id = $1
            "#,
            user_id
        )
        .fetch_all(&*self.storage.pool)
        .await?;
        Ok(rows)
    }

    /// Return every stored session for a single backup version.
    pub async fn get_keys_for_version(&self, user_id: &str, version: &str) -> Result<Vec<BackupKeyInfo>, ApiError> {
        let rows = sqlx::query_as!(
            BackupKeyInfo,
            r#"
            SELECT
                kb.user_id,
                COALESCE(kb.backup_id_text, kb.version::text) AS "backup_id!",
                bk.room_id,
                bk.session_id,
                bk.first_message_index,
                bk.forwarded_count,
                bk.is_verified,
                bk.session_data
            FROM backup_keys bk
            JOIN key_backups kb ON kb.backup_id = bk.backup_id
            WHERE kb.user_id = $1
              AND (kb.backup_id_text = $2 OR kb.version::text = $2)
            "#,
            user_id,
            version
        )
        .fetch_all(&*self.storage.pool)
        .await?;
        Ok(rows)
    }

    /// See [`get_backup_key_count_for_version`].
    pub async fn get_backup_key_count_for_version(&self, user_id: &str, version: &str) -> Result<i64, ApiError> {
        let count = sqlx::query_scalar!(
            r#"
            SELECT COALESCE(COUNT(*), 0) AS "count!"
            FROM backup_keys bk
            JOIN key_backups kb ON kb.backup_id = bk.backup_id
            WHERE kb.user_id = $1
              AND (kb.backup_id_text = $2 OR kb.version::text = $2)
            "#,
            user_id,
            version
        )
        .fetch_one(&*self.storage.pool)
        .await?;

        Ok(count)
    }

    /// See [`get_room_backup_keys`].
    pub async fn get_room_backup_keys(
        &self,
        user_id: &str,
        room_id: &str,
        version: &str,
    ) -> Result<Vec<BackupKeyInfo>, ApiError> {
        let backup = self
            .storage
            .get_backup_version(user_id, version)
            .await?
            .ok_or_else(|| ApiError::not_found("Backup not found".to_string()))?;

        self.key_storage.get_room_backup_keys_by_backup_id(user_id, &backup.backup_id, room_id).await
    }

    /// See [`get_backup_key`].
    pub async fn get_backup_key(
        &self,
        user_id: &str,
        room_id: &str,
        session_id: &str,
        version: &str,
    ) -> Result<Option<BackupKeyInfo>, ApiError> {
        let backup = match self.storage.get_backup_version(user_id, version).await? {
            Some(b) => b,
            None => return Ok(None),
        };

        self.key_storage.get_backup_key_by_backup_id(user_id, &backup.backup_id, room_id, session_id).await
    }

    /// See [`get_room_key`].
    pub async fn get_room_key(
        &self,
        user_id: &str,
        room_id: &str,
        session_id: &str,
    ) -> Result<Option<BackupKeyInfo>, ApiError> {
        self.key_storage.get_backup_key(user_id, room_id, session_id).await
    }
}
