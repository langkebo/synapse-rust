use super::*;

pub(super) async fn get_friends(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixQuery(params): MatrixQuery<FriendListQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let cursor = synapse_services::friend_room_service::decode_friend_list_cursor(params.from.as_deref());
    let legacy_offset = match (params.from.as_deref(), cursor.as_ref(), params.offset) {
        (_, Some(_), offset) => offset,
        (Some(from), None, offset) => from.parse::<usize>().ok().or(offset),
        (None, None, offset) => offset,
    };
    if params.offset.unwrap_or(0) > 0 && cursor.is_none() {
        return Err(ApiError::invalid_param("Legacy offset pagination is no longer supported; use from cursor"));
    }
    if params.from.is_some() && cursor.is_none() && legacy_offset.is_none() {
        return Err(ApiError::invalid_param("Invalid friend list pagination cursor"));
    }
    // BE-10：`limit` 必须显式落在 1..=200。此前 web 层 `clamp(1, 200)`、service 层
    // 又 `clamp(1, 100)`，导致 `limit=0` 回显 1、`limit=10001` 回显 100 —— 回显值与
    // 请求值不一致，客户端无法判断自己的参数被静默改写。改为严格校验，越界即 400，
    // 合法值原样透传，响应 `limit` 恒等于请求值。
    let limit = resolve_friend_list_limit(params.limit)?;
    let page = ctx
        .friend_room_service
        .get_friends_page(
            &auth_user.user_id,
            synapse_services::friend_room_service::FriendListRequest {
                limit,
                offset: legacy_offset.map(|offset| offset.clamp(0, 10000)),
                from: cursor,
                sort_by: params.sort_by.unwrap_or_else(|| "alphabet".to_string()),
            },
        )
        .await?;
    let items = serde_json::to_value(&page.items)
        .map_err(|e| ApiError::internal_with_cause("Failed to serialize friend list", e))?;

    Ok(Json(json!({
        "friends": items,
        "total": page.total,
        "limit": page.limit,
        "offset": page.offset,
        "next_offset": page.next_offset,
        "next_batch": page.next_batch,
        "room_id": page.room_id,
        "version": page.version,
        "cached": page.cached,
        "generated_ts": page.generated_ts
    })))
}

pub(super) async fn search_friend_directory(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixQuery(query): MatrixQuery<FriendSearchQuery>,
    bytes: axum::body::Bytes,
) -> Result<Json<Value>, ApiError> {
    // Manually parse the body so that an empty JSON body (Content-Type: application/json
    // with no payload) is treated as None instead of returning 400 "EOF while parsing".
    let body: Option<Value> = if bytes.is_empty() { None } else { serde_json::from_slice::<Value>(&bytes).ok() };
    let body_value = body.as_ref();
    let search_term = resolve_friend_search_term(&query, body_value);
    let Some(search_term) = search_term else {
        return Err(ApiError::invalid_param("Search term cannot be empty"));
    };

    let exact_only = body_value
        .and_then(|b| b.get("mode").and_then(|v| v.as_str()))
        .map_or_else(|| matches!(query.mode.as_deref(), Some("exact")), |m: &str| m == "exact");
    let search_limit = body_value
        .and_then(|b| b.get("limit").and_then(|v| v.as_i64()))
        .unwrap_or_else(|| query.limit.unwrap_or(DEFAULT_FRIEND_LIST_LIMIT) as i64) as usize;
    let rate_limit_key = format!("ratelimit:friend-search:{}", auth_user.user_id);
    let decision = ctx.cache.rate_limit_token_bucket_take(&rate_limit_key, 2, 20).await?;
    if !decision.allowed {
        return Err(ApiError::rate_limited("Too many friend search requests"));
    }

    let mut results: Vec<synapse_services::user_service::UserDirectorySearchResult> =
        ctx.account_identity_service.search_directory_users(&search_term, search_limit as i64, exact_only).await?;

    let target_user_ids: Vec<String> =
        results.iter().filter(|r| r.user_id != auth_user.user_id).map(|r| r.user_id.clone()).collect();
    let visibility: std::collections::HashMap<String, bool> =
        can_view_profile_for_requester_batch(&ctx.account_identity_service, Some(&auth_user.user_id), &target_user_ids)
            .await?;

    let mut visible = Vec::new();
    for result in results.drain(..) {
        if result.user_id == auth_user.user_id {
            continue;
        }
        if !visibility.get(&result.user_id).copied().unwrap_or(true) {
            continue;
        }
        let presence_str = result.presence.unwrap_or_else(|| "offline".to_string());
        let presence_state = synapse_common::PresenceState::from_str_opt(&presence_str)
            .unwrap_or(synapse_common::PresenceState::Offline);
        let online = presence_state == synapse_common::PresenceState::Online;

        visible.push(json!({
            "user_id": result.user_id,
            "username": result.username,
            "displayname": result.displayname,
            "avatar_url": result.avatar_url,
            "presence": presence_state.to_string(),
            "online": online,
            "last_active_ts": result.last_active_ts,
            "last_seen_ts": result.last_active_ts,
            "created_ts": result.created_ts,
            "match_score": result.match_score,
            "match_type": result.match_type
        }));
    }
    let count = visible.len();
    let limit = search_limit;

    Ok(Json(json!({
        "results": visible,
        "count": count,
        "mode": if exact_only { "exact" } else { "fuzzy" },
        "limited": count == limit,
        "retry_after_seconds": if decision.allowed { 0 } else { decision.retry_after_seconds }
    })))
}

