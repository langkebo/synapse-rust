use crate::routes::context::{AdminContext, RoomContext};
use crate::routes::handlers::room::ensure_room_view_access;
use crate::routes::{validate_room_id, ApiError, AuthenticatedUser};
use std::sync::Arc;

// =============================================================================
// Core helpers — take room_service directly to avoid depending on a specific
// state type. Both AppState and RoomContext wrappers delegate here.
// =============================================================================

async fn is_member_via(
    room_service: &Arc<synapse_services::room::RoomService>,
    user_id: &str,
    room_id: &str,
) -> Result<bool, ApiError> {
    let membership = room_service.membership().get_room_membership(room_id, user_id).await?;
    Ok(membership.is_some_and(|m| m == "join"))
}

// =============================================================================
// RoomContext-based helpers — used by handlers migrated to State<RoomContext>.
// =============================================================================

/// See [`is_member_ctx`].
pub(crate) async fn is_member_ctx(ctx: &RoomContext, user_id: &str, room_id: &str) -> Result<bool, ApiError> {
    is_member_via(&ctx.room_service, user_id, room_id).await
}

/// See [`is_member_or_creator_ctx`].
pub(crate) async fn is_member_or_creator_ctx(
    ctx: &RoomContext,
    user_id: &str,
    room_id: &str,
    creator_user_id: Option<&str>,
) -> Result<bool, ApiError> {
    if creator_user_id == Some(user_id) {
        return Ok(true);
    }
    is_member_ctx(ctx, user_id, room_id).await
}

/// See [`ensure_room_member_ctx`].
pub(crate) async fn ensure_room_member_ctx(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
    error_message: &str,
) -> Result<(), ApiError> {
    if auth_user.is_admin {
        return Ok(());
    }
    let is_member = is_member_via(&ctx.room_service, &auth_user.user_id, room_id).await?;
    if !is_member {
        return Err(ApiError::forbidden(error_message.to_string()));
    }
    Ok(())
}

/// See [`ensure_room_member_strict_ctx`].
pub(crate) async fn ensure_room_member_strict_ctx(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
    error_message: &str,
) -> Result<(), ApiError> {
    let is_member = is_member_via(&ctx.room_service, &auth_user.user_id, room_id).await?;
    if !is_member {
        return Err(ApiError::forbidden(error_message.to_string()));
    }
    Ok(())
}

// =============================================================================
// 400 + 404 腿：房间格式校验与存在性判定
// =============================================================================

/// 房间存在的**唯一**写法：`400 M_INVALID_PARAM` → `404 M_NOT_FOUND`。
///
/// `MatrixPath<RoomId>` 只保证非空字符串，格式校验是这里的事；而"房间不存在"
/// 必须先于任何鉴权判定回答 404，否则等于告诉非成员"这个房间存在"。
/// 需要 view 检查的端点用 [`require_room_view`]，需要成员检查的用
/// [`require_room_member`]，两者都建立在本函数之上。
pub(crate) async fn require_room_exists(ctx: &RoomContext, room_id: &str) -> Result<(), ApiError> {
    require_room_exists_via(&ctx.room_service, room_id).await
}

/// See [`require_room_exists`]；`AdminContext` 版本。
pub(crate) async fn require_room_exists_admin(ctx: &AdminContext, room_id: &str) -> Result<(), ApiError> {
    require_room_exists_via(&ctx.room_service, room_id).await
}

async fn require_room_exists_via(
    room_service: &Arc<synapse_services::room::RoomService>,
    room_id: &str,
) -> Result<(), ApiError> {
    validate_room_id(room_id)?;
    if !room_service.state().room_exists(room_id).await.map_err(ApiError::from)? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }
    Ok(())
}

/// 成员判定的完整前置：`400` → `404` → `403`。
///
/// 与 [`require_room_view`] 同构，只是第三步换成成员检查（管理员旁路在
/// [`ensure_room_member_ctx`] 内）。手抄这三步的 handler 一律改调本函数：
/// 顺序即语义，散在调用点就再也守不住。
pub(crate) async fn require_room_member(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
    error_message: &str,
) -> Result<(), ApiError> {
    require_room_exists_via(&ctx.room_service, room_id).await?;
    ensure_room_member_ctx(ctx, auth_user, room_id, error_message).await
}

/// Gate a **view** request on a room, in the one order that defines the answer.
///
/// The sequence is the policy, not an implementation detail: a room that does
/// not exist must answer `404 M_NOT_FOUND` **even for a non-member**. Checking
/// membership first turns `/rooms/!gone:server/capabilities` into `403`, which
/// tells the client the room exists and contradicts every endpoint that gets the
/// order right. Keeping the three steps here is what makes that boundary a
/// single decision instead of 36 copies spread over 7 handler files.
///
/// `validate_room_id` stays inside because `MatrixPath<RoomId>` only enforces a
/// non-empty string — the format check is not the extractor's job. The record is
/// left to the caller: only some endpoints need it, and naming the storage type
/// here would make the web layer depend on `synapse-storage` directly.
pub(crate) async fn require_room_view(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
) -> Result<(), ApiError> {
    require_room_exists_via(&ctx.room_service, room_id).await?;
    ensure_room_view_access(ctx, auth_user, room_id).await
}

// =============================================================================
// AdminContext-based helpers — used by handlers migrated to State<AdminContext>.
// =============================================================================

/// See [`ensure_room_member_admin`].
pub(crate) async fn ensure_room_member_admin(
    ctx: &AdminContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
    error_message: &str,
) -> Result<(), ApiError> {
    if auth_user.is_admin {
        return Ok(());
    }
    let is_member = is_member_via(&ctx.room_service, &auth_user.user_id, room_id).await?;
    if !is_member {
        return Err(ApiError::forbidden(error_message.to_string()));
    }
    Ok(())
}

/// See [`ensure_room_member_strict_admin`].
pub(crate) async fn ensure_room_member_strict_admin(
    ctx: &AdminContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
    error_message: &str,
) -> Result<(), ApiError> {
    let is_member = is_member_via(&ctx.room_service, &auth_user.user_id, room_id).await?;
    if !is_member {
        return Err(ApiError::forbidden(error_message.to_string()));
    }
    Ok(())
}

// =============================================================================
// RoomService-based helpers — for callers that have room_service directly.
// =============================================================================

// NOTE: `is_joined_room_member_svc` removed as dead code — callers use
// `is_member_via` directly when they already hold a `room_service` reference.
