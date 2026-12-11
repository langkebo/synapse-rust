use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use std::sync::Arc;

/// The `RegistrationCaptcha` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct RegistrationCaptcha {
    /// The `id` field.
    pub id: i64,
    /// The `captcha_id` field.
    pub captcha_id: String,
    /// The `captcha_type` field.
    pub captcha_type: String,
    /// The `target` field.
    pub target: String,
    /// The `code` field.
    pub code: String,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `expires_at` field.
    pub expires_at: i64,
    #[sqlx(rename = "used_at")]
    /// The `used_ts` field.
    pub used_ts: Option<i64>,
    #[sqlx(rename = "verified_at")]
    /// The `verified_ts` field.
    pub verified_ts: Option<i64>,
    /// The `ip_address` field.
    pub ip_address: Option<String>,
    /// The `user_agent` field.
    pub user_agent: Option<String>,
    /// The `attempt_count` field.
    pub attempt_count: i32,
    /// The `max_attempts` field.
    pub max_attempts: i32,
    /// The `status` field.
    pub status: String,
    /// The `metadata` field.
    pub metadata: serde_json::Value,
}

/// The `CaptchaSendLog` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct CaptchaSendLog {
    /// The `id` field.
    pub id: i64,
    /// The `captcha_id` field.
    pub captcha_id: Option<String>,
    /// The `captcha_type` field.
    pub captcha_type: String,
    /// The `target` field.
    pub target: String,
    /// The `sent_ts` field.
    pub sent_ts: i64,
    /// The `ip_address` field.
    pub ip_address: Option<String>,
    /// The `user_agent` field.
    pub user_agent: Option<String>,
    /// The `is_success` field.
    pub is_success: Option<bool>,
    /// The `error_message` field.
    pub error_message: Option<String>,
    /// The `provider` field.
    pub provider: Option<String>,
    /// The `provider_response` field.
    pub provider_response: Option<String>,
}

/// The `CaptchaRateLimit` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct CaptchaRateLimit {
    /// The `id` field.
    pub id: i64,
    /// The `target` field.
    pub target: String,
    /// The `ip_address` field.
    pub ip_address: Option<String>,
    /// The `captcha_type` field.
    pub captcha_type: String,
    /// The `request_count` field.
    pub request_count: i32,
    /// The `first_request_at` field.
    pub first_request_at: i64,
    /// The `last_request_at` field.
    pub last_request_at: i64,
    /// The `blocked_until` field.
    pub blocked_until: Option<i64>,
}

/// The `CaptchaTemplate` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct CaptchaTemplate {
    /// The `id` field.
    pub id: i64,
    /// The `template_name` field.
    pub template_name: String,
    /// The `captcha_type` field.
    pub captcha_type: String,
    /// The `subject` field.
    pub subject: Option<String>,
    /// The `content` field.
    pub content: String,
    /// The `variables` field.
    pub variables: serde_json::Value,
    /// The `is_default` field.
    pub is_default: bool,
    /// The `is_enabled` field.
    pub is_enabled: bool,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
}

/// The `CaptchaConfig` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct CaptchaConfig {
    /// The `id` field.
    pub id: i64,
    /// The `config_key` field.
    pub config_key: String,
    /// The `config_value` field.
    pub config_value: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: i64,
}

/// The `CreateCaptchaRequest` struct.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateCaptchaRequest {
    /// The `captcha_type` field.
    pub captcha_type: String,
    /// The `target` field.
    pub target: String,
    /// The `code` field.
    pub code: String,
    /// The `expires_in_seconds` field.
    pub expires_in_seconds: i64,
    /// The `ip_address` field.
    pub ip_address: Option<String>,
    /// The `user_agent` field.
    pub user_agent: Option<String>,
    /// The `max_attempts` field.
    pub max_attempts: i32,
    /// The `metadata` field.
    pub metadata: Option<serde_json::Value>,
}

/// The `CreateSendLogRequest` struct.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateSendLogRequest {
    /// The `captcha_id` field.
    pub captcha_id: Option<String>,
    /// The `captcha_type` field.
    pub captcha_type: String,
    /// The `target` field.
    pub target: String,
    /// The `ip_address` field.
    pub ip_address: Option<String>,
    /// The `user_agent` field.
    pub user_agent: Option<String>,
    #[serde(rename = "success")]
    /// The `is_success` field.
    pub is_success: bool,
    /// The `error_message` field.
    pub error_message: Option<String>,
    /// The `provider` field.
    pub provider: Option<String>,
    /// The `provider_response` field.
    pub provider_response: Option<String>,
}

// ── Trait ───────────────────────────────────────────────────────────────

// ── Postgres implementation ─────────────────────────────────────────────

/// The `CaptchaStorage` struct.
#[derive(Debug, Clone)]
pub struct CaptchaStorage {
    pool: Arc<PgPool>,
}

impl CaptchaStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }
}

mod lifecycle;
mod send_log;
mod template_config;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod db_tests;
