//! Batch / transactional writes for [`KeyRotationStorage`]（BE-04）。
//!
//! 2026-12-03 从 `service.rs` 外置：这些方法让「一次轮换」与「一次补发」只付
//! 一次往返，同时把 `service.rs` 收回体积天花板以内。放在 `service/` 子模块里，
//! 与 `tests.rs` / `db_tests.rs` 同一约定。

use super::KeyRotationStorage;
use std::collections::HashSet;
use synapse_common::current_timestamp_millis;
use synapse_common::map_database;
use synapse_common::ApiError;

impl KeyRotationStorage {
    /// BE-04: batch replacement for the per-session `record_key_share`.
    /// Writes one `megolm_key_shares` row per session id in a single statement.
    pub async fn record_key_shares(
        &self,
        room_id: &str,
        session_ids: &[String],
        recipient_user_id: &str,
        share_reason: &str,
    ) -> Result<(), ApiError> {
        if session_ids.is_empty() {
            return Ok(());
        }
        let now = current_timestamp_millis();
        sqlx::query!(
            r"
            INSERT INTO megolm_key_shares (room_id, session_id, recipient_user_id, share_reason, shared_at)
            SELECT $1, session_id, $3, $4, $5
            FROM UNNEST($2::TEXT[]) AS session_id
            ON CONFLICT (room_id, session_id, recipient_user_id)
            DO UPDATE SET share_reason = $4, shared_at = $5
            ",
            room_id,
            session_ids,
            recipient_user_id,
            share_reason,
            now,
        )
        .execute(&*self.pool)
        .await
        .map_err(map_database!("record_key_shares"))?;

        Ok(())
    }

    /// E-07 dedup helper (batch). Returns the subset of `session_ids` that already
    /// have a `(room_id, session_id, recipient_user_id)` row in `megolm_key_shares`.
    /// Used by `KeyRotationService::forward_keys_for_new_member` to suppress
    /// duplicate to-device `m.room_key` messages for the same recipient.
    pub async fn key_shares_for_recipient(
        &self,
        room_id: &str,
        recipient_user_id: &str,
        session_ids: &[String],
    ) -> Result<HashSet<String>, ApiError> {
        if session_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let rows = sqlx::query_scalar!(
            r"
            SELECT session_id
            FROM megolm_key_shares
            WHERE room_id = $1 AND recipient_user_id = $2 AND session_id = ANY($3)
            ",
            room_id,
            recipient_user_id,
            session_ids,
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(map_database!("key_shares_for_recipient"))?;

        Ok(rows.into_iter().collect())
    }

    /// BE-04: the three audit writes of one rotation — rotation log, key-share
    /// record and rotation state — are one fact. Committing them separately let a
    /// mid-way failure leave the log claiming a rotation the state table never
    /// saw, so the next sweep would rotate the same session again.
    pub async fn record_rotation(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        session_id: &str,
    ) -> Result<(), ApiError> {
        let now = current_timestamp_millis();
        let new_key_id = uuid::Uuid::new_v4().to_string();
        let mut tx = self.pool.begin().await.map_err(map_database!("record_rotation begin"))?;

        sqlx::query!(
            "INSERT INTO key_rotation_log
             (user_id, device_id, room_id, rotation_type, old_key_id, new_key_id, reason, rotated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            user_id,
            device_id,
            room_id,
            "megolm",
            None::<String>,
            &new_key_id,
            None::<String>,
            now,
        )
        .execute(&mut *tx)
        .await
        .map_err(map_database!("record_rotation log"))?;

        sqlx::query!(
            r"
            INSERT INTO megolm_key_shares (room_id, session_id, recipient_user_id, share_reason, shared_at)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (room_id, session_id, recipient_user_id)
            DO UPDATE SET share_reason = $4, shared_at = $5
            ",
            room_id,
            session_id,
            user_id,
            "rotated",
            now,
        )
        .execute(&mut *tx)
        .await
        .map_err(map_database!("record_rotation key share"))?;

        // D-43: 这里曾写 `rotation_count` / `last_rotation_ts` 两列 —— 它们在
        // `key_rotation_state`（`PRIMARY KEY (user_id, room_id)`）里**都不存在**（表里是
        // `is_rotated BOOLEAN` + `rotated_at BIGINT`），所以这条 INSERT 在真 schema 下
        // 必然 42703；`rotation_count` 全仓也没有任何读取方（写-only 死数据），
        // 故按既有列重写而不是加列。
        sqlx::query!(
            r"
            INSERT INTO key_rotation_state (user_id, room_id, is_rotated, rotated_at)
            VALUES ($1, $2, TRUE, $3)
            ON CONFLICT (user_id, room_id) DO UPDATE SET
                is_rotated = TRUE,
                rotated_at = EXCLUDED.rotated_at
            ",
            user_id,
            room_id,
            now,
        )
        .execute(&mut *tx)
        .await
        .map_err(map_database!("record_rotation state"))?;

        tx.commit().await.map_err(map_database!("record_rotation commit"))?;

        Ok(())
    }
}
