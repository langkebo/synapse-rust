use super::*;
use synapse_common::current_timestamp_millis;

impl RoomSummaryStorage {
    /// See [`set_state`].
    pub async fn set_state(
        &self,
        room_id: &str,
        event_type: &str,
        state_key: &str,
        event_id: Option<&str>,
        content: serde_json::Value,
    ) -> Result<RoomSummaryState, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            RoomSummaryState,
            r"
            INSERT INTO room_summary_state (room_id, event_type, state_key, event_id, content, updated_ts)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (room_id, event_type, state_key) DO UPDATE SET
                event_id = EXCLUDED.event_id,
                content = EXCLUDED.content,
                updated_ts = EXCLUDED.updated_ts
            RETURNING id, room_id, event_type, state_key, event_id, content, updated_ts
            ",
            room_id,
            event_type,
            state_key,
            event_id,
            &content,
            now
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// Batch upsert for room summary state events, avoiding N+1 round trips when
    /// syncing many state events for a room.
    pub async fn set_states_batch(&self, room_id: &str, entries: &[RoomSummaryStateEntry]) -> Result<u64, sqlx::Error> {
        if entries.is_empty() {
            return Ok(0);
        }

        let now = current_timestamp_millis();
        let event_types: Vec<String> = entries.iter().map(|e| e.event_type.clone()).collect();
        let state_keys: Vec<String> = entries.iter().map(|e| e.state_key.clone()).collect();
        let event_ids: Vec<Option<String>> = entries.iter().map(|e| e.event_id.clone()).collect();
        let contents: Vec<serde_json::Value> = entries.iter().map(|e| e.content.clone()).collect();

        // NOTE(C9): intentionally dynamic, same sqlx limitation as `add_members_batch` above:
        // `event_ids` is `Vec<Option<String>>` and sqlx-postgres registers no `Vec<Option<T>>`
        // param mapping, so `query!` rejects it with E0308. Tightening direction:
        // `jsonb_to_recordset($3)` single-argument form.
        let result = sqlx::query(
            r"
            INSERT INTO room_summary_state (room_id, event_type, state_key, event_id, content, updated_ts)
            SELECT $1, et, sk, ei, co, $2
            FROM UNNEST($3::TEXT[], $4::TEXT[], $5::TEXT[], $6::JSONB[])
            AS t(et, sk, ei, co)
            ON CONFLICT (room_id, event_type, state_key) DO UPDATE SET
                event_id = EXCLUDED.event_id,
                content = EXCLUDED.content,
                updated_ts = EXCLUDED.updated_ts
            ",
        )
        .bind(room_id)
        .bind(now)
        .bind(&event_types)
        .bind(&state_keys)
        .bind(&event_ids)
        .bind(&contents)
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    /// See [`get_state`].
    pub async fn get_state(
        &self,
        room_id: &str,
        event_type: &str,
        state_key: &str,
    ) -> Result<Option<RoomSummaryState>, sqlx::Error> {
        let row = sqlx::query_as!(
            RoomSummaryState,
            r"SELECT id, room_id, event_type, state_key, event_id, content, updated_ts FROM room_summary_state WHERE room_id = $1 AND event_type = $2 AND state_key = $3",
            room_id,
            event_type,
            state_key
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_all_state`].
    pub async fn get_all_state(&self, room_id: &str) -> Result<Vec<RoomSummaryState>, sqlx::Error> {
        let rows = sqlx::query_as!(
            RoomSummaryState,
            r"SELECT id, room_id, event_type, state_key, event_id, content, updated_ts FROM room_summary_state WHERE room_id = $1",
            room_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }
}
