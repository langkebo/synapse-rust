//! Private helpers for the admin user handlers.

use super::*;

/// Resolve a user id / username to the admin user record.
pub(super) async fn resolve_user(ctx: &AdminContext, identifier: &str) -> Result<AdminUserRecord, ApiError> {
    ctx.user_service.get_user_or_not_found(identifier).await
}
