//! B-17 `server` handling on `/publicRooms` (extracted from `directory_reporting.rs` for
//! the file-size ratchet).

use super::resolve_remote_directory;
use crate::routes::extractors::OptionalAuthenticatedUser;
use synapse_common::error::MatrixErrorCode;

const LOCAL: &str = "example.com";

fn anonymous() -> OptionalAuthenticatedUser {
    OptionalAuthenticatedUser {
        user_id: None,
        device_id: None,
        is_admin: false,
        is_shadow_banned: false,
        is_guest: false,
        appservice_id: None,
        access_token: None,
    }
}

fn authenticated() -> OptionalAuthenticatedUser {
    OptionalAuthenticatedUser {
        user_id: Some("@alice:example.com".to_string()),
        device_id: Some("DEV".to_string()),
        is_admin: false,
        is_shadow_banned: false,
        is_guest: false,
        appservice_id: None,
        access_token: Some("token".to_string()),
    }
}

#[test]
fn absent_server_stays_local() {
    assert_eq!(resolve_remote_directory(None, &anonymous(), LOCAL).unwrap(), None);
}

#[test]
fn own_server_name_stays_local_case_insensitively() {
    assert_eq!(resolve_remote_directory(Some("EXAMPLE.COM"), &anonymous(), LOCAL).unwrap(), None);
}

#[test]
fn structurally_invalid_server_name_is_rejected() {
    for bad in ["", "evil.example/../admin", "evil\0.example"] {
        let err = resolve_remote_directory(Some(bad), &authenticated(), LOCAL).unwrap_err();
        assert_eq!(err.code(), &MatrixErrorCode::InvalidParam, "{bad:?} must be a 400");
    }
}

#[test]
fn anonymous_remote_relay_requires_a_token() {
    let err = resolve_remote_directory(Some("remote.example"), &anonymous(), LOCAL).unwrap_err();
    assert_eq!(err.code(), &MatrixErrorCode::MissingToken);
}

#[test]
fn authenticated_remote_relay_is_resolved() {
    assert_eq!(
        resolve_remote_directory(Some("remote.example"), &authenticated(), LOCAL).unwrap(),
        Some("remote.example".to_string())
    );
}
