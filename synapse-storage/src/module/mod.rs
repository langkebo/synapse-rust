use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use sqlx::PgPool;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use tracing::{info, instrument};

fn decode_module_cursor(cursor: &str) -> Option<(&str, i32, &str)> {
    let mut parts = cursor.split('|');
    let module_type = parts.next()?;
    let priority = parts.next()?.parse::<i32>().ok()?;
    let module_name = parts.next()?;
    if module_type.is_empty() || module_name.is_empty() || parts.next().is_some() {
        return None;
    }
    Some((module_type, priority, module_name))
}

fn encode_module_cursor(module_type: &str, priority: i32, module_name: &str) -> String {
    format!("{module_type}|{priority}|{module_name}")
}

/// Encodes the `(ts, id)` keyset cursor shared by the module log/history listings.
fn encode_ts_id_cursor(ts: i64, id: i64) -> String {
    format!("{ts}|{id}")
}

#[cfg(test)]
mod cursor_tests {
    use super::{decode_module_cursor, encode_module_cursor};

    #[test]
    fn test_module_cursor_round_trip() {
        let cursor = encode_module_cursor("spam_checker", 10, "basic-module");
        assert_eq!(decode_module_cursor(&cursor), Some(("spam_checker", 10, "basic-module")));
    }

    #[test]
    fn test_module_cursor_rejects_invalid_value() {
        assert_eq!(decode_module_cursor("bad-cursor"), None);
        assert_eq!(decode_module_cursor("type|x|name"), None);
        assert_eq!(decode_module_cursor("type|1|"), None);
    }
}

/// The `Module` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct Module {
    /// The `id` field.
    pub id: i64,
    /// The `module_name` field.
    pub module_name: String,
    /// The `module_type` field.
    pub module_type: String,
    /// The `version` field.
    pub version: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `is_enabled` field.
    pub is_enabled: bool,
    /// The `priority` field.
    pub priority: i32,
    /// The `config` field.
    pub config: Option<serde_json::Value>,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: i64,
    /// The `last_executed_ts` field.
    pub last_executed_ts: Option<i64>,
    /// The `execution_count` field.
    pub execution_count: i32,
    /// The `error_count` field.
    pub error_count: i32,
    /// The `last_error` field.
    pub last_error: Option<String>,
}

/// The `CreateModuleRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateModuleRequest {
    /// The `module_name` field.
    pub module_name: String,
    /// The `module_type` field.
    pub module_type: String,
    /// The `version` field.
    pub version: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `is_enabled` field.
    pub is_enabled: Option<bool>,
    /// The `priority` field.
    pub priority: Option<i32>,
    /// The `config` field.
    pub config: Option<serde_json::Value>,
}

/// The `SpamCheckResult` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SpamCheckResult {
    /// The `id` field.
    pub id: i64,
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `sender` field.
    pub sender: String,
    /// The `event_type` field.
    pub event_type: String,
    /// The `content` field.
    pub content: Option<serde_json::Value>,
    /// The `result` field.
    pub result: String,
    /// The `score` field.
    pub score: i32,
    /// The `reason` field.
    pub reason: Option<String>,
    /// The `checker_module` field.
    pub checker_module: String,
    /// The `checked_ts` field.
    pub checked_ts: i64,
    /// The `action_taken` field.
    pub action_taken: Option<String>,
}

/// The `CreateSpamCheckRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSpamCheckRequest {
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `sender` field.
    pub sender: String,
    /// The `event_type` field.
    pub event_type: String,
    /// The `content` field.
    pub content: serde_json::Value,
    /// The `result` field.
    pub result: String,
    /// The `score` field.
    pub score: Option<i32>,
    /// The `reason` field.
    pub reason: Option<String>,
    /// The `checker_module` field.
    pub checker_module: String,
    /// The `action_taken` field.
    pub action_taken: Option<String>,
}

/// The `ThirdPartyRuleResult` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ThirdPartyRuleResult {
    /// The `id` field.
    pub id: i64,
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `sender` field.
    pub sender: String,
    /// The `event_type` field.
    pub event_type: String,
    /// The `rule_name` field.
    pub rule_name: String,
    #[serde(rename = "allowed")]
    #[sqlx(rename = "is_allowed")]
    /// The `is_allowed` field.
    pub is_allowed: bool,
    /// The `reason` field.
    pub reason: Option<String>,
    /// The `modified_content` field.
    pub modified_content: Option<serde_json::Value>,
    /// The `checked_ts` field.
    pub checked_ts: i64,
}

/// The `CreateThirdPartyRuleRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateThirdPartyRuleRequest {
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `sender` field.
    pub sender: String,
    /// The `event_type` field.
    pub event_type: String,
    /// The `rule_name` field.
    pub rule_name: String,
    #[serde(rename = "allowed")]
    /// The `is_allowed` field.
    pub is_allowed: bool,
    /// The `reason` field.
    pub reason: Option<String>,
    /// The `modified_content` field.
    pub modified_content: Option<serde_json::Value>,
}

