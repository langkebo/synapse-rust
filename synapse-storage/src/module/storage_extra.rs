use super::*;

impl ModuleStorage {
    /// See [`get_execution_logs`].
    #[instrument(skip(self))]
    pub async fn get_execution_logs(
        &self,
        module_name: &str,
        limit: i64,
        cursor: Option<(i64, i64)>,
    ) -> Result<(Vec<ModuleExecutionLog>, Option<String>), sqlx::Error> {
        let rows = sqlx::query_as!(
            ModuleExecutionLog,
            r#"
            SELECT id, module_name, module_type, event_id, room_id, execution_time_ms,
                is_success, error_message, metadata, executed_ts
            FROM module_execution_logs
            WHERE module_name = $1
              AND ($2::BIGINT IS NULL OR executed_ts < $2::BIGINT
                   OR (executed_ts = $2::BIGINT AND id < $3::BIGINT))
            ORDER BY executed_ts DESC, id DESC
            LIMIT $4
            "#,
            module_name,
            cursor.map(|c| c.0),
            cursor.map(|c| c.1),
            limit + 1
        )
        .fetch_all(&*self.pool)
        .await?;

        let has_more = rows.len() as i64 > limit;
        let mut rows = rows;
        if has_more {
            rows.pop();
        }
        let next_batch =
            if has_more { rows.last().map(|row| encode_ts_id_cursor(row.executed_ts, row.id)) } else { None };

        Ok((rows, next_batch))
    }

