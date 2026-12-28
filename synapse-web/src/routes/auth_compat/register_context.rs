//! `POST /register` 专用上下文。
//!
//! 注册门禁（审计 WEB-05）需要访问 `CaptchaService` 与 `RegistrationTokenService`，
//! 两者此前只挂在 `AdminContext` 上。把它们塞进 `AuthContext` 会让公共登录路径
//! 无故多背两个依赖，也会推高 `routes/context.rs`（受文件体量棘轮约束）。
//! 因此单独定义一个窄上下文，只装配注册端点真正用到的服务。

use std::sync::Arc;

use axum::extract::FromRef;

use crate::routes::AppState;

/// `POST /register` 所需的依赖集合。
#[derive(Clone)]
pub(crate) struct RegisterContext {
    /// 读取注册开关、captcha 开关与公开 URL。
    pub config: Arc<synapse_common::config::Config>,
    /// 注册时校验用户名/密码格式。
    pub validator: Arc<synapse_common::validation::Validator>,
    /// 建账号并签发首次登录令牌。
    pub credential_auth: Arc<dyn synapse_services::auth::CredentialAuth>,
    /// 读取 access token 有效期（游客注册响应使用）。
    pub token_auth: Arc<dyn synapse_services::auth::TokenAuth>,
    /// 非游客注册的落库入口。
    pub registration_service: Arc<synapse_services::registration_service::RegistrationService>,
    /// 拼接 user_id。
    pub server_name: String,
    /// 应用服务（MSC4190）注册判据。
    pub app_service_manager: Arc<synapse_services::application_service::ApplicationServiceManager>,
    /// `enable_registration_captcha` 开启时校验 `captcha_id` + `code`。
    pub captcha_service: Arc<synapse_services::captcha_service::CaptchaService>,
    /// `m.login.registration_token` 阶段校验并消费注册 token。
    pub registration_token_service: Arc<synapse_services::registration_token_service::RegistrationTokenService>,
    /// `m.login.email.identity` 阶段校验已提交的邮箱会话并消费。
    pub email_verification_service: Arc<synapse_services::email_verification_service::EmailVerificationService>,
    /// 邮箱占用检查与注册成功后的已验证邮箱绑定。
    pub account_identity_service: Arc<synapse_services::account_identity_service::AccountIdentityService>,
}

impl FromRef<AppState> for RegisterContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            config: state.services.core.config.clone(),
            validator: state.services.core.validator.clone(),
            credential_auth: state.services.core.credential_auth.clone(),
            token_auth: state.services.core.token_auth.clone(),
            registration_service: state.services.core.registration_service.clone(),
            server_name: state.services.core.server_name.clone(),
            app_service_manager: state.services.admin.modules.app_service_manager.clone(),
            captcha_service: state.services.admin.security.captcha_service.clone(),
            registration_token_service: state.services.admin.user.registration_token_service.clone(),
            email_verification_service: state.services.admin.user.email_verification_service.clone(),
            account_identity_service: state.services.account.account_identity_service.clone(),
        }
    }
}
