//! `key_rotation_pending` 的定期回收（P2-2）。
//!
//! 该表只被 `mark_key_rotation_needed` 置位、此前从没有任何清除路径，长期部署会永久累积，
//! 而且每次 sync 都把这批房间当作「需要轮换」下发给客户端。保留期与
//! [`KEY_ROTATION_PENDING_TTL_MS`] 一致，由 `src/server/mod.rs` 的 pruning 循环调用。

use super::service::KeyRotationStorage;
use synapse_common::current_timestamp_millis;
use synapse_common::map_database;
use synapse_common::ApiError;

/// `key_rotation_pending` 提示的有效期（毫秒）：超过后不再下发，并由回收任务删除。
const KEY_ROTATION_PENDING_TTL_MS: i64 = 7 * 24 * 3600 * 1000;

/// Implementation of [`KeyRotationStorage`] 的维护方法。
impl KeyRotationStorage {
    /// 该用户**仍需轮换**的房间：仍在保留期内，且该用户在该房间尚未完成轮换。
    ///
    /// `key_rotation_pending` 只被置位、从不清除，不过滤的话客户端每次 sync 都会被要求
    /// 轮换同一批房间（P2-2）。
    pub async fn get_rooms_needing_key_rotation(&self, user_id: &str) -> Result<Vec<String>, ApiError> {
        let rows = sqlx::query_scalar!(
            r"
            SELECT DISTINCT krp.room_id
            FROM key_rotation_pending krp
            INNER JOIN room_memberships rm ON krp.room_id = rm.room_id
            WHERE rm.user_id = $1
              AND rm.membership = 'join'
              AND krp.created_ts >= $2
              AND NOT EXISTS (
                  SELECT 1 FROM key_rotation_state krs
                  WHERE krs.room_id = krp.room_id
                    AND krs.user_id = $1
                    AND krs.is_rotated = TRUE
              )
            ",
            user_id,
            current_timestamp_millis() - KEY_ROTATION_PENDING_TTL_MS,
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(map_database!("get_rooms_needing_key_rotation"))?;

        Ok(rows)
    }

    /// 删除超过保留期的「需要轮换」提示，返回删除行数。
    pub async fn prune_expired_pending(&self) -> Result<u64, ApiError> {
        let cutoff_ts = current_timestamp_millis() - KEY_ROTATION_PENDING_TTL_MS;
        let result = sqlx::query!(
            r"
            DELETE FROM key_rotation_pending WHERE created_ts < $1
            ",
            cutoff_ts,
        )
        .execute(&*self.pool)
        .await
        .map_err(map_database!("prune_expired_pending"))?;

        Ok(result.rows_affected())
    }
}
