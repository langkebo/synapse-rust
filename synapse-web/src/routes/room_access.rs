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
    validate_room_id(room_id)?;
    if !ctx.room_service.state().room_exists(room_id).await.map_err(ApiError::from)? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }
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
