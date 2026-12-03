//! 模块系统对外暴露的领域类型与 trait（spam / third-party / password auth）。
//!
//! 从 `module_service.rs` 拆出（RD-10），路径经 `pub use` 保持 `module_service::*` 不变。

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use synapse_common::error::ApiError;

/// The `SpamCheckResultType` enum.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SpamCheckResultType {
    #[serde(rename = "allow")]
    /// The `Allow` variant.
    Allow,
    #[serde(rename = "block")]
    /// The `Block` variant.
    Block,
    #[serde(rename = "shadow_ban")]
    /// The `ShadowBan` variant.
    ShadowBan,
}

impl SpamCheckResultType {
    /// See [`as_str`].
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Block => "block",
            Self::ShadowBan => "shadow_ban",
        }
    }
}

impl FromStr for SpamCheckResultType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "allow" => Ok(Self::Allow),
            "block" => Ok(Self::Block),
            "shadow_ban" => Ok(Self::ShadowBan),
            _ => Err(format!("Invalid spam check result type: {s}")),
        }
    }
}

/// The `SpamCheckContext` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpamCheckContext {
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
}

/// The `SpamCheckOutput` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpamCheckOutput {
    /// The `result` field.
    pub result: SpamCheckResultType,
    /// The `score` field.
    pub score: i32,
    /// The `reason` field.
    pub reason: Option<String>,
    /// The `action_taken` field.
    pub action_taken: Option<String>,
}

/// The `SpamChecker` trait.
#[async_trait]
pub trait SpamChecker: Send + Sync {
    /// See [`name`].
    fn name(&self) -> &str;

    /// See [`check`].
    async fn check(&self, context: &SpamCheckContext) -> Result<SpamCheckOutput, ApiError>;
}

/// The `ThirdPartyRuleContext` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThirdPartyRuleContext {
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
    /// The `state_events` field.
    pub state_events: Vec<serde_json::Value>,
}

/// The `ThirdPartyRuleOutput` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThirdPartyRuleOutput {
    #[serde(rename = "allowed")]
    /// The `is_allowed` field.
    pub is_allowed: bool,
    /// The `reason` field.
    pub reason: Option<String>,
    /// The `modified_content` field.
    pub modified_content: Option<serde_json::Value>,
}

/// The `ThirdPartyRule` trait.
#[async_trait]
pub trait ThirdPartyRule: Send + Sync {
    /// See [`name`].
    fn name(&self) -> &str;

    /// See [`check`].
    async fn check(&self, context: &ThirdPartyRuleContext) -> Result<ThirdPartyRuleOutput, ApiError>;
}

/// The `PasswordAuthContext` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordAuthContext {
    /// The `user_id` field.
    pub user_id: String,
    /// The `password` field.
    pub password: String,
    /// The `device_id` field.
    pub device_id: Option<String>,
    /// The `initial_device_display_name` field.
    pub initial_device_display_name: Option<String>,
}

/// The `PasswordAuthOutput` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordAuthOutput {
    /// The `valid` field.
    pub valid: bool,
    /// The `user_id` field.
    pub user_id: Option<String>,
}

/// The `PasswordAuthProviderTrait` trait.
#[async_trait]
pub trait PasswordAuthProviderTrait: Send + Sync {
    /// See [`name`].
    fn name(&self) -> &str;

    /// See [`check`].
    async fn check(&self, context: &PasswordAuthContext) -> Result<PasswordAuthOutput, ApiError>;
}
