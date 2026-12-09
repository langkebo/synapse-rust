use super::*;

impl BackgroundUpdateStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// See [`create_update`].
    pub async fn create_update(&self, request: CreateBackgroundUpdateRequest) -> Result<BackgroundUpdate, sqlx::Error> {
        let now = current_timestamp_millis();

        // `background_updates.update_name` is `TEXT NOT NULL` with no default and is the
        // column every other statement in this module addresses rows by
        // (`get_update` / `update_status` / `update_progress` / `set_error` /
        // `delete_update` / `retry_failed`). Omitting it made every create fail with
        // 23502 (not-null violation) on the migrated schema. `job_name` is the nullable
        // duplicate of the same value, so both are written from the same parameter ($1).
        //
        // Schema column `depends_on` is JSONB (default '[]'), but
        // CreateBackgroundUpdateRequest.depends_on is Vec<String>. Encode the
        // Vec as a JSON array so sqlx sends it as a JSONB parameter instead of
        // a PostgreSQL text[].
        let depends_on_json: serde_json::Value = match &request.depends_on {
            Some(v) => serde_json::Value::Array(v.iter().map(|s| serde_json::Value::String(s.clone())).collect()),
            None => serde_json::Value::Array(vec![]),
        };

        let row = sqlx::query_as!(
            BackgroundUpdate,
            r#"
            INSERT INTO background_updates (
                update_name, job_name, job_type, description, table_name, column_name, total_items,
                batch_size, sleep_ms, depends_on, metadata, created_ts, status, max_retries
            )
            VALUES ($1, $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'pending', 3)
            RETURNING
                job_name AS "job_name!",
                job_type AS "job_type!",
                description,
                table_name,
                column_name,
                status AS "status!",
                progress AS "progress!",
                total_items AS "total_items!",
                processed_items AS "processed_items!",
                created_ts,
                started_ts,
                completed_ts,
                updated_ts,
                error_message,
                retry_count AS "retry_count!",
                max_retries AS "max_retries!",
                batch_size AS "batch_size!",
                sleep_ms AS "sleep_ms!",
                depends_on,
                metadata
            "#,
            &request.job_name,
            &request.job_type,
            request.description.as_deref(),
            request.table_name.as_deref(),
            request.column_name.as_deref(),
            request.total_items.unwrap_or(0),
            request.batch_size.unwrap_or(100),
            request.sleep_ms.unwrap_or(1000),
            &depends_on_json,
            request.metadata.as_ref(),
            now,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_update`].
    pub async fn get_update(&self, job_name: &str) -> Result<Option<BackgroundUpdate>, sqlx::Error> {
        let row = sqlx::query_as!(
            BackgroundUpdate,
            r#"
            SELECT job_name AS "job_name!", job_type AS "job_type!", description, table_name, column_name,
                   status AS "status!", progress AS "progress!", total_items AS "total_items!",
                   processed_items AS "processed_items!", created_ts, started_ts, completed_ts, updated_ts,
                   error_message, retry_count AS "retry_count!", max_retries AS "max_retries!",
                   batch_size AS "batch_size!", sleep_ms AS "sleep_ms!", depends_on, metadata
            FROM background_updates WHERE update_name = $1
            "#,
            job_name
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_all_updates`].
    pub async fn get_all_updates(
        &self,
        limit: i64,
        from: Option<String>,
    ) -> Result<(Vec<BackgroundUpdate>, Option<String>), sqlx::Error> {
        let decoded = from.as_deref().and_then(decode_background_update_cursor);
        let rows = sqlx::query_as!(
            BackgroundUpdate,
            r#"
            SELECT job_name AS "job_name!", job_type AS "job_type!", description, table_name, column_name,
                   status AS "status!", progress AS "progress!", total_items AS "total_items!",
                   processed_items AS "processed_items!", created_ts, started_ts, completed_ts, updated_ts,
                   error_message, retry_count AS "retry_count!", max_retries AS "max_retries!",
                   batch_size AS "batch_size!", sleep_ms AS "sleep_ms!", depends_on, metadata
            FROM background_updates
            -- STO-18: created_ts 可空，`< $2` 对 NULL 求值为 NULL ⇒ 翻页整批跳过。
            WHERE ($2::BIGINT IS NULL AND $3::TEXT IS NULL)
               OR COALESCE(created_ts, 0) < $2
               OR (COALESCE(created_ts, 0) = $2 AND job_name < $3)
            ORDER BY COALESCE(created_ts, 0) DESC, job_name DESC
            LIMIT $1
            "#,
            limit,
            decoded.map(|(created_ts, _)| created_ts),
            decoded.map(|(_, job_name)| job_name),
        )
        .fetch_all(&*self.pool)
        .await?;

        let next_from = if rows.len() as i64 == limit {
            rows.last().map(|row| encode_background_update_cursor(row.created_ts.unwrap_or(0), &row.job_name))
        } else {
            None
        };

        Ok((rows, next_from))
    }

    /// See [`get_updates_by_status`].
    pub async fn get_updates_by_status(&self, status: &str) -> Result<Vec<BackgroundUpdate>, sqlx::Error> {
        let rows = sqlx::query_as!(
            BackgroundUpdate,
            r#"
            SELECT job_name AS "job_name!", job_type AS "job_type!", description, table_name, column_name,
                   status AS "status!", progress AS "progress!", total_items AS "total_items!",
                   processed_items AS "processed_items!", created_ts, started_ts, completed_ts, updated_ts,
                   error_message, retry_count AS "retry_count!", max_retries AS "max_retries!",
                   batch_size AS "batch_size!", sleep_ms AS "sleep_ms!", depends_on, metadata
            FROM background_updates WHERE status = $1 ORDER BY created_ts ASC, id ASC
            LIMIT $2
            "#,
            status,
            MAX_UPDATES_BY_STATUS
        )
        .fetch_all(&*self.pool)
        .await?;

        if rows.len() as i64 >= MAX_UPDATES_BY_STATUS {
            tracing::warn!(
                status = %status,
                limit = MAX_UPDATES_BY_STATUS,
                "get_updates_by_status hit the row cap; some background updates were not returned"
            );
        }

        Ok(rows)
    }

    /// See [`get_pending_updates`].
    pub async fn get_pending_updates(&self) -> Result<Vec<BackgroundUpdate>, sqlx::Error> {
        self.get_updates_by_status("pending").await
    }

    /// See [`get_running_updates`].
    pub async fn get_running_updates(&self) -> Result<Vec<BackgroundUpdate>, sqlx::Error> {
        self.get_updates_by_status("running").await
    }

    /// See [`update_status`].
    pub async fn update_status(&self, job_name: &str, status: &str) -> Result<Option<BackgroundUpdate>, sqlx::Error> {
        let now = current_timestamp_millis();

        let started_ts = if status == "running" { Some(now) } else { None };

        let completed_ts = if status == "completed" { Some(now) } else { None };

        let row = sqlx::query_as!(
            BackgroundUpdate,
            r#"
            UPDATE background_updates SET
                status = $2,
                started_ts = COALESCE($3, started_ts),
                completed_ts = COALESCE($4, completed_ts),
                updated_ts = $5
            WHERE update_name = $1
            RETURNING
                job_name AS "job_name!",
                job_type AS "job_type!",
                description,
                table_name,
                column_name,
                status AS "status!",
                progress AS "progress!",
                total_items AS "total_items!",
                processed_items AS "processed_items!",
                created_ts,
                started_ts,
                completed_ts,
                updated_ts,
                error_message,
                retry_count AS "retry_count!",
                max_retries AS "max_retries!",
                batch_size AS "batch_size!",
                sleep_ms AS "sleep_ms!",
                depends_on,
                metadata
            "#,
            job_name,
            status,
            started_ts,
            completed_ts,
            now,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`update_progress`].
    pub async fn update_progress(
        &self,
        job_name: &str,
        items_processed: i32,
        total_items: Option<i32>,
    ) -> Result<Option<BackgroundUpdate>, sqlx::Error> {
        let now = current_timestamp_millis();

        // Schema column `progress` is JSONB (default '{}'), so wrap the
        // computed percentage as a JSONB value to keep CASE branch types
        // consistent.
        let row = sqlx::query_as!(
            BackgroundUpdate,
            r#"
            UPDATE background_updates SET
                processed_items = processed_items + $2,
                total_items = COALESCE($3, total_items),
                updated_ts = $4,
                progress = CASE
                    WHEN COALESCE($3, total_items) > 0
                    THEN to_jsonb(ROUND((processed_items + $2)::FLOAT / COALESCE($3, total_items) * 100)::INTEGER)
                    ELSE progress
                END
            WHERE update_name = $1
            RETURNING
                job_name AS "job_name!",
                job_type AS "job_type!",
                description,
                table_name,
                column_name,
                status AS "status!",
                progress AS "progress!",
                total_items AS "total_items!",
                processed_items AS "processed_items!",
                created_ts,
                started_ts,
                completed_ts,
                updated_ts,
                error_message,
                retry_count AS "retry_count!",
                max_retries AS "max_retries!",
                batch_size AS "batch_size!",
                sleep_ms AS "sleep_ms!",
                depends_on,
                metadata
            "#,
            job_name,
            items_processed,
            total_items,
            now,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`set_error`].
    pub async fn set_error(
        &self,
        job_name: &str,
        error_message: &str,
    ) -> Result<Option<BackgroundUpdate>, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            BackgroundUpdate,
            r#"
            UPDATE background_updates SET
                status = 'failed',
                error_message = $2,
                updated_ts = $3,
                retry_count = retry_count + 1
            WHERE update_name = $1
            RETURNING
                job_name AS "job_name!",
                job_type AS "job_type!",
                description,
                table_name,
                column_name,
                status AS "status!",
                progress AS "progress!",
                total_items AS "total_items!",
                processed_items AS "processed_items!",
                created_ts,
                started_ts,
                completed_ts,
                updated_ts,
                error_message,
                retry_count AS "retry_count!",
                max_retries AS "max_retries!",
                batch_size AS "batch_size!",
                sleep_ms AS "sleep_ms!",
                depends_on,
                metadata
            "#,
            job_name,
            error_message,
            now,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`delete_update`].
    pub async fn delete_update(&self, job_name: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query!("DELETE FROM background_updates WHERE update_name = $1", job_name)
            .execute(&*self.pool)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    /// See [`acquire_lock`].
    pub async fn acquire_lock(
        &self,
        job_name: &str,
        locked_by: &str,
        lock_duration_ms: i64,
    ) -> Result<bool, sqlx::Error> {
        let now = current_timestamp_millis();
        let expires = now + lock_duration_ms;

        let result = sqlx::query!(
            r"
            INSERT INTO background_update_locks (lock_name, owner, acquired_ts, expires_at)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (lock_name) DO UPDATE SET
                owner = $2,
                acquired_ts = $3,
                expires_at = $4
            WHERE background_update_locks.expires_at < $3
            ",
            job_name,
            locked_by,
            now,
            expires,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    /// Acquire a background update lock with exponential backoff retry.
    ///
    /// This method retries lock acquisition up to `max_retries` times, with
    /// exponential backoff capped at `max_retry_interval_ms`. This prevents
    /// CPU starvation / DoS under lock contention while still allowing
    /// workers to eventually acquire the lock.
    ///
    /// Aligned with Synapse v1.153.0 which lowered
    /// `WORKER_LOCK_MAX_RETRY_INTERVAL` to 5 seconds.
    ///
    /// Returns `Ok(true)` if the lock was acquired, `Ok(false)` if all
    /// retries were exhausted without acquiring the lock.
    pub async fn acquire_lock_with_retry(
        &self,
        job_name: &str,
        locked_by: &str,
        lock_duration_ms: i64,
        max_retries: u32,
        max_retry_interval_ms: u64,
    ) -> Result<bool, sqlx::Error> {
        // First attempt without delay.
        if self.acquire_lock(job_name, locked_by, lock_duration_ms).await? {
            return Ok(true);
        }

        // Retry with exponential backoff: 100ms, 200ms, 400ms, ..., capped.
        let mut delay_ms: u64 = 100;
        for _attempt in 0..max_retries {
            let sleep_ms = delay_ms.min(max_retry_interval_ms);
            tokio::time::sleep(std::time::Duration::from_millis(sleep_ms)).await;

            if self.acquire_lock(job_name, locked_by, lock_duration_ms).await? {
                return Ok(true);
            }
            delay_ms = delay_ms.saturating_mul(2);
        }

        Ok(false)
    }

    /// See [`is_locked`].
    pub async fn is_locked(&self, job_name: &str) -> Result<bool, sqlx::Error> {
        let now = current_timestamp_millis();

        let count: i64 = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!" FROM background_update_locks WHERE lock_name = $1 AND expires_at > $2"#,
            job_name,
            now,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(count > 0)
    }

    /// See [`cleanup_expired_locks`].
    pub async fn cleanup_expired_locks(&self) -> Result<i64, sqlx::Error> {
        let now = current_timestamp_millis();

        let result =
            sqlx::query!("DELETE FROM background_update_locks WHERE expires_at < $1", now).execute(&*self.pool).await?;

        Ok(result.rows_affected() as i64)
    }

    /// See [`add_history`].
    pub async fn add_history(
        &self,
        job_name: &str,
        status: &str,
        items_processed: i32,
        error_message: Option<&str>,
        metadata: Option<serde_json::Value>,
    ) -> Result<BackgroundUpdateHistory, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            BackgroundUpdateHistory,
            r#"
            INSERT INTO background_update_history (
                job_name, execution_start_ts, execution_end_ts, status, items_processed, error_message, metadata
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            RETURNING id, job_name, execution_start_ts, execution_end_ts, status, items_processed, error_message, metadata
            "#,
            job_name,
            now,
            now,
            status,
            items_processed,
            error_message,
            metadata.as_ref(),
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_history`].
    pub async fn get_history(&self, job_name: &str, limit: i64) -> Result<Vec<BackgroundUpdateHistory>, sqlx::Error> {
        let rows = sqlx::query_as!(
            BackgroundUpdateHistory,
            r#"
            SELECT id, job_name, execution_start_ts, execution_end_ts, status, items_processed, error_message, metadata
            FROM background_update_history WHERE job_name = $1 ORDER BY execution_start_ts DESC, id DESC LIMIT $2
            "#,
            job_name,
            limit,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`retry_failed`].
    pub async fn retry_failed(&self) -> Result<i64, sqlx::Error> {
        let result = sqlx::query!(
            r"
            UPDATE background_updates SET
                status = 'pending',
                error_message = NULL,
                retry_count = retry_count + 1
            WHERE status = 'failed' AND retry_count < max_retries
            ",
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() as i64)
    }

    /// See [`count_by_status`].
    pub async fn count_by_status(&self, status: &str) -> Result<i64, sqlx::Error> {
        let count: i64 =
            sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!" FROM background_updates WHERE status = $1"#, status)
                .fetch_one(&*self.pool)
                .await?;

        Ok(count)
    }

    /// See [`count_all`].
    pub async fn count_all(&self) -> Result<i64, sqlx::Error> {
        let count: i64 = sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!" FROM background_updates"#)
            .fetch_one(&*self.pool)
            .await?;

        Ok(count)
    }

    /// See [`get_stats`].
    pub async fn get_stats(&self, limit: i32) -> Result<Vec<BackgroundUpdateStats>, sqlx::Error> {
        let rows = sqlx::query_as!(
            BackgroundUpdateStats,
            r#"
            SELECT id, job_name, total_updates, completed_updates, failed_updates, last_run_ts, next_run_ts,
                   average_duration_ms, created_ts, updated_ts
            FROM background_update_stats ORDER BY created_ts DESC, id DESC LIMIT $1
            "#,
            limit as i64,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }
}
