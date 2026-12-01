use crate::routes::context::FriendContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::UserId;
use crate::routes::MatrixJson;
use crate::routes::{
    account_compat::can_view_profile_for_requester_batch, validate_user_id, AppState, AuthenticatedUser,
};
use crate::utils::auth::resolve_request_id;
use axum::{
    extract::State,
    http::HeaderMap,
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;

mod dm;
mod friends;
mod groups;

use dm::*;
use friends::*;
use groups::*;

#[cfg(test)]
mod tests;

const DEFAULT_FRIEND_LIST_LIMIT: usize = 20;

/// See [`create_friend_router`].
pub fn create_friend_router(state: AppState) -> Router<AppState> {
    Router::new()
// ISSUE-13: 私有端点唯一规范位置是 /_matrix/vendor/v1（client 别名已按 AGENTS.md 铁律 1 删除）
        .route("/_matrix/vendor/v1/friends", get(get_friends).post(send_friend_request))
        .route(
            "/_matrix/vendor/v1/friends/search",
            get(search_friend_directory).post(search_friend_directory),
        )
        .route(
            "/_matrix/vendor/v1/friends/requests/incoming",
            get(get_incoming_requests),
        )
        .route(
            "/_matrix/vendor/v1/friends/requests/outgoing",
            get(get_outgoing_requests),
        )
        .route(
            "/_matrix/vendor/v1/friends/request",
            post(send_friend_request),
        )
        .route(
            "/_matrix/vendor/v1/friends/request/{user_id}/accept",
            post(accept_friend_request),
        )
        .route(
            "/_matrix/vendor/v1/friends/request/{user_id}/reject",
            post(reject_friend_request),
        )
        .route(
            "/_matrix/vendor/v1/friends/request/{user_id}/cancel",
            post(cancel_friend_request),
        )
        .route(
            "/_matrix/vendor/v1/friends/check/{user_id}",
            get(check_friendship),
        )
        .route(
            "/_matrix/vendor/v1/friends/suggestions",
            get(get_friend_suggestions),
        )
        .route(
            "/_matrix/vendor/v1/friends/{user_id}",
            delete(remove_friend),
        )
        .route(
            "/_matrix/vendor/v1/friends/{user_id}/note",
            put(update_friend_note),
        )
        .route(
            "/_matrix/vendor/v1/friends/{user_id}/status",
            get(get_friend_status).put(update_friend_status),
        )
        .route(
            "/_matrix/vendor/v1/friends/{user_id}/info",
            get(get_friend_info),
        )
        .route(
            "/_matrix/vendor/v1/friends/{user_id}/displayname",
            put(update_friend_displayname),
        )
        .route(
            "/_matrix/vendor/v1/friends/groups",
            get(get_friend_groups).post(create_friend_group),
        )
        .route(
            "/_matrix/vendor/v1/friends/groups/{group_id}",
            delete(delete_friend_group),
        )
        .route(
            "/_matrix/vendor/v1/friends/groups/{group_id}/name",
            put(rename_friend_group),
        )
        .route(
            "/_matrix/vendor/v1/friends/groups/{group_id}/add/{user_id}",
            post(add_friend_to_group),
        )
        .route(
            "/_matrix/vendor/v1/friends/groups/{group_id}/remove/{user_id}",
            delete(remove_friend_from_group),
        )
        .route(
            "/_matrix/vendor/v1/friends/groups/{group_id}/friends",
            get(get_friends_in_group),
        )
        .route(
            "/_matrix/vendor/v1/friends/{user_id}/groups",
            get(get_groups_for_user),
        )
        .route(
            "/_matrix/vendor/v1/friends/dm/{user_id}",
            get(get_friend_dm).post(create_friend_dm),
        )
        .with_state(state)
}

/// The `AddFriendRequest` struct.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddFriendRequest {
    /// The `user_id` field.
    pub user_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `message` field.
    pub message: Option<String>,
}

/// The `UpdateNoteRequest` struct.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateNoteRequest {
    /// The `note` field.
    pub note: String,
}

/// The `UpdateStatusRequest` struct.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateStatusRequest {
    /// The `status` field.
    pub status: String,
}

/// The `UpdateDisplaynameRequest` struct.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateDisplaynameRequest {
    #[serde(rename = "displayname")]
    /// The `display_name` field.
    pub display_name: String,
}

/// The `FriendListQueryParams` struct.
#[derive(Debug, Default, Deserialize)]
// 与仓内其它 query 提取器一致：未知查询参数一律忽略（Matrix 惯例）。此前
// `deny_unknown_fields` 会让前端多带一个参数（如 `userId=`）就整个请求 400。
pub struct FriendListQueryParams {
    #[serde(default)]
    /// The `limit` field.
    pub limit: Option<usize>,
    #[serde(default)]
    /// The `offset` field.
    pub offset: Option<usize>,
    #[serde(default)]
    /// The `from` field.
    pub from: Option<String>,
    #[serde(default)]
    /// The `sort_by` field.
    pub sort_by: Option<String>,
}

/// The `FriendSearchQuery` struct.
#[derive(Debug, Deserialize)]
// 同 `FriendListQueryParams`：查询参数开放，未知参数忽略。客户端多带一个
// `userId=` 之类的字段不应让整个搜索请求 400。
pub struct FriendSearchQuery {
    #[serde(default, alias = "query")]
    /// The `q` field.
    pub q: Option<String>,
    #[serde(default)]
    /// The `mode` field.
    pub mode: Option<String>,
    #[serde(default)]
    /// The `limit` field.
    pub limit: Option<usize>,
}

