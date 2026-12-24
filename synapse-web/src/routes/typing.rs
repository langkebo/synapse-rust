// Typing Routes - 打字提示路由
// Typing indicator management

use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::RoomId;
use crate::routes::MatrixJson;
use crate::routes::{ensure_room_member_strict_ctx, ApiError, AppState, AuthenticatedUser};
use axum::{
    extract::State,
    routing::{get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

async fn ensure_typing_room_access(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
) -> Result<(), ApiError> {
    ensure_room_member_strict_ctx(ctx, auth_user, room_id, "You must be a member of this room to access typing status")
        .await
}

/// Request body for [`set_typing`].
#[derive(Debug, Deserialize)]
pub struct SetTypingBody {
    /// Typing timeout in milliseconds; defaults to `30000`.
    #[serde(default)]
    pub timeout: Option<i64>,
    /// Whether the user is typing; defaults to `true`.
    #[serde(default)]
    pub typing: Option<bool>,
}

/// Set typing indicator
/// PUT /_matrix/client/v3/rooms/{room_id}/typing/{user_id}
pub async fn set_typing(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, user_id)): MatrixPath<(String, String)>,
    MatrixJson(body): MatrixJson<SetTypingBody>,
) -> Result<Json<Value>, ApiError> {
    if user_id != auth_user.user_id {
        return Err(ApiError::forbidden("Cannot set typing for other users".to_string()));
    }

    ensure_typing_room_access(&ctx, &auth_user, &room_id).await?;

    // BUS-19: 规范只要求 timeout 是毫秒整数，但无界值会被直接当作
    // `set_typing`/`expire_ts` 的 TTL 使用——负值经 `as u64` 会变成天文数字，
    // 超大值同样让状态长期不过期。这里收敛到 [1s, 60s]：小于 1s 客户端看不到，
    // 大于 60s 无意义（客户端会周期性重发）。
    let timeout = body.timeout.unwrap_or(30_000).clamp(1_000, 60_000) as u64;

    let is_typing = body.typing.unwrap_or(true);

    if is_typing {
        // BUS-08 + 3-R4: `m.typing` 的 content 是「当前全部正在输入的用户集合」，
        // 客户端按整份替换。读集合 → 清旧行 → 写唯一合并行必须在同一把房间锁内，
        // 否则并发 PUT 会各自基于旧快照覆盖，最终只剩最后一个写者。
        let typing_user_ids = ctx
            .typing_service
            .with_room_lock(&room_id, async {
                ctx.typing_service.set_typing(&room_id, &user_id, timeout).await?;

                let mut typing_user_ids: Vec<String> =
                    ctx.typing_service.get_typing_users(&room_id).await?.into_keys().collect();
                typing_user_ids.sort();
                for other in typing_user_ids.iter().filter(|other| other.as_str() != user_id) {
                    ctx.room_service.messaging().clear_typing_ephemeral_event(&room_id, other).await?;
                }
                ctx.room_service
                    .messaging()
                    .set_typing_ephemeral_event(&room_id, &user_id, &typing_user_ids, timeout as i64)
                    .await?;
                Ok(typing_user_ids)
            })
            .await?;

        let edu = serde_json::json!({
            "edu_type": "m.typing",
            "room_id": room_id,
            "content": {
                "user_ids": typing_user_ids
            }
        });
        if let Err(e) = ctx.event_broadcaster.broadcast_edu_to_room(&room_id, &edu, ctx.server_name.as_str()).await {
            ::tracing::warn!(
                room_id = %room_id,
                user_id = %user_id,
                error = %e,
                "Failed to broadcast typing EDU to federation — local state already updated"
            );
        }

        Ok(Json(json!({})))
    } else {
        // BUS-08 + 3-R4: 停止输入不能简单下发空集合 —— 房间里可能还有别人在输入。
        // 剩余集合的计算、旧行清理与唯一行重写同样放在房间锁内。
        let remaining = ctx
            .typing_service
            .with_room_lock(&room_id, async {
                ctx.typing_service.clear_typing(&room_id, &user_id).await?;

                let mut remaining: Vec<String> =
                    ctx.typing_service.get_typing_users(&room_id).await?.into_keys().collect();
                remaining.sort();

                ctx.room_service.messaging().clear_typing_ephemeral_event(&room_id, &user_id).await?;
                if let Some(writer) = remaining.first().cloned() {
                    for other in remaining.iter().filter(|other| **other != writer) {
                        ctx.room_service.messaging().clear_typing_ephemeral_event(&room_id, other).await?;
                    }
                    // 剩余用户仍在输入，刷新其 TTL；默认 30s，客户端会周期性重发。
                    ctx.room_service
                        .messaging()
                        .set_typing_ephemeral_event(&room_id, &writer, &remaining, 30_000)
                        .await?;
                } else {
                    // 停止输入且无人继续输入：写一条空的 typing tombstone，
                    // 让增量 sync 能感知 `m.typing {user_ids: []}` 的清除事件。
                    ctx.room_service.messaging().set_typing_ephemeral_event(&room_id, &user_id, &[], 30_000).await?;
                }
                Ok(remaining)
            })
            .await?;

        let edu = serde_json::json!({
            "edu_type": "m.typing",
            "room_id": room_id,
            "content": {
                "user_ids": remaining
            }
        });
        if let Err(e) = ctx.event_broadcaster.broadcast_edu_to_room(&room_id, &edu, ctx.server_name.as_str()).await {
            ::tracing::warn!(
                room_id = %room_id,
                user_id = %user_id,
                error = %e,
                "Failed to broadcast typing-clear EDU to federation — local state already updated"
            );
        }

        Ok(Json(json!({})))
    }
}

