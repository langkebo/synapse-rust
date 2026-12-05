//! Identity-provider CRUD for [`SamlStorage`].
//!
//! Split out of `repository.rs` to stay under the file-size ratchet; the
//! `impl SamlStorage` block lives here so callers see no change.

use super::SamlStorage;
use crate::saml::models::*;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use tracing::{debug, info};

impl SamlStorage {
    /// See [`create_identity_provider`].
    pub async fn create_identity_provider(
        &self,
        request: CreateSamlIdentityProviderRequest,
    ) -> Result<SamlIdentityProvider, ApiError> {
        let now = current_timestamp_millis();
        let attribute_mapping = request.attribute_mapping.unwrap_or(serde_json::json!({}));

        let row = sqlx::query_as!(
            SamlIdentityProvider,
            r#"
            INSERT INTO saml_identity_providers (
                entity_id, display_name, description, metadata_url, metadata_xml,
                is_enabled, priority, attribute_mapping, created_ts, updated_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
            ON CONFLICT (entity_id) DO UPDATE SET
                display_name = EXCLUDED.display_name,
                description = EXCLUDED.description,
                metadata_url = EXCLUDED.metadata_url,
                metadata_xml = EXCLUDED.metadata_xml,
                is_enabled = EXCLUDED.is_enabled,
                priority = EXCLUDED.priority,
                attribute_mapping = EXCLUDED.attribute_mapping,
                updated_ts = (EXTRACT(EPOCH FROM NOW())::BIGINT * 1000)
            RETURNING id, entity_id, display_name, description, metadata_url, metadata_xml,
                      is_enabled AS "is_enabled!", priority AS "priority!",
                      attribute_mapping AS "attribute_mapping!", created_ts, updated_ts,
                      last_metadata_refresh_at AS last_metadata_refresh_ts,
                      metadata_valid_until_at AS metadata_valid_until
            "#,
            &request.entity_id,
            request.display_name.as_deref(),
            request.description.as_deref(),
            request.metadata_url.as_deref(),
            request.metadata_xml.as_deref(),
            request.enabled.unwrap_or(true),
            request.priority.unwrap_or(100),
            &attribute_mapping,
            now
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create SAML IdP", e))?;

        info!("Created/updated SAML identity provider: {}", request.entity_id);
        Ok(row)
    }

    /// See [`get_identity_provider`].
    pub async fn get_identity_provider(&self, entity_id: &str) -> Result<Option<SamlIdentityProvider>, ApiError> {
        let row = sqlx::query_as!(
            SamlIdentityProvider,
            r#"SELECT id, entity_id, display_name, description, metadata_url, metadata_xml, is_enabled AS "is_enabled!", priority AS "priority!", attribute_mapping AS "attribute_mapping!", created_ts, updated_ts, last_metadata_refresh_at AS last_metadata_refresh_ts, metadata_valid_until_at AS metadata_valid_until FROM saml_identity_providers WHERE entity_id = $1"#,
            entity_id
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get SAML IdP", e))?;

        Ok(row)
    }

    /// See [`get_all_identity_providers`].
    pub async fn get_all_identity_providers(&self) -> Result<Vec<SamlIdentityProvider>, ApiError> {
        let rows = sqlx::query_as!(
            SamlIdentityProvider,
            r#"SELECT id, entity_id, display_name, description, metadata_url, metadata_xml, is_enabled AS "is_enabled!", priority AS "priority!", attribute_mapping AS "attribute_mapping!", created_ts, updated_ts, last_metadata_refresh_at AS last_metadata_refresh_ts, metadata_valid_until_at AS metadata_valid_until FROM saml_identity_providers ORDER BY priority ASC"#
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get SAML IdPs", e))?;

        Ok(rows)
    }

    /// See [`get_enabled_identity_providers`].
    pub async fn get_enabled_identity_providers(&self) -> Result<Vec<SamlIdentityProvider>, ApiError> {
        let rows = sqlx::query_as!(
            SamlIdentityProvider,
            r#"SELECT id, entity_id, display_name, description, metadata_url, metadata_xml, is_enabled AS "is_enabled!", priority AS "priority!", attribute_mapping AS "attribute_mapping!", created_ts, updated_ts, last_metadata_refresh_at AS last_metadata_refresh_ts, metadata_valid_until_at AS metadata_valid_until FROM saml_identity_providers WHERE is_enabled = true ORDER BY priority ASC"#
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get enabled SAML IdPs", e))?;

        Ok(rows)
    }

    /// See [`update_idp_metadata`].
    pub async fn update_idp_metadata(
        &self,
        entity_id: &str,
        metadata_xml: &str,
        valid_until: Option<i64>,
    ) -> Result<(), ApiError> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"
            UPDATE saml_identity_providers
            SET metadata_xml = $1,
                last_metadata_refresh_at = $4,
                metadata_valid_until_at = $2,
                updated_ts = $4
            WHERE entity_id = $3
            "#,
            metadata_xml,
            valid_until,
            entity_id,
            now
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to update IdP metadata", e))?;

        debug!("Updated SAML IdP metadata: {}", entity_id);
        Ok(())
    }

    /// See [`delete_identity_provider`].
    pub async fn delete_identity_provider(&self, entity_id: &str) -> Result<(), ApiError> {
        sqlx::query!("DELETE FROM saml_identity_providers WHERE entity_id = $1", entity_id)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete SAML IdP", e))?;

        info!("Deleted SAML identity provider: {}", entity_id);
        Ok(())
    }
}
