use crate::routes::context::DeviceContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::response_helpers::filter_users_with_shared_rooms;
use crate::routes::MatrixJson;
use crate::routes::{ApiError, AppState, AuthenticatedUser};
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::types::DeviceId;

async fn require_password_uia(
    ctx: &DeviceContext,
    auth_user: &AuthenticatedUser,
    body: &Value,
) -> Result<(), Response> {
    // MSC4190: an appservice may manage devices on behalf of the virtual user
    // it impersonates without user-interactive auth. The upstream servlets
    // short-circuit UIA when `requester.app_service_id` is set
    // (`synapse/rest/client/devices.py`).
    if auth_user.appservice_id.is_some() {
        ::tracing::debug!(
            target: "device_mgmt",
            user_id = %auth_user.user_id,
            "MSC4190: skipping user-interactive auth for appservice device management"
        );
        return Ok(());
    }

    let auth = body.get("auth");
    // [FIXED] removed intermediate services.core binding
    // [FIXED] removed intermediate services.extensions binding

    match auth {
        None => {
            let session = ctx
                .uia_service
                .create_session(
                    &auth_user.user_id,
                    synapse_services::uia_service::UiaService::get_delete_device_flows(),
                )
                .await;
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(ctx.uia_service.build_uia_response(
                    &session,
                    "M_UIA_REQUIRED",
                    "User-Interactive Authentication required",
                )),
            )
                .into_response());
        }
        Some(auth_val) => {
            // P-054: Do not delegate to `validate_auth` here. That helper marks
            // the stage complete and removes the session *before* the password
            // has actually been verified, which destroys the UIA session on a
            // wrong password and yields "Unknown or expired session" on retry.
            // Instead, look up the session manually, verify credentials, and
            // only complete the stage on success — keeping the session alive
            // across failed attempts so the client can retry with a different
            // password (per Matrix UIA spec).
            let flows = synapse_services::uia_service::UiaService::get_delete_device_flows();
            let session_id = auth_val.get("session").and_then(|v| v.as_str());
            let session = match session_id {
                Some(sid) => match ctx.uia_service.get_session(sid).await {
                    Some(s) if s.user_id == auth_user.user_id => s,
                    Some(_) => {
                        let new_session = ctx.uia_service.create_session(&auth_user.user_id, flows).await;
                        return Err((
                            StatusCode::UNAUTHORIZED,
                            Json(ctx.uia_service.build_uia_response(
                                &new_session,
                                "M_FORBIDDEN",
                                "Session belongs to a different user",
                            )),
                        )
                            .into_response());
                    }
                    None => {
                        let new_session = ctx.uia_service.create_session(&auth_user.user_id, flows).await;
                        return Err((
                            StatusCode::UNAUTHORIZED,
                            Json(ctx.uia_service.build_uia_response(
                                &new_session,
                                "M_UNKNOWN",
                                "Unknown or expired session",
                            )),
                        )
                            .into_response());
                    }
                },
                None => {
                    let new_session = ctx.uia_service.create_session(&auth_user.user_id, flows).await;
                    return Err((
                        StatusCode::UNAUTHORIZED,
                        Json(ctx.uia_service.build_uia_response(
                            &new_session,
                            "M_UIA_REQUIRED",
                            "User-Interactive Authentication required",
                        )),
                    )
                        .into_response());
                }
            };

            let auth_type = auth_val.get("type").and_then(|v| v.as_str()).unwrap_or("");

            // Reject auth types that are not part of any configured flow.
            let valid_stages: Vec<String> = session.flows.iter().flat_map(|f| f.stages.iter().cloned()).collect();
            if !valid_stages.contains(&auth_type.to_string()) {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    Json(ctx.uia_service.build_uia_response(
                        &session,
                        "M_INVALID_PARAM",
                        &format!("Unsupported auth type: {auth_type}"),
                    )),
                )
                    .into_response());
            }

            // Verify credentials. On failure, return the SAME session so the
            // client can retry — the session is NOT deleted or replaced.
            match auth_type {
                "m.login.password" => {
                    if let Err(e) =
                        ctx.uia_service.verify_password_stage(auth_val, &auth_user.user_id, &ctx.credential_auth).await
                    {
                        return Err((
                            StatusCode::UNAUTHORIZED,
                            Json(ctx.uia_service.build_uia_response(&session, "M_FORBIDDEN", &e.to_string())),
                        )
                            .into_response());
                    }
                }
                "m.login.token" => {
                    if let Err(e) =
                        ctx.uia_service.verify_token_stage(auth_val, &auth_user.user_id, &ctx.token_auth).await
                    {
                        return Err((
                            StatusCode::UNAUTHORIZED,
                            Json(ctx.uia_service.build_uia_response(&session, "M_FORBIDDEN", &e.to_string())),
                        )
                            .into_response());
                    }
                }
                _ => {
                    return Err((
                        StatusCode::UNAUTHORIZED,
                        Json(ctx.uia_service.build_uia_response(
                            &session,
                            "M_INVALID_PARAM",
                            &format!("Unsupported auth type: {auth_type}"),
                        )),
                    )
                        .into_response());
                }
            }

            // Credentials verified — now complete the stage.
            let session = ctx.uia_service.complete_stage(&session.session_id, auth_type).await.unwrap_or(session);

            if !ctx.uia_service.is_session_complete(&session) {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    Json(ctx.uia_service.build_uia_response(
                        &session,
                        "M_UIA_REQUIRED",
                        "Additional authentication stages required",
                    )),
                )
                    .into_response());
            }

            // Flow complete — remove the session and fall through to Ok(()).
            ctx.uia_service.remove_session(&session.session_id).await;
        }
    }

    Ok(())
}

