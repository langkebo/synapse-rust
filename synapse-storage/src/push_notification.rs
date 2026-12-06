use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use tracing::info;

/// `PushDevice` 结构体映射数据库 push_device 表。
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct PushDevice {
    /// The `id` field.
    pub id: i64,
    /// The `user_id` field.
    pub user_id: String,
    /// The `device_id` field.
    pub device_id: String,
    /// The `push_token` field.
    pub push_token: String,
    /// The `push_type` field.
    pub push_type: String,
    /// The `app_id` field.
    pub app_id: Option<String>,
    /// The `platform` field.
    pub platform: Option<String>,
    /// The `platform_version` field.
    pub platform_version: Option<String>,
    /// The `app_version` field.
    pub app_version: Option<String>,
    /// The `locale` field.
    pub locale: Option<String>,
    /// The `timezone` field.
    pub timezone: Option<String>,
    /// The `is_enabled` field.
    pub is_enabled: bool,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
    #[sqlx(rename = "last_used_at")]
    /// The `last_used_ts` field.
    pub last_used_ts: Option<i64>,
    /// The `last_error` field.
    pub last_error: Option<String>,
    /// The `error_count` field.
    pub error_count: i32,
    /// The `metadata` field.
    pub metadata: serde_json::Value,
}

/// The `PushNotificationQueue` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct PushNotificationQueue {
    /// The `id` field.
    pub id: i64,
    /// The `user_id` field.
    pub user_id: String,
    /// The `device_id` field.
    pub device_id: String,
    /// The `event_id` field.
    pub event_id: Option<String>,
    /// The `room_id` field.
    pub room_id: Option<String>,
    /// The `notification_type` field.
    pub notification_type: Option<String>,
    /// The `content` field.
    pub content: serde_json::Value,
    /// The `priority` field.
    pub priority: i32,
    /// The `status` field.
    pub status: String,
    /// The `attempts` field.
    pub attempts: i32,
    /// The `max_attempts` field.
    pub max_attempts: i32,
    /// The `next_attempt_at` field.
    pub next_attempt_at: Option<i64>,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `sent_at` field.
    pub sent_at: Option<i64>,
    /// The `error_message` field.
    pub error_message: Option<String>,
}

/// The `PushNotificationLog` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct PushNotificationLog {
    /// The `id` field.
    pub id: i64,
    /// The `user_id` field.
    pub user_id: String,
    /// The `device_id` field.
    pub device_id: String,
    /// The `event_id` field.
    pub event_id: Option<String>,
    /// The `room_id` field.
    pub room_id: Option<String>,
    /// The `notification_type` field.
    pub notification_type: Option<String>,
    /// The `push_type` field.
    pub push_type: String,
    /// The `sent_at` field.
    pub sent_at: Option<i64>,
    /// The `is_success` field.
    pub is_success: bool,
    /// The `error_message` field.
    pub error_message: Option<String>,
    /// The `provider_response` field.
    pub provider_response: Option<String>,
    /// The `response_time_ms` field.
    pub response_time_ms: Option<i32>,
    /// The `metadata` field.
    pub metadata: serde_json::Value,
}

/// One row of the global push provider configuration (`push_config`).
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct PushConfigEntry {
    /// The `config_key` field (e.g. `fcm.enabled`).
    pub config_key: String,
    /// The `config_value` field.
    pub config_value: String,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
}

/// The `RegisterDeviceRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterDeviceRequest {
    /// The `user_id` field.
    pub user_id: String,
    /// The `device_id` field.
    pub device_id: String,
    /// The `push_token` field.
    pub push_token: String,
    /// The `push_type` field.
    pub push_type: String,
    /// The `app_id` field.
    pub app_id: Option<String>,
    /// The `platform` field.
    pub platform: Option<String>,
    /// The `platform_version` field.
    pub platform_version: Option<String>,
    /// The `app_version` field.
    pub app_version: Option<String>,
    /// The `locale` field.
    pub locale: Option<String>,
    /// The `timezone` field.
    pub timezone: Option<String>,
    /// The `metadata` field.
    pub metadata: Option<serde_json::Value>,
}

