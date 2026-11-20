use super::*;

impl AdminMediaStorage {
    /// Insert (or refresh) the metadata row for one media item.
    ///
    /// `content_hash` is the upstream/Synapse media content hash produced by
    /// [`synapse_common::content_hash`]; it is nullable only because rows that
    /// predate the column exist (see `get_is_hash_quarantined`).
    ///
    /// `quarantine_status` is `None` for a normal upload and
    /// `Some("quarantined")` when the upload matched an already-quarantined
    /// content hash. The conflict branch deliberately COALESCEs both new
    /// columns instead of overwriting with the incoming `NULL`: re-upserting a
    /// row must not erase a hash or silently lift a quarantine ruling that was
    /// recorded elsewhere.
    // reason: `upsert_media_metadata` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_media_metadata(
        &self,
        media_id: &str,
        server_name: &str,
        content_type: &str,
        file_name: &str,
        size: i64,
        uploader_user_id: &str,
        created_ts: i64,
        content_hash: Option<&str>,
        quarantine_status: Option<&str>,
    ) -> Result<(), ApiError> {
        // R5：`content_hash` / `quarantine_status` 是 `Option<&str>`（**按值**绑到可空列），
        // 不是宏拒绝的 `&Option<T>`。
        sqlx::query!(
            r#"
            INSERT INTO media_metadata
                (media_id, server_name, content_type, file_name, size, uploader_user_id, created_ts,
                 content_hash, quarantine_status)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (media_id) DO UPDATE
            SET content_type = EXCLUDED.content_type,
                file_name = EXCLUDED.file_name,
                size = EXCLUDED.size,
                content_hash = COALESCE(EXCLUDED.content_hash, media_metadata.content_hash),
                quarantine_status = COALESCE(EXCLUDED.quarantine_status, media_metadata.quarantine_status)
            "#,
            media_id,
            server_name,
            content_type,
            file_name,
            size,
            uploader_user_id,
            created_ts,
            content_hash,
            quarantine_status,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(())
    }

    /// `TRUE` iff any `media_metadata` row carries `content_hash` **and** is
    /// currently quarantined.
    ///
    /// This backs hash-level automatic quarantine (upstream
    /// `store.get_is_hash_quarantined`, release-v1.161): once one upload of a
    /// given content is quarantined, every later upload of byte-identical
    /// content is quarantined on write without re-scanning.
    ///
    /// The status predicate is the SQL mirror of [`quarantine_status_to_bool`]
    /// — `'quarantined' | 'true' | '1' | 'yes'` — so `NULL`, `''` and `'no'`
    /// (and any other value, including a manual unquarantine writing `''`) are
    /// **not** quarantined. `IN` never matches `NULL`, which is what makes a
    /// pre-column row with no status non-quarantined.
    ///
    /// `content_hash` itself is never `NULL`-for-unset here: callers only reach
    /// this with a real hash, and rows with `content_hash IS NULL` simply do not
    /// match.
    pub async fn get_is_hash_quarantined(&self, content_hash: &str) -> Result<bool, ApiError> {
        // Static `query_scalar!` on purpose: this is new production SQL, and the
        // SQLx literal-dynamic ratchet (`scripts/ci/sqlx_literal_production_baseline`,
        // `scripts/ci/sqlx_dynamic_ratio_baseline`) must not grow for it.
        //
        // The `EXISTS(...)` column has no relation origin, so sqlx infers it as
        // nullable. It is asserted non-null with `AS "exists!"` rather than left
        // as `Option<bool>` + `unwrap_or(false)`: `EXISTS` can never be `NULL`, and
        // an `unwrap_or` here would be a **fail-open** shape — a `NULL` would read
        // as "not quarantined". (`query_scalar!` does accept the `AS "col!"`
        // override; see `room/mod.rs` / `room/admin.rs`.)
        let quarantined = sqlx::query_scalar!(
            r#"
            SELECT EXISTS (
                SELECT 1 FROM media_metadata
                WHERE content_hash = $1
                  AND quarantine_status IN ('quarantined', 'true', '1', 'yes')
            ) AS "exists!"
            "#,
            content_hash
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(quarantined)
    }

    /// Record (or refresh) the index row for one generated thumbnail variant.
    ///
    /// `width` / `height` are the **requested** dimensions — the same values
    /// that form the cache key and the on-disk file name — not the actual
    /// output size. `generate_thumbnail` clamps output to
    /// `MAX_THUMB_OUTPUT_DIMENSION`, so two different requests can produce the
    /// same output size; keying the index on the output size would make them
    /// collide and overwrite each other.
    ///
    /// `is_animated` mirrors the `_animated` file-name suffix (`.webp`) so an
    /// animated and a static variant of the same media/size/method coexist.
    /// Conflicting rows update the mutable facts (content type / size /
    /// timestamp) rather than inserting a duplicate.
    // reason: 缩略图变体字段逐个来自生成点（缓存键的各个分量），打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_thumbnail(
        &self,
        media_id: &str,
        width: i32,
        height: i32,
        method: &str,
        content_type: &str,
        size: i64,
        created_ts: i64,
        is_animated: bool,
    ) -> Result<(), ApiError> {
        sqlx::query!(
            r#"
            INSERT INTO thumbnails (media_id, width, height, method, content_type, size, created_ts, is_animated)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ON CONFLICT (media_id, width, height, method, is_animated) DO UPDATE
            SET content_type = EXCLUDED.content_type,
                size = EXCLUDED.size,
                created_ts = EXCLUDED.created_ts
            "#,
            media_id,
            width,
            height,
            method,
            content_type,
            size,
            created_ts,
            is_animated,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(())
    }

    /// Drop every thumbnail index row belonging to `media_id`.
    ///
    /// Returns the number of rows deleted. Deleting the media row itself also
    /// cascades here, so this is for callers that remove the on-disk
    /// thumbnails but keep the media row.
    pub async fn delete_thumbnails_for_media(&self, media_id: &str) -> Result<u64, ApiError> {
        let result = sqlx::query!(
            r#"
            DELETE FROM thumbnails
            WHERE media_id = $1
            "#,
            media_id,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(result.rows_affected())
    }

    /// Drop thumbnail index rows created before `before_ts`.
    ///
    /// Used by the mtime-based file sweeps (`cleanup_old_thumbnails` /
    /// `purge_media_cache`) so the index stops advertising files those sweeps
    /// just unlinked. Returns the number of rows deleted.
    pub async fn delete_thumbnails_before(&self, before_ts: i64) -> Result<u64, ApiError> {
        let result = sqlx::query!(
            r#"
            DELETE FROM thumbnails
            WHERE created_ts < $1
            "#,
            before_ts,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(result.rows_affected())
    }
}
