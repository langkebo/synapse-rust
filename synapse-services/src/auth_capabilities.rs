//! 认证能力单一真源（CS-12）。
//!
//! `GET /_matrix/client/v3/login`、`POST /login` 的类型白名单、
//! `GET /register/flows` 与 `POST /register` 的 UIA 阶段（广播与校验门禁）、
//! 账户 UIA flow 集合，以及 `GET /capabilities` 中与认证/账户安全相关的路由能力位，
//! 全部由本模块的声明表派生，避免各处各自硬编码造成「声明了但不可用」的漂移。
//!
//! 收敛后的认证面只保留：
//! - 本地密码登录/注册（`m.login.password`）
//! - 邮箱验证（`m.login.email.identity`，以及注册 captcha / 注册令牌门禁）
//! - 项目内辅助登录：一次性登录令牌（`m.login.token`）、应用服务（`m.login.application_service`）
//!
//! SSO / OIDC / CAS / SAML 已整体移除，因此本模块**不再**声明任何
//! `sso_provider_brands` 或 `m.login.sso` / `m.login.cas` / `m.login.oidc`。

use serde_json::{json, Value};
use synapse_common::config::Config;

use crate::uia_service::UiaFlow;

// ---------------------------------------------------------------------------
// Matrix auth type identifiers
// ---------------------------------------------------------------------------

/// `m.login.password` — 本地密码登录与 UIA 密码阶段。
pub const AUTH_TYPE_PASSWORD: &str = "m.login.password";
/// `m.login.token` — 一次性登录令牌（MSC3882 / QR 扫码辅助登录）。
pub const AUTH_TYPE_TOKEN: &str = "m.login.token";
/// `m.login.application_service` — 应用服务替用户换 token（内部辅助登录）。
pub const AUTH_TYPE_APPLICATION_SERVICE: &str = "m.login.application_service";
/// `m.login.email.identity` — 邮箱验证 UIA 阶段。
pub const AUTH_TYPE_EMAIL_IDENTITY: &str = "m.login.email.identity";
/// `m.login.dummy` — 注册 UIA 空阶段（仅在显式开放免验证注册时公布）。
pub const AUTH_TYPE_DUMMY: &str = "m.login.dummy";
/// `m.login.registration_token` — 注册令牌门禁阶段。
pub const AUTH_TYPE_REGISTRATION_TOKEN: &str = "m.login.registration_token";
/// `m.login.registration_captcha` — 注册验证码门禁阶段。
pub const AUTH_TYPE_REGISTRATION_CAPTCHA: &str = "m.login.registration_captcha";

// ---------------------------------------------------------------------------
// Login methods declaration (drives GET /login and POST /login)
// ---------------------------------------------------------------------------

/// `/login` 认证方式声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginMethodDeclaration {
    /// Matrix 登录 `type`。
    pub login_type: &'static str,
    /// 是否在 `GET /login` 的 `flows` 中向客户端公布。
    pub advertised: bool,
    /// `GET /login` 是否附带 `get_login_token: true`（MSC3882 登录令牌能力）。
    pub get_login_token: bool,
    /// 是否依赖本地密码后端（`password_config.enabled`）。
    pub requires_password_backend: bool,
}

/// 本仓支持的全部登录方式（`GET /login` 广播与 `POST /login` 白名单共用）。
pub const LOGIN_METHODS: &[LoginMethodDeclaration] = &[
    LoginMethodDeclaration {
        login_type: AUTH_TYPE_PASSWORD,
        advertised: true,
        get_login_token: false,
        requires_password_backend: true,
    },
    LoginMethodDeclaration {
        login_type: AUTH_TYPE_TOKEN,
        advertised: true,
        get_login_token: true,
        requires_password_backend: false,
    },
    // 应用服务登录是内部辅助能力：按上游语义不在 GET /login 公布，
    // 但 POST /login 接受（仅持合法 as_token 的调用方可用）。
    LoginMethodDeclaration {
        login_type: AUTH_TYPE_APPLICATION_SERVICE,
        advertised: false,
        get_login_token: false,
        requires_password_backend: false,
    },
];

/// 省略 `type` 时的默认登录方式（兼容未显式传 `type` 的旧密码客户端）。
pub const DEFAULT_LOGIN_TYPE: &str = AUTH_TYPE_PASSWORD;

