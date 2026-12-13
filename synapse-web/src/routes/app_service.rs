use crate::routes::context::AdminContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{any, delete, get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};

use crate::routes::extractors::UserId;
use crate::routes::response_helpers::{created_json_from, empty_json, json_from, json_vec_from, require_found};
use crate::routes::validators::validate_as_id;
use crate::routes::MatrixJson;
use crate::routes::{AdminUser, AppState, AuthenticatedUser};
use synapse_common::ApiError;
use synapse_services::application_service::{ApplicationService, UpdateApplicationServiceRequest};
use synapse_services::application_service::{
    ApplicationServiceState, ApplicationServiceUser, RegisterApplicationServiceRequest,
};

/// The `RegisterAppServiceBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterAppServiceBody {
    /// The `id` field.
    pub id: String,
    /// The `url` field. Optional: `null` registers an appservice with **no push
    /// endpoint** (upstream 20273) — it authenticates with its tokens but
    /// receives nothing and cannot be proxied to.
    pub url: Option<String>,
    /// The `as_token` field.
    pub as_token: String,
    /// The `hs_token` field.
    pub hs_token: String,
    /// The `sender` field.
    pub sender: Option<String>,
    /// The `sender_localpart` field.
    pub sender_localpart: Option<String>,
    /// The `description` field.
    pub description: Option<String>,
    #[serde(rename = "rate_limited")]
    /// The `is_rate_limited` field.
    pub is_rate_limited: Option<bool>,
    /// The `protocols` field.
    pub protocols: Option<Vec<String>>,
    /// The `namespaces` field.
    pub namespaces: Option<serde_json::Value>,
}

impl RegisterAppServiceBody {
    fn into_request(self) -> Result<RegisterApplicationServiceRequest, ApiError> {
        let sender = self
            .sender
            .or(self.sender_localpart)
            .ok_or_else(|| ApiError::bad_request("Missing sender or sender_localpart"))?;

        Ok(RegisterApplicationServiceRequest {
            as_id: self.id,
            url: self.url,
            as_token: self.as_token,
            hs_token: self.hs_token,
            sender,
            description: self.description,
            is_rate_limited: self.is_rate_limited,
            protocols: self.protocols,
            namespaces: self.namespaces,
            api_key: None,
            config: None,
        })
    }
}

/// The `UpdateAppServiceBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateAppServiceBody {
    /// The `url` field.
    pub url: Option<String>,
    /// The `description` field.
    pub description: Option<String>,
    #[serde(rename = "rate_limited")]
    /// The `is_rate_limited` field.
    pub is_rate_limited: Option<bool>,
    /// The `protocols` field.
    pub protocols: Option<Vec<String>>,
    /// The `is_enabled` field.
    pub is_enabled: Option<bool>,
}

impl UpdateAppServiceBody {
    fn into_request(self) -> UpdateApplicationServiceRequest {
        let mut request = UpdateApplicationServiceRequest::new();

        if let Some(url) = self.url {
            request = request.url(url);
        }
        if let Some(description) = self.description {
            request = request.description(description);
        }
        if let Some(rate_limited) = self.is_rate_limited {
            request = request.is_rate_limited(rate_limited);
        }
        if let Some(protocols) = self.protocols {
            request = request.protocols(protocols);
        }
        if let Some(is_enabled) = self.is_enabled {
            request = request.is_enabled(is_enabled);
        }

        request
    }
}

/// The `SetStateBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetStateBody {
    /// The `state_key` field.
    pub state_key: String,
    /// The `state_value` field.
    pub state_value: String,
}

/// The `RegisterVirtualUserBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterVirtualUserBody {
    /// The `user_id` field.
    pub user_id: String,
    /// The `displayname` field.
    pub displayname: Option<String>,
    /// The `avatar_url` field.
    pub avatar_url: Option<String>,
}

