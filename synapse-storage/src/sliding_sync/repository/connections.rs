use super::*;

impl SlidingSyncStorage {
    /// See [`delete_connection_data`].
    pub async fn delete_connection_data(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        // C-1: 三条 DELETE 必须在同一事务中，否则部分失败会留下
        // "token 已删（被判 initial）但 lists 残留（陈旧 range）"的不一致状态
        let mut tx = self.pool.begin().await?;

        sqlx::query!(
            r#"
            DELETE FROM sliding_sync_tokens
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
            "#,
            user_id,
            device_id,
            conn_id
        )
        .execute(&mut *tx)
        .await?;

        sqlx::query!(
            r#"
            DELETE FROM sliding_sync_lists
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
            "#,
            user_id,
            device_id,
            conn_id
        )
        .execute(&mut *tx)
        .await?;

        sqlx::query!(
            r#"
            DELETE FROM sliding_sync_rooms
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
            "#,
            user_id,
            device_id,
            conn_id
        )
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(())
    }
}
