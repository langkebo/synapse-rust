use super::*;

#[cfg(test)]
mod request_token_anti_enumeration_tests {
    use super::{hides_registration_state, honest_request_token_error, RequestTokenPurpose};
    use synapse_common::{ApiErrorKind, MatrixErrorCode};

    /// The two directions are opposite, and getting one backwards silently
    /// *creates* the leak the flag exists to close: a password reset hides
    /// "unregistered", registration / 3PID-add hide "already taken".
    #[test]
    fn hides_exactly_the_sensitive_registration_state_per_purpose() {
        assert!(
            hides_registration_state(RequestTokenPurpose::PasswordReset, false),
            "a password reset must hide that the address has no account"
        );
        assert!(
            !hides_registration_state(RequestTokenPurpose::PasswordReset, true),
            "an address with an account is not the sensitive fact for a password reset"
        );

        for purpose in [RequestTokenPurpose::Register, RequestTokenPurpose::ThreePidAdd] {
            assert!(hides_registration_state(purpose, true), "{purpose:?} must hide that the address is already taken");
            assert!(!hides_registration_state(purpose, false), "{purpose:?} has nothing to hide for an unused address");
        }
    }

    /// The honest branch must match the Matrix spec's statuses and errcodes:
    /// both are 400, with `M_THREEPID_NOT_FOUND` for password reset and
    /// `M_THREEPID_IN_USE` for registration / 3PID-add (the latter is specified
    /// as mirroring `/register/email/requestToken`).
    #[test]
    fn honest_errors_match_the_spec_statuses_and_codes() {
        let not_found = honest_request_token_error(RequestTokenPurpose::PasswordReset);
        assert_eq!(not_found.kind, ApiErrorKind::BadRequest);
        assert_eq!(not_found.code, MatrixErrorCode::ThreepidNotFound);
        assert_eq!(not_found.message, "Email not found");

        for purpose in [RequestTokenPurpose::Register, RequestTokenPurpose::ThreePidAdd] {
            let in_use = honest_request_token_error(purpose);
            assert_eq!(
                in_use.kind,
                ApiErrorKind::BadRequest,
                "the spec puts M_THREEPID_IN_USE under 400 for these endpoints, not 409"
            );
            assert_eq!(in_use.code, MatrixErrorCode::ThreepidInUse);
            assert_eq!(in_use.message, "Email is already in use");
        }
    }

    /// `session_data.purpose` is matched literally by the 3PID-add completion
    /// path, so the markers are wire contract, not cosmetics.
    #[test]
    fn session_purpose_markers_are_stable() {
        assert_eq!(RequestTokenPurpose::PasswordReset.as_str(), "password_reset");
        assert_eq!(RequestTokenPurpose::Register.as_str(), "register");
        assert_eq!(RequestTokenPurpose::ThreePidAdd.as_str(), "3pid_add");
    }
}

/// B-4: the shared `requestToken` body must declare the optional `next_link`.
#[cfg(test)]
mod email_token_body_tests {
    use super::RequestEmailTokenBody;

    #[test]
    fn next_link_is_accepted_and_optional() {
        let body: RequestEmailTokenBody = serde_json::from_value(serde_json::json!({
            "email": "alice@example.com",
            "client_secret": "secret",
            "send_attempt": 1,
            "next_link": "https://app.example.com/done"
        }))
        .expect("next_link must be accepted");

        assert_eq!(body.next_link.as_deref(), Some("https://app.example.com/done"));

        let without: RequestEmailTokenBody = serde_json::from_value(serde_json::json!({
            "email": "alice@example.com",
            "client_secret": "secret",
            "send_attempt": 1
        }))
        .unwrap();

        assert_eq!(without.next_link, None, "next_link 是可选字段");
    }
}

/// UIA stage list for `POST /register`（WEB-05）。
#[cfg(test)]
mod registration_uia_tests {
    use synapse_common::config::Config;
    use synapse_services::auth_capabilities::registration_uia_flows;

    fn advertised_stages(config: &Config) -> Vec<String> {
        registration_uia_flows(config).into_iter().flat_map(|flow| flow.stages).collect()
    }

    #[test]
    fn without_verification_flag_gates_dummy_flow() {
        let mut config = Config::default();
        assert!(!config.server.enable_registration_captcha, "默认不启用 captcha");
        assert!(!config.server.enable_registration_without_verification, "上游默认 false");
        assert!(!config.server.registration_requires_token, "上游默认 false（审计 #8）");
        assert!(advertised_stages(&config).is_empty(), "未开启任何注册验证方式时不得广播 dummy / registration_token");

        config.server.enable_registration_without_verification = true;
        assert_eq!(advertised_stages(&config), vec!["m.login.dummy"]);

        config.server.registration_requires_token = true;
        assert_eq!(advertised_stages(&config), vec!["m.login.dummy", "m.login.registration_token"]);
    }

    /// 审计 #8：`m.login.registration_token` 只在显式开启 `registration_requires_token`
    /// 时公布（此前无条件公布，与上游语义不一致）。
    #[test]
    fn registration_token_is_only_advertised_when_configured() {
        let mut config = Config::default();
        assert!(advertised_stages(&config).is_empty(), "默认不得广播 m.login.registration_token");

        config.server.registration_requires_token = true;
        assert_eq!(advertised_stages(&config), vec!["m.login.registration_token"]);
    }

