//! Key Transparency HTTP endpoints (Top 10 #5).
//!
//! Public read-only surface under the vendor prefix:
//!
//! * `GET /_matrix/vendor/v1/key_transparency/head` — current signed tree head
//! * `GET /_matrix/vendor/v1/key_transparency/key` — STH verification key
//! * `GET /_matrix/vendor/v1/key_transparency/entry/{user_id}/{device_id}` —
//!   newest device-key binding plus its inclusion proof
//! * `GET /_matrix/vendor/v1/key_transparency/proof/inclusion/{leaf_index}`
//! * `GET /_matrix/vendor/v1/key_transparency/proof/consistency/{first_size}`
//! * `GET /_matrix/vendor/v1/key_transparency/gossip/status` — current head plus
//!   quorum-ranked conflicting witness roots for client alert UIs
//!
//! The log is public audit material: clients verify heads, proofs and
//! signatures locally, so these endpoints do not require a bearer token.
//! They still sit behind the global IP rate limiter like every other route.
//! When `key_transparency.enabled = false` the service is absent and every
//! endpoint answers 404 `M_NOT_FOUND`, matching the "feature not deployed"
//! semantics used elsewhere.

use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;
use synapse_common::ApiError;
use synapse_e2ee::key_transparency::{KeyTransparencyError, SignedTreeHead};
use synapse_e2ee::key_transparency_service::{
    ConsistencyBundle, EntryBundle, GossipStatus, InclusionBundle, KeyTransparencyService, KeyTransparencyServiceError,
    KeyTransparencyVerificationKey,
};

use super::state::AppState;

/// Optional filters for the entry lookup endpoint.
#[derive(Debug, Deserialize)]
pub struct EntryQuery {
    /// Optional exact key id (for example `ed25519:DEVICE`).
    pub key_id: Option<String>,
}

fn service(state: &AppState) -> Result<&KeyTransparencyService, ApiError> {
    state
        .services
        .e2ee
        .key_transparency_service
        .as_ref()
        .ok_or_else(|| ApiError::not_found("Key transparency is not enabled on this server".to_string()))
}

fn map_error(err: KeyTransparencyServiceError) -> ApiError {
    match err {
        KeyTransparencyServiceError::EntryNotFound => {
            ApiError::not_found("No key transparency entry for this device".to_string())
        }
        e @ (KeyTransparencyServiceError::Log(KeyTransparencyError::IndexOutOfBounds { .. })
        | KeyTransparencyServiceError::Log(KeyTransparencyError::InvalidRange { .. })) => {
            ApiError::bad_request(e.to_string())
        }
        other => {
            tracing::error!(error = %other, "key transparency request failed");
            ApiError::internal("Key transparency request failed".to_string())
        }
    }
}

/// `GET /_matrix/vendor/v1/key_transparency/head`
pub async fn get_head(State(state): State<AppState>) -> Result<Json<SignedTreeHead>, ApiError> {
    let svc = service(&state)?;
    svc.current_head().await.map(Json).map_err(map_error)
}

/// `GET /_matrix/vendor/v1/key_transparency/key`
pub async fn get_key(State(state): State<AppState>) -> Result<Json<KeyTransparencyVerificationKey>, ApiError> {
    let svc = service(&state)?;
    Ok(Json(svc.verification_key()))
}

/// `GET /_matrix/vendor/v1/key_transparency/entry/{user_id}/{device_id}`
pub async fn get_entry(
    State(state): State<AppState>,
    Path((user_id, device_id)): Path<(String, String)>,
    Query(query): Query<EntryQuery>,
) -> Result<Json<EntryBundle>, ApiError> {
    let svc = service(&state)?;
    svc.entry_bundle(&user_id, &device_id, query.key_id.as_deref()).await.map(Json).map_err(map_error)
}

/// `GET /_matrix/vendor/v1/key_transparency/proof/inclusion/{leaf_index}`
pub async fn get_inclusion_proof(
    State(state): State<AppState>,
    Path(leaf_index): Path<u64>,
) -> Result<Json<InclusionBundle>, ApiError> {
    let svc = service(&state)?;
    svc.inclusion_proof(leaf_index).await.map(Json).map_err(map_error)
}

/// `GET /_matrix/vendor/v1/key_transparency/proof/consistency/{first_size}`
pub async fn get_consistency_proof(
    State(state): State<AppState>,
    Path(first_size): Path<u64>,
) -> Result<Json<ConsistencyBundle>, ApiError> {
    let svc = service(&state)?;
    svc.consistency_proof(first_size).await.map(Json).map_err(map_error)
}

/// `GET /_matrix/vendor/v1/key_transparency/gossip/status`
pub async fn get_gossip_status(State(state): State<AppState>) -> Result<Json<GossipStatus>, ApiError> {
    let svc = service(&state)?;
    let quorum = state.services.core.config.key_transparency.witness_quorum;
    svc.gossip_status(quorum).await.map(Json).map_err(map_error)
}
