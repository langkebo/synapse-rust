// Widget Storage - MSC4261
// Implements embedded application support for Matrix rooms
// Following project field naming standards

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

/// The `Widget` struct.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Widget {
    /// The `id` field.
    pub id: i64,
    /// The `widget_id` field.
    pub widget_id: String,
    /// Room scope of the widget. Widgets are always room-scoped: there is no
    /// account-level widget surface, so this matches `widgets.room_id NOT NULL`
    /// in the baseline instead of being an `Option` the database can never hold.
    pub room_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `widget_type` field.
    pub widget_type: String,
    /// The `url` field.
    pub url: String,
    /// The `name` field.
    pub name: String,
    /// The `data` field.
    pub data: serde_json::Value,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
    /// The `is_active` field.
    pub is_active: bool,
}

/// The `CreateWidgetParams` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateWidgetParams {
    /// The `widget_id` field.
    pub widget_id: String,
    /// Room the widget belongs to. Required — see [`Widget::room_id`].
    pub room_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `widget_type` field.
    pub widget_type: String,
    /// The `url` field.
    pub url: String,
    /// The `name` field.
    pub name: String,
    /// The `data` field.
    pub data: serde_json::Value,
}

/// The `WidgetPermission` struct.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct WidgetPermission {
    /// The `id` field.
    pub id: i64,
    /// The `widget_id` field.
    pub widget_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `permissions` field.
    pub permissions: serde_json::Value,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
}

/// The `WidgetSession` struct.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct WidgetSession {
    /// The `id` field.
    pub id: i64,
    /// The `session_id` field.
    pub session_id: String,
    /// The `widget_id` field.
    pub widget_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `device_id` field.
    pub device_id: Option<String>,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `last_active_ts` field.
    pub last_active_ts: Option<i64>,
    /// The `expires_at` field.
    pub expires_at: Option<i64>,
    /// The `is_active` field.
    pub is_active: bool,
}

/// The `WidgetStoreApi` trait.
#[async_trait]
pub trait WidgetStoreApi: Send + Sync {
    /// See [`create_widget`].
    async fn create_widget(&self, params: CreateWidgetParams) -> Result<Widget, sqlx::Error>;
    /// See [`get_widget`].
    async fn get_widget(&self, widget_id: &str) -> Result<Option<Widget>, sqlx::Error>;
    /// See [`get_room_widgets`].
    async fn get_room_widgets(&self, room_id: &str) -> Result<Vec<Widget>, sqlx::Error>;
    /// See [`get_user_widgets`].
    async fn get_user_widgets(&self, user_id: &str) -> Result<Vec<Widget>, sqlx::Error>;
    /// See [`update_widget`].
    async fn update_widget(
        &self,
        widget_id: &str,
        url: Option<&str>,
        name: Option<&str>,
        data: Option<&serde_json::Value>,
    ) -> Result<Option<Widget>, sqlx::Error>;
    /// See [`delete_widget`].
    async fn delete_widget(&self, widget_id: &str) -> Result<bool, sqlx::Error>;
    /// See [`set_widget_permission`].
    async fn set_widget_permission(
        &self,
        widget_id: &str,
        user_id: &str,
        permissions: serde_json::Value,
    ) -> Result<WidgetPermission, sqlx::Error>;
    /// See [`get_widget_permissions`].
    async fn get_widget_permissions(&self, widget_id: &str) -> Result<Vec<WidgetPermission>, sqlx::Error>;
    /// See [`get_user_widget_permission`].
    async fn get_user_widget_permission(
        &self,
        widget_id: &str,
        user_id: &str,
    ) -> Result<Option<WidgetPermission>, sqlx::Error>;
    /// See [`delete_widget_permission`].
    async fn delete_widget_permission(&self, widget_id: &str, user_id: &str) -> Result<bool, sqlx::Error>;
    /// See [`create_session`].
    async fn create_session(
        &self,
        session_id: &str,
        widget_id: &str,
        user_id: &str,
        device_id: Option<&str>,
        expires_in_ms: Option<i64>,
    ) -> Result<WidgetSession, sqlx::Error>;
    /// See [`get_session`].
    async fn get_session(&self, session_id: &str) -> Result<Option<WidgetSession>, sqlx::Error>;
    /// See [`update_session_activity`].
    async fn update_session_activity(&self, session_id: &str) -> Result<bool, sqlx::Error>;
    /// See [`terminate_session`].
    async fn terminate_session(&self, session_id: &str) -> Result<bool, sqlx::Error>;
    /// See [`get_widget_sessions`].
    async fn get_widget_sessions(&self, widget_id: &str) -> Result<Vec<WidgetSession>, sqlx::Error>;
    /// See [`cleanup_expired_sessions`].
    async fn cleanup_expired_sessions(&self) -> Result<u64, sqlx::Error>;
}

/// The `WidgetStorage` struct.
#[derive(Clone)]
pub struct WidgetStorage {
    pool: Arc<PgPool>,
}

mod storage;
mod store_api;

#[cfg(test)]
mod db_tests;
#[cfg(test)]
mod tests;
