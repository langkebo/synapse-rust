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

/// UIA stage allow-list for `POST /register`.
#[cfg(test)]
mod registration_uia_tests {
    use super::{check_registration_auth, registration_uia_flows};
    use serde_json::json;

    fn advertised_stages() -> Vec<String> {
        registration_uia_flows().into_iter().flat_map(|flow| flow.stages).collect()
    }

    #[test]
    fn advertised_flows_match_the_challenge_body() {
        assert_eq!(advertised_stages(), vec!["m.login.dummy".to_string(), "m.login.password".to_string()]);
    }

    #[test]
    fn advertised_stage_is_accepted() {
        assert!(check_registration_auth(&json!({ "type": "m.login.dummy" })).is_ok());
        assert!(check_registration_auth(&json!({ "type": "m.login.password" })).is_ok());
    }

    #[test]
    fn forged_stage_is_rejected() {
        // A stage we never advertised must not satisfy UIA, otherwise a bogus
        // registration token would be enough to create accounts.
        assert!(check_registration_auth(&json!({ "type": "m.login.registration_token", "token": "x" })).is_err());
        assert!(check_registration_auth(&json!({ "type": "m.login.terms", "terms": {} })).is_err());
        assert!(check_registration_auth(&json!({ "type": "m.login.recaptcha" })).is_err());
    }

    #[test]
    fn missing_type_is_rejected() {
        assert!(check_registration_auth(&json!({})).is_err());
        assert!(check_registration_auth(&json!({ "session": "abc" })).is_err());
        assert!(check_registration_auth(&json!("m.login.dummy")).is_err());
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
