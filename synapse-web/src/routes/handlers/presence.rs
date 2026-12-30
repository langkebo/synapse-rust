use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::UserId;
use crate::routes::response_helpers::filter_users_with_shared_rooms;
use crate::routes::MatrixJson;
use crate::routes::{validate_user_id, AuthenticatedUser};
use crate::utils::auth::resolve_request_id;
use axum::{
    extract::{Json, State},
    http::HeaderMap,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use synapse_common::current_timestamp_millis;
use synapse_common::{ApiError, PresenceState, MAX_MESSAGE_LENGTH};

/// 把 `last_active_ts`（绝对时间戳，ms）换算为：
/// - `last_active_ago`：距离现在的毫秒数（presence != offline 时有意义）
/// - `currently_active`：是否在近 5 分钟内有活动（presence 为 online 时才可能 true）
fn derive_activity(presence: &PresenceState, last_active_ts: Option<i64>) -> (Option<i64>, Option<bool>) {
    let now = current_timestamp_millis();
    presence.derive_activity(last_active_ts, now)
}

fn ensure_presence_access(auth_user: &AuthenticatedUser, target_user_id: &str) -> Result<(), ApiError> {
    if auth_user.user_id != target_user_id {
        return Err(ApiError::forbidden("Access denied".to_string()));
    }

    Ok(())
}

/// P1-3: Reject presence requests when the presence module is disabled in
/// server config. Returns `M_FORBIDDEN` (403): the feature is administratively
/// disabled, so the request is understood but not permitted — the Matrix spec
/// has no dedicated "feature disabled" errcode, and 403 lets clients cache the
/// decision instead of retrying as a transient failure.
fn ensure_presence_enabled(ctx: &RoomContext) -> Result<(), ApiError> {
    if !ctx.config.server.presence_enabled {
        return Err(ApiError::forbidden("Presence is not supported on this server"));
    }
    Ok(())
}

async fn ensure_presence_access_or_shared_room(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    target_user_id: &str,
) -> Result<(), ApiError> {
    if auth_user.user_id == target_user_id {
        return Ok(());
    }

    let shared = ctx.room_service.membership().share_common_room(&auth_user.user_id, target_user_id).await?;

    if !shared {
        return Err(ApiError::forbidden("Access denied".to_string()));
    }

    Ok(())
}

async fn filter_visible_presence_targets(ctx: &RoomContext, current_user_id: &str, targets: &[String]) -> Vec<String> {
    let allowed = filter_users_with_shared_rooms(&ctx.room_service, current_user_id, targets).await;

    targets.iter().filter(|target_id| allowed.contains(*target_id)).cloned().collect()
}

/// See [`get_presence`].
pub(crate) async fn get_presence(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    ensure_presence_enabled(&ctx)?;
    validate_user_id(&user_id)?;

    // P-052: Check the target user exists *before* the room-membership /
    // presence-visibility check. Otherwise a non-existent user yields 403
    // M_FORBIDDEN (because they share no rooms) instead of 404 M_NOT_FOUND,
    // which leaks user-existence information.
    ctx.account_identity_service.ensure_active_user_exists(&user_id).await?;

    ensure_presence_access_or_shared_room(&ctx, &auth_user, &user_id).await?;

    let presence = ctx.presence_service.get_presence_with_meta(&user_id).await?;

    match presence {
        Some((presence_state, status_msg, last_active_ts)) => {
            let presence_enum = PresenceState::from(presence_state.as_str());
            let (last_active_ago, currently_active) = derive_activity(&presence_enum, last_active_ts);
            Ok(Json(json!({
                "presence": presence_state,
                "status_msg": status_msg,
                "last_active_ago": last_active_ago,
                "currently_active": currently_active,
            })))
        }
        _ => Ok(Json(json!({
            "presence": PresenceState::Offline.to_string(),
            "status_msg": Option::<String>::None,
            "last_active_ago": Option::<i64>::None,
            "currently_active": Option::<bool>::None,
        }))),
    }
}

/// Request body for [`set_presence`].
#[derive(Debug, Deserialize)]
pub struct SetPresenceBody {
    /// One of `online`, `offline`, `unavailable`.
    pub presence: String,
    /// Optional status message.
    #[serde(default)]
    pub status_msg: Option<String>,
}

/// See [`set_presence`].
pub(crate) async fn set_presence(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(user_id): MatrixPath<UserId>,
    MatrixJson(body): MatrixJson<SetPresenceBody>,
) -> Result<Json<Value>, ApiError> {
    ensure_presence_enabled(&ctx)?;
    validate_user_id(&user_id)?;
    ensure_presence_access(&auth_user, &user_id)?;

    let presence_state = PresenceState::from_str_opt(&body.presence).ok_or_else(|| {
        ApiError::invalid_input(format!(
            "Invalid presence status. Must be one of: {}",
            PresenceState::valid_strs().join(", ")
        ))
    })?;

    let status_msg = body.status_msg.as_deref();

    if let Some(msg) = status_msg {
        if msg.len() > MAX_MESSAGE_LENGTH {
            return Err(ApiError::bad_request(format!(
                "Status message too long (max {MAX_MESSAGE_LENGTH} characters)"
            )));
        }
    }

    let started = std::time::Instant::now();
    ctx.presence_service.set_presence(&user_id, presence_state.as_str(), status_msg).await?;
    // 在线状态变化不写入房间事件流；若不显式唤醒订阅者的 Sliding Sync 长轮询，
    // 客户端只能等到 long-poll 超时后下一次响应才看到新状态（实测约 12~19s）。
    // 失败仅影响时延，不影响已落库的状态，故降级为告警不返回错误。
    match ctx.presence_service.get_subscribers(&user_id).await {
        Ok(subscribers) => {
            for subscriber in subscribers {
                ctx.sync_service.notify_user(&subscriber);
            }
        }
        Err(e) => {
            tracing::warn!(user_id = %user_id, error = %e, "Failed to wake presence subscribers");
        }
    }
    // P2-5: `record_presence_update` 此前零调用；服务层是冻结文件，故在最热的 HTTP 入口计时。
    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
        metrics.record_presence_update(started.elapsed().as_secs_f64());
    }

    Ok(Json(json!({})))
}