pub(super) async fn send_friend_request(
    State(ctx): State<FriendContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<AddFriendRequest>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&body.user_id)?;

    if body.user_id == auth_user.user_id {
        return Err(ApiError::invalid_param("Cannot send friend request to yourself".to_string()));
    }

    let request_id = resolve_request_id(&headers);

    // BE-3: `Idempotency-Key` must actually de-duplicate the write, not just feed
    // the tracing/audit `request_id`. Keyed on (sender, key) so two clients can
    // never collide; only the explicit header is honoured — the tracing id may be
    // random or client-supplied and is not an idempotency contract.
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 255)
        .map(|value| format!("idempotency:friend_request:{}:{}", auth_user.user_id, value));

    if let Some(key) = &idempotency_key {
        let cached_id = ctx.cache.get_raw_shared(key).await.and_then(|cached| cached.parse::<i64>().ok());
        if let Some(existing_id) = cached_id {
            return Ok(Json(json!({
                "request_id": existing_id.to_string(),
                "request_id_num": existing_id,
                "status": "pending",
                "idempotent_replay": true
            })));
        }
    }

    let request_id_val: i64 = ctx
        .friend_room_service
        .send_friend_request(&request_id, &auth_user.user_id, &body.user_id, body.message.as_deref())
        .await?;
    let friend_request_id = request_id_val.to_string();

    if let Some(key) = idempotency_key {
        // 24h window: a client reusing the key after that is treated as a new
        // request. Cache failure only weakens de-duplication, never the write.
        ctx.cache.set_raw(&key, &friend_request_id, 86_400).await;
    }

    Ok(Json(json!({
        "request_id": friend_request_id,
        "request_id_num": request_id_val,
        "status": "pending"
    })))
}

pub(super) async fn accept_friend_request(
    State(ctx): State<FriendContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixPath(requester_id): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&requester_id)?;

    let request_id = resolve_request_id(&headers);
    let room_id: String =
        ctx.friend_room_service.accept_friend_request(&request_id, &auth_user.user_id, &requester_id).await?;

    Ok(Json(json!({
        "room_id": room_id,
        "status": "accepted"
    })))
}

pub(super) async fn reject_friend_request(
    State(ctx): State<FriendContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixPath(requester_id): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&requester_id)?;

    let request_id = resolve_request_id(&headers);
    ctx.friend_room_service.reject_friend_request(&request_id, &auth_user.user_id, &requester_id).await?;

    Ok(Json(json!({ "status": "rejected" })))
}

