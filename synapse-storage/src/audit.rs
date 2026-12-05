use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};
use std::sync::Arc;

/// The `AuditEventCursor` struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEventCursor {
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `event_id` field.
    pub event_id: String,
}

/// See [`encode_audit_event_cursor`].
pub fn encode_audit_event_cursor(cursor: &AuditEventCursor) -> String {
    format!("{}|{}", cursor.created_ts, cursor.event_id)
}

/// See [`decode_audit_event_cursor`].
pub fn decode_audit_event_cursor(cursor: Option<&str>) -> Option<AuditEventCursor> {
    let cursor = cursor?;
    let (created_ts, event_id) = cursor.split_once('|')?;
    let created_ts = created_ts.parse::<i64>().ok()?;
    if event_id.is_empty() {
        return None;
    }
    Some(AuditEventCursor { created_ts, event_id: event_id.to_string() })
}

/// The `AuditEvent` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct AuditEvent {
    /// The `event_id` field.
    pub event_id: String,
    /// The `actor_id` field.
    pub actor_id: String,
    /// The `action` field.
    pub action: String,
    /// The `resource_type` field.
    pub resource_type: String,
    /// The `resource_id` field.
    pub resource_id: String,
    /// The `result` field.
    pub result: String,
    /// The `request_id` field.
    pub request_id: String,
    /// The `details` field.
    pub details: Value,
    /// The `created_ts` field.
    pub created_ts: i64,
}

/// The `CreateAuditEventRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateAuditEventRequest {
    /// The `actor_id` field.
    pub actor_id: String,
    /// The `action` field.
    pub action: String,
    /// The `resource_type` field.
    pub resource_type: String,
    /// The `resource_id` field.
    pub resource_id: String,
    /// The `result` field.
    pub result: String,
    /// The `request_id` field.
    pub request_id: String,
    /// The `details` field.
    pub details: Option<Value>,
}

/// The `AuditEventFilters` struct.
#[derive(Debug, Clone, Default)]
pub struct AuditEventFilters {
    /// The `actor_id` field.
    pub actor_id: Option<String>,
    /// The `action` field.
    pub action: Option<String>,
    /// The `resource_type` field.
    pub resource_type: Option<String>,
    /// The `resource_id` field.
    pub resource_id: Option<String>,
    /// The `result` field.
    pub result: Option<String>,
    /// The `limit` field.
    pub limit: i64,
    /// The `from` field.
    pub from: Option<AuditEventCursor>,
}

/// The `AuditEventStorage` struct.
#[derive(Clone)]
pub struct AuditEventStorage {
    pool: Arc<PgPool>,
}

/// The `AuditEventStoreApi` trait.
#[async_trait]
pub trait AuditEventStoreApi: Send + Sync {
    /// See [`create_event`].
    async fn create_event(
        &self,
        event_id: &str,
        created_ts: i64,
        request: &CreateAuditEventRequest,
    ) -> Result<AuditEvent, sqlx::Error>;

    /// See [`get_event`].
    async fn get_event(&self, event_id: &str) -> Result<Option<AuditEvent>, sqlx::Error>;

    /// See [`list_events`].
    async fn list_events(
        &self,
        filters: &AuditEventFilters,
    ) -> Result<(Vec<AuditEvent>, i64, Option<String>), sqlx::Error>;

    /// See [`delete_events_before`].
    async fn delete_events_before(&self, cutoff_ts: i64) -> Result<u64, sqlx::Error>;
}

