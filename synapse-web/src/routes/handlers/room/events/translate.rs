//! Event signing, verification, translation, and conversion endpoints.

use super::super::{ensure_room_view_access, get_room_event};
use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::{EventId, RoomId};
use crate::routes::MatrixJson;
use crate::routes::{validate_event_id, validate_room_id, AuthenticatedUser};
use crate::utils::auth::resolve_request_id;
use axum::extract::{Json, State};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::{current_timestamp_millis, ApiError};

/// Request body for [`sign_room_event`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignRoomEventRequest {
    /// Device that produced the signature (defaults to `default`).
    pub device_id: Option<String>,
    /// Signing key identifier (defaults to `ed25519:<device_id>`).
    pub key_id: Option<String>,
    /// Base64 signature; required.
    pub signature: Option<String>,
    /// Algorithm echoed back to the caller (derived from `key_id` when absent).
    pub algorithm: Option<String>,
}

/// Request body for [`verify_room_event`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerifyRoomEventRequest {
    /// Only return signatures from this user.
    pub user_id: Option<String>,
    /// Only return signatures from this device.
    pub device_id: Option<String>,
}

/// Request body shared by the translation endpoints.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TranslateRequest {
    /// Target language; defaults to the configured language.
    pub target_lang: Option<String>,
    /// Optional source language hint.
    pub source_lang: Option<String>,
    /// Text to translate (otherwise the event body is used).
    pub text: Option<String>,
}

/// See [`sign_room_event`].
pub(crate) async fn sign_room_event(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(RoomId, EventId)>,
    MatrixJson(body): MatrixJson<SignRoomEventRequest>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    validate_event_id(&event_id)?;
    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let _event = ctx.room_service.messaging().get_event(&room_id, &event_id).await?;

    let device_id = body.device_id.as_deref().unwrap_or("default");

    let default_key_id = format!("ed25519:{device_id}");
    let key_id = body.key_id.as_deref().unwrap_or(&default_key_id);

    let signature =
        body.signature.as_deref().ok_or_else(|| ApiError::bad_request("signature is required".to_string()))?;

    // D-99：`algorithm` 只是**回显**给调用方（客户端声明的算法，缺省取 `key_id` 前缀）。
    // 它原先还被写进 `event_signatures.algorithm`，但那一列从来没有人读、且与 `key_id` 前缀
    // 语义重复 ⇒ 列与写入参数已删除，这里保留推导仅用于响应。
    let algorithm = body
        .algorithm
        .clone()
        .unwrap_or_else(|| key_id.split(':').next().filter(|value| !value.is_empty()).unwrap_or("ed25519").to_string());

    let created_ts = current_timestamp_millis();

    ctx.room_service
        .messaging()
        .save_event_signature(&event_id, &auth_user.user_id, device_id, signature, key_id, created_ts)
        .await?;

    Ok(Json(serde_json::json!({
        "event_id": event_id,
        "room_id": room_id,
        "user_id": auth_user.user_id,
        "device_id": device_id,
        "key_id": key_id,
        "algorithm": algorithm,
        "signed": true,
        "created_ts": created_ts
    })))
}

/// See [`verify_room_event`].
pub(crate) async fn verify_room_event(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(RoomId, EventId)>,
    MatrixJson(body): MatrixJson<VerifyRoomEventRequest>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    validate_event_id(&event_id)?;
    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let _event = ctx.room_service.messaging().get_event(&room_id, &event_id).await?;

    let signatures = ctx.room_service.messaging().get_event_signatures(&event_id).await?;

    let verify_user_id = body.user_id.as_deref();
    let verify_device_id = body.device_id.as_deref();

    let verified_signatures: Vec<serde_json::Value> = signatures
        .iter()
        .filter(|s| {
            verify_user_id.is_none_or(|uid| s.user_id == uid) && verify_device_id.is_none_or(|did| s.device_id == did)
        })
        .map(|s| {
            serde_json::json!({
                "user_id": s.user_id,
                "device_id": s.device_id,
                "key_id": s.key_id,
                "signature": s.signature,
                "created_ts": s.created_ts
            })
        })
        .collect();

    let is_valid = !verified_signatures.is_empty();

    Ok(Json(serde_json::json!({
        "event_id": event_id,
        "room_id": room_id,
        "valid": is_valid,
        "signatures": verified_signatures,
        "total": verified_signatures.len()
    })))
}

