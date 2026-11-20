//! Pure helpers for device-key request handling.

use serde_json::Value;

/// Derives the one-time-key algorithm for a key identified by `key_id` with
/// value `key_data`, matching the derivation used when persisting the key.
pub(super) fn one_time_key_algorithm<'a>(key_id: &'a str, key_data: &'a Value) -> &'a str {
    if key_data.is_string() {
        "curve25519"
    } else {
        key_id.split(':').next().unwrap_or("signed_curve25519")
    }
}

pub(super) fn is_local_user_id(user_id: &str, local_server_name: &str) -> bool {
    user_id
        .strip_prefix('@')
        .and_then(|user| user.rsplit_once(':'))
        .is_some_and(|(_, server_name)| server_name == local_server_name)
}
