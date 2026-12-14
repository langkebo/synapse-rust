use async_trait::async_trait;
use std::sync::Arc;
use synapse_common::ApiError;

mod cleanup;
mod metadata;
mod query;
mod store_api_impl;

#[cfg(test)]
mod admin_read_paths_db_tests;

#[cfg(test)]
mod cursor_tests;

/// DB-backed tests for the hash-level quarantine query. These run against the
/// **real migrated schema** (per-test isolated schema), never a hand-built
/// `CREATE TABLE`, so a column rename in the baseline fails them immediately.
#[cfg(test)]
mod db_tests;

/// The `MediaCursor` struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaCursor {
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `media_id` field.
    pub media_id: String,
}

/// See [`decode_media_cursor`].
pub fn decode_media_cursor(cursor: Option<&str>) -> Option<MediaCursor> {
    let cursor = cursor?;
    let (created_ts, media_id) = cursor.split_once('|')?;
    let created_ts = created_ts.parse::<i64>().ok()?;
    if media_id.is_empty() {
        return None;
    }
    Some(MediaCursor { created_ts, media_id: media_id.to_owned() })
}

/// See [`encode_media_cursor`].
pub fn encode_media_cursor(cursor: &MediaCursor) -> String {
    format!("{}|{}", cursor.created_ts, cursor.media_id)
}

/// The `AdminMediaInfo` struct.
#[derive(Debug, Clone)]
pub struct AdminMediaInfo {
    /// The `media_id` field.
    pub media_id: String,
    /// The `content_type` field.
    pub content_type: Option<String>,
    /// The `file_name` field.
    pub file_name: Option<String>,
    /// The `size` field.
    pub size: i64,
    /// The `uploader_user_id` field.
    pub uploader_user_id: Option<String>,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `last_accessed_at` field.
    pub last_accessed_at: Option<i64>,
    /// The `quarantined` field.
    pub quarantined: bool,
    /// 媒体所属服务器（`media_metadata.server_name`，NOT NULL）。
    ///
    /// 前端据此拼 `mxc://<server_name>/<media_id>`；缺了它就只能拿到一个裸
    /// media_id，无法构造可请求的 URL（此前 `/media` 列表接口因此无法做预览）。
    pub server_name: String,
}

/// The `AdminMediaPage` struct.
#[derive(Debug, Clone)]
pub struct AdminMediaPage {
    /// The `media` field.
    pub media: Vec<AdminMediaInfo>,
    /// The `next_batch` field.
    pub next_batch: Option<String>,
    /// 满足筛选条件的**全量**条数（与 `limit` / 游标无关）。
    ///
    /// 管理端要靠它算总页数：此前 handler 用 `media.len()` 当 `total`，
    /// 于是 limit=1 时 total 恒为 1（"总数"变成"当前页长度"）。
    pub total: i64,
}

/// The `AdminMediaQuotaSummary` struct.
#[derive(Debug, Clone)]
pub struct AdminMediaQuotaSummary {
    /// The `total_size` field.
    pub total_size: i64,
    /// The `total_count` field.
    pub total_count: i64,
}

#[derive(Debug, sqlx::FromRow)]
struct AdminMediaRow {
    media_id: String,
    content_type: Option<String>,
    file_name: Option<String>,
    size: i64,
    uploader_user_id: Option<String>,
    created_ts: i64,
    last_accessed_at: Option<i64>,
    quarantine_status: Option<String>,
    server_name: String,
}

fn quarantine_status_to_bool(value: Option<&str>) -> bool {
    matches!(value, Some("quarantined") | Some("true") | Some("1") | Some("yes"))
}

fn map_media_row(row: AdminMediaRow) -> AdminMediaInfo {
    AdminMediaInfo {
        media_id: row.media_id,
        content_type: row.content_type,
        file_name: row.file_name,
        size: row.size,
        uploader_user_id: row.uploader_user_id,
        created_ts: row.created_ts,
        last_accessed_at: row.last_accessed_at,
        quarantined: quarantine_status_to_bool(row.quarantine_status.as_deref()),
        server_name: row.server_name,
    }
}

/// The `AdminMediaStorage` struct.
///
/// Holds the `Arc<PgPool>` handle it was built with, not a downgraded inner
/// clone: the test-schema janitor drops a per-test schema as soon as the last
/// `Arc<PgPool>` is released (`synapse_common::test_schema_guard`), so a
/// service that downgrades the handle lets a fixture release the schema while
/// the service is still querying it. Unqualified queries then resolve through
/// `search_path` into the shared `public` schema — the media chunked-download
/// and quota flakes of 2026-09-19.
#[derive(Clone)]
pub struct AdminMediaStorage {
    pool: Arc<sqlx::PgPool>,
}

/// The `AdminMediaStoreApi` trait.
#[async_trait]
pub trait AdminMediaStoreApi: Send + Sync {
    /// See [`get_all_media`].
    async fn get_all_media(&self, limit: i64, cursor: Option<MediaCursor>) -> Result<AdminMediaPage, ApiError>;
    /// See [`get_media_info`].
    async fn get_media_info(&self, media_id: &str) -> Result<Option<AdminMediaInfo>, ApiError>;
    /// See [`delete_media`].
    async fn delete_media(&self, media_id: &str) -> Result<bool, ApiError>;
    /// See [`get_media_quota`].
    async fn get_media_quota(&self) -> Result<AdminMediaQuotaSummary, ApiError>;
    /// See [`get_user_media`].
    async fn get_user_media(
        &self,
        user_id: &str,
        limit: i64,
        cursor: Option<MediaCursor>,
    ) -> Result<AdminMediaPage, ApiError>;
    /// See [`delete_user_media`].
    async fn delete_user_media(&self, user_id: &str) -> Result<u64, ApiError>;
    /// See [`get_room_media`].
    async fn get_room_media(
        &self,
        room_id: &str,
        limit: i64,
        cursor: Option<MediaCursor>,
    ) -> Result<AdminMediaPage, ApiError>;
    /// See [`delete_room_media`].
    async fn delete_room_media(&self, room_id: &str, media_id: &str) -> Result<bool, ApiError>;

    // ───────────────────────────────────────────────────────────────────────────
    // Missing endpoints to be implemented (U-5)
    // ───────────────────────────────────────────────────────────────────────────

    /// See [`quarantine_user_media`].
    async fn quarantine_user_media(&self, user_id: &str) -> Result<i64, ApiError>;
    /// See [`delete_media_by_policy`].
    async fn delete_media_by_policy(&self, before_ts: i64, max_size: i64) -> Result<u64, ApiError>;
    /// See [`purge_media_cache`].
    async fn purge_media_cache(&self, before_ts: i64) -> Result<u64, ApiError>;
    /// See [`unprotect_media`].
    async fn unprotect_media(&self, media_id: &str, changed_by: &str) -> Result<i64, ApiError>;
}

impl AdminMediaStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<sqlx::PgPool>) -> Self {
        Self { pool: pool.clone() }
    }
}
