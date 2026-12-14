use super::*;

impl AdminMediaStorage {
    /// See [`get_all_media`].
    pub async fn get_all_media(&self, limit: i64, cursor: Option<MediaCursor>) -> Result<AdminMediaPage, ApiError> {
        // 9 列与 `AdminMediaRow` 9 字段一一对应（可空列 ⇒ `Option` 字段，R4 一致）；
        // 游标两参是 `Option<i64>` / `Option<&str>`，按值绑定。
        let media: Vec<AdminMediaRow> = sqlx::query_as!(
            AdminMediaRow,
            r#"SELECT media_id, content_type, file_name, size, uploader_user_id, created_ts, last_accessed_at, quarantine_status, server_name
               FROM media_metadata
               WHERE ($1::BIGINT IS NULL AND $2::TEXT IS NULL)
                  OR created_ts < $1
                  OR (created_ts = $1 AND media_id < $2)
               ORDER BY created_ts DESC, media_id DESC
               LIMIT $3"#,
            cursor.as_ref().map(|cursor| cursor.created_ts),
            cursor.as_ref().map(|cursor| cursor.media_id.as_str()),
            limit,
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        let next_batch = if media.len() as i64 == limit {
            media.last().map(|row| {
                encode_media_cursor(&MediaCursor { created_ts: row.created_ts, media_id: row.media_id.clone() })
            })
        } else {
            None
        };
        let total = self.count_all_media().await?;

        Ok(AdminMediaPage { media: media.into_iter().map(map_media_row).collect(), next_batch, total })
    }

    /// 全量媒体总数（`AdminMediaPage::total` 的唯一口径，与分页无关）。
    async fn count_all_media(&self) -> Result<i64, ApiError> {
        // R4 ①：聚合在空集上落到 0，`COUNT(*)` 本身非空。
        // 与 `get_media_quota` 共用同一条 SQL（同一个 `.sqlx` 缓存键）。
        sqlx::query_scalar!(r#"SELECT COUNT(*)::BIGINT AS "total_count!" FROM media_metadata"#)
            .fetch_one(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))
    }

    /// See [`get_media_info`].
    pub async fn get_media_info(&self, media_id: &str) -> Result<Option<AdminMediaInfo>, ApiError> {
        let media: Option<AdminMediaRow> = sqlx::query_as!(
            AdminMediaRow,
            r#"SELECT media_id, content_type, file_name, size, uploader_user_id, created_ts, last_accessed_at, quarantine_status, server_name
               FROM media_metadata WHERE media_id = $1"#,
            media_id,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(media.map(map_media_row))
    }

    /// See [`get_media_quota`].
    pub async fn get_media_quota(&self) -> Result<AdminMediaQuotaSummary, ApiError> {
        // R4 ①：`COALESCE(SUM(...), 0)` 没有关系来源 ⇒ sqlx 推成可空；谁保证非空：聚合在空集上
        // 落到字面量 0。
        let total_size =
            sqlx::query_scalar!(r#"SELECT COALESCE(SUM(size), 0)::BIGINT AS "total_size!" FROM media_metadata"#)
                .fetch_one(&*self.pool)
                .await
                .map_err(|e| ApiError::internal_with_cause("Database error", e))?;
        let total_count = self.count_all_media().await?;

        Ok(AdminMediaQuotaSummary { total_size, total_count })
    }

    /// See [`get_user_media`].
    ///
    /// Keyset pagination on `(created_ts, media_id)`; `limit + 1` rows are fetched so
    /// `next_batch` is only returned when another page provably exists.
    pub async fn get_user_media(
        &self,
        user_id: &str,
        limit: i64,
        cursor: Option<MediaCursor>,
    ) -> Result<AdminMediaPage, ApiError> {
        // 后两列是 `NULL::BIGINT` / `NULL::TEXT` 常量（R4 ①：无关系来源 ⇒ 可空），
        // 与 `AdminMediaRow` 的 `Option` 字段一致。
        let mut media: Vec<AdminMediaRow> = sqlx::query_as!(
            AdminMediaRow,
            r#"SELECT media_id, content_type, file_name, size, uploader_user_id, created_ts,
               NULL::BIGINT AS "last_accessed_at: i64",
               NULL::TEXT AS "quarantine_status: String", server_name
               FROM media_metadata WHERE uploader_user_id = $1
                 AND (($2::BIGINT IS NULL AND $3::TEXT IS NULL) OR created_ts < $2
                      OR (created_ts = $2 AND media_id < $3))
               ORDER BY created_ts DESC, media_id DESC LIMIT $4"#,
            user_id,
            cursor.as_ref().map(|cursor| cursor.created_ts),
            cursor.as_ref().map(|cursor| cursor.media_id.as_str()),
            limit + 1
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        let has_more = media.len() as i64 > limit;
        if has_more {
            media.pop();
        }
        let next_batch = if has_more {
            media.last().map(|row| {
                encode_media_cursor(&MediaCursor { created_ts: row.created_ts, media_id: row.media_id.clone() })
            })
        } else {
            None
        };

        // 该用户的全量媒体数（与游标/limit 无关；否则 total 就是当前页长度）。
        let total: i64 =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::BIGINT FROM media_metadata WHERE uploader_user_id = $1")
                .bind(user_id)
                .fetch_one(&*self.pool)
                .await
                .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(AdminMediaPage { media: media.into_iter().map(map_media_row).collect(), next_batch, total })
    }

    /// See [`get_room_media`].
    pub async fn get_room_media(
        &self,
        room_id: &str,
        limit: i64,
        cursor: Option<MediaCursor>,
    ) -> Result<AdminMediaPage, ApiError> {
        // List media in a room: join room_events to find mxc:// URLs in this room,
        // extract the media_id portion, then join media_metadata for details.
        // Only non-encrypted media (content_type not null) is returned.
        //
        // mxc:// URL format: `mxc://server_name/media_id`
        // SUBSTRING(url FROM 7) strips the `mxc://` prefix (6 chars), yielding
        // `server_name/media_id`. SPLIT_PART(..., '/', 2) extracts `media_id`.
        let media: Vec<AdminMediaRow> = sqlx::query_as!(
            AdminMediaRow,
            "SELECT DISTINCT mm.media_id, mm.content_type, mm.file_name, mm.size, mm.uploader_user_id, mm.created_ts, mm.last_accessed_at, mm.quarantine_status, mm.server_name FROM room_events re INNER JOIN media_metadata mm ON mm.media_id = SPLIT_PART(SUBSTRING(re.content->>'url' FROM 7), '/', 2) WHERE re.room_id = $1 AND re.content->>'url' LIKE 'mxc://%%' AND mm.content_type IS NOT NULL AND (($2::BIGINT IS NULL AND $3::TEXT IS NULL) OR mm.created_ts < $2 OR (mm.created_ts = $2 AND mm.media_id < $3)) ORDER BY mm.created_ts DESC, mm.media_id DESC LIMIT $4",
            room_id,
            cursor.as_ref().map(|cursor| cursor.created_ts),
            cursor.as_ref().map(|cursor| cursor.media_id.as_str()),
            limit,
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        let next_batch = if media.len() as i64 == limit {
            media.last().map(|row| {
                encode_media_cursor(&MediaCursor { created_ts: row.created_ts, media_id: row.media_id.clone() })
            })
        } else {
            None
        };

        // 房间内全量媒体数（同一筛选条件、去掉游标；管理端要靠它算总页数）。
        let total: i64 = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(DISTINCT mm.media_id)::BIGINT FROM room_events re INNER JOIN media_metadata mm ON mm.media_id = SPLIT_PART(SUBSTRING(re.content->>'url' FROM 7), '/', 2) WHERE re.room_id = $1 AND re.content->>'url' LIKE 'mxc://%' AND mm.content_type IS NOT NULL",
        )
        .bind(room_id)
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(AdminMediaPage { media: media.into_iter().map(map_media_row).collect(), next_batch, total })
    }
}