pub(super) async fn cancel_friend_request(
    State(ctx): State<FriendContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixPath(target_id): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&target_id)?;

    let request_id = resolve_request_id(&headers);
    ctx.friend_room_service.cancel_friend_request(&request_id, &auth_user.user_id, &target_id).await?;

    Ok(Json(json!({ "status": "cancelled" })))
}

pub(super) async fn get_incoming_requests(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let requests: Vec<serde_json::Value> = ctx.friend_room_service.get_incoming_requests(&auth_user.user_id).await?;

    Ok(Json(json!({ "requests": requests })))
}

pub(super) async fn get_outgoing_requests(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let requests: Vec<serde_json::Value> = ctx.friend_room_service.get_outgoing_requests(&auth_user.user_id).await?;

    Ok(Json(json!({ "requests": requests })))
}

pub(super) async fn remove_friend(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(friend_id): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&friend_id)?;

    ctx.friend_room_service.remove_friend(&auth_user.user_id, &friend_id).await?;

    Ok(Json(json!({
        "removed": true,
        "user_id": friend_id,
        "removed_ts": current_timestamp_millis()
    })))
}

pub(super) async fn update_friend_note(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(friend_id): MatrixPath<String>,
    MatrixJson(body): MatrixJson<UpdateNoteRequest>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&friend_id)?;

    if body.note.len() > 1000 {
        return Err(ApiError::invalid_param("Note exceeds maximum length of 1000 characters".to_string()));
    }

    ctx.friend_room_service.update_friend_note(&auth_user.user_id, &friend_id, &body.note).await?;

    Ok(Json(json!({
        "user_id": friend_id,
        "note": body.note,
        "updated_ts": current_timestamp_millis()
    })))
}

pub(super) async fn update_friend_status(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(friend_id): MatrixPath<String>,
    MatrixJson(body): MatrixJson<UpdateStatusRequest>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&friend_id)?;

    let valid_statuses = ["favorite", "normal", "blocked", "hidden"];
    if !valid_statuses.contains(&body.status.as_str()) {
        return Err(ApiError::invalid_param(format!("Invalid status. Valid values: {}", valid_statuses.join(", "))));
    }

    ctx.friend_room_service.update_friend_status(&auth_user.user_id, &friend_id, &body.status).await?;

    Ok(Json(json!({
        "user_id": friend_id,
        "status": body.status,
        "updated_ts": current_timestamp_millis()
    })))
}

pub(super) async fn get_friend_info(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(friend_id): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&friend_id)?;

    let info: Option<serde_json::Value> =
        ctx.friend_room_service.get_friend_info(&auth_user.user_id, &friend_id).await?;
    let info: serde_json::Value = info.ok_or_else(|| ApiError::not_found(format!("Friend {friend_id} not found")))?;

    Ok(Json(info))
}

pub(super) async fn update_friend_displayname(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(friend_id): MatrixPath<String>,
    MatrixJson(body): MatrixJson<UpdateDisplaynameRequest>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&friend_id)?;

    if body.display_name.is_empty() || body.display_name.len() > 256 {
        return Err(ApiError::invalid_param("Display name must be between 1 and 256 characters".to_string()));
    }

    ctx.friend_room_service.update_friend_displayname(&auth_user.user_id, &friend_id, &body.display_name).await?;

    Ok(Json(json!({
        "user_id": friend_id,
        "displayname": body.display_name,
        "updated_ts": current_timestamp_millis()
    })))
}

pub(super) async fn get_friend_status(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(friend_id): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&friend_id)?;

    let status: serde_json::Value = ctx.friend_room_service.get_friend_status(&auth_user.user_id, &friend_id).await?;

    Ok(Json(status))
}

pub(super) async fn check_friendship(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(target_id): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&target_id)?;

    let is_friend: bool = ctx.friend_room_service.check_friendship(&auth_user.user_id, &target_id).await?;

    Ok(Json(json!({
        "user_id": target_id,
        "is_friend": is_friend,
        "are_friends": is_friend
    })))
}
