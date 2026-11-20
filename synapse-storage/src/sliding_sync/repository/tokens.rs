use super::*;
use synapse_common::current_timestamp_millis;

impl SlidingSyncStorage {
    /// See [`create_or_update_token`].
    ///
    /// B9: 每轮同步插入**新行**（唯一键在 `token` 上），并在同事务内把该连接的位点
    /// 裁剪到最近 [`Self::RESUME_TOKEN_WINDOW`] 个——对齐上游 Synapse
    /// `SlidingSyncConnectionStore` 的有界 token 列表：窗口内的旧 pos 仍可续传，
    /// 只有 truly unknown（或已过期）才回 `M_UNKNOWN_POS`。
    pub async fn create_or_update_token(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        event_stream_pos: i64,
    ) -> Result<SlidingSyncToken, sqlx::Error> {
        let now = current_timestamp_millis();
        let expires_at = now + 7 * 24 * 3600 * 1000;

        let token = uuid::Uuid::new_v4().simple().to_string();

        let mut tx = self.pool.begin().await?;

        // S14: event_stream_pos 记录本轮同步开始时的事件流水快照，
        // 下一轮增量同步据此过滤 timeline（只下发更新的）。
        let issued = sqlx::query_as!(
            SlidingSyncToken,
            r"
            INSERT INTO sliding_sync_tokens (user_id, device_id, token, conn_id, pos, created_ts, expires_at, event_stream_pos)
            VALUES ($1, $2, $3, $4, nextval('sliding_sync_pos_seq'), $5, $6, $7)
            RETURNING id, user_id, device_id, conn_id, token, pos, created_ts, expires_at, event_stream_pos
            ",
            user_id,
            device_id,
            &token,
            conn_id,
            now,
            expires_at,
            event_stream_pos
        )
        .fetch_one(&mut *tx)
        .await?;

        // B9: 只保留该连接最近的 N 个位点（`pos` 来自序列，天然唯一）。
        sqlx::query!(
            r"
            DELETE FROM sliding_sync_tokens
            WHERE user_id = $1 AND device_id = $2 AND conn_id IS NOT DISTINCT FROM $3
              AND pos NOT IN (
                  SELECT pos FROM sliding_sync_tokens
                  WHERE user_id = $1 AND device_id = $2 AND conn_id IS NOT DISTINCT FROM $3
                  ORDER BY pos DESC
                  LIMIT $4
              )
            ",
            user_id,
            device_id,
            conn_id,
            Self::RESUME_TOKEN_WINDOW
        )
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(issued)
    }

    /// See [`get_token`].
    pub async fn get_token(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<Option<SlidingSyncToken>, sqlx::Error> {
        sqlx::query_as!(
            SlidingSyncToken,
            r"
            SELECT id, user_id, device_id, conn_id, token, pos, created_ts, expires_at, event_stream_pos FROM sliding_sync_tokens
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
            ORDER BY pos DESC
            LIMIT 1
            ",
            user_id,
            device_id,
            conn_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`resolve_pos`].
    ///
    /// B9: 接受**已消费**的位点——只要它落在这条连接最近
    /// [`Self::RESUME_TOKEN_WINDOW`] 个已签发位点内。返回命中的 token 行（含 `pos`
    /// 与 `event_stream_pos`）：调用方必须用**该行**的 `event_stream_pos` 截 timeline，
    /// 而不是最新 token 的水位线，否则两者之间的 timeline 事件会被永久跳过。
    /// `None` 表示未知、已淘汰或已过期，调用方回 `M_UNKNOWN_POS`。
    pub async fn resolve_pos(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        pos: &str,
    ) -> Result<Option<SlidingSyncToken>, sqlx::Error> {
        let Ok(pos) = pos.parse::<i64>() else {
            return Ok(None);
        };
        let now = current_timestamp_millis();

        sqlx::query_as!(
            SlidingSyncToken,
            r"
            SELECT id, user_id, device_id, conn_id, token, pos, created_ts, expires_at, event_stream_pos
            FROM sliding_sync_tokens
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
              AND pos = $4
              AND (expires_at IS NULL OR expires_at > $5)
            ORDER BY pos DESC
            LIMIT 1
            ",
            user_id,
            device_id,
            conn_id,
            pos,
            now
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`cleanup_expired_tokens`].
    pub async fn cleanup_expired_tokens(&self) -> Result<u64, sqlx::Error> {
        let now = current_timestamp_millis();

        let result = sqlx::query!(
            r"
            DELETE FROM sliding_sync_tokens
            WHERE expires_at IS NOT NULL AND expires_at < $1
            ",
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }
}