fn parse_device_ids(body: &Value) -> Result<Vec<String>, ApiError> {
    let raw_device_ids = body
        .get("device_ids")
        .or_else(|| body.get("devices"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| ApiError::bad_request("Missing device_ids".to_string()))?;

    if raw_device_ids.iter().any(|value| !value.is_string()) {
        return Err(ApiError::bad_request("device_ids must be an array of strings".to_string()));
    }

    Ok(raw_device_ids.iter().filter_map(|value| value.as_str().map(String::from)).collect())
}

fn parse_stream_id(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    let s = value.as_str()?;
    let s = s.strip_prefix('s').unwrap_or(s);
    s.parse::<i64>().ok()
}

/// 构造一条 `m.device_list_update` EDU 的 `content`。
///
/// 抽成自由函数是为了能被单测覆盖：`deleted` 字段此前**根本没有**，而接收端
/// （`federation::edu::validate_device_list_update_content`）正是靠它决定
/// `change_type` 是 `deleted` 还是 `updated` —— 于是"删掉一台设备"在对端被记成
/// "更新"，客户端的设备列表里那台设备会**一直在**（审计 NEW-07 的第二半）。
///
/// `stream_id` 必须是**本服务器的**设备列表流序号（`device_lists_stream.stream_id`），
/// 不是墙上时钟：它是对端唯一的排序依据，用毫秒时间戳会让同一毫秒内的两次变更
/// 拿到同一个序号。
fn device_list_update_edu_content(user_id: &str, device_id: &str, stream_id: i64, deleted: bool) -> serde_json::Value {
    serde_json::json!({
        "user_id": user_id,
        "device_id": device_id,
        "stream_id": stream_id,
        "prev_ids": [],
        "deleted": deleted,
    })
}

async fn broadcast_device_list_update(ctx: &DeviceContext, user_id: &str, device_id: &str, deleted: bool) {
    let server_name = ctx.config.server.server_name.as_deref().unwrap_or("localhost");

    // Bump/read the device-list stream **before** building the EDU: the row was written by
    // the storage layer (device create/delete/rename), so this is the id the peer should
    // order by. Fall back to the wall clock only if the query fails — a missing stream id
    // must not suppress the notification itself.
    let stream_id = match ctx.account_device_list_service.get_max_device_list_stream_id_for_user(user_id).await {
        Ok(id) => id,
        Err(e) => {
            ::tracing::warn!(
                %user_id,
                error = %e,
                "Could not read device-list stream id for the outbound m.device_list_update; \
                 falling back to a timestamp (remote ordering for this user may be unstable)"
            );
            current_timestamp_millis()
        }
    };

    let edu = serde_json::json!({
        "edu_type": "m.device_list_update",
        "content": device_list_update_edu_content(user_id, device_id, stream_id, deleted),
    });

    if let Some(pos) = user_id.find(':') {
        let user_server = &user_id[pos + 1..];
        if user_server == server_name {
            if let Ok(shared_rooms) = ctx.room_service.membership().get_joined_rooms(user_id).await {
                let mut sent_servers: std::collections::HashSet<String> = std::collections::HashSet::new();
                for room_id in &shared_rooms {
                    if let Ok(members) = ctx.room_service.membership().get_joined_members_with_profiles(room_id).await {
                        for member in &members {
                            if let Some(mpos) = member.user_id.find(':') {
                                let member_server = &member.user_id[mpos + 1..];
                                if member_server != server_name && !sent_servers.contains(member_server) {
                                    sent_servers.insert(member_server.to_string());
                                    if let Err(e) =
                                        ctx.event_broadcaster.broadcast_edu(member_server, &edu, server_name).await
                                    {
                                        ::tracing::warn!(
                                            target_server = %member_server,
                                            error = %e,
                                            "Failed to broadcast device list update EDU — remote server will not see this device change until next device list resync"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn create_device_compat_router() -> Router<AppState> {
    Router::new()
        .route("/devices", get(get_devices))
        .route("/delete_devices", post(delete_devices))
        .route("/devices/{device_id}", get(get_device).put(update_device).delete(delete_device))
        .route("/keys/device_list_updates", post(get_device_list_updates))
}

/// See [`get_devices`].
pub async fn get_devices(
    State(ctx): State<DeviceContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let devices = ctx.account_device_list_service.get_user_devices(&auth_user.user_id).await?;

    let device_list: Vec<Value> = devices
        .into_iter()
        .map(|d| {
            json!({
                "device_id": d.device_id,
                "display_name": d.display_name,
                "last_seen_ts": d.last_seen_ts,
                "last_seen_ip": d.last_seen_ip,
            })
        })
        .collect();

    Ok(Json(json!({
        "devices": device_list
    })))
}

/// 404 for the device CRUD paths when the device does not exist **or is not
/// owned by the caller**.
///
/// The Matrix spec does not define `M_UNKNOWN_DEVICE` for these endpoints: the
/// 404 of `GET`/`PUT`/`DELETE /_matrix/client/v3/devices/{deviceId}` is described
/// as _"The current user has no device with the given ID"_, i.e. the standard
/// `M_NOT_FOUND` (verified against `data/api/client-server/device_management.yaml`
/// in matrix-org/matrix-spec). `M_UNKNOWN_DEVICE` comes from MSC4326
/// (_Device masquerading for appservices_), which this server does not implement,
/// so the stable code stays defined in `synapse_common::MatrixErrorCode` but has
/// no endpoint to apply to here.
///
/// Both "does not exist" and "belongs to someone else" return this same error:
/// the response must not reveal whether another user's device exists.
fn device_not_found_error() -> ApiError {
    ApiError::not_found("Device not found".to_string())
}

/// See [`get_device`].
pub async fn get_device(
    State(ctx): State<DeviceContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(device_id): MatrixPath<DeviceId>,
) -> Result<Json<Value>, ApiError> {
    let device = ctx.account_device_list_service.get_device(&auth_user.user_id, device_id.as_str()).await?;

    match device {
        Some(d) => Ok(Json(json!({
            "device": {
                "device_id": d.device_id,
                "display_name": d.display_name,
                "last_seen_ts": d.last_seen_ts,
            },
            "device_id": d.device_id,
            "display_name": d.display_name,
            "last_seen_ts": d.last_seen_ts,
        }))),
        None => Err(device_not_found_error()),
    }
}

/// Request body for [`update_device`].
#[derive(Debug, Deserialize)]
pub struct UpdateDeviceBody {
    /// New human-readable display name for the device.
    #[serde(default)]
    pub display_name: Option<String>,
}

/// See [`update_device`].
pub async fn update_device(
    State(ctx): State<DeviceContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(device_id): MatrixPath<DeviceId>,
    MatrixJson(body): MatrixJson<UpdateDeviceBody>,
) -> Result<Response, ApiError> {
    let display_name = body.display_name.as_deref();
    if let Some(display_name) = display_name {
        if display_name.len() > 100 {
            return Err(ApiError::bad_request("display_name must not exceed 100 characters".to_string()));
        }
    }

    // MSC4190: an appservice may upsert a device for the virtual user it
    // impersonates. Mirrors `synapse/rest/client/devices.py`, where an
    // appservice `PUT /devices/{deviceId}` creates the device when missing
    // (201) and updates it otherwise (200), with an empty response body.
    if auth_user.appservice_id.is_some() {
        let existing = ctx.account_device_list_service.get_device(&auth_user.user_id, device_id.as_str()).await?;
        match existing {
            Some(_) => {
                if let Some(display_name) = display_name {
                    ctx.account_device_list_service
                        .update_user_device_display_name(&auth_user.user_id, device_id.as_str(), display_name)
                        .await?;
                }
                broadcast_device_list_update(&ctx, &auth_user.user_id, device_id.as_str(), false).await;
                return Ok((StatusCode::OK, Json(json!({}))).into_response());
            }
            None => {
                ctx.account_device_list_service
                    .create_device(device_id.as_str(), &auth_user.user_id, display_name)
                    .await?;
                broadcast_device_list_update(&ctx, &auth_user.user_id, device_id.as_str(), false).await;
                return Ok((StatusCode::CREATED, Json(json!({}))).into_response());
            }
        }
    }

    if let Some(display_name) = display_name {
        let rows_affected: u64 = ctx
            .account_device_list_service
            .update_user_device_display_name(&auth_user.user_id, device_id.as_str(), display_name)
            .await?;

        if rows_affected == 0 {
            return Err(device_not_found_error());
        }
    }

    let device = ctx
        .account_device_list_service
        .get_device(&auth_user.user_id, device_id.as_str())
        .await?
        .ok_or_else(device_not_found_error)?;

    broadcast_device_list_update(&ctx, &auth_user.user_id, device_id.as_str(), false).await;

    Ok(Json(json!({
        "device_id": device.device_id,
        "display_name": device.display_name,
        "updated_ts": current_timestamp_millis()
    }))
    .into_response())
}

/// See [`delete_device`].
pub async fn delete_device(
    State(ctx): State<DeviceContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(device_id): MatrixPath<DeviceId>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Response, ApiError> {
    if let Err(challenge) = require_password_uia(&ctx, &auth_user, &body).await {
        return Ok(challenge);
    }

    let rows: u64 = ctx.token_auth.revoke_device(&auth_user.user_id, device_id.as_str()).await?;

    if rows == 0 {
        return Err(device_not_found_error());
    }

    // B-4：设备下线后必须清掉它的密钥材料。
    // 只删 `devices` 行的话，device_keys（含 OTK / fallback）仍留在库里，
    // 可被 `/keys/query`、`/keys/claim` 继续查到 —— 等于留下一个能建 Olm 会话的幽灵设备。
    // 顺序：先撤销 token（安全关键），再清密钥；反过来的话设备还有 token，
    // 下一次 /sync 就会把密钥重新上传回来。
    if let Err(err) = ctx.device_keys_service.purge_device_keys(&auth_user.user_id, device_id.as_str()).await {
        tracing::error!(
            user_id = %auth_user.user_id,
            device_id = %device_id,
            "撤销设备成功但清理密钥失败（密钥会残留在库中）: {err}"
        );
        return Err(err);
    }

    broadcast_device_list_update(&ctx, &auth_user.user_id, device_id.as_str(), true).await;

    Ok(Json(json!({})).into_response())
}

/// See [`delete_devices`].
pub async fn delete_devices(
    State(ctx): State<DeviceContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Response, ApiError> {
    if let Err(challenge) = require_password_uia(&ctx, &auth_user, &body).await {
        return Ok(challenge);
    }

    let device_ids = parse_device_ids(&body)?;

    ctx.token_auth.revoke_devices(&auth_user.user_id, &device_ids).await?;

    // B-4：批量删除同样要清密钥。逐设备清理而不是整用户清空 ——
    // 用户可能还有别的设备在线（这里只删指定的几台）。
    for device_id in &device_ids {
        if let Err(err) = ctx.device_keys_service.purge_device_keys(&auth_user.user_id, device_id).await {
            tracing::error!(
                user_id = %auth_user.user_id,
                device_id = %device_id,
                "批量撤销设备后清理密钥失败（密钥会残留在库中）: {err}"
            );
            return Err(err);
        }
    }

    for device_id in &device_ids {
        broadcast_device_list_update(&ctx, &auth_user.user_id, device_id, true).await;
    }

    Ok(Json(json!({})).into_response())
}

/// Request body for [`get_device_list_updates`].
#[derive(Debug, Deserialize)]
pub struct GetDeviceListUpdatesBody {
    /// User IDs whose device lists are requested.
    pub users: Vec<String>,
    /// Stream token to start from.
    #[serde(default)]
    pub since: Option<Value>,
    /// Legacy alias for `since`.
    #[serde(default)]
    pub from: Option<Value>,
    /// Stream token to stop at.
    #[serde(default)]
    pub to: Option<Value>,
}

/// See [`get_device_list_updates`].
pub async fn get_device_list_updates(
    State(ctx): State<DeviceContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<GetDeviceListUpdatesBody>,
) -> Result<Json<Value>, ApiError> {
    let requested_users = body.users;

    let users: Vec<String> = filter_users_with_shared_rooms(&ctx.room_service, &auth_user.user_id, &requested_users)
        .await
        .into_iter()
        .collect();

    let since = body.since.as_ref().or(body.from.as_ref()).and_then(parse_stream_id);

    if since.is_none() {
        let snapshot = ctx.account_device_list_service.get_device_list_snapshot(&users).await?;
        let changed: Vec<Value> = snapshot
            .changed
            .into_iter()
            .map(|device| {
                json!({
                    "user_id": device.user_id,
                    "device_id": device.device_id,
                    "device_data": {
                        "display_name": device.display_name,
                        "last_seen_ts": device.last_seen_ts,
                    }
                })
            })
            .collect();

        return Ok(Json(json!({
            "changed": changed,
            "left": snapshot.left
        })));
    }

    let since = since.unwrap_or(0);
    let to = body.to.as_ref().and_then(parse_stream_id).unwrap_or(0);
    let delta = ctx
        .account_device_list_service
        .get_device_list_delta(since, if to > 0 { Some(to) } else { None }, &users)
        .await?;
    let changed: Vec<Value> = delta
        .changed
        .into_iter()
        .map(|device| {
            json!({
                "user_id": device.user_id,
                "device_id": device.device_id,
                "device_data": {
                    "display_name": device.display_name,
                    "last_seen_ts": device.last_seen_ts,
                }
            })
        })
        .collect();
    let deleted: Vec<Value> = delta
        .deleted
        .into_iter()
        .map(|device| {
            json!({
                "user_id": device.user_id,
                "device_id": device.device_id
            })
        })
        .collect();

    Ok(Json(json!({
        "changed": changed,
        "deleted": deleted,
        "left": delta.left,
        "stream_id": delta.stream_id
    })))
}

/// See [`create_device_router`].
pub fn create_device_router() -> Router<AppState> {
    let compat_router = create_device_compat_router();

    Router::new().nest("/_matrix/client/v3", compat_router)
}

#[cfg(test)]
mod tests;