/// The `ModuleExecutionLog` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ModuleExecutionLog {
    /// The `id` field.
    pub id: i64,
    /// The `module_name` field.
    pub module_name: String,
    /// The `module_type` field.
    pub module_type: String,
    /// The `event_id` field.
    pub event_id: Option<String>,
    /// The `room_id` field.
    pub room_id: Option<String>,
    /// The `execution_time_ms` field.
    pub execution_time_ms: Option<i64>,
    /// The `is_success` field.
    pub is_success: bool,
    /// The `error_message` field.
    pub error_message: Option<String>,
    /// The `metadata` field.
    pub metadata: Option<serde_json::Value>,
    /// The `executed_ts` field.
    pub executed_ts: i64,
}

/// The `CreateExecutionLogRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateExecutionLogRequest {
    /// The `module_name` field.
    pub module_name: String,
    /// The `module_type` field.
    pub module_type: String,
    /// The `event_id` field.
    pub event_id: Option<String>,
    /// The `room_id` field.
    pub room_id: Option<String>,
    /// The `execution_time_ms` field.
    pub execution_time_ms: i64,
    /// The `is_success` field.
    pub is_success: bool,
    /// The `error_message` field.
    pub error_message: Option<String>,
    /// The `metadata` field.
    pub metadata: Option<serde_json::Value>,
}

/// The `AccountValidity` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct AccountValidity {
    /// The `user_id` field.
    pub user_id: String,
    /// The `expiration_at` field.
    pub expiration_at: Option<i64>,
    /// The `last_check_at` field.
    pub last_check_at: Option<i64>,
    /// The `renewal_token` field.
    pub renewal_token: Option<String>,
    /// 内存中的临时状态，不持久化到数据库。记录 renewal_token 的生成时间，
    /// 用于判断 token 是否过期，服务重启后会丢失。
    #[sqlx(skip)]
    /// The `renewal_token_ts` field.
    pub renewal_token_ts: Option<i64>,
    /// The `is_valid` field.
    pub is_valid: bool,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: i64,
}

/// The `CreateAccountValidityRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateAccountValidityRequest {
    /// The `user_id` field.
    pub user_id: String,
    /// The `expiration_at` field.
    pub expiration_at: i64,
    /// The `is_valid` field.
    pub is_valid: Option<bool>,
}

/// The `PasswordAuthProvider` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct PasswordAuthProvider {
    /// The `id` field.
    pub id: i64,
    /// The `provider_name` field.
    pub provider_name: String,
    /// The `provider_type` field.
    pub provider_type: String,
    /// The `config` field.
    pub config: Option<serde_json::Value>,
    /// The `is_enabled` field.
    pub is_enabled: bool,
    /// The `priority` field.
    pub priority: i32,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: i64,
}

/// The `CreatePasswordAuthProviderRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatePasswordAuthProviderRequest {
    /// The `provider_name` field.
    pub provider_name: String,
    /// The `provider_type` field.
    pub provider_type: String,
    /// The `config` field.
    pub config: serde_json::Value,
    /// The `is_enabled` field.
    pub is_enabled: Option<bool>,
    /// The `priority` field.
    pub priority: Option<i32>,
}

/// The `MediaCallback` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct MediaCallback {
    /// The `id` field.
    pub id: i64,
    /// The `callback_type` field.
    pub callback_type: String,
    /// The `media_id` field.
    pub media_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `status` field.
    pub status: String,
    /// The `result` field.
    pub result: Option<serde_json::Value>,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `completed_ts` field.
    pub completed_ts: Option<i64>,
    /// The `is_enabled` field.
    pub is_enabled: bool,
}

/// The `CreateMediaCallbackRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMediaCallbackRequest {
    /// The `callback_name` field.
    pub callback_name: String,
    /// The `callback_type` field.
    pub callback_type: String,
    /// The `url` field.
    pub url: String,
    /// The `method` field.
    pub method: Option<String>,
    /// The `headers` field.
    pub headers: Option<serde_json::Value>,
    /// The `is_enabled` field.
    pub is_enabled: Option<bool>,
    /// The `timeout_ms` field.
    pub timeout_ms: Option<i32>,
    /// The `retry_count` field.
    pub retry_count: Option<i32>,
    /// The user the callback is registered by (the acting admin).
    ///
    /// `media_callbacks.user_id` is `TEXT NOT NULL DEFAULT ''` and the baseline's
    /// generated `ck_media_callbacks_user_id_format` only accepts a Matrix id, so the
    /// default `''` made every insert fail with 23514. The owner has to be supplied
    /// explicitly; the admin route passes the authenticated admin's id.
    pub user_id: String,
}

/// The `AccountDataCallback` struct.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct AccountDataCallback {
    /// The `id` field.
    pub id: i64,
    /// The `callback_name` field.
    pub callback_name: String,
    /// The `is_enabled` field.
    pub is_enabled: bool,
    /// The `data_types` field.
    pub data_types: Option<Vec<String>>,
    /// The `config` field.
    pub config: Option<serde_json::Value>,
    /// The `created_ts` field.
    pub created_ts: i64,
}

/// The `CreateAccountDataCallbackRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateAccountDataCallbackRequest {
    /// The `callback_name` field.
    pub callback_name: String,
    /// The `config` field.
    pub config: serde_json::Value,
    /// The `is_enabled` field.
    pub is_enabled: Option<bool>,
    /// The `data_types` field.
    pub data_types: Option<Vec<String>>,
}

/// The `ModuleStorage` struct.
#[derive(Clone)]
pub struct ModuleStorage {
    pool: Arc<PgPool>,
}

mod storage;
mod storage_extra;

#[cfg(test)]
mod tests;
