use super::{ensure_room_view_access, get_room_event};
use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::MatrixJson;
use crate::routes::{
    ensure_room_member_ctx, is_member_or_creator_ctx, validate_event_id, validate_receipt_type, validate_room_id,
    AuthenticatedUser,
};
use axum::extract::{Json, State};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;

/// See [`send_receipt`].
pub(crate) async fn send_receipt(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, receipt_type, event_id)): MatrixPath<(RoomId, String, EventId)>,
    body: String,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    validate_receipt_type(&receipt_type)?;
    let event_id = event_id.replace("%24", "$");
    validate_event_id(&event_id)?;

    ensure_room_member_ctx(&ctx, &auth_user, &room_id, "You must be a member of this room to send receipts").await?;

    // Element may attempt to send a read receipt for a local-echo event before the
    // remote echo has landed in the event store. Synapse tolerates that race; we
    // therefore treat "event not found" as a compatibility no-op while still
    // rejecting receipts that explicitly target an event from another room.
    if let Some(event) = ctx.room_service.messaging().get_event_record(&event_id).await? {
        if event.room_id != room_id.as_ref() {
            return Err(ApiError::not_found("Event not found".to_string()));
        }
    } else {
        return Ok(Json(json!({
            "room_id": room_id,
            "event_id": event_id,
            "receipt_type": receipt_type,
            "ts": current_timestamp_millis()
        })));
    }

    let body: Value = if body.trim().is_empty() { json!({}) } else { serde_json::from_str(&body).unwrap_or(json!({})) };

    ctx.room_service.messaging().send_receipt(&room_id, &auth_user.user_id, &event_id, &receipt_type, &body).await?;

    maybe_schedule_burn_on_read(&ctx, &auth_user.user_id, &room_id, &event_id, &receipt_type).await;

    Ok(Json(json!({
        "room_id": room_id,
        "event_id": event_id,
        "receipt_type": receipt_type,
        "ts": current_timestamp_millis()
    })))
}

/// See [`get_receipts`].
pub(crate) async fn get_receipts(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, receipt_type, event_id)): MatrixPath<(RoomId, String, EventId)>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;
    validate_receipt_type(&receipt_type)?;
    let event_id = event_id.replace("%24", "$");
    validate_event_id(&event_id)?;

    ensure_room_view_access(&ctx, &auth_user, &room_id).await?;
    get_room_event(&ctx, &room_id, &event_id).await?;

    let receipts = ctx.room_service.messaging().get_receipts(&room_id, &receipt_type, &event_id).await?;

    Ok(Json(json!({
        "receipts": receipts
    })))
}

/// `m.marked_unread` payload for [`set_read_markers`].
#[derive(Debug, Deserialize, Serialize)]
pub struct MarkedUnreadBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<String>>,
}

/// Request body for [`set_read_markers`].
#[derive(Debug, Deserialize, Serialize)]
pub struct SetReadMarkersBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_backward: Option<bool>,
    #[serde(rename = "m.fully_read", default, skip_serializing_if = "Option::is_none")]
    pub m_fully_read: Option<String>,
    // B-24: the spec key is `m.read.private` (MSC2285). `m.private_read` was a
    // typo that no client sends; keep it as an input-only alias so any caller
    // that adopted the old name keeps working.
    #[serde(rename = "m.read.private", alias = "m.private_read", default, skip_serializing_if = "Option::is_none")]
    pub m_private_read: Option<String>,
    #[serde(rename = "m.marked_unread", default, skip_serializing_if = "Option::is_none")]
    pub m_marked_unread: Option<MarkedUnreadBody>,
    #[serde(rename = "m.read", default, skip_serializing_if = "Option::is_none")]
    pub m_read: Option<String>,
}

/// See [`set_read_markers`].
pub(crate) async fn set_read_markers(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixJson(body): MatrixJson<SetReadMarkersBody>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    let room = ctx.room_service.get_room(&room_id).await?;

    let is_member =
        is_member_or_creator_ctx(&ctx, &auth_user.user_id, &room_id, room.get("creator").and_then(|v| v.as_str()))
            .await?;

    if !is_member {
        return Err(ApiError::forbidden("You are not a member of this room".to_string()));
    }

    let body = serde_json::to_value(&body)
        .map_err(|e| ApiError::internal_with_cause("Failed to serialize read markers body", e))?;
    ctx.room_service.messaging().set_read_markers(&room_id, &auth_user.user_id, &body).await?;

    // B4：`/read_markers` 与回执端点是两条独立的阅读路径。客户端常用它一次性
    // 上报 `m.read` / `m.read.private`，若这里不触发，燃烧计时只能等下一次回执，
    // 或者永远不开始。两个字段都按「读到该消息」处理。
    for event_id in
        [body_read_event_id(&body, "m.read"), body_read_event_id(&body, "m.read.private")].into_iter().flatten()
    {
        maybe_schedule_burn_on_read(&ctx, &auth_user.user_id, &room_id, &event_id, "m.read").await;
    }

    Ok(Json(json!({
        "room_id": room_id,
        "updated_ts": current_timestamp_millis()
    })))
}

use crate::routes::extractors::{EventId, RoomId};

