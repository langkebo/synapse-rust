//! Sealed sender delivery HTTP endpoints (Top 10 #8).
//!
//! The delivery endpoint accepts only an opaque relay token inside the sealed
//! envelope, so it deliberately has no Matrix access-token extractor. Token
//! issuance, key publication and inbox claims are authenticated as the owner.
//! When `sealed_sender.enabled = false` every endpoint answers 404 `M_NOT_FOUND`.

use axum::extract::{FromRef, Path, State};
use axum::Json;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::server_metrics::global_server_metrics;
use synapse_common::{current_timestamp_millis, ApiError};
use synapse_e2ee::sealed_sender::{SealedEnvelope, SealedSenderError};
use synapse_e2ee::sealed_sender_service::SealedSenderService;

use super::context::AdminContext;
use super::room_access::ensure_room_member_strict_admin;
use super::{AppState, AuthenticatedUser, MatrixJson};

#[derive(Debug, Deserialize)]
pub struct PublishKeyRequest {
    pub key: String,
}

#[derive(Debug, Deserialize)]
pub struct IssueTokenRequest {
    pub room_id: String,
}

#[derive(Debug, Deserialize)]
pub struct ReportAbuseRequest {
    pub token_id: String,
    pub room_id: String,
    #[serde(default)]
    pub event_id: Option<String>,
    pub reason: String,
}

fn service(state: &AppState) -> Result<&SealedSenderService, ApiError> {
    state
        .services
        .e2ee
        .sealed_sender_service
        .as_deref()
        .ok_or_else(|| ApiError::not_found("Sealed sender is not enabled on this server".to_string()))
}

fn map_error(err: SealedSenderError) -> ApiError {
    match err {
        SealedSenderError::UnknownToken
        | SealedSenderError::TokenRevoked
        | SealedSenderError::TokenExpired
        | SealedSenderError::TokenConsumed
        | SealedSenderError::ScopeMismatch(_) => ApiError::unknown_token("Invalid or expired relay token"),
        SealedSenderError::RateLimited => ApiError::rate_limited("Relay token issuance rate limited"),
        SealedSenderError::InboxFull => ApiError::rate_limited("Recipient sealed sender inbox is full"),
        SealedSenderError::RecipientKeyNotFound => {
            ApiError::not_found("Recipient sealed sender key not found".to_string())
        }
        SealedSenderError::DeliveryNotFound => ApiError::not_found("Sealed delivery not found".to_string()),
        SealedSenderError::EmptyField(_)
        | SealedSenderError::InvalidTtl
        | SealedSenderError::InvalidMaxUses
        | SealedSenderError::InvalidAbuseReportLimit
        | SealedSenderError::InvalidRecipientKey
        | SealedSenderError::MalformedEnvelope(_)
        | SealedSenderError::PayloadTooLarge { .. }
        | SealedSenderError::InvalidReport(_) => ApiError::bad_request(err.to_string()),
        other => {
            tracing::error!(error = %other, "sealed sender request failed");
            ApiError::internal("Sealed sender request failed".to_string())
        }
    }
}

/// `PUT /_matrix/vendor/v1/sealed_sender/key`
pub async fn publish_key(
    State(state): State<AppState>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<PublishKeyRequest>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    svc.publish_key(&auth_user.user_id, &body.key).map_err(map_error)?;
    Ok(Json(json!({ "user_id": auth_user.user_id, "key": body.key })))
}

/// `GET /_matrix/vendor/v1/sealed_sender/key/{user_id}`
pub async fn get_key(
    State(state): State<AppState>,
    _auth_user: AuthenticatedUser,
    Path(user_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let key = svc.recipient_public_key(&user_id).map_err(map_error)?;
    Ok(Json(json!({ "user_id": user_id, "key": STANDARD.encode(key) })))
}

/// `POST /_matrix/vendor/v1/sealed_sender/token`
pub async fn issue_token(
    State(state): State<AppState>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<IssueTokenRequest>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let ctx = AdminContext::from_ref(&state);
    if ctx.validator.validate_room_id(&body.room_id).is_err() {
        return Err(ApiError::bad_request("Invalid room ID"));
    }
    ensure_room_member_strict_admin(
        &ctx,
        &auth_user,
        &body.room_id,
        "You must be a room member to issue sealed sender tokens",
    )
    .await?;
    let token = svc.issue_token(&auth_user.user_id, &body.room_id, current_timestamp_millis()).map_err(map_error)?;
    Ok(Json(json!({
        "token": token.token,
        "token_id": token.token_id,
        "expires_at_ms": token.expires_at_ms,
        "room_id": body.room_id,
    })))
}

/// `POST /_matrix/vendor/v1/sealed_sender/token/{token_id}/revoke`
pub async fn revoke_token(
    State(state): State<AppState>,
    auth_user: AuthenticatedUser,
    Path(token_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    svc.revoke_token(&auth_user.user_id, &token_id).map_err(map_error)?;
    Ok(Json(json!({ "revoked": true, "token_id": token_id })))
}

/// `POST /_matrix/vendor/v1/sealed_sender/deliver`
///
/// Unauthenticated by Matrix access token: the relay token inside the envelope
/// is the capability. Failures are counted as token-validation failures without
/// logging the token, sender or plaintext.
pub async fn deliver(
    State(state): State<AppState>,
    MatrixJson(envelope): MatrixJson<SealedEnvelope>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    match svc.deliver(envelope, current_timestamp_millis()) {
        Ok(receipt) => {
            if let Some(metrics) = global_server_metrics() {
                metrics.record_token_validation(true);
            }
            Ok(Json(json!({
                "accepted": true,
                "token_id": receipt.token_id,
                "remaining_uses": receipt.remaining_uses,
                "received_at_ms": receipt.received_at_ms,
            })))
        }
        Err(err) => {
            if let Some(metrics) = global_server_metrics() {
                metrics.record_token_validation(false);
            }
            tracing::warn!(target: "synapse_rust::sealed_sender", reason = %err, "sealed delivery rejected");
            Err(map_error(err))
        }
    }
}

/// `POST /_matrix/vendor/v1/sealed_sender/inbox/claim`
pub async fn claim_inbox(State(state): State<AppState>, auth_user: AuthenticatedUser) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let messages = svc.claim_inbox(&auth_user.user_id).map_err(map_error)?;
    Ok(Json(json!({ "messages": messages })))
}

/// `POST /_matrix/vendor/v1/sealed_sender/report`
///
/// Recipient-only abuse report linked to an existing delivery log entry. The
/// report records no sender identity, IP or device and never echoes the raw
/// relay token.
pub async fn report_abuse(
    State(state): State<AppState>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<ReportAbuseRequest>,
) -> Result<Json<Value>, ApiError> {
    let svc = service(&state)?;
    let report = svc
        .report_abuse(
            &auth_user.user_id,
            &body.token_id,
            &body.room_id,
            body.event_id.as_deref(),
            &body.reason,
            current_timestamp_millis(),
        )
        .map_err(map_error)?;
    tracing::info!(
        target: "synapse_rust::sealed_sender",
        token_id = %report.token_id,
        "sealed sender abuse report recorded"
    );
    Ok(Json(json!({
        "reported": true,
        "report_id": report.report_id,
        "token_id": report.token_id,
        "room_id": report.room_id,
    })))
}
