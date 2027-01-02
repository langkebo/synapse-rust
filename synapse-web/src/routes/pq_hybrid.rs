//! Post-quantum hybrid device key HTTP endpoints (Top 10 #6).
//!
//! Uploads are dual-signed (Ed25519 + ML-DSA-65) over a transcript binding the
//! user id, device id, advertised algorithms and both hybrid public keys. The
//! signing key's Ed25519 half must equal the device's existing Matrix Ed25519
//! identity, and any advertisement missing a hybrid algorithm is rejected.
//! When `pq_hybrid.enabled = false` every endpoint answers 404 `M_NOT_FOUND`.

use axum::extract::{Path, State};
use axum::Json;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::{current_timestamp_millis, ApiError};
use synapse_e2ee::pq_hybrid_service::{PqHybridDeviceKey, PqHybridService, PqHybridServiceError, PqHybridUpload};

use super::{AppState, AuthenticatedUser, MatrixJson};

#[derive(Debug, Deserialize)]
pub struct UploadKeysRequest {
    pub device_id: String,
    pub algorithms: Vec<String>,
    pub kem_key: String,
    pub signing_key: String,
    pub signature: String,
}

fn service(state: &AppState) -> Result<&PqHybridService, ApiError> {
    state
        .services
        .e2ee
        .pq_hybrid_service
        .as_deref()
        .ok_or_else(|| ApiError::not_found("PQ hybrid keys are not enabled on this server".to_string()))
}

fn map_error(err: &PqHybridServiceError, state: &AppState) -> ApiError {
    match err {
        PqHybridServiceError::DowngradeRejected(missing) => {
            state.services.core.server_metrics.record_pq_hybrid_downgrade_rejection();
            tracing::warn!(target: "synapse_rust::pq_hybrid", missing, "PQ hybrid downgrade rejected");
            ApiError::bad_request(format!("Post-quantum hybrid downgrade rejected: missing {missing}"))
        }
        PqHybridServiceError::IdentityMismatch => ApiError::forbidden(err.to_string()),
        PqHybridServiceError::EmptyField(_)
        | PqHybridServiceError::InvalidBase64(_)
        | PqHybridServiceError::InvalidPublicKey(_)
        | PqHybridServiceError::InvalidSignature(_) => ApiError::bad_request(err.to_string()),
        PqHybridServiceError::NotFound => ApiError::not_found("PQ hybrid keys not found".to_string()),
        PqHybridServiceError::StateUnavailable => {
            tracing::error!(error = %err, "PQ hybrid service state unavailable");
            ApiError::internal("PQ hybrid service unavailable".to_string())
        }
    }
}

fn render_key(key: &PqHybridDeviceKey) -> Value {
    json!({
        "user_id": key.user_id,
        "device_id": key.device_id,
        "algorithms": key.algorithms,
        "kem_key": STANDARD.encode(&key.kem_key),
        "signing_key": STANDARD.encode(&key.signing_key),
        "uploaded_at_ms": key.uploaded_at_ms,
    })
}

fn decode_ed25519_identity(encoded: &str) -> Result<[u8; 32], ApiError> {
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| ApiError::internal("Stored device identity key is malformed".to_string()))?;
    bytes.try_into().map_err(|_| ApiError::internal("Stored device identity key has invalid length".to_string()))
}

/// `PUT /_matrix/vendor/v1/pq_hybrid/keys`
pub async fn upload_keys(
    State(state): State<AppState>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<UploadKeysRequest>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    if body.device_id.is_empty() {
        return Err(ApiError::bad_request("Device ID required".to_string()));
    }
    match auth_user.device_id.as_deref() {
        Some(token_device) if token_device == body.device_id => {}
        Some(_) => {
            return Err(ApiError::forbidden("Device ID does not match the access token".to_string()));
        }
        None => return Err(ApiError::bad_request("Device ID required".to_string())),
    }
    let device_key = state
        .services
        .e2ee
        .device_keys_service
        .get_device_key(&auth_user.user_id, &body.device_id, "ed25519")
        .await?
        .ok_or_else(|| ApiError::bad_request("Device has no uploaded Ed25519 identity key".to_string()))?;
    let expected_ed25519 = decode_ed25519_identity(&device_key.public_key)?;
    let upload = PqHybridUpload {
        device_id: body.device_id,
        algorithms: body.algorithms,
        kem_key: body.kem_key,
        signing_key: body.signing_key,
        signature: body.signature,
    };
    let stored = svc
        .upload_keys(&auth_user.user_id, upload, &expected_ed25519, current_timestamp_millis())
        .map_err(|err| map_error(&err, &state))?;
    Ok(Json(render_key(&stored)))
}

/// `GET /_matrix/vendor/v1/pq_hybrid/keys/{user_id}/{device_id}`
pub async fn get_keys(
    State(state): State<AppState>,
    _auth_user: AuthenticatedUser,
    Path((user_id, device_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let stored = svc.get_keys(&user_id, &device_id).map_err(|err| map_error(&err, &state))?;
    Ok(Json(render_key(&stored)))
}
