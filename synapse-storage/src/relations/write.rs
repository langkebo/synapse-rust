use super::*;

impl RelationsStorage {
    /// See [`create_relation`].
    pub async fn create_relation(&self, params: CreateRelationParams) -> Result<EventRelation, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            EventRelation,
            r#"
            INSERT INTO event_relations (
                room_id, event_id, relates_to_event_id, relation_type,
                sender, origin_server_ts, content, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ON CONFLICT (event_id, relation_type, sender) DO UPDATE SET
                content = EXCLUDED.content,
                origin_server_ts = EXCLUDED.origin_server_ts,
                is_redacted = FALSE
            RETURNING id, room_id, event_id, relates_to_event_id, relation_type,
                      sender, origin_server_ts, content, is_redacted, created_ts
            "#,
            &params.room_id,
            &params.event_id,
            &params.relates_to_event_id,
            &params.relation_type,
            &params.sender,
            params.origin_server_ts,
            &params.content,
            now,
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// Transactional variant — executes within a caller-supplied transaction.
    /// Used by `send_message` (DB-03-a) to keep event + relation writes atomic.
    pub async fn create_relation_in_tx(
        &self,
        params: CreateRelationParams,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<EventRelation, sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            EventRelation,
            r#"
            INSERT INTO event_relations (
                room_id, event_id, relates_to_event_id, relation_type,
                sender, origin_server_ts, content, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ON CONFLICT (event_id, relation_type, sender) DO UPDATE SET
                content = EXCLUDED.content,
                origin_server_ts = EXCLUDED.origin_server_ts,
                is_redacted = FALSE
            RETURNING id, room_id, event_id, relates_to_event_id, relation_type,
                      sender, origin_server_ts, content, is_redacted, created_ts
            "#,
            &params.room_id,
            &params.event_id,
            &params.relates_to_event_id,
            &params.relation_type,
            &params.sender,
            params.origin_server_ts,
            &params.content,
            now,
        )
        .fetch_one(&mut **tx)
        .await
    }
    /// See [`redact_relation`].
    pub async fn redact_relation(&self, room_id: &str, event_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            UPDATE event_relations
            SET is_redacted = TRUE, content = '{}'
            WHERE room_id = $1 AND event_id = $2
            "#,
            room_id,
            event_id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`delete_relation`].
    pub async fn delete_relation(&self, room_id: &str, event_id: &str, sender: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            DELETE FROM event_relations
            WHERE room_id = $1 AND event_id = $2 AND sender = $3
            "#,
            room_id,
            event_id,
            sender,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }
}
