use super::*;

impl BurnAfterReadStorage {
    /// See [`log_burned_event`].
    pub async fn log_burned_event(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        burned_ts: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            INSERT INTO burn_after_read_log (user_id, room_id, event_id, burned_ts)
            VALUES ($1, $2, $3, $4)
            ",
            user_id,
            room_id,
            event_id,
            burned_ts,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`log_burned_event_batch`].
    pub async fn log_burned_event_batch(&self, entries: &[(String, String, String, i64)]) -> Result<(), sqlx::Error> {
        if entries.is_empty() {
            return Ok(());
        }
        // Build (user_id, room_id, event_id, burned_ts) tuples for UNNEST.
        // 宏的 `ty_match` 对数组参数要求元素类型是 `String`（R5：不要 `Vec<&str>`）。
        let user_ids: Vec<String> = entries.iter().map(|e| e.0.clone()).collect();
        let room_ids: Vec<String> = entries.iter().map(|e| e.1.clone()).collect();
        let event_ids: Vec<String> = entries.iter().map(|e| e.2.clone()).collect();
        let burned_ts: Vec<i64> = entries.iter().map(|e| e.3).collect();
        sqlx::query!(
            r"
            INSERT INTO burn_after_read_log (user_id, room_id, event_id, burned_ts)
            SELECT u, r, e, t
            FROM UNNEST($1::text[], $2::text[], $3::text[], $4::bigint[]) AS x(u, r, e, t)
            ON CONFLICT (user_id, event_id) DO NOTHING
            ",
            &user_ids,
            &room_ids,
            &event_ids,
            &burned_ts,
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }
}