/// `login_type` 是否在 `POST /login` 白名单内。
pub fn is_supported_login_type(login_type: &str) -> bool {
    LOGIN_METHODS.iter().any(|method| method.login_type == login_type)
}

/// 当前配置下某登录方式是否可用。
fn login_method_available(config: &Config, method: &LoginMethodDeclaration) -> bool {
    !method.requires_password_backend || config.password_config.enabled
}

/// 构造 `GET /login` 的 `flows` 数组。
///
/// 与 `POST /login` 的白名单同源：只有声明在 [`LOGIN_METHODS`] 且当前配置下
/// 可用的方式才会被公布，因此不会出现「广播了但登录接口拒绝」的漂移。
pub fn login_flows(config: &Config) -> Vec<Value> {
    LOGIN_METHODS
        .iter()
        .filter(|method| method.advertised && login_method_available(config, method))
        .map(|method| {
            if method.get_login_token {
                json!({ "type": method.login_type, "get_login_token": true })
            } else {
                json!({ "type": method.login_type })
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Registration UIA declaration (drives GET /register/flows and POST /register)
// ---------------------------------------------------------------------------

/// 注册 UIA 阶段声明。
#[derive(Debug, Clone, Copy)]
pub struct RegistrationUiaStageDeclaration {
    /// Matrix UIA 阶段类型。
    pub stage: &'static str,
    /// 当前配置下该阶段是否启用。
    pub enabled: fn(&Config) -> bool,
}

/// 注册 UIA 阶段表（顺序即 `GET /register/flows` 与 401 challenge 的广播顺序）。
pub const REGISTRATION_UIA_STAGES: &[RegistrationUiaStageDeclaration] = &[
    RegistrationUiaStageDeclaration { stage: AUTH_TYPE_REGISTRATION_CAPTCHA, enabled: registration_captcha_enabled },
    RegistrationUiaStageDeclaration { stage: AUTH_TYPE_DUMMY, enabled: registration_dummy_enabled },
    RegistrationUiaStageDeclaration { stage: AUTH_TYPE_EMAIL_IDENTITY, enabled: registration_email_enabled },
    RegistrationUiaStageDeclaration { stage: AUTH_TYPE_REGISTRATION_TOKEN, enabled: registration_token_enabled },
];

/// 注册验证码门禁是否启用。
fn registration_captcha_enabled(config: &Config) -> bool {
    config.server.enable_registration_captcha
}

/// `m.login.dummy` 只在显式开放免验证注册且未启用 captcha 时启用
/// （captcha 开启后 dummy 不得再作为开放注册入口）。
fn registration_dummy_enabled(config: &Config) -> bool {
    !config.server.enable_registration_captcha && config.server.enable_registration_without_verification
}

/// 邮箱验证注册是否启用：验证码投递依赖 SMTP。
fn registration_email_enabled(config: &Config) -> bool {
    config.smtp.enabled
}

/// 注册令牌门禁是否启用。
fn registration_token_enabled(config: &Config) -> bool {
    config.server.registration_requires_token
}

/// 当前配置下注册 UIA 可用的阶段集合。
pub fn registration_uia_flows(config: &Config) -> Vec<UiaFlow> {
    REGISTRATION_UIA_STAGES
        .iter()
        .filter(|declaration| (declaration.enabled)(config))
        .map(|declaration| UiaFlow { stages: vec![declaration.stage.to_string()] })
        .collect()
}

/// `POST /register` 是否接受该 UIA 阶段（与 [`registration_uia_flows`] 同源）。
pub fn registration_stage_enabled(config: &Config, auth_type: &str) -> bool {
    REGISTRATION_UIA_STAGES.iter().any(|declaration| declaration.stage == auth_type && (declaration.enabled)(config))
}

// ---------------------------------------------------------------------------
// Account UIA flows
// ---------------------------------------------------------------------------

/// 仅密码阶段的 UIA flow（改密之外的账户操作入口）。
///
/// 这些入口（删设备、注销账号、3PID、跨签名、登录令牌）没有 `sid` 归属校验，
/// 通告 `m.login.email.identity` 等于让任意 access token 免口令通过 UIA。
pub fn password_only_uia_flows() -> Vec<UiaFlow> {
    vec![UiaFlow { stages: vec![AUTH_TYPE_PASSWORD.to_string()] }]
}

/// 改密 UIA flows：密码或邮箱验证二选一。
///
/// 改密是唯一例外 —— `change_password_uia` 会用 `claim_used_token` 校验
/// `sid` 并要求 `client_secret` 匹配，因此 `m.login.email.identity` 在这里可验证。
pub fn password_change_uia_flows() -> Vec<UiaFlow> {
    vec![
        UiaFlow { stages: vec![AUTH_TYPE_PASSWORD.to_string()] },
        UiaFlow { stages: vec![AUTH_TYPE_EMAIL_IDENTITY.to_string()] },
    ]
}

// ---------------------------------------------------------------------------
// Authentication-related `GET /capabilities` declarations
// ---------------------------------------------------------------------------

/// `m.change_password` 能力位键名。
pub const CAPABILITY_CHANGE_PASSWORD: &str = "m.change_password";
/// `m.set_displayname` 能力位键名。
pub const CAPABILITY_SET_DISPLAYNAME: &str = "m.set_displayname";
/// `m.set_avatar_url` 能力位键名。
pub const CAPABILITY_SET_AVATAR_URL: &str = "m.set_avatar_url";
/// `m.3pid_changes` 能力位键名。
pub const CAPABILITY_THREEPID_CHANGES: &str = "m.3pid_changes";

/// `GET /capabilities` 中与认证/账户安全相关的能力位声明。
///
/// 按路由面推导：探针路由已注册即宣告可用，避免「声明了但不可用」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthCapabilityDeclaration {
    /// 能力位键名。
    pub capability: &'static str,
    /// 探针路由的 HTTP 方法。
    pub method: &'static str,
    /// 探针路由路径（必须与路由表逐字一致）。
    pub route: &'static str,
}

/// 认证/账户安全相关能力位声明表。
pub const AUTH_CAPABILITY_DECLARATIONS: &[AuthCapabilityDeclaration] = &[
    AuthCapabilityDeclaration {
        capability: CAPABILITY_CHANGE_PASSWORD,
        method: "POST",
        route: "/_matrix/client/v3/account/password",
    },
    AuthCapabilityDeclaration {
        capability: CAPABILITY_SET_DISPLAYNAME,
        method: "PUT",
        route: "/_matrix/client/v3/profile/{user_id}/displayname",
    },
    AuthCapabilityDeclaration {
        capability: CAPABILITY_SET_AVATAR_URL,
        method: "PUT",
        route: "/_matrix/client/v3/profile/{user_id}/avatar_url",
    },
    AuthCapabilityDeclaration {
        capability: CAPABILITY_THREEPID_CHANGES,
        method: "POST",
        route: "/_matrix/client/v3/account/3pid",
    },
];

/// 按能力位键名查找认证能力声明。
pub fn auth_capability_declaration(capability: &str) -> Option<&'static AuthCapabilityDeclaration> {
    AUTH_CAPABILITY_DECLARATIONS.iter().find(|declaration| declaration.capability == capability)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login_flow_types(config: &Config) -> Vec<(String, Option<bool>)> {
        login_flows(config)
            .into_iter()
            .map(|flow| {
                (
                    flow["type"].as_str().unwrap_or_default().to_string(),
                    flow.get("get_login_token").and_then(Value::as_bool),
                )
            })
            .collect()
    }

    fn registration_stages(config: &Config) -> Vec<String> {
        registration_uia_flows(config).into_iter().flat_map(|flow| flow.stages).collect()
    }

    #[test]
    fn login_flows_advertise_password_and_token_when_password_enabled() {
        let config = Config::default();
        assert!(config.password_config.enabled, "默认开启本地密码后端");

        assert_eq!(
            login_flow_types(&config),
            vec![("m.login.password".to_string(), None), ("m.login.token".to_string(), Some(true)),]
        );
    }

    #[test]
    fn login_flows_hide_password_when_password_backend_disabled() {
        let mut config = Config::default();
        config.password_config.enabled = false;

        assert_eq!(login_flow_types(&config), vec![("m.login.token".to_string(), Some(true))]);
    }

    #[test]
    fn every_advertised_login_method_is_accepted_and_whitelist_is_exact() {
        for method in LOGIN_METHODS.iter().filter(|method| method.advertised) {
            assert!(is_supported_login_type(method.login_type), "公布但未进白名单: {}", method.login_type);
        }
        // 应用服务登录是内部辅助能力：不在 GET /login 公布，但 POST /login 接受。
        assert!(is_supported_login_type(AUTH_TYPE_APPLICATION_SERVICE));
        assert!(!LOGIN_METHODS
            .iter()
            .any(|method| method.login_type == AUTH_TYPE_APPLICATION_SERVICE && method.advertised));

        assert!(is_supported_login_type(DEFAULT_LOGIN_TYPE));
        assert_eq!(DEFAULT_LOGIN_TYPE, AUTH_TYPE_PASSWORD);
        assert!(!is_supported_login_type("m.login.nonexistent"));
        assert!(!is_supported_login_type("m.login.sso"));
        assert!(!is_supported_login_type("m.login.cas"));
        assert!(!is_supported_login_type("m.login.oidc"));
    }

    #[test]
    fn registration_flows_default_to_no_stage() {
        let config = Config::default();
        assert!(registration_stages(&config).is_empty());
        for stage in REGISTRATION_UIA_STAGES {
            assert!(!registration_stage_enabled(&config, stage.stage));
        }
    }

    #[test]
    fn registration_flows_match_stage_gates() {
        let cases: &[(bool, bool, bool, &[&str])] = &[
            (false, false, true, &["m.login.registration_token"]),
            (false, true, false, &["m.login.dummy"]),
            (false, true, true, &["m.login.dummy", "m.login.registration_token"]),
            (true, false, true, &["m.login.registration_captcha", "m.login.registration_token"]),
            (true, true, false, &["m.login.registration_captcha"]),
            (true, true, true, &["m.login.registration_captcha", "m.login.registration_token"]),
        ];

        for (captcha, without_verification, requires_token, expected) in cases {
            let mut config = Config::default();
            config.server.enable_registration_captcha = *captcha;
            config.server.enable_registration_without_verification = *without_verification;
            config.server.registration_requires_token = *requires_token;

            assert_eq!(registration_stages(&config), expected.to_vec());

            // 广播与校验门禁同源：每个已公布阶段都必须被 POST /register 接受，
            // 未公布阶段必须被拒绝。
            for stage in REGISTRATION_UIA_STAGES {
                let advertised = expected.contains(&stage.stage);
                assert_eq!(
                    registration_stage_enabled(&config, stage.stage),
                    advertised,
                    "stage {} gate drifted from advertised flows",
                    stage.stage
                );
            }
        }
    }

    #[test]
    fn registration_email_identity_follows_smtp_enabled() {
        let mut config = Config::default();
        assert!(!registration_stage_enabled(&config, AUTH_TYPE_EMAIL_IDENTITY));
        assert!(registration_stages(&config).is_empty());

        config.smtp.enabled = true;
        assert_eq!(registration_stages(&config), vec![AUTH_TYPE_EMAIL_IDENTITY.to_string()]);
        assert!(registration_stage_enabled(&config, AUTH_TYPE_EMAIL_IDENTITY));
    }

    #[test]
    fn password_uia_flows_stay_password_only() {
        let flows = password_only_uia_flows();
        assert_eq!(flows.len(), 1);
        assert_eq!(flows[0].stages, vec![AUTH_TYPE_PASSWORD.to_string()]);
    }

    #[test]
    fn password_change_uia_flows_offer_password_or_email() {
        let flows = password_change_uia_flows();
        assert_eq!(flows.len(), 2);
        assert_eq!(flows[0].stages, vec![AUTH_TYPE_PASSWORD.to_string()]);
        assert_eq!(flows[1].stages, vec![AUTH_TYPE_EMAIL_IDENTITY.to_string()]);
    }

    #[test]
    fn auth_capability_declarations_are_unique_and_lookupable() {
        let mut seen = Vec::new();
        for declaration in AUTH_CAPABILITY_DECLARATIONS {
            assert!(!declaration.method.is_empty());
            assert!(declaration.route.starts_with("/_matrix/client/"));
            assert!(!seen.contains(&declaration.capability), "duplicate auth capability: {}", declaration.capability);
            seen.push(declaration.capability);

            let found = auth_capability_declaration(declaration.capability)
                .expect("declared auth capability must be lookupable");
            assert_eq!(found, declaration);
        }

        for key in [
            CAPABILITY_CHANGE_PASSWORD,
            CAPABILITY_SET_DISPLAYNAME,
            CAPABILITY_SET_AVATAR_URL,
            CAPABILITY_THREEPID_CHANGES,
        ] {
            assert!(auth_capability_declaration(key).is_some(), "missing auth capability declaration: {key}");
        }
        assert!(auth_capability_declaration("m.unknown").is_none());
        assert!(auth_capability_declaration("m.sso").is_none());
    }
}
