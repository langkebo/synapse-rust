use sqlx::PgPool;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;
use tracing::{info, warn};

pub use super::chunked_upload_types::{
    ChunkUploadRequest, ChunkUploadResponse, CompletedUploadData, CreateChunkedUploadRequest, StoreUploadChunkRequest,
    UploadProgress,
};

// ── Trait ───────────────────────────────────────────────────────────────

/// The `ChunkedUploadStorage` struct.
///
/// Keeps the `Arc<PgPool>` handle rather than a downgraded inner clone. The
/// test-schema janitor frees a per-test schema as soon as the last
/// `Arc<PgPool>` is released, so downgrading here let a fixture drop the schema
/// while the chunked-upload flow was still writing to it: the chunk INSERTs
/// landed in the isolated schema, the later `SELECT chunk_data` resolved into
/// `public` through `search_path`, and the download came back empty
/// (`left: []` in `test_chunked_complete_can_be_downloaded_via_media_service`).
#[derive(Clone)]
pub struct ChunkedUploadStorage {
    pool: Arc<PgPool>,
}

/// How many expired uploads one cleanup page deletes before re-querying.
///
/// Each upload is removed in its own transaction, so a page bounds both the ids
/// held in memory and how long one query's snapshot can go stale. Paging (rather
/// than fetching every expired id at once) keeps a backlog from becoming a single
/// unbounded `SELECT`.
pub const EXPIRED_UPLOAD_CLEANUP_PAGE: i64 = 100;