/// Request body for [`presence_list`].
#[derive(Debug, Deserialize)]
pub struct PresenceListBody {
    /// User IDs to subscribe to.
    #[serde(default)]
    pub subscribe: Option<Vec<String>>,
    /// User IDs to unsubscribe from.
    #[serde(default)]
    pub unsubscribe: Option<Vec<String>>,
}

/// See [`presence_list`].
pub(crate) async fn presence_list(
    State(ctx): State<RoomContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<PresenceListBody>,
) -> Result<Json<Value>, ApiError> {
    ensure_presence_enabled(&ctx)?;
    let request_id = resolve_request_id(&headers);
    let user_id = &auth_user.user_id;

    if let Some(subscribe) = body.subscribe {
        let mut requested_targets = Vec::new();
        for target_id in subscribe {
            validate_user_id(&target_id)?;
            requested_targets.push(target_id);
        }

        let visible_targets = filter_visible_presence_targets(&ctx, user_id, &requested_targets).await;

        for target_id in visible_targets {
            if let Err(e) = ctx.presence_service.add_subscription(user_id, &target_id).await {
                ::tracing::warn!(
                    request_id = %request_id,
                    user_id = %user_id,
                    target_user_id = %target_id,
                    error = %e,
                    "Failed to add presence subscription"
                );
            }
        }
    }

    if let Some(unsubscribe) = body.unsubscribe {
        for target_id in &unsubscribe {
            validate_user_id(target_id)?;

            if let Err(e) = ctx.presence_service.remove_subscription(user_id, target_id).await {
                ::tracing::warn!(
                    request_id = %request_id,
                    user_id = %user_id,
                    target_user_id = %target_id,
                    error = %e,
                    "Failed to remove presence subscription"
                );
            }
        }
    }

    let subscriptions = ctx.presence_service.get_subscriptions(user_id).await?;
    let subscriptions = filter_visible_presence_targets(&ctx, user_id, &subscriptions).await;

    let presence_batch = ctx.presence_service.get_presence_batch_with_meta(&subscriptions).await?;

    let mut presences = Vec::new();

    for (target_id, presence_state, status_msg, last_active_ts) in presence_batch {
        let presence_enum = PresenceState::from(presence_state.as_str());
        let (last_active_ago, currently_active) = derive_activity(&presence_enum, last_active_ts);

        presences.push(json!({
            "user_id": target_id,
            "presence": presence_state,
            "status_msg": status_msg,
            "last_active_ago": last_active_ago,
            "currently_active": currently_active,
        }));
    }

    let present_user_ids: HashSet<String> =
        presences.iter().filter_map(|p| p["user_id"].as_str().map(String::from)).collect();

    for target_id in &subscriptions {
        if !present_user_ids.contains(target_id.as_str()) {
            presences.push(json!({
                "user_id": target_id,
                "presence": PresenceState::Offline.to_string(),
                "status_msg": None::<String>,
                "last_active_ago": None::<i64>,
                "currently_active": None::<bool>,
            }));
        }
    }

    Ok(Json(json!({
        "presences": presences
    })))
}

