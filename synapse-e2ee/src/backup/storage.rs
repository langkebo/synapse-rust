use super::models::*;
use sqlx::PgPool;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;

#[derive(Debug, Clone)]
/// The `BackupKeyInsertParams` type.
pub struct BackupKeyInsertParams {
    /// The `user_id` field.
    pub user_id: String,
    /// The `backup_id` field.
    pub backup_id: String,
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
    /// The `backup_data` field.
    pub backup_data: serde_json::Value,
}

#[derive(Clone)]
/// The `KeyBackupStorage` type.
pub struct KeyBackupStorage {
    /// The `pool` field.
    pub pool: Arc<PgPool>,
}

/// Implementation of [`KeyBackupStorage`] methods.
impl KeyBackupStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// See [`create_backup`].
    pub async fn create_backup(&self, backup: &KeyBackup) -> Result<(), ApiError> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r"
            INSERT INTO key_backups (
                user_id,
                backup_id_text,
                version,
                algorithm,
                auth_key,
                mgmt_key,
                auth_data,
                etag,
                created_ts,
                updated_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
            ON CONFLICT (user_id, version) DO UPDATE
            SET algorithm = EXCLUDED.algorithm,
                auth_key = EXCLUDED.auth_key,
                mgmt_key = EXCLUDED.mgmt_key,
                auth_data = EXCLUDED.auth_data,
                etag = EXCLUDED.etag,
                backup_id_text = EXCLUDED.backup_id_text,
                updated_ts = EXCLUDED.updated_ts
            ",
            &backup.user_id,
            &backup.backup_id,
            backup.version,
            &backup.algorithm,
            &backup.auth_key,
            &backup.mgmt_key,
            &backup.backup_data,
            backup.etag.as_deref(),
            now,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`get_backup`].
    pub async fn get_backup(&self, user_id: &str) -> Result<Option<KeyBackup>, ApiError> {
        let row = sqlx::query_as!(
            KeyBackupRow,
            r#"
            SELECT
                user_id,
                COALESCE(backup_id_text, version::text) AS "backup_id!",
                version,
                algorithm,
                auth_key,
                mgmt_key,
                auth_data AS backup_data,
                etag
            FROM key_backups
            WHERE user_id = $1
            ORDER BY version DESC
            LIMIT 1
            "#,
            user_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row.map(KeyBackup::from))
    }

    /// See [`get_all_backup_versions`].
    pub async fn get_all_backup_versions(&self, user_id: &str) -> Result<Vec<KeyBackup>, ApiError> {
        let rows = sqlx::query_as!(
            KeyBackupRow,
            r#"
            SELECT
                user_id,
                COALESCE(backup_id_text, version::text) AS "backup_id!",
                version,
                algorithm,
                auth_key,
                mgmt_key,
                auth_data AS backup_data,
                etag
            FROM key_backups
            WHERE user_id = $1
            ORDER BY version DESC
            "#,
            user_id,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(KeyBackup::from).collect())
    }

    /// See [`get_backup_version`].
    pub async fn get_backup_version(&self, user_id: &str, version: &str) -> Result<Option<KeyBackup>, ApiError> {
        // E-05: instead of `version.parse().unwrap_or(0)` (which silently
        // degrades UUID or other non-numeric versions to a lookup of
        // `version = 0`), branch on whether the string is parseable as i64.
        // Pure-numeric versions hit the i64 index; everything else falls
        // through to the text-equality path against `backup_id_text` (which
        // stores the original string for non-numeric versions).
        if let Ok(version_int) = version.parse::<i64>() {
            let row = sqlx::query_as!(
                KeyBackupRow,
                r#"
                SELECT
                    user_id,
                    COALESCE(backup_id_text, version::text) AS "backup_id!",
                    version,
                    algorithm,
                    auth_key,
                    mgmt_key,
                    auth_data AS backup_data,
                    etag
                FROM key_backups
                WHERE user_id = $1 AND version = $2
                "#,
                user_id,
                version_int,
            )
            .fetch_optional(&*self.pool)
            .await?;
            Ok(row.map(KeyBackup::from))
        } else {
            let row = sqlx::query_as!(
                KeyBackupRow,
                r#"
                SELECT
                    user_id,
                    COALESCE(backup_id_text, version::text) AS "backup_id!",
                    version,
                    algorithm,
                    auth_key,
                    mgmt_key,
                    auth_data AS backup_data,
                    etag
                FROM key_backups
                WHERE user_id = $1 AND backup_id_text = $2
                "#,
                user_id,
                version,
            )
            .fetch_optional(&*self.pool)
            .await?;
            Ok(row.map(KeyBackup::from))
        }
    }

    /// See [`delete_backup`].
    pub async fn delete_backup(&self, user_id: &str, version: &str) -> Result<(), ApiError> {
        // E-05: same fix as `get_backup_version` — branch on i64 vs text
        // rather than silently coercing non-numeric versions to 0.
        if let Ok(version_int) = version.parse::<i64>() {
            sqlx::query!(
                r"
                DELETE FROM key_backups
                WHERE user_id = $1 AND version = $2
                ",
                user_id,
                version_int,
            )
            .execute(&*self.pool)
            .await?;
        } else {
            sqlx::query!(
                r"
                DELETE FROM key_backups
                WHERE user_id = $1 AND backup_id_text = $2
                ",
                user_id,
                version,
            )
            .execute(&*self.pool)
            .await?;
        }

        Ok(())
    }

    /// Delete **every** key-backup version for `user_id`, returning the number of
    /// backup rows removed.
    ///
    /// Used by account deactivation. Unlike [`Self::delete_backup`] (which takes a
    /// single version), this reaches all of the user's versions in one statement.
    /// `backup_keys.backup_id` has `ON DELETE CASCADE` onto `key_backups`, so the
    /// per-version key material is removed along with the versions.
    pub async fn delete_all_for_user(&self, user_id: &str) -> Result<u64, ApiError> {
        let result = sqlx::query!("DELETE FROM key_backups WHERE user_id = $1", user_id).execute(&*self.pool).await?;

        Ok(result.rows_affected())
    }
}

