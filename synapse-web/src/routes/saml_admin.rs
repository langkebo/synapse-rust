//! Admin endpoints for SAML: user-mapping CRUD, admin-initiated logout and
//! runtime config (closes audit R2-SAML-01). All mounted under
//! `/_synapse/admin/v1` and guarded by `admin_auth_middleware`.
//!
//! Split out of `routes/saml.rs` to keep both files under the file-size ratchet;
//! the public login/logout/metadata surface stays in that module.

use crate::routes::context::SsoContext;
use crate::routes::extractors::{MatrixJson, MatrixPath, MatrixQuery};
use axum::{extract::State, response::IntoResponse, Json};
use serde::{Deserialize, Serialize};
use synapse_common::error::ApiError;

/// The `SamlMappingListQuery` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamlMappingListQuery {
    /// The `limit` field.
    pub limit: Option<i64>,
    /// The `from` field.
    pub from: Option<String>,
}

/// The `SamlMappingView` struct.
#[derive(Debug, Serialize)]
pub struct SamlMappingView {
    /// The `name_id` field.
    pub name_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `issuer` field.
    pub issuer: String,
    /// The `first_seen_ts` field.
    pub first_seen_ts: i64,
    /// The `last_authenticated_ts` field.
    pub last_authenticated_ts: i64,
    /// The `authentication_count` field.
    pub authentication_count: i32,
    /// The `attributes` field.
    pub attributes: serde_json::Value,
}

impl From<synapse_services::saml_service::SamlUserMapping> for SamlMappingView {
    fn from(m: synapse_services::saml_service::SamlUserMapping) -> Self {
        Self {
            name_id: m.name_id,
            user_id: m.user_id,
            issuer: m.issuer,
            first_seen_ts: m.first_seen_ts,
            last_authenticated_ts: m.last_authenticated_ts,
            authentication_count: m.authentication_count,
            attributes: m.attributes,
        }
    }
}

/// The `SamlMappingPage` struct.
#[derive(Debug, Serialize)]
pub struct SamlMappingPage {
    /// The `mappings` field.
    pub mappings: Vec<SamlMappingView>,
    /// The `next_token` field.
    pub next_token: Option<String>,
}

/// The `UpdateSamlMappingBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSamlMappingBody {
    /// The `user_id` field.
    pub user_id: Option<String>,
    /// The `attributes` field.
    pub attributes: Option<serde_json::Value>,
}

/// The `SamlLogoutAdminBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamlLogoutAdminBody {
    /// The `user_id` field.
    pub user_id: String,
}

/// The `SamlLogoutAdminResponse` struct.
#[derive(Debug, Serialize)]
pub struct SamlLogoutAdminResponse {
    /// The `user_id` field.
    pub user_id: String,
    /// The `redirect_url` field.
    pub redirect_url: Option<String>,
    /// The `sessions_invalidated` field.
    pub sessions_invalidated: u32,
}

/// See [`list_saml_mappings_admin`].
pub async fn list_saml_mappings_admin(
    State(ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<SamlMappingListQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 50, 500);
    let rows = ctx.saml_service.list_user_mappings(limit, query.from.as_deref()).await?;

    let next_token = if rows.len() as i64 == limit { rows.last().map(|r| r.name_id.clone()) } else { None };

    Ok(Json(SamlMappingPage { mappings: rows.into_iter().map(SamlMappingView::from).collect(), next_token }))
}

/// See [`get_saml_mapping_admin`].
pub async fn get_saml_mapping_admin(
    State(ctx): State<SsoContext>,
    MatrixPath(name_id): MatrixPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let row = ctx
        .saml_service
        .get_user_mapping_any_issuer(&name_id)
        .await?
        .ok_or_else(|| ApiError::not_found("SAML user mapping not found"))?;
    Ok(Json(SamlMappingView::from(row)))
}

/// See [`update_saml_mapping_admin`].
pub async fn update_saml_mapping_admin(
    State(ctx): State<SsoContext>,
    MatrixPath(name_id): MatrixPath<String>,
    MatrixJson(body): MatrixJson<UpdateSamlMappingBody>,
) -> Result<impl IntoResponse, ApiError> {
    if body.user_id.is_none() && body.attributes.is_none() {
        return Err(ApiError::bad_request("At least one of user_id / attributes must be provided"));
    }
    let row = ctx
        .saml_service
        .update_user_mapping_by_name_id(&name_id, body.user_id.as_deref(), body.attributes.as_ref())
        .await?
        .ok_or_else(|| ApiError::not_found("SAML user mapping not found"))?;
    Ok(Json(SamlMappingView::from(row)))
}

/// See [`delete_saml_mapping_admin`].
pub async fn delete_saml_mapping_admin(
    State(ctx): State<SsoContext>,
    MatrixPath(name_id): MatrixPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let removed = ctx.saml_service.delete_user_mapping_by_name_id(&name_id).await?;
    if removed == 0 {
        return Err(ApiError::not_found("SAML user mapping not found"));
    }
    Ok(Json(serde_json::json!({ "removed": removed })))
}

/// See [`saml_logout_admin`].
pub async fn saml_logout_admin(
    State(ctx): State<SsoContext>,
    MatrixJson(body): MatrixJson<SamlLogoutAdminBody>,
) -> Result<impl IntoResponse, ApiError> {
    if body.user_id.is_empty() {
        return Err(ApiError::bad_request("user_id is required"));
    }
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let session = ctx.saml_service.get_session_by_user(&body.user_id).await?;

    let Some(session) = session else {
        return Ok(Json(SamlLogoutAdminResponse {
            user_id: body.user_id,
            redirect_url: None,
            sessions_invalidated: 0,
        }));
    };

    let redirect_url = ctx.saml_service.initiate_logout(&session.session_id, Some("Admin initiated logout")).await.ok();

    Ok(Json(SamlLogoutAdminResponse { user_id: body.user_id, redirect_url, sessions_invalidated: 1 }))
}

/// See [`get_saml_admin_config`].
pub async fn get_saml_admin_config(State(ctx): State<SsoContext>) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(ctx.saml_service.effective_config()))
}

/// See [`update_saml_admin_config`].
pub async fn update_saml_admin_config(
    State(ctx): State<SsoContext>,
    MatrixJson(body): MatrixJson<serde_json::Value>,
) -> Result<impl IntoResponse, ApiError> {
    let merged = ctx.saml_service.apply_runtime_overrides(body).await?;
    Ok(Json(merged))
}

/// Refreshes the cached IdP metadata from the configured metadata URL.
pub async fn refresh_idp_metadata(State(ctx): State<SsoContext>) -> Result<impl IntoResponse, ApiError> {
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let metadata = ctx.saml_service.get_idp_metadata().await?;

    Ok(Json(crate::routes::saml::SamlMetadataResponse {
        entity_id: metadata.entity_id,
        sso_url: metadata.sso_url,
        slo_url: metadata.slo_url,
        certificate: Some(metadata.certificate),
    }))
}