/// The `PushEventBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushEventBody {
    /// The `room_id` field.
    pub room_id: String,
    /// The `event_type` field.
    pub event_type: String,
    /// The `sender` field.
    pub sender: String,
    /// The `content` field.
    pub content: serde_json::Value,
    /// The `state_key` field.
    pub state_key: Option<String>,
}

/// The `QueryLimit` struct.
#[derive(Debug, Deserialize)]
pub struct QueryLimit {
    /// The `limit` field.
    pub limit: Option<i64>,
    /// Opaque `next_token` cursor returned by the previous page.
    ///
    /// B-28: only `GET /appservices/{as_id}/events` reads it; other handlers
    /// sharing this struct simply ignore the key.
    pub from: Option<String>,
}

/// The `QueryUser` struct.
#[derive(Debug, Deserialize)]
pub struct QueryUser {
    /// The `user_id` field.
    pub user_id: String,
}

/// The `QueryAlias` struct.
#[derive(Debug, Deserialize)]
pub struct QueryAlias {
    /// The `alias` field.
    pub alias: String,
}

/// The `AppServiceResponse` struct.
#[derive(Debug, Serialize)]
pub struct AppServiceResponse {
    /// The `id` field.
    pub id: i64,
    /// The `as_id` field.
    pub as_id: String,
    /// The `url` field. `null` for an appservice registered without a push
    /// endpoint (upstream 20273) — reported as JSON `null`, not `""`.
    pub url: Option<String>,
    /// The `sender` field.
    pub sender: String,
    /// The `description` field.
    pub description: Option<String>,
    #[serde(rename = "rate_limited")]
    /// The `is_rate_limited` field.
    pub is_rate_limited: bool,
    /// The `protocols` field.
    pub protocols: Vec<String>,
    /// The `is_enabled` field.
    pub is_enabled: bool,
    /// The `created_ts` field.
    pub created_ts: i64,
}

impl From<ApplicationService> for AppServiceResponse {
    fn from(svc: ApplicationService) -> Self {
        Self {
            id: svc.id,
            as_id: svc.as_id,
            url: svc.url,
            sender: svc.sender_localpart,
            description: svc.description,
            is_rate_limited: svc.is_rate_limited,
            protocols: svc.protocols,
            is_enabled: svc.is_enabled,
            created_ts: svc.created_ts,
        }
    }
}

/// The `VirtualUserResponse` struct.
#[derive(Debug, Serialize)]
pub struct VirtualUserResponse {
    /// The `as_id` field.
    pub as_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `displayname` field.
    pub displayname: Option<String>,
    /// The `avatar_url` field.
    pub avatar_url: Option<String>,
    /// The `created_ts` field.
    pub created_ts: i64,
}

impl From<ApplicationServiceUser> for VirtualUserResponse {
    fn from(user: ApplicationServiceUser) -> Self {
        Self {
            as_id: user.as_id,
            user_id: user.user_id,
            displayname: user.displayname,
            avatar_url: user.avatar_url,
            created_ts: user.created_ts,
        }
    }
}

fn app_service_state_json(state_entry: &ApplicationServiceState) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "as_id": state_entry.as_id,
        "state_key": state_entry.state_key,
        "state_value": state_entry.state_value,
        "updated_ts": state_entry.updated_ts
    }))
}

pub(crate) fn extract_as_token(headers: &HeaderMap) -> Result<String, ApiError> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(|s| s.to_string())
        .ok_or_else(|| ApiError::missing_token("Missing or invalid authorization header"))
}

/// See [`register_app_service`].
pub async fn register_app_service(
    State(ctx): State<AdminContext>,
    _admin: AdminUser,
    MatrixJson(body): MatrixJson<RegisterAppServiceBody>,
) -> Result<impl IntoResponse, ApiError> {
    let request = body.into_request()?;

    let service = ctx.app_service_manager.register(request).await?;

    Ok(created_json_from::<_, AppServiceResponse>(service))
}