impl AuditEventStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// See [`create_event`].
    pub async fn create_event(
        &self,
        event_id: &str,
        created_ts: i64,
        request: &CreateAuditEventRequest,
    ) -> Result<AuditEvent, sqlx::Error> {
        insert_audit_event(&*self.pool, event_id, created_ts, request).await
    }

    /// See [`get_event`].
    pub async fn get_event(&self, event_id: &str) -> Result<Option<AuditEvent>, sqlx::Error> {
        sqlx::query_as!(
            AuditEvent,
            r#"
            SELECT event_id, actor_id, action, resource_type, resource_id, result, request_id, details, created_ts
            FROM audit_events
            WHERE event_id = $1
            "#,
            event_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`list_events`].
    pub async fn list_events(
        &self,
        filters: &AuditEventFilters,
    ) -> Result<(Vec<AuditEvent>, i64, Option<String>), sqlx::Error> {
        let actor_id = filters.actor_id.clone();
        let action = filters.action.clone();
        let resource_type = filters.resource_type.clone();
        let resource_id = filters.resource_id.clone();
        let result = filters.result.clone();

        let mut count_query = QueryBuilder::<Postgres>::new("SELECT COUNT(*)::BIGINT FROM audit_events WHERE 1=1");
        if let Some(ref v) = actor_id {
            count_query.push(" AND actor_id = ");
            count_query.push_bind(v.clone());
        }
        if let Some(ref v) = action {
            count_query.push(" AND action = ");
            count_query.push_bind(v.clone());
        }
        if let Some(ref v) = resource_type {
            count_query.push(" AND resource_type = ");
            count_query.push_bind(v.clone());
        }
        if let Some(ref v) = resource_id {
            count_query.push(" AND resource_id = ");
            count_query.push_bind(v.clone());
        }
        if let Some(ref v) = result {
            count_query.push(" AND result = ");
            count_query.push_bind(v.clone());
        }
        let total = count_query.build_query_scalar::<i64>().fetch_one(&*self.pool).await?;

        let mut query = QueryBuilder::<Postgres>::new(
            "SELECT event_id, actor_id, action, resource_type, resource_id, result, request_id, details, created_ts FROM audit_events WHERE 1=1",
        );
        if let Some(ref v) = actor_id {
            query.push(" AND actor_id = ");
            query.push_bind(v.clone());
        }
        if let Some(ref v) = action {
            query.push(" AND action = ");
            query.push_bind(v.clone());
        }
        if let Some(ref v) = resource_type {
            query.push(" AND resource_type = ");
            query.push_bind(v.clone());
        }
        if let Some(ref v) = resource_id {
            query.push(" AND resource_id = ");
            query.push_bind(v.clone());
        }
        if let Some(ref v) = result {
            query.push(" AND result = ");
            query.push_bind(v.clone());
        }
        if let Some(ref cursor) = filters.from {
            query.push(" AND (created_ts, event_id) < (");
            query.push_bind(cursor.created_ts);
            query.push(", ");
            query.push_bind(cursor.event_id.clone());
            query.push(")");
        }
        query.push(" ORDER BY created_ts DESC, event_id DESC LIMIT ");
        query.push_bind(filters.limit + 1);

        let events = query.build_query_as::<AuditEvent>().fetch_all(&*self.pool).await?;

        // P5-fix: anchor the cursor to the LAST RETURNED row, not `get(limit)`.
        // The query fetches `LIMIT limit + 1` to detect a further page, and the
        // continue predicate is the strict `... < cursor`. Using the (limit+1)-th
        // row — which was never returned — made the next page skip it entirely
        // (5 rows with limit=2 yielded pages of 2 + 2 + 0). See P5 report §3.5.
        let next_batch = if events.len() > filters.limit as usize {
            events.get(filters.limit.saturating_sub(1) as usize).map(|event| {
                encode_audit_event_cursor(&AuditEventCursor {
                    created_ts: event.created_ts,
                    event_id: event.event_id.clone(),
                })
            })
        } else {
            None
        };

        let events = events.into_iter().take(filters.limit as usize).collect();

        Ok((events, total, next_batch))
    }

    /// See [`delete_events_before`].
    pub async fn delete_events_before(&self, cutoff_ts: i64) -> Result<u64, sqlx::Error> {
        // Wrap in a transaction so that set_config (is_local=true) applies to
        // the DELETE statement and bypasses the append-only trigger guard.
        let mut tx = self.pool.begin().await?;
        // 单列 SELECT 的 `query!` 只生成 `Map`、没有 `.execute()`（R6 ①）⇒ 用
        // `query_scalar!` + `fetch_one`。`set_config(...)` 是无关系来源的函数调用，
        // 宏按可空推断（R6 ③），而返回值本就要丢弃 ⇒ `let _ =` 明确忽略。
        let _ = sqlx::query_scalar!("SELECT set_config('synapse.allow_audit_delete', 'true', true)")
            .fetch_one(&mut *tx)
            .await?;
        let result =
            sqlx::query!("DELETE FROM audit_events WHERE created_ts < $1", cutoff_ts).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(result.rows_affected())
    }
}

