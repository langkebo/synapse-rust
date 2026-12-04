//! 密码登录的单一用例：锁定 → 密码 → 管理员 MFA → 建会话。
//!
//! `/login` 与 CAS 表单是同一条「用矩阵账号密码换会话」的路径。此前两者各写
//! 一份：CAS 那份既没有登录锁定，也没有管理员 MFA（审计 WEB-02 / WEB-03），
//! 同一条口令因此可以在 CAS 上无限猜，管理员也能不带 TOTP 登录。
//!
//! 这里把顺序固定下来，两个入口共用，避免再次漂移：
//!
//! 1. 先按 `(ip, username)` 检查锁定（含 per-IP 聚合桶）；
//! 2. **先验密码**——MFA 检查不得出现在密码之前，否则不带密码、只看响应差异
//!    就能枚举出哪些用户名是管理员；
//! 3. 仅当密码正确、账号是管理员且服务端开启 MFA 时校验 TOTP；
//! 4. 密码或 MFA 任一失败都计入锁定计数，整套成功才清零。
//!
//! 账号不存在时走 `CredentialAuth::login` 的 dummy 哈希分支，保持失败耗时与
//! 真实账号一致，不引入新的用户名枚举侧信道。

use synapse_cache::CacheManager;
use synapse_common::config::Config;
use synapse_common::ApiResult;
use synapse_services::account::UserService;
use synapse_services::account_identity_service::AccountIdentityService;
use synapse_services::auth::CredentialAuth;
use synapse_services::user_service::User;

use crate::utils::admin_auth::enforce_admin_login_mfa_svc;
use crate::utils::login_lockout::{check_login_lockout, clear_login_failures, record_login_failure};

/// 认证所需的共享依赖（按请求构建，全部是借用）。
pub(crate) struct PasswordLoginContext<'a> {
    /// 登录锁定计数器所在缓存。
    pub cache: &'a CacheManager,
    /// 读取 `security.*` 锁定与 MFA 配置。
    pub config: &'a Config,
    /// 真正的密码校验与设备/令牌签发。
    pub credential_auth: &'a dyn CredentialAuth,
    /// 管理员 MFA 需要按用户名解析账号。
    pub user_service: &'a UserService,
    /// 按 identifier 解析账号，用于判断是否需要管理员 MFA。
    pub account_identity_service: &'a AccountIdentityService,
    /// 已按受信代理规则归一化的客户端地址。
    pub client_ip: &'a str,
}

/// 单次密码登录请求的内容。
pub(crate) struct PasswordLoginRequest<'a> {
    /// 用户名或完整 user_id。
    pub username: &'a str,
    /// 明文密码。
    pub password: &'a str,
    /// 可选的设备 id（CAS 表单没有，传 `None`）。
    pub device_id: Option<&'a str>,
    /// 可选的初始设备显示名。
    pub initial_display_name: Option<&'a str>,
    /// 管理员 MFA 验证码（非管理员可忽略）。
    pub mfa_code: Option<&'a str>,
}

/// 登录成功后的会话材料：`(user, access_token, refresh_token, device_id)`。
pub(crate) type LoginSession = (User, String, String, String);

/// 唯一的密码登录入口：校验锁定、密码与管理员 MFA 后签发会话。
///
/// 失败语义：密码错误返回 `M_FORBIDDEN`（与未知用户一致）；管理员缺少或输错
/// MFA 返回 `M_ADMIN_MFA_REQUIRED` / `M_FORBIDDEN`。两类失败都会递增锁定计数，
/// 因此 TOTP 不再能被无限次在线穷举。
pub(crate) async fn authenticate_local_password(
    ctx: &PasswordLoginContext<'_>,
    req: &PasswordLoginRequest<'_>,
) -> ApiResult<LoginSession> {
    check_login_lockout(ctx.cache, ctx.config, ctx.client_ip, req.username).await?;

    // 只用于判断「该账号是否需要管理员 MFA」。这里即使提前查库，也不会在密码
    // 校验前产生任何可区分响应：密码错误一律走下面的通用失败分支。
    let resolved = ctx.account_identity_service.get_user_by_identifier(req.username).await?;
    let requires_admin_mfa = resolved.as_ref().is_some_and(|user| admin_mfa_applies(user.is_admin, ctx.config));

    if let (true, Some(user)) = (requires_admin_mfa, resolved.as_ref()) {
        let user_id = user.user_id();

        // 密码先于 MFA：失败与普通登录失败完全相同，不泄露「本账号是管理员」。
        if let Err(err) = ctx.credential_auth.verify_user_credentials(&user_id, req.password).await {
            record_login_failure(ctx.cache, ctx.config, ctx.client_ip, req.username).await;
            return Err(err);
        }

        if let Err(err) =
            enforce_admin_login_mfa_svc(&ctx.config.security, ctx.user_service, req.username, req.mfa_code).await
        {
            // MFA 失败必须计数，否则 6 位 TOTP 可被无限在线穷举。
            record_login_failure(ctx.cache, ctx.config, ctx.client_ip, req.username).await;
            return Err(err);
        }
    }

    match ctx.credential_auth.login(req.username, req.password, req.device_id, req.initial_display_name).await {
        Ok(session) => {
            clear_login_failures(ctx.cache, ctx.client_ip, req.username).await;
            Ok(session)
        }
        Err(err) => {
            record_login_failure(ctx.cache, ctx.config, ctx.client_ip, req.username).await;
            Err(err)
        }
    }
}

/// 是否要为这次登录校验管理员 TOTP：只有「管理员账号 + 服务端开启 MFA」两条同时成立。
fn admin_mfa_applies(is_admin: bool, config: &Config) -> bool {
    is_admin && config.security.admin_mfa_required
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mfa_is_only_required_for_admins_when_enabled() {
        let mut config = Config::default();
        config.security.admin_mfa_required = true;

        assert!(admin_mfa_applies(true, &config), "开启 MFA 时管理员登录必须要求 TOTP");
        assert!(!admin_mfa_applies(false, &config), "普通账号不得被要求 TOTP");
    }

    #[test]
    fn mfa_is_not_required_when_globally_disabled() {
        let mut config = Config::default();
        config.security.admin_mfa_required = false;

        assert!(!admin_mfa_applies(true, &config), "总开关关闭时不得要求 TOTP");
        assert!(!admin_mfa_applies(false, &config));
    }
}