/// See [`get_app_service`].
pub async fn get_app_service(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let service = ctx.app_service_manager.get(&as_id).await?;

    Ok(json_from::<_, AppServiceResponse>(require_found(service, "Application service not found")?))
}

/// See [`list_app_services`].
pub async fn list_app_services(
    State(ctx): State<AdminContext>,
    _admin: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    let services = ctx.app_service_manager.get_all_active().await?;

    Ok(json_vec_from::<_, AppServiceResponse>(services))
}

/// See [`update_app_service`].
pub async fn update_app_service(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
    MatrixJson(body): MatrixJson<UpdateAppServiceBody>,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let request = body.into_request();

    let service = ctx.app_service_manager.update(&as_id, request).await?;

    Ok(json_from::<_, AppServiceResponse>(service))
}

/// See [`delete_app_service`].
pub async fn delete_app_service(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    ctx.app_service_manager.unregister(&as_id).await?;

    Ok(StatusCode::NO_CONTENT)
}

/// See [`ping_app_service`].
pub async fn ping_app_service(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let is_alive = ctx.app_service_manager.ping(&as_id).await?;

    Ok(Json(serde_json::json!({
        "as_id": as_id,
        "alive": is_alive
    })))
}

/// See [`set_app_service_state`].
pub async fn set_app_service_state(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
    MatrixJson(body): MatrixJson<SetStateBody>,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let state_entry = ctx.app_service_manager.set_state(&as_id, &body.state_key, &body.state_value).await?;

    Ok(app_service_state_json(&state_entry))
}

/// See [`get_app_service_state`].
pub async fn get_app_service_state(
    State(ctx): State<AdminContext>,
    MatrixPath((as_id, state_key)): MatrixPath<(String, String)>,
    _admin: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let state_entry = ctx.app_service_manager.get_state(&as_id, &state_key).await?;

    Ok(app_service_state_json(&require_found(state_entry, "State not found")?))
}

/// See [`get_app_service_states`].
pub async fn get_app_service_states(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let states = ctx.app_service_manager.get_all_states(&as_id).await?;

    Ok(Json(states))
}

// =============================================================================
// MSC4512: Application Services Proxy
// =============================================================================

/// Headers a proxy must not relay: the hop-by-hop set from RFC 9110 §7.6.1,
/// plus `host` and `content-length`, which [`reqwest`] derives from the target
/// URL and the forwarded body. Relaying the caller's `Host`/`Content-Length`
/// would describe a different request than the one the AS actually receives.
///
/// Shared with the MSC4512 proxy surface in
/// [`crate::routes::msc4512_proxy`].
pub(crate) fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
    )
}

/// MED-09: rebuild a wildcard path into a safe relative URL path.
///
/// The inbound wildcard is attacker-controlled. Rejecting `.`/`..` segments
/// stops `reqwest`'s URL normalisation from climbing out of the registered AS
/// base URL; dropping empty segments removes `//`; and percent-encoding each
/// segment (after axum already decoded it) prevents CRLF/`?`/`#`/absolute-URL
/// injection from changing the authority or query.
fn sanitize_proxy_path(path: &str) -> Result<String, ApiError> {
    let mut segments = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return Err(ApiError::invalid_param("Proxy path must not contain '.' or '..' segments"));
        }
        if segment.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(ApiError::invalid_param("Proxy path contains invalid characters"));
        }
        segments.push(urlencoding::encode(segment).into_owned());
    }
    Ok(segments.join("/"))
}

/// MED-09: request headers worth forwarding to an application service.
///
/// Everything else (including the hop-by-hop set and `Host`) is dropped: the
/// target host is the registered AS URL, not the homeserver the caller reached.
fn is_forwardable_request_header(name: &str) -> bool {
    matches!(name, "authorization" | "content-type" | "accept" | "content-encoding" | "user-agent")
}

