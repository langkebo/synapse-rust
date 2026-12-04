use super::*;
use synapse_common::current_timestamp_millis;

impl BurnAfterReadStorage {
    /// See [`get_settings`].
    pub async fn get_settings(&self, user_id: &str, room_id: &str) -> Result<Option<BurnSettingsRow>, sqlx::Error> {
        sqlx::query_as!(
            BurnSettingsRow,
            r"
            SELECT user_id, room_id, is_enabled, burn_after_ms, created_ts, updated_ts
            FROM burn_after_read_settings
            WHERE user_id = $1 AND room_id = $2
            ",
            user_id,
            room_id,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// Room-level effective burn settings (D17): the most recently written row
    /// for the room, regardless of which member wrote it.
    ///
    /// `burn_after_read_settings` keeps one row per `(user_id, room_id)` for
    /// history, but the policy itself is room-wide. Picking the newest row
    /// makes the last write the room's current state, so a member who never
    /// toggled the switch still observes (and can act on) it.
    pub async fn get_room_settings(&self, room_id: &str) -> Result<Option<BurnSettingsRow>, sqlx::Error> {
        sqlx::query_as!(
            BurnSettingsRow,
            r"
            SELECT user_id, room_id, is_enabled, burn_after_ms, created_ts, updated_ts
            FROM burn_after_read_settings
            WHERE room_id = $1
            ORDER BY COALESCE(updated_ts, created_ts) DESC, user_id ASC
            LIMIT 1
            ",
            room_id,
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`set_settings`].
    pub async fn set_settings(
        &self,
        user_id: &str,
        room_id: &str,
        is_enabled: bool,
        burn_after_ms: i64,
    ) -> Result<BurnSettingsRow, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            BurnSettingsRow,
            r"
            INSERT INTO burn_after_read_settings (user_id, room_id, is_enabled, burn_after_ms, created_ts, updated_ts)
            VALUES ($1, $2, $3, $4, $5, $5)
            ON CONFLICT (user_id, room_id) DO UPDATE SET
                is_enabled = EXCLUDED.is_enabled,
                burn_after_ms = EXCLUDED.burn_after_ms,
                updated_ts = EXCLUDED.updated_ts
            RETURNING user_id, room_id, is_enabled, burn_after_ms, created_ts, updated_ts
            ",
            user_id,
            room_id,
            is_enabled,
            burn_after_ms,
            now,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_user_stats`].
    pub async fn get_user_stats(&self, user_id: &str) -> Result<BurnStatsRow, sqlx::Error> {
        // 三个聚合都是"无关系来源的表达式"（子查询 + COALESCE）⇒ 宏一律推可空，而
        // `BurnStatsRow` 的字段是非 `Option` 的 `i64`。按 R4 断言非空：**`COALESCE(…, 0)`
        // 本身就是"谁保证非空"的答案**（最坏情况返回 0，不可能是 NULL）。
        //
        // B8（D17 房间级视图）：焚毁开关是**房间级**的，`get_room_settings` 取该房间
        // 最新一行（任意成员写的）。若这里按 caller 自己的行计数，同一房间内多位成员
        // 各写一行就会把 `rooms_enabled` 放大。这里先按房间归约到最新一行再计数，
        // 与房间级视图保持同一口径。
        //
        // B32：`total_pending` 只统计仍可推进的行。dead-letter 行是等待人工补偿的
        // 终态，计入「待焚毁」会让用户看到一个永远不会减少的数字。
        let row = sqlx::query_as!(
            BurnStatsRow,
            r#"
            SELECT
                COALESCE((SELECT COUNT(*) FROM burn_after_read_log WHERE user_id = $1), 0) AS "total_burned!",
                COALESCE((SELECT COUNT(*) FROM burn_after_read_pending WHERE user_id = $1 AND is_processed = FALSE AND is_dead_letter = FALSE), 0) AS "total_pending!",
                COALESCE((
                    SELECT COUNT(*)
                    FROM (
                        SELECT DISTINCT ON (room_id) room_id, is_enabled
                        FROM burn_after_read_settings
                        WHERE user_id = $1
                        ORDER BY room_id, updated_ts DESC NULLS LAST, created_ts DESC
                    ) latest
                    WHERE latest.is_enabled = TRUE
                ), 0) AS "rooms_enabled!"
            "#,
            user_id,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_user_default`].
    pub async fn get_user_default(&self, user_id: &str) -> Result<Option<BurnUserDefaultsRow>, sqlx::Error> {
        let row = sqlx::query_as!(
            BurnUserDefaultsRow,
            r"
            SELECT user_id, default_burn_ms, created_ts, updated_ts
            FROM burn_after_read_user_defaults
            WHERE user_id = $1
            ",
            user_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`set_user_default`].
    pub async fn set_user_default(&self, user_id: &str, default_burn_ms: i64) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"
            INSERT INTO burn_after_read_user_defaults (user_id, default_burn_ms, created_ts, updated_ts)
            VALUES ($1, $2, $3, $3)
            ON CONFLICT (user_id) DO UPDATE SET
                default_burn_ms = EXCLUDED.default_burn_ms,
                updated_ts = EXCLUDED.updated_ts
            ",
            user_id,
            default_burn_ms,
            now,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }
}
