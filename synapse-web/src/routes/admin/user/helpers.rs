//! Private helpers for the admin user handlers.

use super::*;

/// Resolve a user id / username to the admin user record.
pub(super) async fn resolve_user(ctx: &AdminContext, identifier: &str) -> Result<AdminUserRecord, ApiError> {
    ctx.user_service.get_user_or_not_found(identifier).await
}

/// 记录管理员对用户执行敏感操作失败的错误日志，并原样返回错误。
pub(super) fn log_admin_user_action_error(
    admin_user_id: &str,
    target_user_id: &str,
    action: &'static str,
    error: ApiError,
) -> ApiError {
    tracing::error!(
        admin_user = %admin_user_id,
        target_user = %target_user_id,
        action,
        error = %error,
        "Admin user action failed"
    );
    error
}
