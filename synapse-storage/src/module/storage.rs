use super::*;

impl ModuleStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// See [`register_module`].
    #[instrument(skip(self))]
    pub async fn register_module(&self, request: CreateModuleRequest) -> Result<Module, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            Module,
            r#"
            INSERT INTO modules (
                module_name, module_type, version, description, is_enabled, priority, config, created_ts, updated_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
            RETURNING id, module_name, module_type, version, description,
                is_enabled AS "is_enabled!", priority AS "priority!", config,
                created_ts, updated_ts, last_executed_ts, execution_count, error_count, last_error
            "#,
            request.module_name.as_str(),
            request.module_type.as_str(),
            request.version.as_str(),
            request.description.as_deref(),
            request.is_enabled.unwrap_or(true),
            request.priority.unwrap_or(100),
            request.config.as_ref(),
            now
        )
        .fetch_one(&*self.pool)
        .await?;

        info!("Registered module: {} ({})", request.module_name, request.module_type);
        Ok(row)
    }

    /// See [`get_module`].
    #[instrument(skip(self))]
    pub async fn get_module(&self, module_name: &str) -> Result<Option<Module>, sqlx::Error> {
        let row = sqlx::query_as!(
            Module,
            r#"
            SELECT id, module_name, module_type, version, description,
                is_enabled AS "is_enabled!", priority AS "priority!", config,
                created_ts, updated_ts, last_executed_ts, execution_count, error_count, last_error
            FROM modules WHERE module_name = $1
            "#,
            module_name
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_modules_by_type`].
    #[instrument(skip(self))]
    pub async fn get_modules_by_type(&self, module_type: &str) -> Result<Vec<Module>, sqlx::Error> {
        let rows = sqlx::query_as!(
            Module,
            r#"
            SELECT id, module_name, module_type, version, description,
                is_enabled AS "is_enabled!", priority AS "priority!", config,
                created_ts, updated_ts, last_executed_ts, execution_count, error_count, last_error
            FROM modules WHERE module_type = $1 AND is_enabled = true ORDER BY priority ASC
            "#,
            module_type
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`get_all_modules`].
    #[instrument(skip(self))]
    pub async fn get_all_modules(
        &self,
        limit: i64,
        from: Option<String>,
    ) -> Result<(Vec<Module>, Option<String>), sqlx::Error> {
        let decoded = from.as_deref().and_then(decode_module_cursor);
        let cursor_module_type = decoded.map(|(module_type, _, _)| module_type);
        let cursor_priority = decoded.map(|(_, priority, _)| priority);
        let cursor_module_name = decoded.map(|(_, _, module_name)| module_name);
        let rows = sqlx::query_as!(
            Module,
            r#"
            SELECT id, module_name, module_type, version, description,
                is_enabled AS "is_enabled!", priority AS "priority!", config,
                created_ts, updated_ts, last_executed_ts, execution_count, error_count, last_error
            FROM modules
             WHERE ($2::TEXT IS NULL AND $3::INT4 IS NULL AND $4::TEXT IS NULL)
                OR module_type > $2
                OR (module_type = $2 AND priority > $3)
                OR (module_type = $2 AND priority = $3 AND module_name > $4)
             ORDER BY module_type ASC, priority ASC, module_name ASC
             LIMIT $1
            "#,
            limit,
            cursor_module_type,
            cursor_priority,
            cursor_module_name
        )
        .fetch_all(&*self.pool)
        .await?;

        let next_from = if rows.len() as i64 == limit {
            rows.last().map(|row| encode_module_cursor(&row.module_type, row.priority, &row.module_name))
        } else {
            None
        };

        Ok((rows, next_from))
    }

    /// See [`update_module_config`].
    #[instrument(skip(self))]
    pub async fn update_module_config(
        &self,
        module_name: &str,
        config: serde_json::Value,
    ) -> Result<Module, sqlx::Error> {
        let row = sqlx::query_as!(
            Module,
            r#"
            UPDATE modules SET config = $2, updated_ts = EXTRACT(EPOCH FROM NOW()) * 1000
            WHERE module_name = $1
            RETURNING id, module_name, module_type, version, description,
                is_enabled AS "is_enabled!", priority AS "priority!", config,
                created_ts, updated_ts, last_executed_ts, execution_count, error_count, last_error
            "#,
            module_name,
            &config
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`enable_module`].
    #[instrument(skip(self))]
    pub async fn enable_module(&self, module_name: &str, is_enabled: bool) -> Result<Module, sqlx::Error> {
        let row = sqlx::query_as!(
            Module,
            r#"
            UPDATE modules SET is_enabled = $2, updated_ts = EXTRACT(EPOCH FROM NOW()) * 1000
            WHERE module_name = $1
            RETURNING id, module_name, module_type, version, description,
                is_enabled AS "is_enabled!", priority AS "priority!", config,
                created_ts, updated_ts, last_executed_ts, execution_count, error_count, last_error
            "#,
            module_name,
            is_enabled
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`delete_module`].
    #[instrument(skip(self))]
    pub async fn delete_module(&self, module_name: &str) -> Result<(), sqlx::Error> {
        sqlx::query!("DELETE FROM modules WHERE module_name = $1", module_name).execute(&*self.pool).await?;

        info!("Deleted module: {}", module_name);
        Ok(())
    }

    /// See [`record_execution`].
    #[instrument(skip(self))]
    pub async fn record_execution(
        &self,
        module_name: &str,
        success: bool,
        error: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();

        sqlx::query!(
            r"
            UPDATE modules SET
                last_executed_ts = $2,
                execution_count = execution_count + 1,
                error_count = CASE WHEN $3 THEN error_count ELSE error_count + 1 END,
                last_error = $4
            WHERE module_name = $1
            ",
            module_name,
            now,
            success,
            error
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`create_spam_check_result`].
    #[instrument(skip(self))]
    pub async fn create_spam_check_result(
        &self,
        request: CreateSpamCheckRequest,
    ) -> Result<SpamCheckResult, sqlx::Error> {
        let now = current_timestamp_millis();
        let score = request.score.unwrap_or(0);

        let row = sqlx::query_as!(
            SpamCheckResult,
            r#"
            INSERT INTO spam_check_results (
                event_id, room_id, sender, event_type, content, result, score,
                reason, checker_module, checked_ts, action_taken, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $10)
            RETURNING id, event_id, room_id, sender, event_type, content, result, score,
                reason, checker_module, checked_ts, action_taken
            "#,
            request.event_id,
            request.room_id,
            request.sender,
            request.event_type,
            request.content,
            request.result,
            score,
            request.reason,
            request.checker_module,
            now,
            request.action_taken
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_spam_check_result`].
    #[instrument(skip(self))]
    pub async fn get_spam_check_result(&self, event_id: &str) -> Result<Option<SpamCheckResult>, sqlx::Error> {
        sqlx::query_as!(
            SpamCheckResult,
            r#"
            SELECT id, event_id, room_id, sender, event_type, content, result, score,
                reason, checker_module, checked_ts, action_taken
            FROM spam_check_results
            WHERE event_id = $1
            ORDER BY checked_ts DESC, id DESC
            LIMIT 1
            "#,
            event_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_spam_check_results_by_sender`].
    #[instrument(skip(self))]
    pub async fn get_spam_check_results_by_sender(
        &self,
        sender: &str,
        limit: i64,
        cursor: Option<(i64, i64)>,
    ) -> Result<(Vec<SpamCheckResult>, Option<String>), sqlx::Error> {
        // `limit + 1` probes for a next page: `next_batch` is set only when provably more data exists.
        let mut rows = sqlx::query_as!(
            SpamCheckResult,
            r#"
            SELECT id, event_id, room_id, sender, event_type, content, result, score,
                reason, checker_module, checked_ts, action_taken
            FROM spam_check_results
            WHERE sender = $1
              AND ($2::BIGINT IS NULL OR checked_ts < $2::BIGINT
                   OR (checked_ts = $2::BIGINT AND id < $3::BIGINT))
            ORDER BY checked_ts DESC, id DESC
            LIMIT $4
            "#,
            sender,
            cursor.map(|c| c.0),
            cursor.map(|c| c.1),
            limit + 1
        )
        .fetch_all(&*self.pool)
        .await?;

        let has_more = rows.len() as i64 > limit;
        if has_more {
            rows.pop();
        }
        let next_batch =
            if has_more { rows.last().map(|row| encode_ts_id_cursor(row.checked_ts, row.id)) } else { None };

        Ok((rows, next_batch))
    }

    /// See [`create_third_party_rule_result`].
    #[instrument(skip(self))]
    pub async fn create_third_party_rule_result(
        &self,
        request: CreateThirdPartyRuleRequest,
    ) -> Result<ThirdPartyRuleResult, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            ThirdPartyRuleResult,
            r#"
            INSERT INTO third_party_rule_results (
                event_id, room_id, sender, event_type, rule_name,
                is_allowed, reason, modified_content, checked_ts, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
            RETURNING id, event_id AS "event_id!", room_id AS "room_id!", sender, event_type, rule_name,
                is_allowed AS "is_allowed!", reason, modified_content, checked_ts
            "#,
            request.event_id,
            request.room_id,
            request.sender,
            request.event_type,
            request.rule_name,
            request.is_allowed,
            request.reason,
            request.modified_content,
            now
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_third_party_rule_results`].
    #[instrument(skip(self))]
    pub async fn get_third_party_rule_results(&self, event_id: &str) -> Result<Vec<ThirdPartyRuleResult>, sqlx::Error> {
        sqlx::query_as!(
            ThirdPartyRuleResult,
            r#"
            SELECT id, event_id AS "event_id!", room_id AS "room_id!", sender, event_type, rule_name,
                is_allowed AS "is_allowed!", reason, modified_content, checked_ts
            FROM third_party_rule_results
            WHERE event_id = $1
            ORDER BY checked_ts DESC, id DESC
            "#,
            event_id
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`create_execution_log`].
    #[instrument(skip(self))]
    pub async fn create_execution_log(
        &self,
        request: CreateExecutionLogRequest,
    ) -> Result<ModuleExecutionLog, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            ModuleExecutionLog,
            r#"
            INSERT INTO module_execution_logs (
                module_name, module_type, event_id, room_id, execution_time_ms, is_success, error_message, metadata, executed_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            RETURNING id, module_name, module_type, event_id, room_id, execution_time_ms,
                is_success, error_message, metadata, executed_ts
            "#,
            request.module_name,
            request.module_type,
            request.event_id,
            request.room_id,
            request.execution_time_ms,
            request.is_success,
            request.error_message,
            request.metadata,
            now
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }
}