/// See [`get_presence_list_no_path`].
pub(crate) async fn get_presence_list_no_path(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    ensure_presence_enabled(&ctx)?;
    let user_id = &auth_user.user_id;

    let subscriptions = ctx.presence_service.get_subscriptions(user_id).await?;
    let subscriptions = filter_visible_presence_targets(&ctx, user_id, &subscriptions).await;

    let presence_batch = ctx.presence_service.get_presence_batch_with_meta(&subscriptions).await?;

    let mut presences = Vec::new();

    for (target_id, presence_state, status_msg, last_active_ts) in presence_batch {
        let presence_enum = PresenceState::from(presence_state.as_str());
        let (last_active_ago, currently_active) = derive_activity(&presence_enum, last_active_ts);
        presences.push(json!({
            "user_id": target_id,
            "presence": presence_state,
            "status_msg": status_msg,
            "last_active_ago": last_active_ago,
            "currently_active": currently_active,
        }));
    }

    let present_user_ids: HashSet<String> =
        presences.iter().filter_map(|p| p["user_id"].as_str().map(String::from)).collect();

    for target_id in &subscriptions {
        if !present_user_ids.contains(target_id.as_str()) {
            presences.push(json!({
                "user_id": target_id,
                "presence": PresenceState::Offline.to_string(),
                "status_msg": None::<String>,
                "last_active_ago": None::<i64>,
                "currently_active": None::<bool>,
            }));
        }
    }

    Ok(Json(json!({
        "presences": presences
    })))
}

/// See [`get_presence_list`].
pub(crate) async fn get_presence_list(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    ensure_presence_enabled(&ctx)?;
    validate_user_id(&user_id)?;
    ensure_presence_access(&auth_user, &user_id)?;

    let subscriptions = ctx.presence_service.get_subscriptions(&user_id).await?;
    let subscriptions = filter_visible_presence_targets(&ctx, &user_id, &subscriptions).await;

    let presence_batch = ctx.presence_service.get_presence_batch_with_meta(&subscriptions).await?;

    let mut presences = Vec::new();

    for (target_id, presence_state, status_msg, last_active_ts) in presence_batch {
        let presence_enum = PresenceState::from(presence_state.as_str());
        let (last_active_ago, currently_active) = derive_activity(&presence_enum, last_active_ts);

        presences.push(json!({
            "user_id": target_id,
            "presence": presence_state,
            "status_msg": status_msg,
            "last_active_ago": last_active_ago,
            "currently_active": currently_active,
        }));
    }

    let present_user_ids: HashSet<String> =
        presences.iter().filter_map(|p| p["user_id"].as_str().map(String::from)).collect();

    for target_id in &subscriptions {
        if !present_user_ids.contains(target_id.as_str()) {
            presences.push(json!({
                "user_id": target_id,
                "presence": PresenceState::Offline.to_string(),
                "status_msg": None::<String>,
                "last_active_ago": None::<i64>,
                "currently_active": None::<bool>,
            }));
        }
    }

    Ok(Json(json!({
        "presences": presences
    })))
}