#[derive(Clone)]
/// The `BackupKeyStorage` type.
pub struct BackupKeyStorage {
    pool: Arc<PgPool>,
}

/// Implementation of [`BackupKeyStorage`] methods.
impl BackupKeyStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// See [`upload_backup_key`].
    pub async fn upload_backup_key(&self, params: BackupKeyInsertParams) -> Result<(), ApiError> {
        let mut tx = self.pool.begin().await?;

        sqlx::query!(
            r"
            DELETE FROM backup_keys
            WHERE backup_id IN (
                SELECT kb.backup_id
                FROM key_backups kb
                WHERE kb.user_id = $1
                  AND (kb.backup_id_text = $2 OR kb.version::text = $2)
            )
              AND room_id = $3
              AND session_id = $4
            ",
            &params.user_id,
            &params.backup_id,
            &params.room_id,
            &params.session_id,
        )
        .execute(&mut *tx)
        .await?;

        sqlx::query!(
            r"
            INSERT INTO backup_keys (
                backup_id, room_id, session_id, session_data, created_ts,
                first_message_index, forwarded_count, is_verified
            )
            SELECT kb.backup_id, $3, $4, $5, $6, $7, $8, $9
            FROM key_backups kb
            WHERE kb.user_id = $1
              AND (kb.backup_id_text = $2 OR kb.version::text = $2)
            ",
            &params.user_id,
            &params.backup_id,
            &params.room_id,
            &params.session_id,
            &params.backup_data,
            current_timestamp_millis(),
            params.first_message_index,
            params.forwarded_count,
            params.is_verified,
        )
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(())
    }

    /// See [`get_room_backup_keys`].
    pub async fn get_room_backup_keys(&self, user_id: &str, room_id: &str) -> Result<Vec<BackupKeyInfo>, ApiError> {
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
            WHERE kb.user_id = $1 AND bk.room_id = $2
            "#,
            user_id,
            room_id,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`get_room_backup_keys_by_backup_id`].
    pub async fn get_room_backup_keys_by_backup_id(
        &self,
        user_id: &str,
        backup_id: &str,
        room_id: &str,
    ) -> Result<Vec<BackupKeyInfo>, ApiError> {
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
              AND bk.room_id = $3
            "#,
            user_id,
            backup_id,
            room_id,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`get_backup_keys_by_rooms`].
    pub async fn get_backup_keys_by_rooms(
        &self,
        user_id: &str,
        backup_id: &str,
        room_ids: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<BackupKeyInfo>>, ApiError> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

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
              AND bk.room_id = ANY($3)
            "#,
            user_id,
            backup_id,
            room_ids,
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut result: std::collections::HashMap<String, Vec<BackupKeyInfo>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();

        for key in rows {
            if let Some(room_keys) = result.get_mut(&key.room_id) {
                room_keys.push(key);
            }
        }

        Ok(result)
    }

    /// See [`get_backup_key`].
    pub async fn get_backup_key(
        &self,
        user_id: &str,
        room_id: &str,
        session_id: &str,
    ) -> Result<Option<BackupKeyInfo>, ApiError> {
        let row = sqlx::query_as!(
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
            WHERE kb.user_id = $1 AND bk.room_id = $2 AND bk.session_id = $3
            "#,
            user_id,
            room_id,
            session_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_backup_key_by_backup_id`].
    pub async fn get_backup_key_by_backup_id(
        &self,
        user_id: &str,
        backup_id: &str,
        room_id: &str,
        session_id: &str,
    ) -> Result<Option<BackupKeyInfo>, ApiError> {
        let row = sqlx::query_as!(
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
              AND bk.room_id = $3
              AND bk.session_id = $4
            "#,
            user_id,
            backup_id,
            room_id,
            session_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`delete_backup_key`].
    pub async fn delete_backup_key(&self, user_id: &str, room_id: &str, session_id: &str) -> Result<(), ApiError> {
        sqlx::query!(
            r"
            DELETE FROM backup_keys bk
            USING key_backups kb
            WHERE kb.backup_id = bk.backup_id
              AND kb.user_id = $1
              AND bk.room_id = $2
              AND bk.session_id = $3
            ",
            user_id,
            room_id,
            session_id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// Spec-scoped delete: limit to the given backup version.
    pub async fn delete_session_for_version(
        &self,
        user_id: &str,
        version: &str,
        room_id: &str,
        session_id: &str,
    ) -> Result<u64, ApiError> {
        let result = sqlx::query!(
            r"
            DELETE FROM backup_keys bk
            USING key_backups kb
            WHERE kb.backup_id = bk.backup_id
              AND kb.user_id = $1
              AND (kb.backup_id_text = $2 OR kb.version::text = $2)
              AND bk.room_id = $3
              AND bk.session_id = $4
            ",
            user_id,
            version,
            room_id,
            session_id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// See [`delete_room_for_version`].
    pub async fn delete_room_for_version(&self, user_id: &str, version: &str, room_id: &str) -> Result<u64, ApiError> {
        let result = sqlx::query!(
            r"
            DELETE FROM backup_keys bk
            USING key_backups kb
            WHERE kb.backup_id = bk.backup_id
              AND kb.user_id = $1
              AND (kb.backup_id_text = $2 OR kb.version::text = $2)
              AND bk.room_id = $3
            ",
            user_id,
            version,
            room_id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// See [`delete_all_for_version`].
    pub async fn delete_all_for_version(&self, user_id: &str, version: &str) -> Result<u64, ApiError> {
        let result = sqlx::query!(
            r"
            DELETE FROM backup_keys bk
            USING key_backups kb
            WHERE kb.backup_id = bk.backup_id
              AND kb.user_id = $1
              AND (kb.backup_id_text = $2 OR kb.version::text = $2)
            ",
            user_id,
            version,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod tests;

/// DB round-trip on the **migration template** schema (D-36 / W5 口径).
///
/// Before C19b the `backup` module had **zero** DB coverage: every `test_` here
/// was a pure constructor, and the only DB exercise was
/// `tests/integration/key_backup_storage_tests_migrated.rs`, which builds its
/// own simplified `key_backups` / `backup_keys` (`version BIGINT DEFAULT 1`
/// without `NOT NULL`, nullable `first_message_index`). That is exactly the
/// D-36 anti-pattern that let **D-46** hide: the dynamic
/// `query_as::<_, KeyBackupRow>` + `FromRow` path never compared the row type
/// against the real catalog, so the nullable `version` and the
/// `COALESCE(backup_id_text, version::text)` projection looked fine.
///
/// This case runs the same storage APIs against the real v12 baseline, so any
/// schema/type/nullability mismatch surfaces on the first round trip.
#[cfg(test)]
mod db_tests;