    #[test]
    fn captcha_replaces_dummy_when_enabled() {
        let mut config = Config::default();
        config.server.enable_registration_without_verification = true;
        config.server.enable_registration_captcha = true;
        config.server.registration_requires_token = true;
        assert_eq!(advertised_stages(&config), vec!["m.login.registration_captcha", "m.login.registration_token"]);
        assert!(
            !advertised_stages(&config).iter().any(|stage| stage == "m.login.dummy"),
            "captcha 开启后 dummy 不得再作为开放注册入口"
        );
    }

    /// WEB-05：注册没有可校验的账号密码，不得再广播一个「看起来需要密码」的阶段。
    #[test]
    fn password_stage_is_never_advertised() {
        for (captcha, without_verification) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut config = Config::default();
            config.server.enable_registration_captcha = captcha;
            config.server.enable_registration_without_verification = without_verification;
            assert!(!advertised_stages(&config).iter().any(|stage| stage == "m.login.password"));
        }
    }
}

/// 审计 #9：`password_config` 默认值与策略注入（单一事实来源）。
#[cfg(test)]
mod password_config_tests {
    use synapse_common::config::Config;
    use synapse_common::validation::Validator;

    #[test]
    fn password_config_defaults_keep_existing_behaviour() {
        let config = Config::default();
        assert!(config.password_config.enabled, "默认允许本地密码登录/注册");
        let policy = &config.password_config.policy;
        assert!(policy.enabled, "默认策略开启，保持既有硬编码校验");
        assert_eq!(policy.minimum_length, 8);
        assert!(policy.require_lowercase);
        assert!(policy.require_uppercase);
        assert!(policy.require_digit);
        assert!(policy.require_symbol);
    }

    #[test]
    fn password_config_deserializes_enabled_and_policy() {
        let config: synapse_common::config::PasswordConfig = serde_json::from_value(serde_json::json!({
            "enabled": false,
            "policy": {
                "enabled": true,
                "minimum_length": 12,
                "require_lowercase": true,
                "require_uppercase": false,
                "require_digit": true,
                "require_symbol": false
            }
        }))
        .unwrap();
        assert!(!config.enabled);
        assert_eq!(config.policy.minimum_length, 12);
        assert!(!config.policy.require_uppercase);
        assert!(!config.policy.require_symbol);
    }

    #[test]
    fn validator_follows_configured_password_policy() {
        let mut policy = Config::default().password_config.policy;
        policy.minimum_length = 12;
        policy.require_symbol = false;
        let validator = Validator::default().with_password_policy(policy);

        assert!(validator.validate_password("Short1!").is_err(), "短于 minimum_length 应拒绝");
        assert!(validator.validate_password("LongEnough12").is_ok(), "不要求 symbol 时纯字母数字可过");

        let mut disabled = Config::default().password_config.policy;
        disabled.enabled = false;
        let validator = Validator::default().with_password_policy(disabled);
        assert!(validator.validate_password("a").is_ok(), "policy.enabled=false 时跳过强度检查");
        assert!(validator.validate_password("").is_err(), "空密码始终拒绝");
    }
}

/// I-15: `POST /login` used to default **any** `type` into the password branch,
/// so `{"type": "m.login.nonexistent"}` returned a 200 + access token. An
/// unknown type is a client error (400 `M_UNKNOWN`), never a password login.
#[cfg(test)]
mod login_type_tests {
    use super::resolve_login_type;
    use axum::http::StatusCode;
    use serde_json::json;
    use synapse_common::MatrixErrorCode;

    #[test]
    fn absent_type_defaults_to_password() {
        assert_eq!(resolve_login_type(&json!({})).unwrap(), "m.login.password");
    }

    #[test]
    fn every_handled_type_is_accepted() {
        for login_type in ["m.login.password", "m.login.token", "m.login.application_service"] {
            assert_eq!(resolve_login_type(&json!({ "type": login_type })).unwrap(), login_type);
        }
    }

    #[test]
    fn unknown_type_is_rejected_with_400_unknown() {
        let err = resolve_login_type(&json!({ "type": "m.login.nonexistent" })).unwrap_err();
        assert_eq!(err.http_status(), StatusCode::BAD_REQUEST);
        assert_eq!(err.code, MatrixErrorCode::Unknown);
    }

    #[test]
    fn non_string_type_is_rejected() {
        let err = resolve_login_type(&json!({ "type": 42 })).unwrap_err();
        assert_eq!(err.http_status(), StatusCode::BAD_REQUEST);
        assert_eq!(err.code, MatrixErrorCode::Unknown);
    }
}

#[cfg(test)]
mod register_available_enumeration_tests {
    use super::should_reveal_username_availability;

    // WEB-28: `/register/available` must not be a membership oracle for anonymous
    // callers; authenticated callers keep the precise answer unless inhibited.
    #[test]
    fn anonymous_never_reveals_precise_availability() {
        assert!(!should_reveal_username_availability(false, false));
        assert!(!should_reveal_username_availability(false, true));
    }

    #[test]
    fn authenticated_reveals_unless_inhibited() {
        assert!(should_reveal_username_availability(true, false));
        assert!(!should_reveal_username_availability(true, true));
    }
}
