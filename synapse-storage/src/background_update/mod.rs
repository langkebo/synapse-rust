use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

fn decode_background_update_cursor(cursor: &str) -> Option<(i64, &str)> {
    let (created_ts, job_name) = cursor.split_once('|')?;
    let created_ts = created_ts.parse::<i64>().ok()?;
    if job_name.is_empty() {
        return None;
    }
    Some((created_ts, job_name))
}

fn encode_background_update_cursor(created_ts: i64, job_name: &str) -> String {
    format!("{created_ts}|{job_name}")
}

/// PERF-03: upper bound on the number of rows returned by
/// [`BackgroundUpdateStorage::get_updates_by_status`].
///
/// The number of background updates is small in practice, so the cap is set
/// generously — it only guards against an unbounded scan (e.g. a status that
/// accumulates rows) returning an unbounded `Vec` into memory.
pub const MAX_UPDATES_BY_STATUS: i64 = 10_000;

#[cfg(test)]
mod cursor_tests {
    use super::{decode_background_update_cursor, encode_background_update_cursor};

    #[test]
    fn test_background_update_cursor_round_trip() {
        let cursor = encode_background_update_cursor(1_700_000_000_000, "job-name");
        assert_eq!(decode_background_update_cursor(&cursor), Some((1_700_000_000_000, "job-name")));
    }

    #[test]
    fn test_background_update_cursor_rejects_invalid_value() {
        assert_eq!(decode_background_update_cursor("bad-cursor"), None);
        assert_eq!(decode_background_update_cursor("123|"), None);
    }
}

/// The `BackgroundUpdate` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct BackgroundUpdate {
    /// The `job_name` field.
    pub job_name: String,
    /// The `job_type` field.
    pub job_type: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `table_name` field.
    pub table_name: Option<String>,
    /// The `column_name` field.
    pub column_name: Option<String>,
    /// The `status` field.
    pub status: String,
    /// The `progress` field.
    pub progress: serde_json::Value,
    /// The `total_items` field.
    pub total_items: i32,
    /// The `processed_items` field.
    pub processed_items: i32,
    /// The `created_ts` field.
    pub created_ts: Option<i64>,
    /// The `started_ts` field.
    pub started_ts: Option<i64>,
    /// The `completed_ts` field.
    pub completed_ts: Option<i64>,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
    /// The `error_message` field.
    pub error_message: Option<String>,
    /// The `retry_count` field.
    pub retry_count: i32,
    /// The `max_retries` field.
    pub max_retries: i32,
    /// The `batch_size` field.
    pub batch_size: i32,
    /// The `sleep_ms` field.
    pub sleep_ms: i32,
    /// The `depends_on` field.
    pub depends_on: Option<serde_json::Value>,
    /// The `metadata` field.
    pub metadata: Option<serde_json::Value>,
}

/// The `BackgroundUpdateHistory` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct BackgroundUpdateHistory {
    /// The `id` field.
    pub id: i64,
    /// The `job_name` field.
    pub job_name: String,
    /// The `execution_start_ts` field.
    pub execution_start_ts: i64,
    /// The `execution_end_ts` field.
    pub execution_end_ts: Option<i64>,
    /// The `status` field.
    pub status: String,
    /// The `items_processed` field.
    pub items_processed: i32,
    /// The `error_message` field.
    pub error_message: Option<String>,
    /// The `metadata` field.
    pub metadata: Option<serde_json::Value>,
}

/// The `BackgroundUpdateLock` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct BackgroundUpdateLock {
    /// The `lock_name` field.
    pub lock_name: String,
    /// The `owner` field.
    pub owner: Option<String>,
    /// The `acquired_ts` field.
    pub acquired_ts: i64,
    /// The `expires_at` field.
    pub expires_at: i64,
}

/// The `BackgroundUpdateStats` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct BackgroundUpdateStats {
    /// The `id` field.
    pub id: i64,
    /// The `job_name` field.
    pub job_name: String,
    /// The `total_updates` field.
    pub total_updates: i32,
    /// The `completed_updates` field.
    pub completed_updates: i32,
    /// The `failed_updates` field.
    pub failed_updates: i32,
    /// The `last_run_ts` field.
    pub last_run_ts: Option<i64>,
    /// The `next_run_ts` field.
    pub next_run_ts: Option<i64>,
    /// The `average_duration_ms` field.
    pub average_duration_ms: i64,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: i64,
}

/// The `CreateBackgroundUpdateRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateBackgroundUpdateRequest {
    /// The `job_name` field.
    pub job_name: String,
    /// The `job_type` field.
    pub job_type: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `table_name` field.
    pub table_name: Option<String>,
    /// The `column_name` field.
    pub column_name: Option<String>,
    /// The `total_items` field.
    pub total_items: Option<i32>,
    /// The `batch_size` field.
    pub batch_size: Option<i32>,
    /// The `sleep_ms` field.
    pub sleep_ms: Option<i32>,
    /// The `depends_on` field.
    pub depends_on: Option<Vec<String>>,
    /// The `metadata` field.
    pub metadata: Option<serde_json::Value>,
}

/// The `UpdateBackgroundUpdateRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpdateBackgroundUpdateRequest {
    /// The `status` field.
    pub status: Option<String>,
    /// The `progress` field.
    pub progress: Option<i32>,
    /// The `total_items` field.
    pub total_items: Option<i32>,
    /// The `processed_items` field.
    pub processed_items: Option<i32>,
    /// The `error_message` field.
    pub error_message: Option<String>,
}

/// The `BackgroundUpdateStoreApi` trait.
#[async_trait]
pub trait BackgroundUpdateStoreApi: Send + Sync {
    /// See [`create_update`].
    async fn create_update(&self, request: CreateBackgroundUpdateRequest) -> Result<BackgroundUpdate, sqlx::Error>;
    /// See [`get_update`].
    async fn get_update(&self, job_name: &str) -> Result<Option<BackgroundUpdate>, sqlx::Error>;
    /// See [`get_all_updates`].
    async fn get_all_updates(
        &self,
        limit: i64,
        from: Option<String>,
    ) -> Result<(Vec<BackgroundUpdate>, Option<String>), sqlx::Error>;
    /// See [`get_pending_updates`].
    async fn get_pending_updates(&self) -> Result<Vec<BackgroundUpdate>, sqlx::Error>;
    /// See [`get_running_updates`].
    async fn get_running_updates(&self) -> Result<Vec<BackgroundUpdate>, sqlx::Error>;
    /// See [`update_status`].
    async fn update_status(&self, job_name: &str, status: &str) -> Result<Option<BackgroundUpdate>, sqlx::Error>;
    /// See [`update_progress`].
    async fn update_progress(
        &self,
        job_name: &str,
        items_processed: i32,
        total_items: Option<i32>,
    ) -> Result<Option<BackgroundUpdate>, sqlx::Error>;
    /// See [`set_error`].
    async fn set_error(&self, job_name: &str, error_message: &str) -> Result<Option<BackgroundUpdate>, sqlx::Error>;
    /// See [`delete_update`]. Returns whether a row was actually removed, so the
    /// service layer can answer `404` for unknown jobs instead of a silent `204`.
    async fn delete_update(&self, job_name: &str) -> Result<bool, sqlx::Error>;
    /// See [`acquire_lock_with_retry`].
    async fn acquire_lock_with_retry(
        &self,
        job_name: &str,
        locked_by: &str,
        lock_duration_ms: i64,
        max_retries: u32,
        max_retry_interval_ms: u64,
    ) -> Result<bool, sqlx::Error>;
    /// See [`release_lock`].
    async fn release_lock(&self, job_name: &str) -> Result<(), sqlx::Error>;
    /// See [`is_locked`].
    async fn is_locked(&self, job_name: &str) -> Result<bool, sqlx::Error>;
    /// See [`cleanup_expired_locks`].
    async fn cleanup_expired_locks(&self) -> Result<i64, sqlx::Error>;
    /// See [`add_history`].
    async fn add_history(
        &self,
        job_name: &str,
        status: &str,
        items_processed: i32,
        error_message: Option<&str>,
        metadata: Option<serde_json::Value>,
    ) -> Result<BackgroundUpdateHistory, sqlx::Error>;
    /// See [`get_history`].
    async fn get_history(&self, job_name: &str, limit: i64) -> Result<Vec<BackgroundUpdateHistory>, sqlx::Error>;
    /// See [`retry_failed`].
    async fn retry_failed(&self) -> Result<i64, sqlx::Error>;
    /// See [`count_by_status`].
    async fn count_by_status(&self, status: &str) -> Result<i64, sqlx::Error>;
    /// See [`count_all`].
    async fn count_all(&self) -> Result<i64, sqlx::Error>;
    /// See [`get_stats`].
    async fn get_stats(&self, limit: i32) -> Result<Vec<BackgroundUpdateStats>, sqlx::Error>;
}

/// The `BackgroundUpdateStorage` struct.
#[derive(Clone)]
pub struct BackgroundUpdateStorage {
    pub(crate) pool: Arc<PgPool>,
}

mod locks;

mod api_impl;
mod storage;

#[cfg(test)]
mod tests;