/// MSC4512: Proxy a request to the Application Service.
///
/// Validates the AS registration, authenticates with the AS `hs_token` (supplied
/// as `Authorization: Bearer <hs_token>`), forwards the request to the AS, and
/// relays the AS response back to the caller.
///
/// The upstream URL is `{service.url}/_matrix/app/v1/{path}`: `/_matrix/app/v1`
/// is the AS API namespace, so the inbound `.../proxy/{as_id}` prefix is not part
/// of the upstream path. Both registered proxy routes share this handler and
/// therefore forward into the AS `/_matrix/app/v1` namespace.
pub async fn proxy_to_as(
    State(ctx): State<AdminContext>,
    MatrixPath((as_id, path)): MatrixPath<(String, String)>,
    headers: HeaderMap,
    method: axum::http::Method,
    body: Bytes,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    use axum::http::Response;

    validate_as_id(&as_id)?;

    let service = ctx.app_service_manager.get(&as_id).await?;
    let service = require_found(service, "Application service not found")?;

    if !service.is_enabled {
        return Err(ApiError::bad_request("Application service is disabled"));
    }

    // Validate HS token authentication (homeserver-to-AS trust relationship)
    let auth_header = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::missing_token("Missing authorization header"))?;

    let bearer_token =
        auth_header.strip_prefix("Bearer ").ok_or_else(|| ApiError::missing_token("Invalid authorization format"))?;

    // WEB-25: `hs_token` is a shared secret; compare without early exit so the
    // matching-prefix length is not observable through response timing.
    if !synapse_common::crypto::constant_time_eq(bearer_token.as_bytes(), service.hs_token.as_bytes()) {
        return Err(ApiError::unknown_token("Invalid HS token"));
    }

    // Construct target URL. An appservice registered with `url: null`
    // (upstream 20273) has no endpoint at all, so there is nothing to forward
    // to — fail closed rather than building a URL out of thin air.
    let Some(base_url) = service.url.as_deref() else {
        return Err(ApiError::service_unavailable(
            "Application service is registered with `url: null` and has no endpoint to proxy to",
        ));
    };
    let safe_path = sanitize_proxy_path(&path)?;
    let target_url = format!("{}/_matrix/app/v1/{}", base_url.trim_end_matches('/'), safe_path);

    // Forward the request through the process-wide pooled client (audit F-1):
    // a fresh `reqwest::Client` per request would drop connection reuse and the
    // configured connect/total timeouts.
    let mut req_builder = synapse_common::http_client::default_client().request(method, &target_url);

    // Only relay an allow-list of end-to-end headers. `Content-Type` is
    // forwarded verbatim rather than forced to JSON: the AS API namespace also
    // carries non-JSON bodies, and forcing it duplicated the header.
    for (key, value) in headers.iter() {
        if is_forwardable_request_header(key.as_str()) {
            req_builder = req_builder.header(key, value);
        }
    }

    // Set body if present
    if !body.is_empty() {
        req_builder = req_builder.body(body);
    }

    let response = req_builder.send().await.map_err(|e| {
        ApiError::internal_with_cause(&format!("Failed to forward request to application service {as_id}"), e)
    })?;

    // Extract status code and headers from response
    let status = response.status();
    let response_headers = response.headers().clone();
    let response_body = response
        .text()
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to read application service response body", e))?;

    // Build response with forwarded headers (excluding hop-by-hop)
    let mut response_builder = Response::builder().status(status);

    for (key, value) in response_headers.iter() {
        // `content-length` is recomputed by axum from the relayed body, so the
        // upstream value could contradict the body length actually sent.
        if !is_hop_by_hop_header(key.as_str()) {
            response_builder = response_builder.header(key, value);
        }
    }

    let final_response = response_builder
        .body(axum::body::Body::from(response_body))
        .map_err(|e| ApiError::internal_with_cause("Failed to build proxy response", e))?;

    Ok(final_response)
}