fn resolve_friend_search_term(query: &FriendSearchQuery, body: Option<&Value>) -> Option<String> {
    body.and_then(|payload| {
        payload
            .get("q")
            .or_else(|| payload.get("query"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    })
    .or_else(|| query.q.as_deref().map(str::trim).map(ToOwned::to_owned))
    .filter(|s| !s.is_empty())
}

/// The `FriendRequest` struct.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FriendRequest {
    /// The `user_id` field.
    pub user_id: String,
    #[serde(rename = "displayname")]
    /// The `display_name` field.
    pub display_name: Option<String>,
    /// The `avatar_url` field.
    pub avatar_url: Option<String>,
    /// The `message` field.
    pub message: Option<String>,
    /// The `timestamp` field.
    pub timestamp: i64,
    /// The `status` field.
    pub status: FriendRequestStatus,
}

/// The `FriendRequestStatus` enum.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FriendRequestStatus {
    /// The `Pending` variant.
    Pending,
    /// The `Accepted` variant.
    Accepted,
    /// The `Rejected` variant.
    Rejected,
    /// The `Cancelled` variant.
    Cancelled,
}

/// `/friends` 分页 `limit` 的合法区间与缺省值（BE-10）。
const FRIEND_LIST_MIN_LIMIT: usize = 1;
const FRIEND_LIST_MAX_LIMIT: usize = 200;
const FRIEND_LIST_DEFAULT_LIMIT: usize = 50;

/// 校验 `/friends` 的 `limit` 查询参数。
///
/// 缺省为 50；显式给出时必须落在 `1..=200`，越界返回 400 `M_INVALID_PARAM`，
/// 而不是静默 clamp —— 静默改写会让响应里的 `limit` 与请求值不一致。
fn resolve_friend_list_limit(limit: Option<usize>) -> Result<usize, ApiError> {
    let limit = limit.unwrap_or(FRIEND_LIST_DEFAULT_LIMIT);
    if !(FRIEND_LIST_MIN_LIMIT..=FRIEND_LIST_MAX_LIMIT).contains(&limit) {
        return Err(ApiError::invalid_param(format!(
            "limit must be between {FRIEND_LIST_MIN_LIMIT} and {FRIEND_LIST_MAX_LIMIT} (got {limit})"
        )));
    }
    Ok(limit)
}

/// The `FriendSuggestionsQuery` struct.
#[derive(Debug, Deserialize)]
// 同 `FriendListQueryParams`：未知查询参数忽略。
pub struct FriendSuggestionsQuery {
    /// The `limit` field.
    pub limit: Option<i64>,
}

/// The `CreateGroupRequest` struct.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateGroupRequest {
    /// The `name` field.
    pub name: String,
}

/// The `RenameGroupRequest` struct.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameGroupRequest {
    /// The `name` field.
    pub name: String,
}

/// `POST /_matrix/vendor/v1/friends/dm/{user_id}` 的可选请求体（B-2）。
///
/// `is_private: true` 只在**新建**房间时生效：额外写 `history_visibility=invited`、
/// `com.hula.privacy` state 与默认 7 天 retention；命中已有房间时只回显请求值。
/// 契约见 `docs/sdk/friends.md`「私信房间」。
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateFriendDmRequest {
    /// 是否创建私密 DM。
    #[serde(default)]
    pub is_private: Option<bool>,
}

/// Build the room config for a friend DM. Kept separate from the handler so the
/// encryption policy is directly testable.
fn build_friend_dm_room_config(
    friend_user_id: &str,
    is_private: bool,
) -> synapse_services::friend_room_service::FriendRoomCreateRoomConfig {
    synapse_services::friend_room_service::FriendRoomCreateRoomConfig {
        visibility: Some("private".to_string()),
        room_alias_name: None,
        name: None,
        topic: None,
        invite_list: Some(vec![friend_user_id.to_string()]),
        preset: Some("private_chat".to_string()),
        // B-1：好友 DM 一律写 m.room.encryption。
        // 这个端点只有可选的 `is_private` body，不提供 allow_plaintext 逃生口：它是产品主路径，
        // 造出明文私聊没有任何合理场景。需要明文（自动化/机器人）请走
        // /_matrix/vendor/v1/create_dm 并显式传 allow_plaintext。
        encryption: Some(crate::routes::dm::DM_ENCRYPTION_ALGORITHM.to_string()),
        // B-6：好友 DM 按「1 天 / 50 条」轮换 Megolm session。
        encryption_rotation_period_ms: Some(synapse_services::room::DM_MEGOLM_ROTATION_PERIOD_MS),
        encryption_rotation_period_msgs: Some(synapse_services::room::DM_MEGOLM_ROTATION_PERIOD_MSGS),
        // B-2：私密 DM 收紧历史可见性，并写 com.hula.privacy 标记；
        // 非私密 DM 保持既有行为（交由 preset 默认值）。
        history_visibility: is_private.then(|| "invited".to_string()),
        is_direct: Some(true),
        room_type: None,
        initial_state: is_private.then(|| {
            vec![json!({
                "type": "com.hula.privacy",
                "state_key": "",
                "content": {"action": "block_screenshot", "is_private": true},
            })]
        }),
        creation_content: None,
        room_version: None,
        power_level_content_override: None,
    }
}
