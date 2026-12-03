//! HTTP handlers for the Matrix Client-Server push rules API.
//!
//! All pure push-rule logic (default rule generation, merge, validation) lives
//! in `synapse_common::push_rules`. This module only contains the Axum HTTP
//! handlers that call into that shared logic.

use crate::routes::context::SyncContext;
use crate::routes::extractors::AuthenticatedUser;
use axum::{extract::State, Json};
use serde_json::Value;
use synapse_common::ApiError;

// Re-export shared logic from synapse-common (single source of truth).
pub use synapse_common::push_rules::{default_push_rules_for_user, merge_default_push_rules};

/// See [`get_push_rules_default`].
pub async fn get_push_rules_default(
    State(ctx): State<SyncContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let msc4210_enabled = ctx.config.experimental.msc4210_enabled;
    let msc4075_enabled = ctx.config.experimental.msc4075_enabled;
    let row: Option<Value> = ctx.client_push_service.get_push_rules_content(&auth_user.user_id).await?;

    let username: &str = auth_user.user_id.trim_start_matches('@').split(':').next().unwrap_or("");

    if let Some(mut content) = row {
        merge_default_push_rules(&mut content, &auth_user.user_id, username, msc4210_enabled, msc4075_enabled);
        return Ok(Json(content));
    }

    Ok(Json(default_push_rules_for_user(&auth_user.user_id, username, msc4210_enabled, msc4075_enabled)))
}

/// See [`get_push_rules_global_default`].
pub async fn get_push_rules_global_default(
    State(ctx): State<SyncContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let username: String = auth_user.user_id.trim_start_matches('@').split(':').next().unwrap_or("").to_string();
    let user_id: String = auth_user.user_id.clone();
    let msc4210_enabled = ctx.config.experimental.msc4210_enabled;
    let msc4075_enabled = ctx.config.experimental.msc4075_enabled;
    let rules: Json<Value> = get_push_rules_default(State(ctx), auth_user).await?;
    if let Some(global) = rules.0.get("global") {
        Ok(Json(global.clone()))
    } else {
        Ok(Json(default_push_rules_for_user(&user_id, &username, msc4210_enabled, msc4075_enabled)["global"].clone()))
    }
}