/// See [`register_virtual_user`].
pub async fn register_virtual_user(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
    MatrixJson(body): MatrixJson<RegisterVirtualUserBody>,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let user = ctx
        .app_service_manager
        .register_virtual_user(&as_id, &body.user_id, body.displayname.as_deref(), body.avatar_url.as_deref())
        .await?;

    Ok(created_json_from::<_, VirtualUserResponse>(user))
}

/// See [`get_virtual_users`].
pub async fn get_virtual_users(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let users = ctx.app_service_manager.get_virtual_users(&as_id).await?;

    Ok(json_vec_from::<_, VirtualUserResponse>(users))
}

/// See [`get_namespaces`].
pub async fn get_namespaces(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let namespaces = ctx.app_service_manager.get_namespaces(&as_id).await?;

    Ok(Json(namespaces))
}

/// Decode the `from` cursor of `GET /_synapse/admin/v1/appservices/{as_id}/events`.
///
/// The token is `"{origin_server_ts}|{id}"` — the same `(created_ts, id)` pair the
/// storage layer orders by, so a page boundary can never skip or duplicate a row.
fn parse_event_cursor(raw: &str) -> Result<(i64, i64), ApiError> {
    let invalid = || ApiError::invalid_param("Invalid `from` cursor; expected `{origin_server_ts}|{id}`".to_string());

    let (ts, id) = raw.split_once('|').ok_or_else(invalid)?;
    let ts = ts.parse::<i64>().map_err(|_| invalid())?;
    let id = id.parse::<i64>().map_err(|_| invalid())?;
    Ok((ts, id))
}

/// See [`get_pending_events`].
pub async fn get_pending_events(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
    MatrixQuery(query): MatrixQuery<QueryLimit>,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 500);
    let after = query.from.as_deref().map(parse_event_cursor).transpose()?;
    let events = ctx.app_service_manager.get_pending_events_after(&as_id, after, limit).await?;

    // B-28: only emit a cursor when the page was full; otherwise there is
    // nothing left to fetch and `next_token: null` ends the loop.
    let next_token = if events.len() as i64 == limit {
        events.last().map(|event| format!("{}|{}", event.origin_server_ts, event.id))
    } else {
        None
    };

    Ok(Json(serde_json::json!({
        "events": events,
        "next_token": next_token,
    })))
}

/// See [`push_event`].
pub async fn push_event(
    State(ctx): State<AdminContext>,
    MatrixPath(as_id): MatrixPath<String>,
    _admin: AdminUser,
    MatrixJson(body): MatrixJson<PushEventBody>,
) -> Result<impl IntoResponse, ApiError> {
    validate_as_id(&as_id)?;
    let event = ctx
        .app_service_manager
        .push_event(&as_id, &body.room_id, &body.event_type, &body.sender, body.content, body.state_key.as_deref())
        .await?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "event_id": event.event_id,
            "as_id": event.as_id,
            "room_id": event.room_id,
            "event_type": event.event_type
        })),
    ))
}

/// See [`query_user`].
pub async fn query_user(
    State(ctx): State<AdminContext>,
    _admin: AdminUser,
    MatrixQuery(query): MatrixQuery<QueryUser>,
) -> Result<impl IntoResponse, ApiError> {
    let as_id = ctx.app_service_manager.query_user(&query.user_id).await?;

    Ok(Json(serde_json::json!({
        "user_id": query.user_id,
        "application_service": as_id,
        "exists": as_id.is_some()
    })))
}

/// See [`query_room_alias`].
pub async fn query_room_alias(
    State(ctx): State<AdminContext>,
    _admin: AdminUser,
    MatrixQuery(query): MatrixQuery<QueryAlias>,
) -> Result<impl IntoResponse, ApiError> {
    let as_id = ctx.app_service_manager.query_room_alias(&query.alias).await?;

    Ok(Json(serde_json::json!({
        "alias": query.alias,
        "application_service": as_id,
        "exists": as_id.is_some()
    })))
}