/// The `QueueNotificationRequest` struct.
#[derive(Debug, Clone, Deserialize)]
pub struct QueueNotificationRequest {
    /// The `user_id` field.
    pub user_id: String,
    /// The `device_id` field.
    pub device_id: String,
    /// The `event_id` field.
    pub event_id: Option<String>,
    /// The `room_id` field.
    pub room_id: Option<String>,
    /// The `notification_type` field.
    pub notification_type: Option<String>,
    /// The `content` field.
    pub content: serde_json::Value,
    /// The `priority` field.
    pub priority: i32,
}

/// The `CreateNotificationLogRequest` struct.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct CreateNotificationLogRequest {
    /// The `user_id` field.
    pub user_id: String,
    /// The `device_id` field.
    pub device_id: String,
    /// The `event_id` field.
    pub event_id: Option<String>,
    /// The `room_id` field.
    pub room_id: Option<String>,
    /// The `notification_type` field.
    pub notification_type: Option<String>,
    /// The `push_type` field.
    pub push_type: String,
    /// The `is_success` field.
    pub is_success: bool,
    /// The `error_message` field.
    pub error_message: Option<String>,
    /// The `provider_response` field.
    pub provider_response: Option<String>,
    /// The `response_time_ms` field.
    pub response_time_ms: Option<i32>,
}

impl CreateNotificationLogRequest {
    /// See [`new`].
    pub fn new(
        user_id: impl Into<String>,
        device_id: impl Into<String>,
        push_type: impl Into<String>,
        is_success: bool,
    ) -> Self {
        Self {
            user_id: user_id.into(),
            device_id: device_id.into(),
            push_type: push_type.into(),
            is_success,
            ..Default::default()
        }
    }

    /// See [`event_id`].
    pub fn event_id(mut self, event_id: impl Into<String>) -> Self {
        self.event_id = Some(event_id.into());
        self
    }

    /// See [`room_id`].
    pub fn room_id(mut self, room_id: impl Into<String>) -> Self {
        self.room_id = Some(room_id.into());
        self
    }

    /// See [`notification_type`].
    pub fn notification_type(mut self, notification_type: impl Into<String>) -> Self {
        self.notification_type = Some(notification_type.into());
        self
    }

    /// See [`error_message`].
    pub fn error_message(mut self, error_message: impl Into<String>) -> Self {
        self.error_message = Some(error_message.into());
        self
    }

    /// See [`provider_response`].
    pub fn provider_response(mut self, provider_response: impl Into<String>) -> Self {
        self.provider_response = Some(provider_response.into());
        self
    }

    /// See [`response_time_ms`].
    pub fn response_time_ms(mut self, response_time_ms: i32) -> Self {
        self.response_time_ms = Some(response_time_ms);
        self
    }
}

/// The `PushNotificationStorage` struct.
#[derive(Debug, Clone)]
pub struct PushNotificationStorage {
    pool: Arc<PgPool>,
}

