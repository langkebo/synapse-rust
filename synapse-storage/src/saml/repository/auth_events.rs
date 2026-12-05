//! Auth-event and logout-request persistence for [`SamlStorage`].
//!
//! Split out of `repository.rs` to stay under the file-size ratchet; the
//! `impl SamlStorage` block lives here so callers see no change.

use super::SamlStorage;
use crate::saml::models::*;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use tracing::{debug, info};

impl SamlStorage {
    /// See [`create_auth_event`].
    pub async fn create_auth_event(&self, request: CreateSamlAuthEventRequest) -> Result<SamlAuthEvent, ApiError> {
        let now = current_timestamp_millis();
        let attributes_json = serde_json::to_value(&request.attributes).unwrap_or(serde_json::json!({}));

        let row = sqlx::query_as!(
            SamlAuthEvent,
            r#"
            INSERT INTO saml_auth_events (
                session_id, user_id, name_id, issuer, event_type, status,
                error_message, ip_address, user_agent, request_id, attributes, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
            RETURNING id, session_id, user_id, name_id, issuer, event_type, status,
                      error_message, ip_address, user_agent, request_id,
                      attributes AS "attributes!", created_ts
            "#,
            request.session_id.as_deref(),
            request.user_id.as_deref(),
            request.name_id.as_deref(),
            request.issuer.as_deref(),
            &request.event_type,
            &request.status,
            request.error_message.as_deref(),
            request.ip_address.as_deref(),
            request.user_agent.as_deref(),
            request.request_id.as_deref(),
            &attributes_json,
            now
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create SAML auth event", e))?;

        debug!("Created SAML auth event: {} - {}", request.event_type, request.status);
        Ok(row)
    }

    /// See [`get_auth_events_by_user`].
    pub async fn get_auth_events_by_user(&self, user_id: &str, limit: i64) -> Result<Vec<SamlAuthEvent>, ApiError> {
        let rows = sqlx::query_as!(
            SamlAuthEvent,
            r#"
            SELECT id, session_id, user_id, name_id, issuer, event_type, status, error_message, ip_address, user_agent, request_id, attributes AS "attributes!", created_ts FROM saml_auth_events
            WHERE user_id = $1
            ORDER BY created_ts DESC, id DESC
            LIMIT $2
            "#,
            user_id,
            limit
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get auth events", e))?;

        Ok(rows)
    }

    /// See [`create_logout_request`].
    pub async fn create_logout_request(
        &self,
        request: CreateSamlLogoutRequestRequest,
    ) -> Result<SamlLogoutRequest, ApiError> {
        let now = current_timestamp_millis();
        let row = sqlx::query_as!(
            SamlLogoutRequest,
            r#"
            INSERT INTO saml_logout_requests (
                request_id, session_id, user_id, name_id, issuer, idp_entity_id,
                reason, status, created_ts, expires_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending', $8, $9)
            RETURNING id, request_id, session_id, user_id, name_id, issuer, idp_entity_id,
                      reason, status AS "status!", created_ts, expires_at,
                      processed_at AS processed_ts
            "#,
            &request.request_id,
            request.session_id.as_deref(),
            request.user_id.as_deref(),
            request.name_id.as_deref(),
            request.issuer.as_deref(),
            request.idp_entity_id.as_deref(),
            request.reason.as_deref(),
            now,
            request.expires_at
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create logout request", e))?;

        info!("Created SAML logout request: {}", request.request_id);
        Ok(row)
    }

    /// See [`get_logout_request`].
    pub async fn get_logout_request(&self, request_id: &str) -> Result<Option<SamlLogoutRequest>, ApiError> {
        let row = sqlx::query_as!(
            SamlLogoutRequest,
            r#"SELECT id, request_id, session_id, user_id, name_id, issuer, idp_entity_id, reason, status AS "status!", created_ts, expires_at, processed_at AS processed_ts FROM saml_logout_requests WHERE request_id = $1"#,
            request_id
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get logout request", e))?;

        Ok(row)
    }

    /// Atomically consume a pending logout request.
    ///
    /// `UPDATE ... WHERE status = 'pending'` guarantees an `InResponseTo`
    /// can only ever invalidate one session: a replayed or concurrent
    /// response matches zero rows and yields `Ok(None)`. Expired requests
    /// are equally unconsumable. `idp_entity_id`, when recorded, must match
    /// the `Issuer` of the inbound response; `clock_skew_ms` widens the
    /// expiry window in the IdP's favour.
    pub async fn consume_logout_request(
        &self,
        request_id: &str,
        issuer: &str,
        clock_skew_ms: i64,
    ) -> Result<Option<SamlLogoutRequest>, ApiError> {
        let now_ts = current_timestamp_millis();
        let expiry_floor = now_ts.saturating_sub(clock_skew_ms);
        let row = sqlx::query_as!(
            SamlLogoutRequest,
            r#"
            UPDATE saml_logout_requests
            SET status = 'processed', processed_at = $2
            WHERE request_id = $1 AND status = 'pending'
              AND (expires_at IS NULL OR expires_at > $3)
              AND (idp_entity_id IS NULL OR idp_entity_id = $4)
            RETURNING id, request_id, session_id, user_id, name_id, issuer, idp_entity_id,
                      reason, status AS "status!", created_ts, expires_at,
                      processed_at AS processed_ts
            "#,
            request_id,
            now_ts,
            expiry_floor,
            issuer
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to consume logout request", e))?;

        if row.is_some() {
            info!("Consumed SAML logout request: {}", request_id);
        }
        Ok(row)
    }

    /// See [`cleanup_old_auth_events`].
    pub async fn cleanup_old_auth_events(&self, days: i64) -> Result<u64, ApiError> {
        let result = sqlx::query!(
            "DELETE FROM saml_auth_events WHERE created_ts < (EXTRACT(EPOCH FROM NOW())::BIGINT * 1000) - $1::BIGINT * 86400000",
            days
        )
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to cleanup auth events", e))?;

        let count = result.rows_affected();
        if count > 0 {
            info!("Cleaned up {} old SAML auth events", count);
        }
        Ok(count)
    }
}