/// See [`get_statistics`].
pub async fn get_statistics(State(ctx): State<AdminContext>, _admin: AdminUser) -> Result<impl IntoResponse, ApiError> {
    let stats = ctx.app_service_manager.get_statistics().await?;

    Ok(Json(stats))
}

/// See [`app_service_ping`].
pub async fn app_service_ping(
    State(ctx): State<AdminContext>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let as_token = extract_as_token(&headers)?;

    let service = ctx.app_service_manager.validate_token(&as_token).await?;

    Ok(Json(serde_json::json!({
        "as_id": service.as_id
    })))
}

/// See [`app_service_transactions`].
pub async fn app_service_transactions(
    State(ctx): State<AdminContext>,
    MatrixPath((as_id, txn_id)): MatrixPath<(String, String)>,
    headers: HeaderMap,
    MatrixJson(body): MatrixJson<serde_json::Value>,
) -> Result<impl IntoResponse, ApiError> {
    let as_token = extract_as_token(&headers)?;

    let service = ctx.app_service_manager.validate_token(&as_token).await?;

    if service.as_id != as_id {
        return Err(ApiError::forbidden("Application service ID mismatch"));
    }

    let events = body.get("events").and_then(|e| e.as_array()).cloned().unwrap_or_default();

    ctx.app_service_manager.send_transaction(&as_id, &txn_id, events).await?;

    Ok(empty_json())
}

/// See [`app_service_user_query`].
pub async fn app_service_user_query(
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let as_token = extract_as_token(&headers)?;

    let service = ctx.app_service_manager.validate_token(&as_token).await?;

    let namespace_as_id = ctx.app_service_manager.query_user(&user_id).await?;

    if namespace_as_id.as_ref() != Some(&service.as_id) {
        return Err(ApiError::forbidden("User not in application service namespace"));
    }

    Ok(empty_json())
}

/// See [`app_service_room_alias_query`].
pub async fn app_service_room_alias_query(
    State(ctx): State<AdminContext>,
    MatrixPath(alias): MatrixPath<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let as_token = extract_as_token(&headers)?;

    let service = ctx.app_service_manager.validate_token(&as_token).await?;

    let namespace_as_id = ctx.app_service_manager.query_room_alias(&alias).await?;

    if namespace_as_id.as_ref() != Some(&service.as_id) {
        return Err(ApiError::forbidden("Room alias not in application service namespace"));
    }

    Ok(empty_json())
}

/// See [`app_service_query`].
pub async fn app_service_query(
    State(ctx): State<AdminContext>,
    headers: HeaderMap,
    MatrixPath(as_id): MatrixPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    // Same `as_token` gate as every sibling in this file (`app_service_ping`,
    // `app_service_user_query`, `app_service_room_alias_query`, ...). Without it
    // this endpoint answered anonymously for any `as_id`, disclosing the
    // application service's `url`, `sender_localpart`, `description` and
    // `protocols` — configuration disclosure plus an `as_id` enumerator.
    //
    // Authentication is checked before `as_id` is validated so an unauthenticated
    // caller gets no format oracle either. The ownership check mirrors the
    // siblings' namespace check: a token may only describe its own AS.
    let as_token = extract_as_token(&headers)?;
    let token_service = ctx.app_service_manager.validate_token(&as_token).await?;
    if token_service.as_id != as_id {
        return Err(ApiError::forbidden("Token does not belong to this application service".to_string()));
    }

    validate_as_id(&as_id)?;
    let service = ctx.app_service_manager.get(&as_id).await?;

    let service = require_found(service, "Application service not found")?;

    Ok(Json(serde_json::json!({
        "id": service.as_id,
        "url": service.url,
        "sender": service.sender_localpart,
        "description": service.description,
        "is_enabled": service.is_enabled,
        "protocols": service.protocols,
    })))
}