#[async_trait]
impl AuditEventStoreApi for AuditEventStorage {
    async fn create_event(
        &self,
        event_id: &str,
        created_ts: i64,
        request: &CreateAuditEventRequest,
    ) -> Result<AuditEvent, sqlx::Error> {
        self.create_event(event_id, created_ts, request).await
    }

    async fn get_event(&self, event_id: &str) -> Result<Option<AuditEvent>, sqlx::Error> {
        self.get_event(event_id).await
    }

    async fn list_events(
        &self,
        filters: &AuditEventFilters,
    ) -> Result<(Vec<AuditEvent>, i64, Option<String>), sqlx::Error> {
        self.list_events(filters).await
    }

    async fn delete_events_before(&self, cutoff_ts: i64) -> Result<u64, sqlx::Error> {
        self.delete_events_before(cutoff_ts).await
    }
}

pub(crate) async fn insert_audit_event<'e, E>(
    executor: E,
    event_id: &str,
    created_ts: i64,
    request: &CreateAuditEventRequest,
) -> Result<AuditEvent, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query_as!(
        AuditEvent,
        r#"
        INSERT INTO audit_events (
            event_id,
            actor_id,
            action,
            resource_type,
            resource_id,
            result,
            request_id,
            details,
            created_ts
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        RETURNING event_id, actor_id, action, resource_type, resource_id, result, request_id, details, created_ts
        "#,
        event_id,
        &request.actor_id,
        &request.action,
        &request.resource_type,
        &request.resource_id,
        &request.result,
        &request.request_id,
        request.details.clone().unwrap_or_else(|| serde_json::json!({})),
        created_ts
    )
    .fetch_one(executor)
    .await
}

#[cfg(test)]
mod cursor_tests {
    use super::{decode_audit_event_cursor, encode_audit_event_cursor, AuditEventCursor};

    #[test]
    fn audit_event_cursor_round_trip() {
        let cursor = AuditEventCursor { created_ts: 1_746_700_000_000, event_id: "evt-123".to_string() };

        let encoded = encode_audit_event_cursor(&cursor);
        assert_eq!(decode_audit_event_cursor(Some(&encoded)), Some(cursor));
    }

    #[test]
    fn audit_event_cursor_rejects_invalid_values() {
        assert_eq!(decode_audit_event_cursor(None), None);
        assert_eq!(decode_audit_event_cursor(Some("bad")), None);
        assert_eq!(decode_audit_event_cursor(Some("123|")), None);
    }
}

#[cfg(test)]
mod db_tests {
    use super::*;
    use synapse_common::current_timestamp_millis;
    use uuid::Uuid;