/// Get typing users in a room
/// GET /_matrix/client/v3/rooms/{room_id}/typing
pub async fn get_typing_users(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<Value>, ApiError> {
    ensure_typing_room_access(&ctx, &auth_user, &room_id).await?;

    let typing: std::collections::HashMap<String, u64> = ctx.typing_service.get_typing_users(&room_id).await?;
    let users: Vec<String> = typing.into_keys().collect();
    Ok(Json(json!({ "typing": users })))
}

/// Get user typing
/// GET /_matrix/client/v3/rooms/{room_id}/typing/{user_id}
pub async fn get_user_typing(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, user_id)): MatrixPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    ensure_typing_room_access(&ctx, &auth_user, &room_id).await?;

    let typing_ts: Option<u64> = ctx.typing_service.get_user_typing(&room_id, &user_id).await?;
    let is_typing: bool = typing_ts.is_some();
    Ok(Json(json!({ "typing": is_typing })))
}

/// Request body for [`bulk_get_typing`].
#[derive(Debug, Deserialize)]
pub struct BulkGetTypingBody {
    /// Room IDs to query; non-string entries are ignored.
    #[serde(default)]
    pub rooms: Option<Vec<Value>>,
}

/// Bulk get typing status
/// POST /_matrix/client/v3/rooms/typing
pub async fn bulk_get_typing(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<BulkGetTypingBody>,
) -> Result<Json<Value>, ApiError> {
    let room_ids =
        body.rooms.unwrap_or_default().iter().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>();

    let mut result = serde_json::Map::new();
    for room_id in room_ids {
        ensure_typing_room_access(&ctx, &auth_user, &room_id).await?;

        let typing: std::collections::HashMap<String, u64> = ctx.typing_service.get_typing_users(&room_id).await?;
        let users: Vec<String> = typing.into_keys().collect();
        result.insert(room_id, json!({ "typing": users }));
    }

    Ok(Json(json!(result)))
}

/// See [`create_typing_router`].
pub fn create_typing_router(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/_matrix/client/v3/rooms/{room_id}/typing/{user_id}",
            put(set_typing).post(set_typing).get(get_user_typing),
        )
        .route("/_matrix/client/v3/rooms/{room_id}/typing", get(get_typing_users))
        .route("/_matrix/client/v3/rooms/typing", post(bulk_get_typing))
        .with_state(state)
}