impl PushNotificationStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// See [`register_device`].
    pub async fn register_device(&self, request: RegisterDeviceRequest) -> Result<PushDevice, ApiError> {
        let now = current_timestamp_millis();
        let metadata = request.metadata.unwrap_or(serde_json::json!({}));

        // C18: the struct field is `last_used_ts` with `#[sqlx(rename = "last_used_at")]`,
        // but `query_as!` honours neither `#[sqlx(rename)]` nor `#[sqlx(skip)]` — it
        // builds the struct literal from the *described column names*, so the projection
        // has to carry the alias itself. `RETURNING *` likewise has to be expanded to the
        // struct's exact column set (extra column ⇒ E0560).
        let row = sqlx::query_as!(
            PushDevice,
            r#"
            INSERT INTO push_device (
                user_id, device_id, push_token, push_type, app_id, platform,
                platform_version, app_version, locale, timezone, created_ts, updated_ts, metadata
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11, $12)
            ON CONFLICT (user_id, device_id) DO UPDATE SET
                push_token = $3,
                push_type = $4,
                app_id = $5,
                platform = $6,
                platform_version = $7,
                app_version = $8,
                locale = $9,
                timezone = $10,
                updated_ts = $11,
                is_enabled = true,
                metadata = $12
            RETURNING
                id, user_id, device_id, push_token, push_type, app_id, platform,
                platform_version, app_version, locale, timezone, is_enabled,
                created_ts, updated_ts, last_used_at AS "last_used_ts", last_error,
                error_count, metadata
            "#,
            request.user_id.as_str(),
            request.device_id.as_str(),
            request.push_token.as_str(),
            request.push_type.as_str(),
            request.app_id.as_deref(),
            request.platform.as_deref(),
            request.platform_version.as_deref(),
            request.app_version.as_deref(),
            request.locale.as_deref(),
            request.timezone.as_deref(),
            now,
            &metadata,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to register device", e))?;

        info!("Registered push device: {} for user: {}", request.device_id, request.user_id);
        Ok(row)
    }

    /// See [`unregister_device`].
    pub async fn unregister_device(&self, user_id: &str, device_id: &str) -> Result<(), ApiError> {
        sqlx::query!(
            "UPDATE push_device SET is_enabled = false WHERE user_id = $1 AND device_id = $2 AND is_enabled = TRUE",
            user_id,
            device_id,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to unregister device", e))?;

        info!("Unregistered push device: {} for user: {}", device_id, user_id);
        Ok(())
    }

    /// See [`get_user_devices`].
    pub async fn get_user_devices(&self, user_id: &str) -> Result<Vec<PushDevice>, ApiError> {
        let rows = sqlx::query_as!(
            PushDevice,
            r#"
                SELECT id, user_id, device_id, push_token, push_type, app_id, platform,
                    platform_version, app_version, locale, timezone, is_enabled,
                    created_ts, updated_ts, last_used_at AS "last_used_ts", last_error,
                    error_count, metadata
                FROM push_device WHERE user_id = $1 AND is_enabled = true
                "#,
            user_id,
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get user devices", e))?;

        Ok(rows)
    }

    /// See [`get_device`].
    pub async fn get_device(&self, user_id: &str, device_id: &str) -> Result<Option<PushDevice>, ApiError> {
        let row = sqlx::query_as!(
            PushDevice,
            r#"
            SELECT id, user_id, device_id, push_token, push_type, app_id, platform,
                platform_version, app_version, locale, timezone, is_enabled,
                created_ts, updated_ts, last_used_at AS "last_used_ts", last_error,
                error_count, metadata
            FROM push_device WHERE user_id = $1 AND device_id = $2 AND is_enabled = true
            "#,
            user_id,
            device_id,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get device", e))?;

        Ok(row)
    }

    /// See [`update_device_last_used`].
    pub async fn update_device_last_used(&self, user_id: &str, device_id: &str) -> Result<(), ApiError> {
        let now = current_timestamp_millis();

        sqlx::query!(
            "UPDATE push_device SET last_used_at = $1, updated_ts = $1 WHERE user_id = $2 AND device_id = $3",
            now,
            user_id,
            device_id,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to update device last used", e))?;

        Ok(())
    }

    /// See [`record_device_error`].
    pub async fn record_device_error(&self, user_id: &str, device_id: &str, error: &str) -> Result<(), ApiError> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r"
            UPDATE push_device
            SET last_error = $1, error_count = error_count + 1, updated_ts = $4
            WHERE user_id = $2 AND device_id = $3
            ",
            error,
            user_id,
            device_id,
            now,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to record device error", e))?;

        Ok(())
    }

    /// See [`queue_notification`].
    pub async fn queue_notification(
        &self,
        request: QueueNotificationRequest,
    ) -> Result<PushNotificationQueue, ApiError> {
        let now_ms = current_timestamp_millis();

        // `content` is nullable in the catalog (`jsonb DEFAULT '{}'`, no NOT NULL) while
        // the struct field is a plain `serde_json::Value` ⇒ `AS "content!"`.
        let row = sqlx::query_as!(
            PushNotificationQueue,
            r#"
            INSERT INTO push_notification_queue (
                user_id, device_id, event_id, room_id, notification_type, content, priority, status, next_attempt_at, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending', $8, $9)
            RETURNING
                id, user_id, device_id, event_id, room_id, notification_type,
                content AS "content!", priority, status, attempts, max_attempts,
                next_attempt_at, created_ts, sent_at, error_message
            "#,
            request.user_id.as_str(),
            request.device_id.as_str(),
            request.event_id.as_deref(),
            request.room_id.as_deref(),
            request.notification_type.as_deref(),
            &request.content,
            request.priority,
            now_ms,
            now_ms,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to queue notification", e))?;

        Ok(row)
    }

    /// P2: Batch-insert push notifications using a single multi-row INSERT.
    /// Each request becomes one row; all rows share the same timestamp for
    /// consistent ordering semantics.
    pub async fn queue_notifications_batch(
        &self,
        requests: &[QueueNotificationRequest],
    ) -> Result<Vec<PushNotificationQueue>, ApiError> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }

        let now_ms = current_timestamp_millis();

        let mut query_builder: sqlx::QueryBuilder<'_, sqlx::Postgres> = sqlx::QueryBuilder::new(
            r#"
            INSERT INTO push_notification_queue (
                user_id, device_id, event_id, room_id, notification_type, content, priority, status, next_attempt_at, created_ts
            ) "#,
        );

        for (i, _req) in requests.iter().enumerate() {
            if i == 0 {
                query_builder.push(" VALUES ");
            } else {
                query_builder.push(", ");
            }
            let bi = i * 10;
            query_builder
                .push("($")
                .push((bi + 1).to_string())
                .push(", $")
                .push((bi + 2).to_string())
                .push(", $")
                .push((bi + 3).to_string())
                .push(", $")
                .push((bi + 4).to_string())
                .push(", $")
                .push((bi + 5).to_string())
                .push(", $")
                .push((bi + 6).to_string())
                .push(", $")
                .push((bi + 7).to_string())
                .push(", 'pending', $")
                .push((bi + 8).to_string())
                .push(", $")
                .push((bi + 9).to_string())
                .push(")");
        }

        query_builder.push(" RETURNING *");

        let mut q = query_builder.build_query_as::<PushNotificationQueue>();
        for req in requests {
            q = q.bind(&req.user_id)
                .bind(&req.device_id)
                .bind(&req.event_id)
                .bind(&req.room_id)
                .bind(&req.notification_type)
                .bind(&req.content)
                .bind(req.priority)
                .bind(now_ms)  // next_attempt_at
                .bind(now_ms); // created_ts
        }

        let rows = q
            .fetch_all(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to batch-queue notifications", e))?;

        Ok(rows)
    }

    /// See [`get_pending_notifications`].
    ///
    /// Claiming is done in a transaction: the `FOR UPDATE SKIP LOCKED` rows are
    /// immediately pushed out of the eligibility window by moving
    /// `next_attempt_at` forward. This keeps the original SELECT text (and its
    /// offline SQLx cache) while preventing two workers from claiming the same
    /// row. If the worker crashes before acknowledging, the lease expires and
    /// the row becomes eligible again.
    pub async fn get_pending_notifications(&self, limit: i32) -> Result<Vec<PushNotificationQueue>, ApiError> {
        /// How long a claimed batch stays invisible to other workers.
        const CLAIM_LEASE_MS: i64 = 300_000;

        let now_ms = current_timestamp_millis();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to begin push claim transaction", e))?;

        let rows = sqlx::query_as!(
            PushNotificationQueue,
            r#"
            SELECT id, user_id, device_id, event_id, room_id, notification_type,
                content AS "content!", priority, status, attempts, max_attempts,
                next_attempt_at, created_ts, sent_at, error_message
            FROM push_notification_queue
            WHERE status = 'pending' AND next_attempt_at <= $1
            ORDER BY priority DESC, created_ts ASC
            LIMIT $2
            FOR UPDATE SKIP LOCKED
            "#,
            now_ms,
            // PG types `LIMIT $2` as BIGINT while the signature takes `i32`; the old
            // `.bind()` sent INT4 and relied on PG's implicit widening cast. The `as i64`
            // cast also acts as the macro's type override, so no ty_match check runs.
            limit as i64,
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get pending notifications", e))?;

        if !rows.is_empty() {
            let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
            let lease_until = now_ms.saturating_add(CLAIM_LEASE_MS);
            sqlx::query!(
                "UPDATE push_notification_queue SET next_attempt_at = $1 WHERE id = ANY($2)",
                lease_until,
                &ids,
            )
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to claim pending notifications", e))?;
        }

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit push claim transaction", e))?;

        Ok(rows)
    }

    /// See [`mark_notification_sent`].
    pub async fn mark_notification_sent(&self, id: i64) -> Result<(), ApiError> {
        let now_ms = current_timestamp_millis();

        sqlx::query!("UPDATE push_notification_queue SET status = 'sent', sent_at = $1 WHERE id = $2", now_ms, id,)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to mark notification sent", e))?;

        Ok(())
    }

    /// See [`mark_notification_failed`].
    pub async fn mark_notification_failed(&self, id: i64, error: &str, retry: bool) -> Result<(), ApiError> {
        let now_ms = current_timestamp_millis();

        if retry {
            let retry_at = now_ms + 60_000; // 60 seconds from now
            let result = sqlx::query!(
                r"
                UPDATE push_notification_queue
                SET status = 'pending', attempts = attempts + 1, error_message = $1, next_attempt_at = $2
                WHERE id = $3 AND attempts < max_attempts
                ",
                error,
                retry_at,
                id,
            )
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to mark notification for retry", e))?;

            // The WHERE clause matched nothing: attempts already reached
            // `max_attempts`. Without this branch the row would stay `pending`
            // forever and be re-delivered on every poll.
            if result.rows_affected() == 0 {
                sqlx::query!(
                    "UPDATE push_notification_queue SET status = 'failed', error_message = $1 \
                     WHERE id = $2 AND status = 'pending'",
                    error,
                    id,
                )
                .execute(&*self.pool)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to mark exhausted notification failed", e))?;
            }
        } else {
            sqlx::query!(
                "UPDATE push_notification_queue SET status = 'failed', error_message = $1 WHERE id = $2",
                error,
                id,
            )
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to mark notification failed", e))?;
        }

        Ok(())
    }

    /// See [`create_notification_log`].
    pub async fn create_notification_log(
        &self,
        request: &CreateNotificationLogRequest,
    ) -> Result<PushNotificationLog, ApiError> {
        // `push_notification_log.created_ts` is `BIGINT NOT NULL` with no default, so
        // omitting it made every delivery log write fail with 23502 — which then
        // flipped already-delivered pushes into the retry path.
        // `push_notification_log` carries eight more columns than the struct maps
        // (`pushkey`, `status`, `retry_count`, `last_attempt_at`, `created_ts`, …), so
        // `RETURNING *` has to be replaced by the struct's exact column set; `push_type`
        // and `is_success` are nullable in the catalog while the fields are not ⇒ `!`.
        //
        // D-33: this method is only called *after* the push attempt has been made, so
        // "sent" and "logged" are the same instant; `sent_at` used to stay NULL for every
        // row, which made `cleanup_old_logs`'s `WHERE sent_at < $1` a no-op and left the
        // append-only table unbounded. It is now written alongside `created_ts`.
        let now = current_timestamp_millis();
        let row = sqlx::query_as!(
            PushNotificationLog,
            r#"
            INSERT INTO push_notification_log (
                user_id, device_id, event_id, room_id, notification_type, push_type,
                is_success, error_message, provider_response, response_time_ms, created_ts, sent_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11)
            RETURNING
                id, user_id, device_id, event_id, room_id, notification_type,
                push_type AS "push_type!", sent_at, is_success AS "is_success!",
                error_message, provider_response, response_time_ms, metadata
            "#,
            request.user_id.as_str(),
            request.device_id.as_str(),
            request.event_id.as_deref(),
            request.room_id.as_deref(),
            request.notification_type.as_deref(),
            request.push_type.as_str(),
            request.is_success,
            request.error_message.as_deref(),
            request.provider_response.as_deref(),
            request.response_time_ms,
            now,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create notification log", e))?;

        Ok(row)
    }

    /// See [`get_config`].
    pub async fn get_config(&self, config_key: &str) -> Result<Option<String>, ApiError> {
        let row = sqlx::query_scalar!("SELECT config_value FROM push_config WHERE config_key = $1", config_key)
            .fetch_optional(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get config", e))?;

        Ok(row)
    }

    /// See [`get_config_as_bool`].
    pub async fn get_config_as_bool(&self, config_key: &str, default: bool) -> Result<bool, ApiError> {
        let value = self.get_config(config_key).await?;

        Ok(match value {
            Some(v) => v.to_lowercase() == "true",
            None => default,
        })
    }

    /// See [`get_config_as_int`].
    pub async fn get_config_as_int(&self, config_key: &str, default: i32) -> Result<i32, ApiError> {
        let value = self.get_config(config_key).await?;

        Ok(match value {
            Some(v) => v.parse().unwrap_or(default),
            None => default,
        })
    }

    /// See [`list_config`].
    pub async fn list_config(&self) -> Result<Vec<PushConfigEntry>, ApiError> {
        sqlx::query_as!(
            PushConfigEntry,
            "SELECT config_key, config_value, updated_ts FROM push_config ORDER BY config_key",
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to list push config", e))
    }

    /// See [`set_config`].
    pub async fn set_config(&self, config_key: &str, config_value: &str) -> Result<PushConfigEntry, ApiError> {
        let now = current_timestamp_millis();

        sqlx::query_as!(
            PushConfigEntry,
            r"
            INSERT INTO push_config (config_key, config_value, created_ts, updated_ts)
            VALUES ($1, $2, $3, $3)
            ON CONFLICT (config_key) DO UPDATE
                SET config_value = EXCLUDED.config_value, updated_ts = EXCLUDED.updated_ts
            RETURNING config_key, config_value, updated_ts
            ",
            config_key,
            config_value,
            now,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to set push config", e))
    }

    /// See [`delete_config`].
    pub async fn delete_config(&self, config_key: &str) -> Result<bool, ApiError> {
        let result = sqlx::query!("DELETE FROM push_config WHERE config_key = $1", config_key)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete push config", e))?;

        Ok(result.rows_affected() > 0)
    }

    /// See [`cleanup_old_logs`].
    pub async fn cleanup_old_logs(&self, days: i32) -> Result<u64, ApiError> {
        let cutoff_ms = current_timestamp_millis() - (days as i64 * 86_400_000);

        // D-33: rows written before `sent_at` was populated carry NULL there, and
        // `NULL < $1` is NULL — so a bare `sent_at < $1` silently matched nothing and the
        // retention endpoint always reported `{"cleaned":0}`. `created_ts` is NOT NULL and
        // is the same instant for every row this crate writes, so it is the fallback.
        let result =
            sqlx::query!("DELETE FROM push_notification_log WHERE COALESCE(sent_at, created_ts) < $1", cutoff_ms)
                .execute(&*self.pool)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to cleanup logs", e))?;

        info!("Cleaned up {} old notification logs", result.rows_affected());
        Ok(result.rows_affected())
    }

    /// Get room notifications for a user.
    pub async fn get_room_notifications(
        &self,
        user_id: &str,
        room_id: &str,
        limit: i64,
    ) -> Result<Vec<RoomNotification>, sqlx::Error> {
        sqlx::query_as!(
            RoomNotification,
            r"
            SELECT event_id, room_id, ts, notification_type, profile_tag, is_read
            FROM notifications
            WHERE user_id = $1 AND room_id = $2
            ORDER BY ts DESC
            LIMIT $3
            ",
            user_id,
            room_id,
            limit,
        )
        .fetch_all(&*self.pool)
        .await
    }
}

// ---------------------------------------------------------------------------
// Room notification model
// ---------------------------------------------------------------------------

/// The `RoomNotification` struct.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RoomNotification {
    /// The `event_id` field.
    pub event_id: Option<String>,
    /// The `room_id` field.
    pub room_id: Option<String>,
    /// The `ts` field.
    pub ts: Option<i64>,
    /// The `notification_type` field.
    pub notification_type: Option<String>,
    /// The `profile_tag` field (规范语义：命中的推送规则的 profile tag)。
    pub profile_tag: Option<String>,
    /// The `is_read` field.
    pub is_read: Option<bool>,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod db_tests;