    /// A per-test schema, not the shared `public` one.
    ///
    /// `delete_events_before(now)` sweeps **every** audit event older than the
    /// caller's timestamp, so on the shared schema one test's cleanup deleted
    /// another test's freshly inserted fixture row and `deleted >= 1` failed
    /// with `deleted == 0` (measured 2026-09-19 under `--test-threads 4`; it
    /// showed up as `test_delete_events_before_bypasses_append_only_guard` and
    /// as the `test_audit_events_reject_unflagged_delete` retry-flake). Dropping
    /// the shared state removes the race instead of serialising around it
    /// (AGENTS.md rule 7) — the same fix `beacon::db_tests` took in `fff782dd`.
    async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<PgPool>) {
        let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
        let pool = isolated.pool();
        (isolated, pool)
    }

    fn sample_request(event_id: &str) -> CreateAuditEventRequest {
        CreateAuditEventRequest {
            actor_id: format!("@user:test_{}", Uuid::new_v4()),
            action: "delete_test".to_string(),
            resource_type: "event".to_string(),
            resource_id: event_id.to_string(),
            result: "success".to_string(),
            request_id: Uuid::new_v4().to_string(),
            details: None,
        }
    }

    #[tokio::test]
    async fn test_delete_events_before_bypasses_append_only_guard() {
        let (_isolated, pool) = test_pool().await;
        let storage = AuditEventStorage::new(&pool);

        let event_id = Uuid::new_v4().to_string();
        let ts = current_timestamp_millis();

        // Insert a test event
        let event = storage
            .create_event(&event_id, ts - 10_000, &sample_request(&event_id))
            .await
            .expect("create_event should succeed");

        assert_eq!(event.event_id, event_id);

        // delete_events_before must bypass the append-only trigger by setting
        // synapse.allow_audit_delete within its transaction.
        let deleted = storage
            .delete_events_before(ts)
            .await
            .expect("delete_events_before should succeed (bypasses trigger guard)");

        // At least the one event we just inserted should be deleted.
        assert!(deleted >= 1, "should have deleted at least the test event");

        // Verify the event is gone
        let found = storage.get_event(&event_id).await.expect("get_event should succeed");
        assert!(found.is_none(), "deleted event should not be found");
    }

    /// The append-only guarantee must be enforced by the DATABASE, not only by the
    /// cleanup path opting in: a bare `DELETE FROM audit_events` without
    /// `synapse.allow_audit_delete='true'` must be rejected by
    /// `trg_prevent_audit_delete` (`migrations/00000000_unified_schema_v12.sql`).
    ///
    /// Without the trigger this test fails, which is exactly how the accidental
    /// removal of `20260710190001_audit_log_append_only.sql` went unnoticed.
    #[tokio::test]
    async fn test_audit_events_reject_unflagged_delete() {
        let (_isolated, pool) = test_pool().await;
        let storage = AuditEventStorage::new(&pool);
        let event_id = Uuid::new_v4().to_string();
        let ts = current_timestamp_millis();

        storage
            .create_event(&event_id, ts - 10_000, &sample_request(&event_id))
            .await
            .expect("create_event should succeed");

        // NOTE: a dynamic `sqlx::query` is used deliberately — proving "the append-only
        // trigger is installed" requires a real DB round-trip, and sqlx's offline
        // metadata is not generated for `#[cfg(test)]`-only queries in this repo. This
        // adds exactly one dynamic query to the ratchet's test-only count.
        let bare_delete =
            sqlx::query("DELETE FROM audit_events WHERE event_id = $1").bind(&event_id).execute(&*pool).await;
        let error = bare_delete.expect_err("a bare DELETE must be rejected by the append-only trigger");
        assert!(error.to_string().contains("append-only"), "expected the append-only guard message, got: {error}");

        // The flagged cleanup path still works, and is used to clean up the fixture.
        // NOTE: the row count is NOT asserted — these db_tests share the `public` schema
        // and run concurrently, so a sibling test's `delete_events_before` may have
        // already removed this row. The property under test is that the flagged path
        // does not error out (it must bypass the guard) and that the row ends up gone.
        storage.delete_events_before(ts).await.expect("flagged cleanup must still bypass the guard");
        assert!(
            storage.get_event(&event_id).await.expect("get_event should succeed").is_none(),
            "the flagged cleanup path must remove the fixture row"
        );
    }
}
