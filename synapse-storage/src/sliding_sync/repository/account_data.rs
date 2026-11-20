use super::*;

impl SlidingSyncStorage {
    /// See [`get_global_account_data`].
    pub async fn get_global_account_data(&self, user_id: &str) -> Result<serde_json::Value, sqlx::Error> {
        let rows = sqlx::query!(
            r"
            SELECT data_type, content
            FROM account_data
            WHERE user_id = $1
            ",
            user_id
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut map = serde_json::Map::new();
        for row in rows {
            map.insert(row.data_type, row.content);
        }
        Ok(serde_json::Value::Object(map))
    }

    /// See [`get_room_account_data`].
    pub async fn get_room_account_data(
        &self,
        user_id: &str,
        room_ids: &[String],
    ) -> Result<serde_json::Value, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(serde_json::json!({}));
        }

        let rows = sqlx::query!(
            r"
            SELECT room_id, data_type, data
            FROM room_account_data
            WHERE user_id = $1 AND room_id = ANY($2::text[])
            ",
            user_id,
            room_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut rooms_map: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        for row in rows {
            let room_id: String = row.room_id;
            let data_type: String = row.data_type;
            let data: serde_json::Value = row.data;

            let entry = rooms_map.entry(room_id).or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            if let Some(obj) = entry.as_object_mut() {
                obj.insert(data_type, data);
            }
        }

        Ok(serde_json::Value::Object(rooms_map))
    }

    /// See [`get_receipts_for_rooms`].
    #[allow(
        clippy::expect_used,
        reason = "or_insert_with always inserts a Value::Object, so as_object_mut cannot return None"
    )]
    pub async fn get_receipts_for_rooms(&self, room_ids: &[String]) -> Result<serde_json::Value, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(serde_json::json!({}));
        }

        // `event_receipts.data` is nullable in the catalog while the old `Row::get`
        // decode assumed non-NULL, so the explicit `!` keeps that assumption.
        let rows = sqlx::query!(
            r#"
            SELECT room_id, event_id, user_id, receipt_type, ts, data AS "data!"
            FROM event_receipts
            WHERE room_id = ANY($1::text[])
            "#,
            room_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut rooms_map: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
        for row in rows {
            let room_id: String = row.room_id;
            let event_id: String = row.event_id;
            let user_id: String = row.user_id;
            let receipt_type: String = row.receipt_type;
            let ts: i64 = row.ts;
            let data: serde_json::Value = row.data;

            let room_obj = rooms_map
                .entry(room_id)
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
                .as_object_mut()
                .expect("or_insert_with always inserts Value::Object");

            let receipt_type_obj = room_obj
                .entry(receipt_type)
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
                .as_object_mut()
                .expect("or_insert_with always inserts Value::Object");

            let event_obj = receipt_type_obj
                .entry(event_id)
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
                .as_object_mut()
                .expect("or_insert_with always inserts Value::Object");

            event_obj.insert(
                user_id,
                serde_json::json!({
                    "ts": ts,
                    "data": data
                }),
            );
        }

        Ok(serde_json::Value::Object(rooms_map))
    }
}
