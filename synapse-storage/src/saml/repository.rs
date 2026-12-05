use std::collections::HashMap;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

use synapse_common::error::ApiError;
use tracing::{debug, info};

use super::models::*;

mod auth_events;
mod idp;

/// The `SamlStorage` struct.
pub struct SamlStorage {
    pool: Arc<sqlx::PgPool>,
}

impl SamlStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<sqlx::PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// See [`create_session`].
    pub async fn create_session(&self, request: CreateSamlSessionRequest) -> Result<SamlSession, ApiError> {
        let now = current_timestamp_millis();
        let expires_at = current_timestamp_millis() + request.expires_in_seconds * 1000;
        let attributes_json = serde_json::to_value(&request.attributes).unwrap_or(serde_json::json!({}));

        let row = sqlx::query_as!(
            SamlSession,
            r#"
            INSERT INTO saml_sessions (
                session_id, user_id, name_id, issuer, session_index, attributes,
                created_ts, expires_at, last_used_ts, status
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $7, 'active')
            RETURNING id, session_id, user_id, name_id, issuer, session_index,
                      attributes AS "attributes!", created_ts, expires_at,
                      last_used_ts, status AS "status!"
            "#,
            &request.session_id,
            &request.user_id,
            request.name_id.as_deref(),
            request.issuer.as_deref(),
            request.session_index.as_deref(),
            &attributes_json,
            now,
            expires_at
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create SAML session", e))?;

        info!("Created SAML session: {} for user: {}", request.session_id, request.user_id);
        Ok(row)
    }

    /// See [`get_session`].
    pub async fn get_session(&self, session_id: &str) -> Result<Option<SamlSession>, ApiError> {
        let row = sqlx::query_as!(
            SamlSession,
            r#"SELECT id, session_id, user_id, name_id, issuer, session_index, attributes AS "attributes!", created_ts, expires_at, last_used_ts, status AS "status!" FROM saml_sessions WHERE session_id = $1 AND status = 'active'"#,
            session_id
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get SAML session", e))?;

        Ok(row)
    }

    /// See [`get_session_by_user`].
    pub async fn get_session_by_user(&self, user_id: &str) -> Result<Option<SamlSession>, ApiError> {
        let now = current_timestamp_millis();
        let row = sqlx::query_as!(
            SamlSession,
            r#"
            SELECT id, session_id, user_id, name_id, issuer, session_index, attributes AS "attributes!", created_ts, expires_at, last_used_ts, status AS "status!" FROM saml_sessions
            WHERE user_id = $1 AND status = 'active' AND expires_at > $2
            ORDER BY created_ts DESC, id DESC
            LIMIT 1
            "#,
            user_id,
            now
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get SAML session by user", e))?;

        Ok(row)
    }

    /// See [`update_session_last_used`].
    pub async fn update_session_last_used(&self, session_id: &str) -> Result<(), ApiError> {
        sqlx::query!(
            "UPDATE saml_sessions SET last_used_ts = (EXTRACT(EPOCH FROM NOW())::BIGINT * 1000) WHERE session_id = $1",
            session_id
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to update session last used", e))?;

        Ok(())
    }

    /// See [`invalidate_session`].
    pub async fn invalidate_session(&self, session_id: &str) -> Result<(), ApiError> {
        sqlx::query!("UPDATE saml_sessions SET status = 'invalidated' WHERE session_id = $1", session_id)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to invalidate SAML session", e))?;

        info!("Invalidated SAML session: {}", session_id);
        Ok(())
    }

    /// See [`cleanup_expired_sessions`].
    pub async fn cleanup_expired_sessions(&self) -> Result<u64, ApiError> {
        let now = current_timestamp_millis();
        let result = sqlx::query!("DELETE FROM saml_sessions WHERE expires_at < $1 OR status = 'invalidated'", now)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to cleanup expired sessions", e))?;

        let count = result.rows_affected();
        if count > 0 {
            info!("Cleaned up {} expired SAML sessions", count);
        }
        Ok(count)
    }

    /// See [`create_user_mapping`].
    pub async fn create_user_mapping(
        &self,
        request: CreateSamlUserMappingRequest,
    ) -> Result<SamlUserMapping, ApiError> {
        let now = current_timestamp_millis();
        let attributes_json = serde_json::to_value(&request.attributes).unwrap_or(serde_json::json!({}));

        let row = sqlx::query_as!(
            SamlUserMapping,
            r#"
            INSERT INTO saml_user_mapping (
                name_id, user_id, issuer, first_seen_ts, last_authenticated_ts,
                authentication_count, attributes
            )
            VALUES ($1, $2, $3, $4, $4, 1, $5)
            ON CONFLICT (name_id, issuer) DO UPDATE SET
                last_authenticated_ts = EXTRACT(EPOCH FROM NOW())::BIGINT * 1000,
                authentication_count = saml_user_mapping.authentication_count + 1,
                attributes = EXCLUDED.attributes
            RETURNING id, name_id, user_id, issuer, first_seen_ts,
                      last_authenticated_ts, authentication_count AS "authentication_count!",
                      attributes AS "attributes!", bound_via, bound_ts
            "#,
            &request.name_id,
            &request.user_id,
            &request.issuer,
            now,
            &attributes_json
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create SAML user mapping", e))?;

        info!("Created/updated SAML user mapping: {} -> {}", request.name_id, request.user_id);
        Ok(row)
    }

    /// Creates or refreshes a mapping that the local user explicitly confirmed
    /// through the account-binding challenge (`bound_via = 'user_confirm'`).
    pub async fn confirm_user_mapping(
        &self,
        request: CreateSamlUserMappingRequest,
    ) -> Result<SamlUserMapping, ApiError> {
        let now = current_timestamp_millis();
        let attributes_json = serde_json::to_value(&request.attributes).unwrap_or(serde_json::json!({}));

        let row = sqlx::query_as!(
            SamlUserMapping,
            r#"
            INSERT INTO saml_user_mapping (
                name_id, user_id, issuer, first_seen_ts, last_authenticated_ts,
                authentication_count, attributes, bound_via, bound_ts
            )
            VALUES ($1, $2, $3, $4, $4, 1, $5, 'user_confirm', $4)
            ON CONFLICT (name_id, issuer) DO UPDATE SET
                last_authenticated_ts = EXTRACT(EPOCH FROM NOW())::BIGINT * 1000,
                authentication_count = saml_user_mapping.authentication_count + 1,
                attributes = EXCLUDED.attributes,
                bound_via = 'user_confirm',
                bound_ts = EXCLUDED.bound_ts
            RETURNING id, name_id, user_id, issuer, first_seen_ts,
                      last_authenticated_ts, authentication_count AS "authentication_count!",
                      attributes AS "attributes!", bound_via, bound_ts
            "#,
            &request.name_id,
            &request.user_id,
            &request.issuer,
            now,
            &attributes_json
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to confirm SAML user mapping", e))?;

        info!("Confirmed SAML user binding: {} -> {}", request.name_id, request.user_id);
        Ok(row)
    }

    /// See [`get_user_mapping_by_name_id`].
    pub async fn get_user_mapping_by_name_id(
        &self,
        name_id: &str,
        issuer: &str,
    ) -> Result<Option<SamlUserMapping>, ApiError> {
        let row = sqlx::query_as!(
            SamlUserMapping,
            r#"SELECT id, name_id, user_id, issuer, first_seen_ts, last_authenticated_ts, authentication_count AS "authentication_count!", attributes AS "attributes!", bound_via, bound_ts FROM saml_user_mapping WHERE name_id = $1 AND issuer = $2"#,
            name_id,
            issuer
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get SAML user mapping", e))?;

        Ok(row)
    }

    /// See [`get_user_mapping_by_user_id`].
    pub async fn get_user_mapping_by_user_id(&self, user_id: &str) -> Result<Option<SamlUserMapping>, ApiError> {
        let row = sqlx::query_as!(
            SamlUserMapping,
            r#"SELECT id, name_id, user_id, issuer, first_seen_ts, last_authenticated_ts, authentication_count AS "authentication_count!", attributes AS "attributes!", bound_via, bound_ts FROM saml_user_mapping WHERE user_id = $1"#,
            user_id
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get SAML user mapping", e))?;

        Ok(row)
    }

    /// See [`delete_user_mapping`].
    pub async fn delete_user_mapping(&self, name_id: &str, issuer: &str) -> Result<(), ApiError> {
        sqlx::query!("DELETE FROM saml_user_mapping WHERE name_id = $1 AND issuer = $2", name_id, issuer)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete SAML user mapping", e))?;

        info!("Deleted SAML user mapping: {} ({})", name_id, issuer);
        Ok(())
    }

    /// List SAML user mappings with keyset pagination on `name_id`.
    ///
    /// `after` is an optional cursor: when provided, only mappings with
    /// `name_id > after` are returned. Rows are ordered ascending by
    /// `(name_id, issuer)` so the cursor remains deterministic even when
    /// the same `name_id` appears under multiple issuers.
    pub async fn list_user_mappings(&self, limit: i64, after: Option<&str>) -> Result<Vec<SamlUserMapping>, ApiError> {
        let rows = if let Some(cursor) = after {
            sqlx::query_as!(
                SamlUserMapping,
                r#"
                SELECT id, name_id, user_id, issuer, first_seen_ts, last_authenticated_ts, authentication_count AS "authentication_count!", attributes AS "attributes!", bound_via, bound_ts FROM saml_user_mapping
                WHERE name_id > $1
                ORDER BY name_id ASC, issuer ASC
                LIMIT $2
                "#,
                cursor,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        } else {
            sqlx::query_as!(
                SamlUserMapping,
                r#"
                SELECT id, name_id, user_id, issuer, first_seen_ts, last_authenticated_ts, authentication_count AS "authentication_count!", attributes AS "attributes!", bound_via, bound_ts FROM saml_user_mapping
                ORDER BY name_id ASC, issuer ASC
                LIMIT $1
                "#,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        }
        .map_err(|e| ApiError::internal_with_cause("Failed to list SAML user mappings", e))?;

        Ok(rows)
    }

    /// Fetch the first SAML user mapping matching `name_id` across any issuer.
    ///
    /// The admin SDK identifies mappings by `name_id` only; when multiple
    /// issuers have produced the same `name_id`, the oldest (`first_seen_ts
    /// ASC`, then `issuer ASC`) is returned for stability. Consumers that
    /// need exactness should use {@link Self::get_user_mapping_by_name_id}
    /// with an explicit issuer.
    pub async fn get_user_mapping_any_issuer(&self, name_id: &str) -> Result<Option<SamlUserMapping>, ApiError> {
        let row = sqlx::query_as!(
            SamlUserMapping,
            r#"
            SELECT id, name_id, user_id, issuer, first_seen_ts, last_authenticated_ts, authentication_count AS "authentication_count!", attributes AS "attributes!", bound_via, bound_ts FROM saml_user_mapping
            WHERE name_id = $1
            ORDER BY first_seen_ts ASC, issuer ASC
            LIMIT 1
            "#,
            name_id
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get SAML user mapping", e))?;

        Ok(row)
    }

    /// Update the first mapping matching `name_id` (across any issuer).
    ///
    /// `new_user_id` replaces the mapped homeserver user when `Some`.
    /// `attributes` replaces the stored attribute JSON when `Some`.
    /// Returns the updated row, or `None` when no mapping matched.
    pub async fn update_user_mapping_by_name_id(
        &self,
        name_id: &str,
        new_user_id: Option<&str>,
        attributes: Option<&serde_json::Value>,
    ) -> Result<Option<SamlUserMapping>, ApiError> {
        let existing = self.get_user_mapping_any_issuer(name_id).await?;
        let Some(existing) = existing else {
            return Ok(None);
        };

        let target_user_id = new_user_id.unwrap_or(&existing.user_id);
        let target_attributes = attributes.cloned().unwrap_or(existing.attributes.clone());

        let row = sqlx::query_as!(
            SamlUserMapping,
            r#"
            UPDATE saml_user_mapping
            SET user_id = $1, attributes = $2,
                bound_via = 'admin',
                bound_ts = EXTRACT(EPOCH FROM NOW())::BIGINT * 1000
            WHERE name_id = $3 AND issuer = $4
            RETURNING id, name_id, user_id, issuer, first_seen_ts,
                      last_authenticated_ts, authentication_count AS "authentication_count!",
                      attributes AS "attributes!", bound_via, bound_ts
            "#,
            target_user_id,
            &target_attributes,
            &existing.name_id,
            &existing.issuer
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to update SAML user mapping", e))?;

        if row.is_some() {
            info!("Updated SAML user mapping: {} -> {}", name_id, target_user_id);
        }
        Ok(row)
    }

    /// Create or replace the active account-binding challenge for
    /// `(user_id, issuer)`, storing only the token hash.
    pub async fn upsert_pending_binding(
        &self,
        token_hash: &str,
        user_id: &str,
        name_id: &str,
        issuer: &str,
        device_id: Option<&str>,
        expires_at: i64,
    ) -> Result<SamlPendingBinding, ApiError> {
        let now = current_timestamp_millis();
        let row = sqlx::query_as!(
            SamlPendingBinding,
            r#"
            INSERT INTO saml_pending_bindings (
                token_hash, user_id, name_id, issuer, device_id, created_ts, expires_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (user_id, issuer) WHERE consumed_at IS NULL DO UPDATE SET
                token_hash = EXCLUDED.token_hash,
                created_ts = EXCLUDED.created_ts,
                expires_at = EXCLUDED.expires_at
            RETURNING id, token_hash, user_id, name_id, issuer, device_id,
                      created_ts, expires_at, consumed_at
            "#,
            token_hash,
            user_id,
            name_id,
            issuer,
            device_id,
            now,
            expires_at
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to upsert SAML pending binding", e))?;

        Ok(row)
    }

    /// Look up an unconsumed, unexpired binding challenge by token hash.
    pub async fn get_active_pending_binding(&self, token_hash: &str) -> Result<Option<SamlPendingBinding>, ApiError> {
        let now = current_timestamp_millis();
        let row = sqlx::query_as!(
            SamlPendingBinding,
            r#"
            SELECT id, token_hash, user_id, name_id, issuer, device_id,
                   created_ts, expires_at, consumed_at
            FROM saml_pending_bindings
            WHERE token_hash = $1 AND consumed_at IS NULL AND expires_at > $2
            "#,
            token_hash,
            now
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get SAML pending binding", e))?;

        Ok(row)
    }

    /// Atomically consume a binding challenge and establish the mapping.
    ///
    /// Returns `Ok(None)` when the token is unknown, already consumed, or
    /// expired. Returns [`ApiError::saml_account_conflict`] — after rolling the
    /// transaction back, so the token stays unused — when `(name_id, issuer)`
    /// is already mapped to a different local account.
    pub async fn consume_pending_binding(&self, token_hash: &str) -> Result<Option<SamlPendingBinding>, ApiError> {
        let now = current_timestamp_millis();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to begin binding transaction", e))?;

        let Some(binding) = sqlx::query_as!(
            SamlPendingBinding,
            r#"
            UPDATE saml_pending_bindings
            SET consumed_at = $2
            WHERE token_hash = $1 AND consumed_at IS NULL AND expires_at > $2
            RETURNING id, token_hash, user_id, name_id, issuer, device_id,
                      created_ts, expires_at, consumed_at
            "#,
            token_hash,
            now
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to consume SAML pending binding", e))?
        else {
            return Ok(None);
        };

        sqlx::query!(
            r#"
            INSERT INTO saml_user_mapping (
                name_id, user_id, issuer, first_seen_ts, last_authenticated_ts,
                authentication_count, attributes, bound_via, bound_ts
            )
            VALUES ($1, $2, $3, $4, $4, 1, '{}'::jsonb, 'user_confirm', $4)
            ON CONFLICT (name_id, issuer) DO NOTHING
            "#,
            &binding.name_id,
            &binding.user_id,
            &binding.issuer,
            now
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create SAML user mapping", e))?;

        let mapped_user_id = sqlx::query_scalar!(
            r#"SELECT user_id FROM saml_user_mapping WHERE name_id = $1 AND issuer = $2 FOR UPDATE"#,
            &binding.name_id,
            &binding.issuer
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to lock SAML user mapping", e))?;

        if mapped_user_id != binding.user_id {
            tx.rollback().await.ok();
            return Err(ApiError::saml_account_conflict("This identity is already bound to a different local account"));
        }

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit binding transaction", e))?;

        Ok(Some(binding))
    }

    /// Delete every mapping row matching `name_id` (across any issuer).
    ///
    /// Returns the number of rows removed.
    pub async fn delete_user_mapping_by_name_id(&self, name_id: &str) -> Result<u64, ApiError> {
        let result = sqlx::query!("DELETE FROM saml_user_mapping WHERE name_id = $1", name_id)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete SAML user mappings", e))?;

        let count = result.rows_affected();
        if count > 0 {
            info!("Deleted {} SAML user mapping rows for name_id {}", count, name_id);
        }
        Ok(count)
    }

    /// Load every persisted SAML runtime config override.
    ///
    /// Called once at service startup to hydrate the in-memory cache
    /// that `SamlService::effective_config()` reads from synchronously.
    pub async fn get_all_config_overrides(&self) -> Result<HashMap<String, serde_json::Value>, ApiError> {
        let rows = sqlx::query!("SELECT config_key, config_value FROM saml_config_overrides")
            .fetch_all(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to load SAML config overrides", e))?;

        debug!("Loaded {} SAML config override(s)", rows.len());
        Ok(rows.into_iter().map(|row| (row.config_key, row.config_value)).collect())
    }

    /// Upsert a single SAML runtime config override.
    ///
    /// The caller (SamlService) is responsible for enforcing the
    /// `MUTABLE_CONFIG_FIELDS` whitelist; this method trusts its inputs.
    pub async fn upsert_config_override(&self, key: &str, value: &serde_json::Value) -> Result<(), ApiError> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"
            INSERT INTO saml_config_overrides (config_key, config_value, updated_ts)
            VALUES ($1, $2, $3)
            ON CONFLICT (config_key) DO UPDATE SET
                config_value = EXCLUDED.config_value,
                updated_ts = EXCLUDED.updated_ts
            "#,
            key,
            value,
            now
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to upsert SAML config override", e))?;

        Ok(())
    }

    /// Remove a single SAML runtime config override.
    ///
    /// Used to reset a field back to the static `SamlConfig` value.
    pub async fn delete_config_override(&self, key: &str) -> Result<(), ApiError> {
        sqlx::query!("DELETE FROM saml_config_overrides WHERE config_key = $1", key)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete SAML config override", e))?;

        Ok(())
    }

    /// 保存 SAML AuthnRequest 待处理记录（以 relay_state 为 key）。
    pub async fn save_pending_request(
        &self,
        relay_state: &str,
        request_id: &str,
        expires_at: i64,
    ) -> Result<(), ApiError> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"
            INSERT INTO saml_pending_requests (relay_state, request_id, created_ts, expires_at)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (relay_state) DO UPDATE SET
                request_id = EXCLUDED.request_id,
                created_ts = EXCLUDED.created_ts,
                expires_at = EXCLUDED.expires_at
            "#,
            relay_state,
            request_id,
            now,
            expires_at
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to save SAML pending request", e))?;

        Ok(())
    }

    /// 原子消费 SAML AuthnRequest 待处理记录（DELETE ... RETURNING，防重放）。
    pub async fn get_and_delete_pending_request(
        &self,
        relay_state: &str,
    ) -> Result<Option<SamlPendingRequest>, ApiError> {
        let row = sqlx::query_as!(
            SamlPendingRequest,
            r#"
            DELETE FROM saml_pending_requests
            WHERE relay_state = $1
            RETURNING id, relay_state, request_id, created_ts, expires_at
            "#,
            relay_state
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to consume SAML pending request", e))?;

        Ok(row)
    }
}