impl ChunkedUploadStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// See [`create_upload`].
    pub async fn create_upload(&self, request: CreateChunkedUploadRequest) -> Result<(), ApiError> {
        sqlx::query!(
            r#"
            INSERT INTO upload_progress
            (upload_id, user_id, filename, content_type, total_size, total_chunks, status, created_ts, expires_at)
            VALUES ($1, $2, $3, $4, $5, $6, 'pending', $7, $8)
            "#,
            &request.upload_id,
            &request.user_id,
            request.filename.as_deref(),
            request.content_type.as_deref(),
            request.total_size,
            request.total_chunks,
            request.created_ts,
            request.expires_at,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to start upload", e))?;

        Ok(())
    }

    /// Persist one chunk and refresh the upload's progress in the same transaction.
    ///
    /// `uploaded_chunks` / `uploaded_size` are **derived** from `upload_chunks`
    /// rather than incremented by one. The previous counter-style update was not
    /// idempotent: re-sending an already stored `chunk_index` (a retry, which
    /// `ON CONFLICT … DO UPDATE` explicitly supports) bumped both counters again,
    /// so a client that retried a chunk could mark an upload complete while chunks
    /// were still missing. Deriving the totals makes retries and out-of-order
    /// uploads converge on the real state, and both writes share one transaction
    /// so a crash between them cannot leave the progress row stale.
    ///
    /// Returns the refreshed progress row so the caller does not have to read it
    /// back.
    pub async fn store_chunk(&self, request: StoreUploadChunkRequest) -> Result<UploadProgress, ApiError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to start chunk transaction", e))?;

        sqlx::query!(
            r#"
            INSERT INTO upload_chunks (upload_id, chunk_index, chunk_data, chunk_size, created_ts)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (upload_id, chunk_index) DO UPDATE SET
                chunk_data = EXCLUDED.chunk_data,
                chunk_size = EXCLUDED.chunk_size
            "#,
            &request.upload_id,
            request.chunk_index,
            &request.chunk_data,
            request.chunk_size,
            request.created_ts,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to store chunk", e))?;

        // `COUNT(*)::INT` is safe: `total_chunks` is capped at 10 000 by the service.
        sqlx::query!(
            r#"
            UPDATE upload_progress
            SET uploaded_chunks = chunk_stats.chunk_count,
                uploaded_size = chunk_stats.chunk_bytes,
                updated_ts = $2,
                status = CASE WHEN chunk_stats.chunk_count >= upload_progress.total_chunks
                              THEN 'complete' ELSE 'pending' END
            FROM (
                SELECT COUNT(*)::INT AS chunk_count,
                       COALESCE(SUM(chunk_size), 0)::BIGINT AS chunk_bytes
                FROM upload_chunks
                WHERE upload_id = $1
            ) AS chunk_stats
            WHERE upload_progress.upload_id = $1
            "#,
            &request.upload_id,
            request.created_ts,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to refresh upload progress", e))?;

        let progress = sqlx::query_as!(
            UploadProgress,
            r#"SELECT upload_id, user_id, filename, content_type, total_size, uploaded_size,
                      total_chunks, uploaded_chunks, status, created_ts, updated_ts, expires_at
               FROM upload_progress WHERE upload_id = $1"#,
            &request.upload_id,
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to read refreshed upload progress", e))?;

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit chunk transaction", e))?;

        Ok(progress)
    }

    /// Size currently stored for one chunk index, if any.
    ///
    /// The size ceiling in `upload_chunk` must compare the *projected* total, so a
    /// retry of an already stored chunk replaces its old size instead of adding to
    /// it. Without this lookup a re-upload at the declared limit was mistaken for
    /// an overflow and the whole session was deleted.
    pub async fn stored_chunk_size(&self, upload_id: &str, chunk_index: i32) -> Result<Option<i64>, ApiError> {
        sqlx::query_scalar!(
            "SELECT chunk_size FROM upload_chunks WHERE upload_id = $1 AND chunk_index = $2",
            upload_id,
            chunk_index,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to read stored chunk size", e))
    }

    /// See [`get_progress`].
    pub async fn get_progress(&self, upload_id: &str) -> Result<Option<UploadProgress>, ApiError> {
        sqlx::query_as!(
            UploadProgress,
            "SELECT upload_id, user_id, filename, content_type, total_size, uploaded_size, total_chunks, uploaded_chunks, status, created_ts, updated_ts, expires_at FROM upload_progress WHERE upload_id = $1",
            upload_id,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get progress", e))
    }

    /// See [`load_chunk_data`].
    ///
    /// `limit` is a hard row cap. Callers pass the chunk count the upload
    /// declared, so a progress row that was tampered with or grown out of band
    /// cannot turn this into an unbounded fetch.
    pub async fn load_chunk_data(&self, upload_id: &str, limit: i64) -> Result<Vec<Vec<u8>>, ApiError> {
        sqlx::query_scalar!(
            "SELECT chunk_data FROM upload_chunks WHERE upload_id = $1 ORDER BY chunk_index LIMIT $2",
            upload_id,
            limit,
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get chunks", e))
    }

    /// See [`finalize_upload`].
    pub async fn finalize_upload(&self, upload_id: &str, now_ts: i64) -> Result<(), ApiError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to start upload finalization transaction", e))?;

        sqlx::query!(
            r#"
            UPDATE upload_progress
            SET status = 'finalized', updated_ts = $2
            WHERE upload_id = $1
            "#,
            upload_id,
            now_ts,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to finalize upload status", e))?;

        sqlx::query!("DELETE FROM upload_chunks WHERE upload_id = $1", upload_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to cleanup finalized upload chunks", e))?;

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit upload finalization", e))?;

        Ok(())
    }

    /// See [`delete_upload`].
    pub async fn delete_upload(&self, upload_id: &str) -> Result<(), ApiError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to start upload deletion transaction", e))?;

        sqlx::query!("DELETE FROM upload_chunks WHERE upload_id = $1", upload_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete upload chunks", e))?;

        sqlx::query!("DELETE FROM upload_progress WHERE upload_id = $1", upload_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete upload progress", e))?;

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit upload deletion", e))?;

        Ok(())
    }

    /// Sum of the declared sizes of the user's in-flight uploads.
    ///
    /// This is the quota reservation: an in-flight upload already holds its
    /// declared size, even though nothing has been written to the user's billed
    /// usage yet. `complete` uploads are still reserved — their bytes only become
    /// billed usage once finalized. `exclude_upload_id` lets the finalizer ignore
    /// the upload being converted from pending to used.
    pub async fn pending_bytes(&self, user_id: &str, exclude_upload_id: Option<&str>) -> Result<i64, ApiError> {
        sqlx::query_scalar!(
            r#"SELECT COALESCE(SUM(total_size), 0)::BIGINT AS "pending_bytes!"
               FROM upload_progress
               WHERE user_id = $1 AND status IN ('pending', 'complete') AND ($2::TEXT IS NULL OR upload_id <> $2)"#,
            user_id,
            exclude_upload_id,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to sum pending upload bytes", e))
    }

    /// See [`list_expired_upload_ids`].
    ///
    /// `limit` is a hard row cap so [`Self::cleanup_expired`] can page through a
    /// backlog instead of holding every expired id in memory at once.
    pub async fn list_expired_upload_ids(&self, now_ts: i64, limit: i64) -> Result<Vec<String>, ApiError> {
        sqlx::query_scalar!("SELECT upload_id FROM upload_progress WHERE expires_at < $1 LIMIT $2", now_ts, limit)
            .fetch_all(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to find expired uploads", e))
    }

    /// Delete all uploads whose `expires_at` is before `now_ts`.
    ///
    /// This lives on the storage struct so that callers that only hold a
    /// `ChunkedUploadStorage` (e.g. `RetentionService`) can drive expired-upload
    /// cleanup without constructing a full `ChunkedUploadService` or holding a
    /// raw `PgPool`.
    pub async fn cleanup_expired(&self) -> Result<u64, ApiError> {
        let now_ts = current_timestamp_millis();

        let mut cleaned = 0u64;
        loop {
            let expired = self.list_expired_upload_ids(now_ts, EXPIRED_UPLOAD_CLEANUP_PAGE).await?;
            if expired.is_empty() {
                break;
            }

            let batch_len = expired.len();
            let mut cleared_in_page = 0usize;
            for upload_id in expired {
                match self.delete_upload(&upload_id).await {
                    Ok(()) => {
                        cleaned += 1;
                        cleared_in_page += 1;
                    }
                    Err(error) => {
                        warn!(error = %error, upload_id = %upload_id, "Failed to cleanup expired upload");
                    }
                }
            }

            // A page that clears nothing would be returned again unchanged, so stop
            // rather than spin. A short page means the backlog is drained.
            if cleared_in_page == 0 || batch_len < EXPIRED_UPLOAD_CLEANUP_PAGE as usize {
                break;
            }
        }

        if cleaned > 0 {
            info!(expired_upload_count = cleaned, "Cleaned up expired chunked uploads");
        }

        Ok(cleaned)
    }
}

// ── Delegation impl for ChunkedUploadStoreApi ─────────────────────────

#[cfg(test)]
mod db_tests {
    use super::*;

    /// Shared `public` is deliberately replaced by a per-test schema here:
    /// `cleanup_expired()` deletes every expired upload/chunk row in the schema, so a
    /// sibling fixture could remove this test's rows mid-assertion.
    ///
    /// Eliminating the shared state removes the race instead of serialising around it
    /// (AGENTS.md rule 7). The guard is returned with the pool so the schema outlives
    /// the whole test — dropping it early spawns a background `DROP SCHEMA`.
    async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<PgPool>) {
        let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
        let pool = isolated.pool();
        (isolated, pool)
    }

    /// Insert a minimal user row so the foreign-key constraint on
    /// `upload_progress.user_id` is satisfied. Uses ON CONFLICT DO NOTHING.
    async fn ensure_test_user(pool: &PgPool, user_id: &str) {
        let now = current_timestamp_millis();
        let username = user_id.strip_prefix('@').and_then(|u| u.split(':').next()).unwrap_or("testuser");
        sqlx::query(
            r#"INSERT INTO users (user_id, username, created_ts)
               VALUES ($1, $2, $3)
               ON CONFLICT (user_id) DO NOTHING"#,
        )
        .bind(user_id)
        .bind(username)
        .bind(now)
        .execute(pool)
        .await
        .expect("failed to create test user");
    }

    /// Clean up any test artifacts for a given upload_id.
    async fn cleanup_upload(pool: &PgPool, upload_id: &str) {
        let _ = sqlx::query("DELETE FROM upload_chunks WHERE upload_id = $1").bind(upload_id).execute(pool).await;
        let _ = sqlx::query("DELETE FROM upload_progress WHERE upload_id = $1").bind(upload_id).execute(pool).await;
    }

    #[tokio::test]
    async fn test_create_upload_session() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let upload_id = format!("upload-create-{suffix}");
        let user_id = format!("@create-test_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;
        cleanup_upload(&pool, &upload_id).await;

        let now = current_timestamp_millis();
        let expires_at = now + 3600000;
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: upload_id.clone(),
                user_id: user_id.clone(),
                filename: Some("test.txt".to_string()),
                content_type: Some("text/plain".to_string()),
                total_size: Some(1024),
                total_chunks: 4,
                created_ts: now,
                expires_at,
            })
            .await
            .expect("create_upload should succeed");

        let progress =
            storage.get_progress(&upload_id).await.expect("get_progress should succeed").expect("upload should exist");

        assert_eq!(progress.upload_id, upload_id);
        assert_eq!(progress.user_id, user_id);
        assert_eq!(progress.filename.as_deref(), Some("test.txt"));
        assert_eq!(progress.content_type.as_deref(), Some("text/plain"));
        assert_eq!(progress.total_size, Some(1024));
        assert_eq!(progress.total_chunks, 4);
        assert_eq!(progress.uploaded_chunks, 0);
        assert_eq!(progress.uploaded_size, 0);
        assert_eq!(progress.status, "pending");

        cleanup_upload(&pool, &upload_id).await;
    }

    #[tokio::test]
    async fn test_get_progress_nonexistent_returns_none() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);

        let result = storage.get_progress("nonexistent-upload-id").await.expect("query should succeed");

        assert!(result.is_none(), "nonexistent upload should return None");
    }

    #[tokio::test]
    async fn test_store_chunk_refreshes_progress() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let upload_id = format!("upload-chunk-{suffix}");
        let user_id = format!("@chunk-test_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;
        cleanup_upload(&pool, &upload_id).await;

        let now = current_timestamp_millis();
        let expires_at = now + 3600000;
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: upload_id.clone(),
                user_id: user_id.clone(),
                filename: None,
                content_type: None,
                total_size: None,
                total_chunks: 2,
                created_ts: now,
                expires_at,
            })
            .await
            .expect("create_upload should succeed");

        let chunk_data = b"hello world".to_vec();
        let chunk_size = chunk_data.len() as i64;
        let stored = storage
            .store_chunk(StoreUploadChunkRequest {
                upload_id: upload_id.clone(),
                chunk_index: 0,
                chunk_data: chunk_data.clone(),
                chunk_size,
                created_ts: now,
            })
            .await
            .expect("store_chunk should succeed");

        let progress =
            storage.get_progress(&upload_id).await.expect("get_progress should succeed").expect("upload should exist");

        assert_eq!(stored.uploaded_chunks, 1);
        assert_eq!(progress.uploaded_chunks, 1);
        assert_eq!(progress.uploaded_size, chunk_size);

        cleanup_upload(&pool, &upload_id).await;
    }

    /// BE-22 gate: re-sending an already stored chunk (a retry) must not inflate
    /// the counters. The old `increment_upload_progress` bumped both on every
    /// `ON CONFLICT DO UPDATE`, so two retries of chunk 0 of a 2-chunk upload
    /// reported "complete" while chunk 1 had never been sent.
    #[tokio::test]
    async fn test_store_chunk_retry_does_not_inflate_progress() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let upload_id = format!("upload-retry-{suffix}");
        let user_id = format!("@retry-test_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;
        cleanup_upload(&pool, &upload_id).await;

        let now = current_timestamp_millis();
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: upload_id.clone(),
                user_id,
                filename: None,
                content_type: None,
                total_size: Some(2),
                total_chunks: 2,
                created_ts: now,
                expires_at: now + 3600000,
            })
            .await
            .expect("create_upload should succeed");

        for _ in 0..3 {
            storage
                .store_chunk(StoreUploadChunkRequest {
                    upload_id: upload_id.clone(),
                    chunk_index: 0,
                    chunk_data: b"a".to_vec(),
                    chunk_size: 1,
                    created_ts: now,
                })
                .await
                .expect("retried store_chunk should succeed");
        }

        let progress =
            storage.get_progress(&upload_id).await.expect("get_progress should succeed").expect("upload should exist");

        assert_eq!(progress.uploaded_chunks, 1, "retries must not count as new chunks");
        assert_eq!(progress.uploaded_size, 1, "retries must not double-count bytes");
        assert_eq!(progress.status, "pending", "one of two chunks is still missing");

        cleanup_upload(&pool, &upload_id).await;
    }

    #[tokio::test]
    async fn test_store_chunk_upserts_on_conflict() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let upload_id = format!("upload-upsert-{suffix}");
        let user_id = format!("@upsert-test_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;
        cleanup_upload(&pool, &upload_id).await;

        let now = current_timestamp_millis();
        let expires_at = now + 3600000;
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: upload_id.clone(),
                user_id,
                filename: None,
                content_type: None,
                total_size: None,
                total_chunks: 1,
                created_ts: now,
                expires_at,
            })
            .await
            .expect("create_upload should succeed");

        let first_chunk = b"first".to_vec();
        storage
            .store_chunk(StoreUploadChunkRequest {
                upload_id: upload_id.clone(),
                chunk_index: 0,
                chunk_data: first_chunk.clone(),
                chunk_size: first_chunk.len() as i64,
                created_ts: now,
            })
            .await
            .expect("first store_chunk should succeed");

        let second_chunk = b"second-overwrite".to_vec();
        storage
            .store_chunk(StoreUploadChunkRequest {
                upload_id: upload_id.clone(),
                chunk_index: 0,
                chunk_data: second_chunk.clone(),
                chunk_size: second_chunk.len() as i64,
                created_ts: now,
            })
            .await
            .expect("second store_chunk should succeed");

        let chunks = storage.load_chunk_data(&upload_id, 10).await.expect("load_chunk_data should succeed");

        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0], second_chunk);

        cleanup_upload(&pool, &upload_id).await;
    }

    #[tokio::test]
    async fn test_load_chunk_data_ordered_by_index() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let upload_id = format!("upload-order-{suffix}");
        let user_id = format!("@order-test_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;
        cleanup_upload(&pool, &upload_id).await;

        let now = current_timestamp_millis();
        let expires_at = now + 3600000;
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: upload_id.clone(),
                user_id,
                filename: None,
                content_type: None,
                total_size: None,
                total_chunks: 3,
                created_ts: now,
                expires_at,
            })
            .await
            .expect("create_upload should succeed");

        // Store out of order to verify ORDER BY chunk_index works
        let chunk2 = b"chunk-2".to_vec();
        let chunk0 = b"chunk-0".to_vec();
        let chunk1 = b"chunk-1".to_vec();

        storage
            .store_chunk(StoreUploadChunkRequest {
                upload_id: upload_id.clone(),
                chunk_index: 2,
                chunk_data: chunk2.clone(),
                chunk_size: chunk2.len() as i64,
                created_ts: now,
            })
            .await
            .expect("store chunk2 should succeed");

        storage
            .store_chunk(StoreUploadChunkRequest {
                upload_id: upload_id.clone(),
                chunk_index: 0,
                chunk_data: chunk0.clone(),
                chunk_size: chunk0.len() as i64,
                created_ts: now,
            })
            .await
            .expect("store chunk0 should succeed");

        storage
            .store_chunk(StoreUploadChunkRequest {
                upload_id: upload_id.clone(),
                chunk_index: 1,
                chunk_data: chunk1.clone(),
                chunk_size: chunk1.len() as i64,
                created_ts: now,
            })
            .await
            .expect("store chunk1 should succeed");

        let chunks = storage.load_chunk_data(&upload_id, 3).await.expect("load_chunk_data should succeed");

        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0], chunk0);
        assert_eq!(chunks[1], chunk1);
        assert_eq!(chunks[2], chunk2);

        cleanup_upload(&pool, &upload_id).await;
    }

    #[tokio::test]
    async fn test_finalize_upload_cleans_chunks() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let upload_id = format!("upload-finalize-{suffix}");
        let user_id = format!("@finalize-test_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;
        cleanup_upload(&pool, &upload_id).await;

        let now = current_timestamp_millis();
        let expires_at = now + 3600000;
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: upload_id.clone(),
                user_id: user_id.clone(),
                filename: None,
                content_type: None,
                total_size: None,
                total_chunks: 1,
                created_ts: now,
                expires_at,
            })
            .await
            .expect("create_upload should succeed");

        let chunk_data = b"finalize-me".to_vec();
        storage
            .store_chunk(StoreUploadChunkRequest {
                upload_id: upload_id.clone(),
                chunk_index: 0,
                chunk_data,
                chunk_size: 11,
                created_ts: now,
            })
            .await
            .expect("store_chunk should succeed");

        storage.finalize_upload(&upload_id, current_timestamp_millis()).await.expect("finalize_upload should succeed");

        let progress = storage
            .get_progress(&upload_id)
            .await
            .expect("get_progress should succeed")
            .expect("upload should still exist");

        assert_eq!(progress.status, "finalized");

        let chunks = storage.load_chunk_data(&upload_id, 10).await.expect("load_chunk_data should succeed");

        assert!(chunks.is_empty(), "chunks should be deleted after finalize");

        cleanup_upload(&pool, &upload_id).await;
    }

    #[tokio::test]
    async fn test_delete_upload_removes_progress_and_chunks() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let upload_id = format!("upload-delete-{suffix}");
        let user_id = format!("@delete-test_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;
        cleanup_upload(&pool, &upload_id).await;

        let now = current_timestamp_millis();
        let expires_at = now + 3600000;
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: upload_id.clone(),
                user_id,
                filename: None,
                content_type: None,
                total_size: None,
                total_chunks: 1,
                created_ts: now,
                expires_at,
            })
            .await
            .expect("create_upload should succeed");

        let chunk_data = b"to-delete".to_vec();
        storage
            .store_chunk(StoreUploadChunkRequest {
                upload_id: upload_id.clone(),
                chunk_index: 0,
                chunk_data,
                chunk_size: 8,
                created_ts: now,
            })
            .await
            .expect("store_chunk should succeed");

        storage.delete_upload(&upload_id).await.expect("delete_upload should succeed");

        let progress = storage.get_progress(&upload_id).await.expect("get_progress should succeed");

        assert!(progress.is_none(), "upload progress should be deleted");

        let chunks = storage.load_chunk_data(&upload_id, 10).await.expect("load_chunk_data should succeed");

        assert!(chunks.is_empty(), "upload chunks should be deleted");
    }

    /// PERF-07 gate: `limit` is a hard row cap, not a hint. Red while the
    /// implementation fetches every chunk row for the upload.
    #[tokio::test]
    async fn test_load_chunk_data_respects_the_row_cap() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let upload_id = format!("upload-capped-{suffix}");
        let user_id = format!("@capped-test_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;
        cleanup_upload(&pool, &upload_id).await;

        let now = current_timestamp_millis();
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: upload_id.clone(),
                user_id,
                filename: None,
                content_type: None,
                total_size: None,
                total_chunks: 4,
                created_ts: now,
                expires_at: now + 3600000,
            })
            .await
            .expect("create_upload should succeed");

        for index in 0..4 {
            let chunk_data = vec![index as u8];
            storage
                .store_chunk(StoreUploadChunkRequest {
                    upload_id: upload_id.clone(),
                    chunk_index: index,
                    chunk_size: chunk_data.len() as i64,
                    chunk_data,
                    created_ts: now,
                })
                .await
                .expect("store_chunk should succeed");
        }

        let capped = storage.load_chunk_data(&upload_id, 2).await.expect("load_chunk_data should succeed");

        assert_eq!(capped, vec![vec![0u8], vec![1u8]], "the cap must bound the rows fetched, in chunk order");

        cleanup_upload(&pool, &upload_id).await;
    }

    /// PERF-07 gate: one cleanup page must never read more than `limit` ids.
    #[tokio::test]
    async fn test_list_expired_upload_ids_respects_the_batch_cap() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let user_id = format!("@expired-cap_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;

        let now = current_timestamp_millis();
        let mut created = Vec::new();
        for index in 0..3 {
            let upload_id = format!("upload-expired-cap-{index}-{suffix}");
            cleanup_upload(&pool, &upload_id).await;
            storage
                .create_upload(CreateChunkedUploadRequest {
                    upload_id: upload_id.clone(),
                    user_id: user_id.clone(),
                    filename: None,
                    content_type: None,
                    total_size: None,
                    total_chunks: 1,
                    created_ts: now - 7200000,
                    expires_at: now - 3600000,
                })
                .await
                .expect("create expired upload should succeed");
            created.push(upload_id);
        }

        let expired = storage.list_expired_upload_ids(now, 2).await.expect("list_expired_upload_ids should succeed");

        assert_eq!(expired.len(), 2, "the batch cap must bound how many expired ids one page returns");

        for upload_id in &created {
            cleanup_upload(&pool, upload_id).await;
        }
    }

    #[tokio::test]
    async fn test_cleanup_expired_removes_expired_uploads() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let user_id = format!("@expired-test_{suffix}:example.com");
        let active_upload = format!("upload-active-{suffix}");
        let expired_upload = format!("upload-expired-{suffix}");

        ensure_test_user(&pool, &user_id).await;
        cleanup_upload(&pool, &active_upload).await;
        cleanup_upload(&pool, &expired_upload).await;

        let now = current_timestamp_millis();

        // Active upload: expires in the future
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: active_upload.clone(),
                user_id: user_id.clone(),
                filename: None,
                content_type: None,
                total_size: None,
                total_chunks: 1,
                created_ts: now,
                expires_at: now + 3600000,
            })
            .await
            .expect("create active upload should succeed");

        // Expired upload: expired 1 hour ago
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: expired_upload.clone(),
                user_id: user_id.clone(),
                filename: None,
                content_type: None,
                total_size: None,
                total_chunks: 1,
                created_ts: now - 7200000,
                expires_at: now - 3600000,
            })
            .await
            .expect("create expired upload should succeed");

        let cleaned = storage.cleanup_expired().await.expect("cleanup_expired should succeed");

        assert_eq!(cleaned, 1, "should clean exactly 1 expired upload");

        let active = storage.get_progress(&active_upload).await.expect("get_progress should succeed");

        assert!(active.is_some(), "active upload should still exist");

        let expired = storage.get_progress(&expired_upload).await.expect("get_progress should succeed");

        assert!(expired.is_none(), "expired upload should be removed");

        cleanup_upload(&pool, &active_upload).await;
    }

    #[tokio::test]
    async fn test_round_trip_full_upload_flow() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let upload_id = format!("upload-roundtrip-{suffix}");
        let user_id = format!("@roundtrip_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;
        cleanup_upload(&pool, &upload_id).await;

        let now = current_timestamp_millis();
        let expires_at = now + 3600000;

        // Step 1: Create the upload session
        storage
            .create_upload(CreateChunkedUploadRequest {
                upload_id: upload_id.clone(),
                user_id: user_id.clone(),
                filename: Some("roundtrip.bin".to_string()),
                content_type: Some("application/octet-stream".to_string()),
                total_size: Some(3),
                total_chunks: 3,
                created_ts: now,
                expires_at,
            })
            .await
            .expect("create_upload should succeed");

        // Step 2: Store chunks; each store refreshes progress in the same tx.
        let chunks: Vec<Vec<u8>> = vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()];
        for (i, chunk) in chunks.iter().enumerate() {
            storage
                .store_chunk(StoreUploadChunkRequest {
                    upload_id: upload_id.clone(),
                    chunk_index: i as i32,
                    chunk_data: chunk.clone(),
                    chunk_size: chunk.len() as i64,
                    created_ts: now + i as i64,
                })
                .await
                .expect("store_chunk should succeed");
        }

        // Step 3: Verify progress after all chunks
        let progress =
            storage.get_progress(&upload_id).await.expect("get_progress should succeed").expect("upload should exist");

        assert_eq!(progress.uploaded_chunks, 3);
        assert_eq!(progress.uploaded_size, 3);
        // When all chunks are uploaded, status becomes 'complete'
        assert_eq!(progress.status, "complete");

        // Step 4: Load chunk data and verify content
        let loaded_chunks = storage.load_chunk_data(&upload_id, 3).await.expect("load_chunk_data should succeed");

        assert_eq!(loaded_chunks.len(), 3);
        assert_eq!(loaded_chunks[0], b"a");
        assert_eq!(loaded_chunks[1], b"b");
        assert_eq!(loaded_chunks[2], b"c");

        // Combined data should match
        let combined: Vec<u8> = loaded_chunks.iter().flatten().copied().collect();
        assert_eq!(combined, b"abc");

        // Step 5: Finalize
        storage.finalize_upload(&upload_id, current_timestamp_millis()).await.expect("finalize_upload should succeed");

        let finalized = storage
            .get_progress(&upload_id)
            .await
            .expect("get_progress should succeed")
            .expect("upload should still exist");

        assert_eq!(finalized.status, "finalized");
        assert_eq!(finalized.filename.as_deref(), Some("roundtrip.bin"));

        let chunks_after = storage.load_chunk_data(&upload_id, 3).await.expect("load_chunk_data should succeed");

        assert!(chunks_after.is_empty(), "chunks should be cleaned after finalize");

        cleanup_upload(&pool, &upload_id).await;
    }

    /// PERF-07 gate: cleanup must drain the backlog page by page. One row over a
    /// page proves a single-page implementation leaves expired uploads behind
    /// while still reporting a partial count.
    #[tokio::test]
    async fn test_cleanup_expired_pages_through_every_batch() {
        let (_isolated, pool) = test_pool().await;
        let storage = ChunkedUploadStorage::new(&pool);
        let suffix = uuid::Uuid::new_v4();
        let user_id = format!("@expired-backlog_{suffix}:example.com");

        ensure_test_user(&pool, &user_id).await;

        let backlog = EXPIRED_UPLOAD_CLEANUP_PAGE + 1;
        let now = current_timestamp_millis();
        let mut created = Vec::new();
        for index in 0..backlog {
            let upload_id = format!("upload-backlog-{index}-{suffix}");
            cleanup_upload(&pool, &upload_id).await;
            storage
                .create_upload(CreateChunkedUploadRequest {
                    upload_id: upload_id.clone(),
                    user_id: user_id.clone(),
                    filename: None,
                    content_type: None,
                    total_size: None,
                    total_chunks: 1,
                    created_ts: now - 7200000,
                    expires_at: now - 3600000,
                })
                .await
                .expect("create expired upload should succeed");
            created.push(upload_id);
        }

        let cleaned = storage.cleanup_expired().await.expect("cleanup_expired should succeed");

        assert_eq!(cleaned, backlog as u64, "cleanup must drain every page, not just the first");

        for upload_id in &created {
            let progress = storage.get_progress(upload_id).await.expect("get_progress should succeed");
            assert!(progress.is_none(), "expired upload {upload_id} should be removed");
        }
    }
}