    /// See [`create_account_validity`].
    #[instrument(skip(self))]
    pub async fn create_account_validity(
        &self,
        request: CreateAccountValidityRequest,
    ) -> Result<AccountValidity, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            AccountValidity,
            r#"
            INSERT INTO account_validity (user_id, expiration_at, is_valid, created_ts, updated_ts)
            VALUES ($1, $2, $3, $4, $4)
            ON CONFLICT (user_id) DO UPDATE SET
                expiration_at = EXCLUDED.expiration_at,
                is_valid = EXCLUDED.is_valid,
                updated_ts = EXCLUDED.updated_ts
            RETURNING
                user_id,
                expiration_at,
                last_check_at,
                renewal_token,
                is_valid AS "is_valid!",
                created_ts,
                COALESCE(updated_ts, created_ts) AS "updated_ts!",
                NULL::BIGINT AS "renewal_token_ts"
            "#,
            request.user_id.as_str(),
            request.expiration_at,
            request.is_valid.unwrap_or(true),
            now
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_account_validity`].
    #[instrument(skip(self))]
    pub async fn get_account_validity(&self, user_id: &str) -> Result<Option<AccountValidity>, sqlx::Error> {
        let row = sqlx::query_as!(
            AccountValidity,
            r#"
            SELECT
                user_id,
                expiration_at,
                last_check_at,
                renewal_token,
                is_valid AS "is_valid!",
                created_ts,
                COALESCE(updated_ts, created_ts) AS "updated_ts!",
                NULL::BIGINT AS "renewal_token_ts"
            FROM account_validity
            WHERE user_id = $1
            "#,
            user_id
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`renew_account`].
    #[instrument(skip(self))]
    pub async fn renew_account(
        &self,
        user_id: &str,
        renewal_token: &str,
        new_expiration_at: i64,
    ) -> Result<AccountValidity, sqlx::Error> {
        let row = sqlx::query_as!(
            AccountValidity,
            r#"
            UPDATE account_validity SET
                expiration_at = $3,
                renewal_token = NULL,
                is_valid = true
            WHERE user_id = $1 AND renewal_token = $2
            RETURNING
                user_id,
                expiration_at,
                last_check_at,
                renewal_token,
                is_valid AS "is_valid!",
                created_ts,
                COALESCE(updated_ts, created_ts) AS "updated_ts!",
                NULL::BIGINT AS "renewal_token_ts"
            "#,
            user_id,
            renewal_token,
            new_expiration_at
        )
        .fetch_optional(&*self.pool)
        .await?;

        row.ok_or_else(|| sqlx::Error::RowNotFound)
    }

    /// See [`set_renewal_token`].
    #[instrument(skip(self))]
    pub async fn set_renewal_token(&self, user_id: &str, token: &str) -> Result<(), sqlx::Error> {
        sqlx::query!("UPDATE account_validity SET renewal_token = $2 WHERE user_id = $1", user_id, token)
            .execute(&*self.pool)
            .await?;

        Ok(())
    }

    /// See [`get_expired_accounts`].
    #[instrument(skip(self))]
    pub async fn get_expired_accounts(&self, before_ts: i64) -> Result<Vec<AccountValidity>, sqlx::Error> {
        let rows = sqlx::query_as!(
            AccountValidity,
            r#"
            SELECT
                user_id,
                expiration_at,
                last_check_at,
                renewal_token,
                is_valid AS "is_valid!",
                created_ts,
                COALESCE(updated_ts, created_ts) AS "updated_ts!",
                NULL::BIGINT AS "renewal_token_ts"
            FROM account_validity
            WHERE expiration_at < $1 AND is_valid = true
            "#,
            before_ts
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`create_password_auth_provider`].
    ///
    /// D-40: this used to be a hardcoded `Err(sqlx::Error::RowNotFound)` stub (the backing
    /// table did not exist either), so the registered
    /// `POST /_synapse/admin/v1/password_auth_providers` route could never succeed.
    ///
    /// `provider_name` is UNIQUE and this is the only write path for the table (no PUT/DELETE
    /// route is registered), so POST is an idempotent create-or-update.
    #[instrument(skip(self))]
    pub async fn create_password_auth_provider(
        &self,
        request: CreatePasswordAuthProviderRequest,
    ) -> Result<PasswordAuthProvider, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            PasswordAuthProvider,
            r#"
            INSERT INTO password_auth_providers (
                provider_name, provider_type, config, is_enabled, priority, created_ts, updated_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $6)
            ON CONFLICT (provider_name) DO UPDATE SET
                provider_type = EXCLUDED.provider_type,
                config = EXCLUDED.config,
                is_enabled = EXCLUDED.is_enabled,
                priority = EXCLUDED.priority,
                updated_ts = EXCLUDED.updated_ts
            RETURNING
                id, provider_name, provider_type, config,
                is_enabled AS "is_enabled!", priority AS "priority!",
                created_ts, updated_ts
            "#,
            request.provider_name.as_str(),
            request.provider_type.as_str(),
            request.config,
            request.is_enabled.unwrap_or(true),
            request.priority.unwrap_or(0),
            now,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_password_auth_providers`].
    ///
    /// D-40: this used to return a hardcoded `Ok(vec![])`, so the registered
    /// `GET /_synapse/admin/v1/password_auth_providers` route always answered `[]` no matter
    /// what had been stored. Ordered by `priority` then `provider_name` so repeated reads are
    /// stable (the admin list is a configuration surface, not a cursor-paginated feed).
    #[instrument(skip(self))]
    pub async fn get_password_auth_providers(&self) -> Result<Vec<PasswordAuthProvider>, sqlx::Error> {
        let rows = sqlx::query_as!(
            PasswordAuthProvider,
            r#"
            SELECT id, provider_name, provider_type, config,
                is_enabled AS "is_enabled!", priority AS "priority!",
                created_ts, updated_ts
            FROM password_auth_providers
            ORDER BY priority ASC, provider_name ASC
            "#,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`create_media_callback`].
    #[instrument(skip(self))]
    pub async fn create_media_callback(
        &self,
        request: CreateMediaCallbackRequest,
    ) -> Result<MediaCallback, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            MediaCallback,
            r#"
            INSERT INTO media_callbacks (
                callback_name, callback_type, url, method, headers, is_enabled, timeout_ms, retry_count,
                user_id, created_ts, updated_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10)
            RETURNING id, callback_type, media_id, user_id, status, result, created_ts, completed_ts,
                is_enabled AS "is_enabled!"
            "#,
            request.callback_name.as_str(),
            request.callback_type.as_str(),
            request.url.as_str(),
            request.method.unwrap_or_else(|| "POST".to_string()),
            request.headers.as_ref(),
            request.is_enabled.unwrap_or(true),
            request.timeout_ms.unwrap_or(5000),
            request.retry_count.unwrap_or(3),
            request.user_id.as_str(),
            now
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_media_callbacks`].
    #[instrument(skip(self))]
    pub async fn get_media_callbacks(&self, callback_type: Option<&str>) -> Result<Vec<MediaCallback>, sqlx::Error> {
        let rows = if let Some(cb_type) = callback_type {
            sqlx::query_as!(
                MediaCallback,
                r#"
                SELECT id, callback_type, media_id, user_id, status, result, created_ts, completed_ts,
                    is_enabled AS "is_enabled!"
                FROM media_callbacks WHERE is_enabled = true AND callback_type = $1
                "#,
                cb_type
            )
            .fetch_all(&*self.pool)
            .await?
        } else {
            sqlx::query_as!(
                MediaCallback,
                r#"
                SELECT id, callback_type, media_id, user_id, status, result, created_ts, completed_ts,
                    is_enabled AS "is_enabled!"
                FROM media_callbacks WHERE is_enabled = true
                "#
            )
            .fetch_all(&*self.pool)
            .await?
        };

        Ok(rows)
    }

    /// See [`create_account_data_callback`].
    #[instrument(skip(self))]
    pub async fn create_account_data_callback(
        &self,
        request: CreateAccountDataCallbackRequest,
    ) -> Result<AccountDataCallback, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            AccountDataCallback,
            r#"
            INSERT INTO account_data_callbacks (
                callback_name, config, is_enabled, data_types, created_ts
            )
            VALUES ($1, $2, $3, $4, $5)
            RETURNING id, callback_name, is_enabled AS "is_enabled!", data_types, config, created_ts
            "#,
            request.callback_name.as_str(),
            &request.config,
            request.is_enabled.unwrap_or(true),
            request.data_types.as_deref(),
            now
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_account_data_callbacks`].
    #[instrument(skip(self))]
    pub async fn get_account_data_callbacks(&self) -> Result<Vec<AccountDataCallback>, sqlx::Error> {
        let rows = sqlx::query_as!(
            AccountDataCallback,
            r#"
            SELECT id, callback_name, is_enabled AS "is_enabled!", data_types, config, created_ts
            FROM account_data_callbacks WHERE is_enabled = true ORDER BY created_ts DESC, id DESC
            "#
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }
}