/// See [`translate_room_event`].
pub(crate) async fn translate_room_event(
    State(ctx): State<RoomContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(RoomId, EventId)>,
    MatrixJson(body): MatrixJson<TranslateRequest>,
) -> Result<Json<Value>, ApiError> {
    let request_id = resolve_request_id(&headers);
    validate_room_id(&room_id)?;
    validate_event_id(&event_id)?;
    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let event = get_room_event(&ctx, &room_id, &event_id).await?;
    let source_text = event.get("content").and_then(|c| c.get("body")).and_then(|value| value.as_str()).unwrap_or("");

    // Extract target language from request body, falling back to config default
    let target_lang = body.target_lang.as_deref().unwrap_or(&ctx.config.translate.default_target_lang);

    // Extract optional source language from request body
    let source_lang = body.source_lang.as_deref();

    // Use the text field if provided, otherwise use the event body
    let text_to_translate = body.text.as_deref().unwrap_or(source_text);

    // Call the translation service
    let translation_result =
        ctx.translation_service.translate(text_to_translate, target_lang, source_lang).await.map_err(|e| {
            ::tracing::warn!(
                request_id = %request_id,
                room_id = %room_id,
                event_id = %event_id,
                error = %e,
                "Translation failed"
            );
            ApiError::bad_request(format!("Translation failed: {}", e))
        })?;

    Ok(Json(json!({
        "room_id": room_id,
        "event_id": event_id,
        "source_text": source_text,
        "translated_text": translation_result.translated_text,
        "detected_source_lang": translation_result.detected_source_lang,
        "target_lang": translation_result.target_lang,
        "provider": translation_result.provider
    })))
}

/// See [`translate_text`].
pub(crate) async fn translate_text(
    State(ctx): State<RoomContext>,
    headers: HeaderMap,
    _auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<TranslateRequest>,
) -> Result<Json<Value>, ApiError> {
    let request_id = resolve_request_id(&headers);
    let text = body.text.as_deref().unwrap_or("");

    if text.is_empty() {
        return Ok(Json(json!({
            "translated_text": "",
            "detected_source_lang": null,
            "target_lang": "",
            "provider": "passthrough"
        })));
    }

    // Validate text length
    let max_len = ctx.config.translate.max_text_length;
    if text.len() > max_len {
        return Err(ApiError::bad_request(format!("Text too long: {} bytes (max: {})", text.len(), max_len)));
    }

    let target_lang = body.target_lang.as_deref().unwrap_or(&ctx.config.translate.default_target_lang);

    let source_lang = body.source_lang.as_deref();

    let translation_result = ctx.translation_service.translate(text, target_lang, source_lang).await.map_err(|e| {
        ::tracing::warn!(
            request_id = %request_id,
            target_lang = %target_lang,
            error = %e,
            "Translation failed"
        );
        ApiError::bad_request(format!("Translation failed: {}", e))
    })?;

    Ok(Json(json!({
        "translated_text": translation_result.translated_text,
        "detected_source_lang": translation_result.detected_source_lang,
        "target_lang": translation_result.target_lang,
        "provider": translation_result.provider
    })))
}

/// See [`convert_room_event`].
pub(crate) async fn convert_room_event(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(RoomId, EventId)>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    validate_event_id(&event_id)?;
    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;

    let event = get_room_event(&ctx, &room_id, &event_id).await?;

    Ok(Json(json!({
        "room_id": room_id,
        "event_id": event.get("event_id"),
        "converted": {
            "type": event.get("type"),
            "content": event.get("content"),
            "sender": event.get("sender"),
            "origin_server_ts": event.get("origin_server_ts")
        }
    })))
}
