use super::*;
use chrono::{Duration, Utc};
use jsonwebtoken::{encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use synapse_common::crypto::{
    hash_password_with_params, is_legacy_hash, migrate_password_hash, verify_password as verify_password_common,
};

mod claims_and_jwt;
mod login_and_registration;
mod passwords_and_service;
mod sessions_and_tokens;

pub(super) fn make_test_user(
    user_id: &str,
    password_hash: Option<&str>,
    is_admin: bool,
    is_deactivated: bool,
) -> synapse_storage::User {
    synapse_storage::User {
        user_id: user_id.to_string(),
        username: user_id.trim_start_matches('@').to_string(),
        password_hash: password_hash.map(|s| s.to_string()),
        is_admin,
        is_guest: false,
        is_shadow_banned: false,
        is_deactivated,
        created_ts: 0,
        updated_ts: None,
        displayname: None,
        avatar_url: None,
        email: None,
        phone: None,
        generation: None,
        consent_version: None,
        appservice_id: None,
        user_type: None,
        invalid_update_at: None,
        migration_state: None,
        password_changed_ts: None,
        failed_login_attempts: 0,
        locked_until: None,
    }
}