/// See [`create_app_service_router`].
pub fn create_app_service_router(state: &AppState) -> Router<AppState> {
    let public_routes = Router::new()
        .route("/_matrix/client/v1/user/{user_id}/appservice", get(get_user_appservice))
        .route("/_matrix/app/v1/ping", post(app_service_ping))
        .route("/_matrix/app/v1/transactions/{as_id}/{txn_id}", put(app_service_transactions))
        .route("/_matrix/app/v1/users/{user_id}", get(app_service_user_query))
        .route("/_matrix/app/v1/rooms/{alias}", get(app_service_room_alias_query))
        .route("/_matrix/app/v1/{as_id}", get(app_service_query))
        .route("/_matrix/app/v1/proxy/{as_id}/{*path}", any(proxy_to_as))
        .route("/_matrix/client/v1/proxy/{as_id}/{*path}", any(proxy_to_as))
        .route("/_matrix/client/v3/appservice/user", get(query_user))
        .route("/_matrix/client/v3/appservice/alias", get(query_room_alias))
        // MSC4512: application-service-initiated federation proxy. The
        // unstable route is the MSC's own identifier; the stable one is where
        // the endpoint is expected to land.
        .route("/_matrix/client/v1/appservice/fed_proxy", post(crate::routes::msc4512_proxy::fed_proxy))
        .route(
            "/_matrix/client/unstable/io.element.msc4512/appservice/fed_proxy",
            post(crate::routes::msc4512_proxy::fed_proxy),
        );

    let admin_routes = Router::new()
        .route("/_synapse/admin/v1/appservices", get(list_app_services))
        .route("/_synapse/admin/v1/appservices", post(register_app_service))
        .route("/_synapse/admin/v1/appservices/{as_id}", get(get_app_service))
        .route("/_synapse/admin/v1/appservices/{as_id}", put(update_app_service))
        .route("/_synapse/admin/v1/appservices/{as_id}", delete(delete_app_service))
        .route("/_synapse/admin/v1/appservices/{as_id}/ping", post(ping_app_service))
        .route("/_synapse/admin/v1/appservices/{as_id}/state", post(set_app_service_state))
        .route("/_synapse/admin/v1/appservices/{as_id}/state", get(get_app_service_states))
        .route("/_synapse/admin/v1/appservices/{as_id}/state/{state_key}", get(get_app_service_state))
        .route("/_synapse/admin/v1/appservices/{as_id}/users", post(register_virtual_user))
        .route("/_synapse/admin/v1/appservices/{as_id}/users", get(get_virtual_users))
        .route("/_synapse/admin/v1/appservices/{as_id}/namespaces", get(get_namespaces))
        .route("/_synapse/admin/v1/appservices/{as_id}/events", get(get_pending_events))
        .route("/_synapse/admin/v1/appservices/{as_id}/events", post(push_event))
        .route("/_synapse/admin/v1/appservices/query/user", get(query_user))
        .route("/_synapse/admin/v1/appservices/query/alias", get(query_room_alias))
        .route("/_synapse/admin/v1/appservices/statistics", get(get_statistics))
        .route_layer(axum::middleware::from_fn_with_state(
            <crate::routes::context::AdminContext as axum::extract::FromRef<crate::routes::AppState>>::from_ref(state),
            crate::middleware::admin_auth_middleware,
        ));

    public_routes.merge(admin_routes)
}

