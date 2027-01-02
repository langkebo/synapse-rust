//! AI agent capability and provenance HTTP endpoints (Top 10 #10).
//!
//! Capability tokens are signed by the granting user's device key and
//! registered/revoked only by that issuer device. Provenance statements contain
//! digests only and are signed by the agent device key; the server never sees
//! prompts, E2EE context or model output. When `agent.enabled = false` every
//! endpoint answers 404 `M_NOT_FOUND`.

use axum::extract::{Path, State};
use axum::Json;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::VerifyingKey;
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::{current_timestamp_millis, ApiError};
use synapse_e2ee::agent_capability::{
    AgentAction, AgentCapabilityClaims, AgentError, SignedAgentCapability, SignedProvenance,
};
use synapse_e2ee::agent_service::{AgentService, AgentServiceError, StoredAgentCapability};

use super::{AppState, AuthenticatedUser, MatrixJson};

/// Body for `PUT /_matrix/vendor/v1/agent/capabilities`.
#[derive(Debug, Deserialize)]
pub struct RegisterCapabilityRequest {
    pub capability: SignedAgentCapability,
}

/// Body for `POST /_matrix/vendor/v1/agent/capabilities/{token_id}/authorize`.
#[derive(Debug, Deserialize)]
pub struct AuthorizeCapabilityRequest {
    #[serde(default)]
    pub room_id: Option<String>,
    pub action: AgentAction,
}

/// Body for `PUT /_matrix/vendor/v1/agent/provenance`.
#[derive(Debug, Deserialize)]
pub struct StoreProvenanceRequest {
    pub provenance: SignedProvenance,
}

fn service(state: &AppState) -> Result<&AgentService, ApiError> {
    state
        .services
        .e2ee
        .agent_service
        .as_deref()
        .ok_or_else(|| ApiError::not_found("AI agent transport is not enabled on this server".to_string()))
}

fn map_agent_error(err: &AgentError) -> ApiError {
    match err {
        AgentError::Expired
        | AgentError::NotYetValid
        | AgentError::RoomNotAllowed
        | AgentError::ActionNotAllowed
        | AgentError::UseLimitExceeded => ApiError::forbidden(err.to_string()),
        AgentError::InvalidSignature
        | AgentError::UnsupportedVersion(_)
        | AgentError::InvalidClaims(_)
        | AgentError::Serialize(_) => ApiError::bad_request(err.to_string()),
    }
}

fn map_error(err: &AgentServiceError) -> ApiError {
    match err {
        AgentServiceError::EmptyField(_) => ApiError::bad_request(err.to_string()),
        AgentServiceError::NotIssuer
        | AgentServiceError::NotAgent
        | AgentServiceError::NotAuthorizedReader
        | AgentServiceError::CapabilityRevoked
        | AgentServiceError::AgentIdentityMismatch => ApiError::forbidden(err.to_string()),
        AgentServiceError::DuplicateCapability(_) | AgentServiceError::DuplicateProvenance => {
            ApiError::conflict(err.to_string())
        }
        AgentServiceError::CapabilityNotFound => ApiError::not_found("Agent capability not found".to_string()),
        AgentServiceError::ProvenanceNotFound => ApiError::not_found("Agent provenance not found".to_string()),
        AgentServiceError::InvalidCapability(inner) | AgentServiceError::InvalidProvenance(inner) => {
            map_agent_error(inner)
        }
        AgentServiceError::StateUnavailable => {
            tracing::error!(error = %err, "Agent service state unavailable");
            ApiError::internal("Agent service unavailable".to_string())
        }
    }
}

fn issuer_device_id(claims: &AgentCapabilityClaims) -> Result<&str, ApiError> {
    claims
        .issuer_key_id
        .strip_prefix("ed25519:")
        .filter(|device_id| !device_id.is_empty())
        .ok_or_else(|| ApiError::bad_request("issuer_key_id must be ed25519:<device_id>".to_string()))
}

async fn device_ed25519_key(state: &AppState, user_id: &str, device_id: &str) -> Result<VerifyingKey, ApiError> {
    let device_key = state
        .services
        .e2ee
        .device_keys_service
        .get_device_key(user_id, device_id, "ed25519")
        .await?
        .ok_or_else(|| ApiError::bad_request("Device has no uploaded Ed25519 identity key".to_string()))?;
    let bytes = STANDARD
        .decode(&device_key.public_key)
        .map_err(|_| ApiError::internal("Stored device identity key is malformed".to_string()))?;
    let key_bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| ApiError::internal("Stored device identity key has invalid length".to_string()))?;
    VerifyingKey::from_bytes(&key_bytes)
        .map_err(|_| ApiError::internal("Stored device identity key is invalid".to_string()))
}

