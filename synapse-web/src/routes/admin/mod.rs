/// The `audit` module.
/// ARCH-04 归档管理端点。
pub mod archive;
pub mod audit;
/// The `cleanup` module.
pub mod cleanup;
/// 官方客户端设备安装管理（client_access）。
pub mod client_installations;
/// The `device_verify` module.
pub mod device_verify;
/// The `federation` module.
pub mod federation;
/// The `invite_lists` module.
pub mod invite_lists;
/// The `media` module.
pub mod media;
pub mod media_response;
/// The `notification` module.
pub mod notification;
/// The `policy` module.
pub mod policy;
/// The `register` module.
pub mod register;
/// The `report` module.
pub mod report;
/// The `retention` module.
pub mod retention;
/// The `room` module.
pub mod room;
/// The `security` module.
pub mod security;
/// The `server` module.
pub mod server;
/// The `token` module.
pub mod token;
/// The `user` module.
pub mod user;

#[cfg(test)]
mod dto_guard_tests;

use crate::routes::AppState;
use axum::middleware;
use axum::Router;

pub use archive::create_archive_router;
pub use audit::create_audit_router;
pub use cleanup::create_cleanup_router;
pub use client_installations::create_client_installations_router;
pub use device_verify::create_device_verify_router;
pub use federation::create_federation_router;
pub use media::create_media_router;
pub use notification::create_notification_router;
pub use policy::create_policy_router;
pub use register::create_register_router;
pub use report::create_report_router;
pub use retention::create_retention_router;
pub use security::create_security_router;
pub use server::create_server_router;
pub use token::create_token_router;
pub use user::create_user_router;

/// See [`ensure_super_admin_for_privilege_change`].
pub(crate) fn ensure_super_admin_for_privilege_change(
    admin: &crate::routes::AdminUser,
) -> Result<(), synapse_common::ApiError> {
    if admin.role != "super_admin" {
        return Err(synapse_common::ApiError::forbidden("Only super_admin can perform this operation".to_string()));
    }
    Ok(())
}

/// 目标是**管理员**时，要求操作者是 super_admin。
///
/// 专用于"改密码"这类跨级敏感操作：普通 admin 给普通用户重置密码是合理运维，但目标
/// 一旦本身是管理员，改密码就等于接管其账号——`/login` 会按目标用户的 `is_admin`
/// 签发 token，而 `should_require_admin_mfa` 只覆盖 `/_synapse/admin/**`，不拦 `/login`。
/// 见 `docs/audit/ADMIN_RBAC_SURFACE_2026-10-21.md` §2。
pub(crate) fn ensure_super_admin_when_target_is_admin(
    target_is_admin: bool,
    admin: &crate::routes::AdminUser,
) -> Result<(), synapse_common::ApiError> {
    if target_is_admin {
        ensure_super_admin_for_privilege_change(admin)
    } else {
        Ok(())
    }
}

/// 同 [`ensure_super_admin_when_target_is_admin`]，但按 `user_id` 自行查一次 `is_admin`。
///
/// 用于只拿到路径参数、没有现成用户记录的 handler（吊销 refresh token、shadow ban）。
/// 目标不存在时返回 `Ok`——"用户不存在"由调用方按自己的语义（404 或幂等成功）处理，
/// 这里只回答"权限够不够"。
pub(crate) async fn ensure_super_admin_when_target_user_is_admin(
    ctx: &crate::routes::context::AdminContext,
    target_user_id: &str,
    admin: &crate::routes::AdminUser,
) -> Result<(), synapse_common::ApiError> {
    let target_is_admin =
        ctx.user_service.get_user_by_identifier(target_user_id).await?.is_some_and(|user| user.is_admin);
    ensure_super_admin_when_target_is_admin(target_is_admin, admin)
}

/// See [`create_admin_module_router`].
pub fn create_admin_module_router(state: AppState) -> Router<crate::routes::AppState> {
    let admin_router = Router::new()
        .merge(create_audit_router())
        .merge(create_user_router())
        .merge(create_server_router(state.clone()))
        .merge(create_security_router())
        .merge(create_cleanup_router(state.clone()))
        .merge(create_notification_router())
        .merge(create_device_verify_router())
        .merge(create_client_installations_router());
    let protected = admin_router
        .merge(create_token_router())
        .merge(create_federation_router())
        .merge(create_media_router())
        .merge(create_report_router())
        .merge(create_retention_router())
        .merge(create_archive_router())
        .merge(create_policy_router())
        .merge(room::create_room_router(state.clone()))
        .route("/_synapse/admin/info", axum::routing::get(server::get_admin_info));

    // P1-4：独立的失败撤回任务重放入口，管理员确认后才重新排队。
    // 必须在 `route_layer(admin_auth_middleware)` **之前**注册，否则该路由
    // 不会套上管理员鉴权中间件。
    #[cfg(feature = "burn-after-read")]
    let protected = protected.route(
        "/_synapse/admin/v1/burn/redaction/replay",
        axum::routing::post(crate::routes::burn_after_read_admin::replay_failed_burn_redactions),
    );

    // B31：死信 pending 行的手动重放入口，复用同一条管理员鉴权链。
    #[cfg(feature = "burn-after-read")]
    let protected = protected.route(
        "/_synapse/admin/v1/burn/pending/replay",
        axum::routing::post(crate::routes::burn_after_read_admin::replay_dead_letter_burns),
    );

    // B36：死信的可观测出口——同时提供 pending 死信列表与媒体清理死信的
    // 列表/重放，运维不必再只靠日志猜测积压。
    #[cfg(feature = "burn-after-read")]
    let protected = protected
        .route(
            "/_synapse/admin/v1/burn/pending/dead-letters",
            axum::routing::get(crate::routes::burn_after_read_admin::list_dead_letter_burns),
        )
        .route(
            "/_synapse/admin/v1/burn/media/dead-letters",
            axum::routing::get(crate::routes::burn_after_read_admin::list_dead_letter_media),
        )
        .route(
            "/_synapse/admin/v1/burn/media/replay",
            axum::routing::post(crate::routes::burn_after_read_admin::replay_dead_letter_media),
        );

    let protected = protected.route_layer(middleware::from_fn_with_state(
        <crate::routes::context::AdminContext as axum::extract::FromRef<crate::routes::AppState>>::from_ref(&state),
        crate::middleware::admin_auth_middleware,
    ));

    Router::new().merge(protected).merge(create_register_router(state))
}