/// 从已序列化的读标记请求体里取出某个键的事件 ID。
///
/// `set_read_markers` 消费的是 `serde_json::Value`，这里复用同一份数据，
/// 避免把请求体拆成两个来源（序列化前后不一致）。
fn body_read_event_id(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// 读到焚毁消息时由服务端代为登记销毁时间。
///
/// 为什么放在这里：客户端的「已读」本来就要发 `m.read` 回执，这是**正常阅读行为**；
/// 让服务端在这里顺手建行，就不必再依赖客户端额外调
/// `PUT /rooms/{room_id}/burn/{event_id}`。后者是纯自愿行为——改个包就能不调，
/// 消息于是永不进入倒计时。
///
/// 边界（与 `burn_after_read::schedule_burn` 保持一致，避免两套语义）：
/// - 只在 `m.read` / `m.read.private` 回执上触发；`m.fully_read` 等标记不算
///   「读到某条具体消息」。
/// - TTL 以**消息级注册表**为准（加密消息服务端看不到正文，只能信 `track`
///   登记的 `ttl_ms`）；只有在注册表缺行（未走 `track` 的明文消息）时，才回退
///   到正文里的 `m.burn_after_read.ttl_ms`，并把该 TTL 补登记进注册表。
/// - 发送方自己不发：允许的话就能替别人驱动焚毁状态。
/// - 任何失败都只记日志，**不能**影响回执本身——回执是主流程，
///   焚毁登记是附带动作，失败了下一次 sweep/回执还能补。
#[cfg(feature = "burn-after-read")]
async fn maybe_schedule_burn_on_read(
    ctx: &RoomContext,
    user_id: &str,
    room_id: &str,
    event_id: &str,
    receipt_type: &str,
) {
    // B4：`m.read.private`（MSC2285）同样是「读到某条具体消息」，只是不对外广播；
    // 焚毁计时与可见性无关，两种回执都触发。
    if !matches!(receipt_type, "m.read" | "m.read.private") {
        return;
    }

    let burn_after_ms = match ctx.burn_after_read.get_burn_event(event_id).await {
        Ok(Some(record)) => {
            if record.room_id != room_id || record.sender == user_id || record.state == "redacted" {
                // 跨房间（不该发生）、自己发的消息、或已焚毁：都不该由本端触发。
                return;
            }
            record.ttl_ms
        }
        Ok(None) => {
            // 明文兜底：消息没有注册表行，从正文读取 TTL 并补登记。
            let Ok(Some(record)) = ctx.room_service.messaging().get_event_record(event_id).await else {
                return;
            };
            if record.room_id != room_id || record.user_id == user_id {
                return;
            }
            let Some(ttl_ms) =
                record.content.get("m.burn_after_read").and_then(|v| v.get("ttl_ms")).and_then(Value::as_i64)
            else {
                return;
            };

            // 未开启阅后即焚的房间不建行，避免污染 pending 列表。
            let Ok(Some(settings)) = ctx.burn_after_read.get_burn_settings(room_id).await else {
                return;
            };
            if !settings.is_enabled {
                return;
            }

            if let Err(e) = ctx.burn_after_read.register_burn_event(event_id, room_id, &record.user_id, ttl_ms).await {
                ::tracing::warn!(
                    error = %e,
                    room_id,
                    event_id,
                    "failed to backfill burn registry from plaintext content"
                );
                return;
            }
            ttl_ms
        }
        Err(e) => {
            ::tracing::warn!(error = %e, room_id, event_id, "failed to read burn registry");
            return;
        }
    };

    // P1-5：调度失败不能只打一行日志——sweep 只处理已存在的 pending 行，
    // 不会反查「已读未登记」的消息。这里对瞬时 DB 错误做有限次重试，
    // 覆盖抖动；仍失败则升级为 error，提示需要人工补偿。
    // 重试之间只让出调度权（不睡固定窗口）：读回执是请求内路径，
    // 固定 sleep 既拖慢响应又是 flake 源。
    const BURN_SCHEDULE_MAX_ATTEMPTS: u32 = 3;
    for attempt in 0..BURN_SCHEDULE_MAX_ATTEMPTS {
        match ctx.burn_after_read.schedule_burn(user_id, room_id, event_id, burn_after_ms).await {
            Ok(_) => return,
            Err(e) if attempt + 1 < BURN_SCHEDULE_MAX_ATTEMPTS => {
                ::tracing::warn!(
                    error = %e,
                    attempt,
                    room_id,
                    event_id,
                    "read receipt landed but burn scheduling failed; retrying"
                );
                tokio::task::yield_now().await;
            }
            Err(e) => {
                ::tracing::error!(
                    error = %e,
                    room_id,
                    event_id,
                    "burn scheduling failed after retries; this message will not count down until another receipt or manual compensation"
                );
            }
        }
    }
}

/// 非 `burn-after-read` 构建下保持调用点编译通过（该 feature 关闭时不做任何事）。
#[cfg(not(feature = "burn-after-read"))]
async fn maybe_schedule_burn_on_read(
    _ctx: &RoomContext,
    _user_id: &str,
    _room_id: &str,
    _event_id: &str,
    _receipt_type: &str,
) {
}