fn render_capability(stored: &StoredAgentCapability) -> Value {
    json!({
        "capability": stored.token,
        "token_id": stored.token.claims.token_id,
        "registered_at_ms": stored.registered_at_ms,
        "revoked_at_ms": stored.revoked_at_ms,
        "uses": stored.uses,
    })
}

fn render_provenance(provenance: &SignedProvenance) -> Value {
    json!({
        "provenance": provenance,
        "output_digest": provenance.claims.output_digest,
    })
}

/// `PUT /_matrix/vendor/v1/agent/capabilities`
pub async fn register_capability(
    State(state): State<AppState>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<RegisterCapabilityRequest>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let issuer_device = issuer_device_id(&body.capability.claims)?.to_string();
    match auth_user.device_id.as_deref() {
        Some(device) if device == issuer_device => {}
        Some(_) => {
            return Err(ApiError::forbidden("Device ID does not match the capability issuer key".to_string()));
        }
        None => return Err(ApiError::bad_request("Device ID required".to_string())),
    }
    let issuer_key = device_ed25519_key(&state, &body.capability.claims.issuer_user_id, &issuer_device).await?;
    let stored = svc
        .register_capability(&auth_user.user_id, body.capability, &issuer_key, current_timestamp_millis())
        .map_err(|err| map_error(&err))?;
    Ok(Json(render_capability(&stored)))
}

/// `GET /_matrix/vendor/v1/agent/capabilities/{token_id}`
pub async fn get_capability(
    State(state): State<AppState>,
    auth_user: AuthenticatedUser,
    Path(token_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let stored = svc.get_capability(&auth_user.user_id, &token_id).map_err(|err| map_error(&err))?;
    Ok(Json(render_capability(&stored)))
}

/// `POST /_matrix/vendor/v1/agent/capabilities/{token_id}/revoke`
pub async fn revoke_capability(
    State(state): State<AppState>,
    auth_user: AuthenticatedUser,
    Path(token_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let stored = svc
        .revoke_capability(&auth_user.user_id, &token_id, current_timestamp_millis())
        .map_err(|err| map_error(&err))?;
    Ok(Json(render_capability(&stored)))
}

/// `POST /_matrix/vendor/v1/agent/capabilities/{token_id}/authorize`
pub async fn authorize_capability(
    State(state): State<AppState>,
    auth_user: AuthenticatedUser,
    Path(token_id): Path<String>,
    MatrixJson(body): MatrixJson<AuthorizeCapabilityRequest>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let authorization = svc
        .authorize_capability_use(
            &auth_user.user_id,
            auth_user.device_id.as_deref(),
            &token_id,
            body.room_id.as_deref(),
            body.action,
            current_timestamp_millis(),
        )
        .map_err(|err| map_error(&err))?;
    Ok(Json(json!({
        "authorized": true,
        "token_id": authorization.token_id,
        "uses": authorization.uses,
        "max_uses": authorization.max_uses,
        "remaining_uses": authorization.remaining_uses,
    })))
}

/// `PUT /_matrix/vendor/v1/agent/provenance`
pub async fn store_provenance(
    State(state): State<AppState>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<StoreProvenanceRequest>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let claims = &body.provenance.claims;
    if auth_user.user_id != claims.agent_user_id {
        return Err(ApiError::forbidden("Caller is not the provenance agent identity".to_string()));
    }
    match auth_user.device_id.as_deref() {
        Some(device) if device == claims.agent_device_id => {}
        Some(_) => return Err(ApiError::forbidden("Device ID does not match the provenance agent".to_string())),
        None => return Err(ApiError::bad_request("Device ID required".to_string())),
    }
    let agent_key = device_ed25519_key(&state, &claims.agent_user_id, &claims.agent_device_id).await?;
    let stored = svc
        .store_provenance(&auth_user.user_id, auth_user.device_id.as_deref(), body.provenance, &agent_key)
        .map_err(|err| map_error(&err))?;
    Ok(Json(render_provenance(&stored)))
}

/// `GET /_matrix/vendor/v1/agent/provenance/{output_digest}`
pub async fn get_provenance(
    State(state): State<AppState>,
    _auth_user: AuthenticatedUser,
    Path(output_digest): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let provenance = svc.get_provenance(&output_digest).map_err(|err| map_error(&err))?;
    Ok(Json(render_provenance(&provenance)))
}