// reason: axum handler 必须保持 `async fn` 才能满足 `Handler`/路由约束，函数体无 `await` 不代表可以去掉 `async`
#[allow(clippy::unused_async)]
async fn get_user_appservice(
    State(_ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_id.as_str();
    if auth_user.user_id != user_id {
        return Err(ApiError::forbidden("Access denied".to_string()));
    }

    Ok(Json(serde_json::json!({
        "user_id": user_id,
        "appservices": []
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// B3 / 上游 20273：无推送端点的 appservice 在 admin 响应里必须是 JSON `null`，
    /// 不能折成空串 —— 客户端要靠 `null` 才能区分"没有 url"与"url 是空串"。
    #[test]
    fn app_service_response_reports_a_missing_url_as_json_null() {
        let service = synapse_services::application_service::ApplicationService {
            id: 7,
            as_id: "nullurl-bridge".to_string(),
            url: None,
            as_token: "as-token".to_string(),
            hs_token: "hs-token".to_string(),
            sender_localpart: "@nullurlbot:example.com".to_string(),
            is_enabled: true,
            is_rate_limited: false,
            protocols: vec![],
            namespaces: serde_json::json!({}),
            created_ts: 0,
            updated_ts: None,
            description: None,
            api_key: None,
            config: serde_json::json!({}),
        };

        let body = serde_json::to_value(AppServiceResponse::from(service)).expect("serialize response");
        assert!(body["url"].is_null(), "`url: None` 必须序列化成 JSON null，实际：{body}");
    }

    #[test]
    fn test_register_app_service_body_into_request_uses_sender_fallback() {
        let body = RegisterAppServiceBody {
            id: "as-1".to_string(),
            url: Some("https://example.com".to_string()),
            as_token: "as-token".to_string(),
            hs_token: "hs-token".to_string(),
            sender: None,
            sender_localpart: Some("@bot:example.com".to_string()),
            description: Some("desc".to_string()),
            is_rate_limited: Some(true),
            protocols: Some(vec!["irc".to_string()]),
            namespaces: Some(serde_json::json!({"users": [], "aliases": [], "rooms": []})),
        };

        let request = body.into_request().expect("sender fallback should succeed");

        assert_eq!(request.as_id, "as-1");
        assert_eq!(request.sender, "@bot:example.com");
        assert_eq!(request.protocols, Some(vec!["irc".to_string()]));
    }

    #[test]
    fn test_register_app_service_body_into_request_requires_sender() {
        let body = RegisterAppServiceBody {
            id: "as-1".to_string(),
            url: Some("https://example.com".to_string()),
            as_token: "as-token".to_string(),
            hs_token: "hs-token".to_string(),
            sender: None,
            sender_localpart: None,
            description: None,
            is_rate_limited: None,
            protocols: None,
            namespaces: None,
        };

        let error = body.into_request().expect_err("missing sender should fail");

        assert!(error.is_bad_request());
        assert!(error.internal_message().contains("Missing sender or sender_localpart"));
    }

    #[test]
    fn test_update_app_service_body_into_request_preserves_fields() {
        let body = UpdateAppServiceBody {
            url: Some("https://updated.example.com".to_string()),
            description: Some("updated".to_string()),
            is_rate_limited: Some(false),
            protocols: Some(vec!["slack".to_string(), "irc".to_string()]),
            is_enabled: Some(true),
        };

        let request = body.into_request();

        assert_eq!(request.url.as_deref(), Some("https://updated.example.com"));
        assert_eq!(request.description.as_deref(), Some("updated"));
        assert_eq!(request.is_rate_limited, Some(false));
        assert_eq!(request.protocols, Some(vec!["slack".to_string(), "irc".to_string()]));
        assert_eq!(request.is_enabled, Some(true));
    }

    #[test]
    fn test_parse_event_cursor_round_trips() {
        assert_eq!(parse_event_cursor("1700000000000|42").expect("valid cursor"), (1700000000000, 42));
    }

    #[test]
    fn test_parse_event_cursor_rejects_malformed_input() {
        for raw in ["", "42", "abc|1", "1|abc", "1|2|3"] {
            let error = parse_event_cursor(raw).expect_err("malformed cursor must be rejected");
            assert!(error.is_bad_request(), "`{raw}` 应返回 400，实际：{error:?}");
        }
    }
}
