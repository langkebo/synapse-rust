use super::*;

// ── Trait delegation ────────────────────────────────────────────────────

#[async_trait]
impl RelationsStoreApi for RelationsStorage {
    async fn create_relation(&self, params: CreateRelationParams) -> Result<EventRelation, sqlx::Error> {
        self.create_relation(params).await
    }

    async fn create_relation_in_tx(
        &self,
        params: CreateRelationParams,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<EventRelation, sqlx::Error> {
        self.create_relation_in_tx(params, tx).await
    }

    async fn get_relation(&self, room_id: &str, event_id: &str) -> Result<Option<EventRelation>, sqlx::Error> {
        self.get_relation(room_id, event_id).await
    }

    async fn get_relations(&self, params: RelationQueryParams) -> Result<Vec<OrderedEventRelation>, sqlx::Error> {
        self.get_relations(params).await
    }

    async fn count_relations(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        relation_type: Option<&str>,
        event_type: Option<&str>,
    ) -> Result<i64, sqlx::Error> {
        self.count_relations(room_id, relates_to_event_id, relation_type, event_type).await
    }

    async fn get_replacement(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        sender: &str,
    ) -> Result<Option<EventRelation>, sqlx::Error> {
        self.get_replacement(room_id, relates_to_event_id, sender).await
    }

    async fn aggregate_annotations(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        visible_from_ts: i64,
        limit: i64,
    ) -> Result<Vec<AggregationResult>, sqlx::Error> {
        self.aggregate_annotations(room_id, relates_to_event_id, visible_from_ts, limit).await
    }

    async fn redact_relation(&self, room_id: &str, event_id: &str) -> Result<(), sqlx::Error> {
        self.redact_relation(room_id, event_id).await
    }

    async fn relation_exists(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        relation_type: &str,
        sender: &str,
    ) -> Result<bool, sqlx::Error> {
        self.relation_exists(room_id, relates_to_event_id, relation_type, sender).await
    }

    async fn annotation_exists(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        sender: &str,
        key: &str,
    ) -> Result<bool, sqlx::Error> {
        self.annotation_exists(room_id, relates_to_event_id, sender, key).await
    }
}
