use super::*;
use synapse_common::current_timestamp_millis;

impl SlidingSyncStorage {
    /// See [`save_list`].
    // reason: `save_list` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    pub async fn save_list(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
        sort: &[String],
        filters: Option<&SlidingSyncFilters>,
        room_subscription: Option<&serde_json::Value>,
        ranges: &[(u32, u32)],
    ) -> Result<SlidingSyncList, sqlx::Error> {
        let now = current_timestamp_millis();
        let sort_json = serde_json::to_value(sort).unwrap_or(serde_json::json!([]));
        let filters_json =
            filters.map(|f| serde_json::to_value(f).unwrap_or(serde_json::json!({}))).unwrap_or(serde_json::json!({}));
        let ranges_json = serde_json::to_value(ranges).unwrap_or(serde_json::json!([]));

        sqlx::query_as!(
            SlidingSyncList,
            r#"
            INSERT INTO sliding_sync_lists
                (user_id, device_id, conn_id, list_key, sort, filters, room_subscription, ranges, created_ts, updated_ts)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
            ON CONFLICT (user_id, device_id, COALESCE(conn_id, ''), list_key) DO UPDATE SET
                sort = EXCLUDED.sort,
                filters = EXCLUDED.filters,
                room_subscription = EXCLUDED.room_subscription,
                ranges = EXCLUDED.ranges,
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, user_id, device_id, conn_id, list_key, sort AS "sort!", filters, room_subscription, ranges, created_ts, updated_ts
            "#,
            user_id,
            device_id,
            conn_id,
            list_key,
            &sort_json,
            &filters_json,
            room_subscription,
            &ranges_json,
            now
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`get_lists`].
    pub async fn get_lists(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<Vec<SlidingSyncList>, sqlx::Error> {
        sqlx::query_as!(
            SlidingSyncList,
            r#"
            SELECT id, user_id, device_id, conn_id, list_key, sort AS "sort!", filters, room_subscription, ranges, created_ts, updated_ts FROM sliding_sync_lists
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL))
            ORDER BY created_ts ASC, id ASC
            "#,
            user_id,
            device_id,
            conn_id
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`delete_list`].
    pub async fn delete_list(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            DELETE FROM sliding_sync_lists
            WHERE user_id = $1 AND device_id = $2 AND (conn_id = $3 OR ($3 IS NULL AND conn_id IS NULL)) AND list_key = $4
            ",
            user_id,
            device_id,
            conn_id,
            list_key
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }
}
