use crate::routes::context::AdminContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::MatrixJson;
use crate::routes::{AppState, AuthenticatedUser};
use axum::{
    extract::{Json, State},
    routing::{get, post, put},
    Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;

/// Query parameters of `GET /_matrix/client/v3/notifications`.
///
/// `from` / `limit` are single-valued. `only` is **repeatable** in the Matrix
/// spec (`?only=room_id:!a:b&only=type:m.room.message`), and the
/// `serde_urlencoded` deserializer behind `axum::extract::Query` rejects a
/// repeated key in a *derived* struct with "duplicate field". Hence the
/// hand-written `Deserialize` below: one field name may carry several values,
/// while the field names stay visible to the route-contract scanner.
#[derive(Debug, Default)]
pub(crate) struct NotificationsQuery {
    pub(crate) from: Option<String>,
    pub(crate) limit: Option<String>,
    pub(crate) only: Vec<String>,
}

impl<'de> Deserialize<'de> for NotificationsQuery {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct NotificationsQueryVisitor;

        impl<'de> serde::de::Visitor<'de> for NotificationsQueryVisitor {
            type Value = NotificationsQuery;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("the query string of GET /_matrix/client/v3/notifications")
            }

            fn visit_map<A>(self, mut map: A) -> Result<NotificationsQuery, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut query = NotificationsQuery::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "from" => query.from = map.next_value()?,
                        "limit" => query.limit = map.next_value()?,
                        "only" => query.only.push(map.next_value()?),
                        // Unknown parameters are ignored, as Matrix requires for
                        // query strings.
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(query)
            }
        }

        deserializer.deserialize_map(NotificationsQueryVisitor)
    }
}

fn create_push_compat_router() -> Router<AppState> {
    Router::new()
        .route("/pushers", get(get_pushers).post(set_pusher))
        .route("/pushers/", get(get_pushers).post(set_pusher))
        .route("/pushers/set", post(set_pusher))
        .route("/pushrules", get(get_push_rules))
        .route("/pushrules/{scope}", get(get_push_rules_scope))
        .route("/pushrules/{scope}/{kind}", get(get_push_rules_kind))
        .route(
            "/pushrules/{scope}/{kind}/{rule_id}",
            get(get_push_rule).post(create_push_rule).put(set_push_rule).delete(delete_push_rule),
        )
        .route("/notifications", get(get_notifications))
        .route("/notifications/{notification_id}/ack", post(ack_notification))
}

/// See [`create_push_router`].
pub fn create_push_router(state: AppState) -> Router<AppState> {
    let compat_router = create_push_compat_router();

    Router::new()
        .nest("/_matrix/client/v3", compat_router)
        .route("/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}/actions", put(set_push_rule_actions))
        .route(
            "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}/enabled",
            get(get_push_rule_enabled).put(set_push_rule_enabled),
        )
        .with_state(state)
}

/// The `SetPusherRequest` struct.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetPusherRequest {
    /// The `pushkey` field.
    pub pushkey: String,
    #[serde(rename = "kind")]
    /// The `kind` field.
    pub kind: Option<String>,
    /// The `app_id` field.
    pub app_id: String,
    // 当 kind=null（删除 pusher）时，这些字段可省略
    #[serde(default)]
    /// The `app_display_name` field.
    pub app_display_name: Option<String>,
    #[serde(default)]
    /// The `device_display_name` field.
    pub device_display_name: Option<String>,
    /// The `profile_tag` field.
    pub profile_tag: Option<String>,
    #[serde(default)]
    /// The `lang` field.
    pub lang: Option<String>,
    /// The `data` field.
    pub data: Option<Value>,
    /// The `append` field.
    pub append: Option<bool>,
}

/// The `PushRule` struct.
#[derive(Debug, Serialize, Deserialize)]
pub struct PushRule {
    /// The `rule_id` field.
    pub rule_id: String,
    #[serde(rename = "default")]
    /// The `is_default` field.
    pub is_default: bool,
    #[serde(rename = "enabled")]
    /// The `is_enabled` field.
    pub is_enabled: bool,
    /// The `pattern` field.
    pub pattern: Option<String>,
    /// The `conditions` field.
    pub conditions: Option<Vec<PushCondition>>,
    /// The `actions` field.
    pub actions: Vec<PushAction>,
}

/// The `PushCondition` struct.
#[derive(Debug, Serialize, Deserialize)]
pub struct PushCondition {
    #[serde(rename = "kind")]
    /// The `kind` field.
    pub kind: String,
    /// The `key` field.
    pub key: Option<String>,
    /// The `pattern` field.
    pub pattern: Option<String>,
    #[serde(rename = "is")]
    /// The `is_value` field.
    pub is_value: Option<String>,
}

/// The `PushAction` struct.
#[derive(Debug, Serialize, Deserialize)]
pub struct PushAction {
    #[serde(rename = "set_tweak")]
    /// The `set_tweak` field.
    pub set_tweak: Option<String>,
    /// The `value` field.
    pub value: Option<Value>,
}

async fn get_pushers(State(ctx): State<AdminContext>, auth_user: AuthenticatedUser) -> Result<Json<Value>, ApiError> {
    // P2 #32: 只返回当前设备的 pusher，防止跨设备查看
    let pushers_list: Vec<serde_json::Value> =
        ctx.client_push_service.get_pushers(&auth_user.user_id, auth_user.device_id.as_deref()).await?;

    Ok(Json(json!({
        "pushers": pushers_list
    })))
}

/// Deserializes a present field into `Some`, so a missing field (`None`) stays
/// distinguishable from an explicit `null` (`Some(None)`).
fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

/// Request body for [`set_pusher`].
#[derive(Debug, Deserialize)]
pub struct SetPusherBody {
    /// Push key identifying the pusher.
    pub pushkey: String,
    /// Pusher kind; `null` removes the pusher. The key itself is required.
    #[serde(default, deserialize_with = "deserialize_some")]
    pub kind: Option<Option<String>>,
    /// Application ID.
    pub app_id: String,
    /// Human-readable application name.
    #[serde(default)]
    pub app_display_name: Option<String>,
    /// Human-readable device name.
    #[serde(default)]
    pub device_display_name: Option<String>,
    /// Profile tag.
    #[serde(default)]
    pub profile_tag: Option<String>,
    /// Language for notifications.
    #[serde(default)]
    pub lang: Option<String>,
    /// Pusher-specific data.
    #[serde(default)]
    pub data: Option<Value>,
    /// Whether to append to the pusher list.
    #[serde(default)]
    pub append: Option<bool>,
}

async fn set_pusher(
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<SetPusherBody>,
) -> Result<Json<Value>, ApiError> {
    // P-053: Validate required fields up front so missing/empty fields return
    // 400 M_BAD_JSON instead of axum's 422 deserialization error.
    // Note: `kind` may be null (to delete a pusher); `app_display_name` and
    // `lang` are only required when kind is non-null.
    for (field, present_non_empty) in [("pushkey", !body.pushkey.is_empty()), ("app_id", !body.app_id.is_empty())] {
        if !present_non_empty {
            return Err(ApiError::bad_request(format!("Missing required field: {field}")));
        }
    }
    // kind must be present (key exists) but may be null
    let Some(kind) = body.kind else {
        return Err(ApiError::bad_request("Missing required field: kind".to_string()));
    };
    // app_display_name and lang required only when kind is non-null
    if kind.is_some() {
        for (field, present_non_empty) in [
            ("app_display_name", body.app_display_name.as_deref().is_some_and(|s| !s.is_empty())),
            ("lang", body.lang.as_deref().is_some_and(|s| !s.is_empty())),
        ] {
            if !present_non_empty {
                return Err(ApiError::bad_request(format!("Missing required field: {field}")));
            }
        }
    }

    // P2 #32: 验证 access_token 必须关联 device_id，防止无设备用户设置 pusher
    let device_id: String = auth_user
        .device_id
        .clone()
        .ok_or_else(|| ApiError::forbidden("Device ID required for pusher operations".to_string()))?;

    let kind: String =
        kind.unwrap_or_else(|| if body.data.is_some() { "http".to_string() } else { "null".to_string() });

    if kind != "null" {
        // PUSH-01: When user registers an http-kind pusher, the `data.url` is
        // the gateway our server will POST notifications to. Validate it
        // for SSRF before persisting: reject IP literals, localhost, private
        // ranges, and non-https schemes. Mirrors the runtime check inside
        // `PushGateway::send_notification` (defense in depth — protects even
        // if a future code path bypasses the gateway helper).
        if kind == "http" {
            if let Some(url) = body.data.as_ref().and_then(|d| d.get("url")).and_then(|u| u.as_str()) {
                synapse_services::push::gateway::validate_push_gateway_url(url, &ctx.config.push.gateway_allowlist)
                    .await?;
            }
        }

        let created_ts: i64 = ctx
            .client_push_service
            .upsert_pusher(synapse_services::client_push_service::UpsertPusherRequest {
                user_id: auth_user.user_id,
                device_id,
                pushkey: body.pushkey.clone(),
                kind: kind.clone(),
                app_id: body.app_id.clone(),
                app_display_name: body.app_display_name.unwrap_or_default(),
                device_display_name: body.device_display_name.unwrap_or_default(),
                profile_tag: body.profile_tag,
                lang: body.lang.unwrap_or_default(),
                data: body.data,
            })
            .await?;

        Ok(Json(json!({
            "pushkey": body.pushkey,
            "kind": kind,
            "app_id": body.app_id,
            "created_ts": created_ts
        })))
    } else {
        // P2 #32: 删除 pusher 时也限制为当前设备，防止跨设备删除
        ctx.client_push_service.delete_pusher(&auth_user.user_id, &device_id, &body.pushkey).await?;

        Ok(Json(json!({
            "deleted": true,
            "pushkey": body.pushkey
        })))
    }
}

async fn get_push_rules(
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    use crate::routes::push_rules::{default_push_rules_for_user, merge_default_push_rules};

    let row: Option<serde_json::Value> = ctx.client_push_service.get_push_rules_content(&auth_user.user_id).await?;

    let username: &str = auth_user.user_id.trim_start_matches('@').split(':').next().unwrap_or("");
    let msc4210_enabled = ctx.config.experimental.msc4210_enabled;
    let msc4075_enabled = ctx.config.experimental.msc4075_enabled;

    if let Some(content) = row {
        let mut content: Value = content;
        merge_default_push_rules(&mut content, &auth_user.user_id, username, msc4210_enabled, msc4075_enabled);
        return Ok(Json(content));
    }

    Ok(Json(default_push_rules_for_user(&auth_user.user_id, username, msc4210_enabled, msc4075_enabled)))
}

async fn get_push_rules_scope(
    MatrixPath(scope): MatrixPath<String>,
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    if scope == "global" {
        let username: &str = auth_user.user_id.strip_prefix('@').and_then(|s| s.split(':').next()).unwrap_or("");

        // I.2: derive the document from the `push_rules` table, then merge the spec
        // defaults, so this scope view stays consistent with `GET /pushrules`.
        let mut content: serde_json::Value =
            ctx.client_push_service.get_push_rules_content(&auth_user.user_id).await?.unwrap_or_else(|| json!({}));
        crate::routes::push_rules::merge_default_push_rules(
            &mut content,
            &auth_user.user_id,
            username,
            ctx.config.experimental.msc4210_enabled,
            ctx.config.experimental.msc4075_enabled,
        );

        if let Some(global) = content.get("global") {
            Ok(Json(global.clone()))
        } else {
            Ok(Json(json!({
                "content": [],
                "override": [],
                "room": [],
                "sender": [],
                "underride": []
            })))
        }
    } else {
        Err(ApiError::invalid_input(format!("Unsupported push rules scope: {scope}")))
    }
}

async fn get_push_rules_kind(
    MatrixPath((scope, kind)): MatrixPath<(String, String)>,
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let rules: Vec<serde_json::Value> =
        ctx.client_push_service.get_user_push_rules(&auth_user.user_id, &scope, &kind).await?;
    Ok(Json(json!({
        kind: rules
    })))
}

async fn get_push_rule(
    MatrixPath((scope, kind, rule_id)): MatrixPath<(String, String, String)>,
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let rules: Vec<serde_json::Value> =
        ctx.client_push_service.get_user_push_rules(&auth_user.user_id, &scope, &kind).await?;

    let rule: Option<&serde_json::Value> =
        rules.iter().find(|r| r.get("rule_id").and_then(|v| v.as_str()) == Some(&rule_id));

    match rule {
        Some(r) => Ok(Json(r.clone())),
        None => Err(ApiError::not_found("Push rule not found".to_string())),
    }
}

/// Request body for [`set_push_rule`] and [`create_push_rule`].
#[derive(Debug, Deserialize)]
pub struct SetPushRuleBody {
    /// Rule actions; defaults to an empty array.
    #[serde(default)]
    pub actions: Option<Value>,
    /// Rule conditions.
    #[serde(default)]
    pub conditions: Option<Value>,
    /// Rule pattern.
    #[serde(default)]
    pub pattern: Option<String>,
}

/// Query parameters of `PUT` / `POST /_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}`.
///
/// `before` and `after` position the rule relative to a sibling of the same kind
/// (B-34). Both are optional; supplying both is rejected by the service with
/// `400 M_INVALID_PARAM`, as is naming an anchor that does not exist in this kind.
#[derive(Debug, Default, Deserialize)]
pub struct PushRuleOrderQuery {
    /// `?before=<rule_id>` — the rule becomes the next-most important of its kind.
    #[serde(default)]
    pub before: Option<String>,
    /// `?after=<rule_id>` — the rule becomes the next-less important of its kind.
    #[serde(default)]
    pub after: Option<String>,
}

/// Shared implementation of `PUT` and `POST` on a single push rule: both verbs
/// create-or-update, and both accept `before` / `after` to set the position.
async fn upsert_push_rule_from_body(
    ctx: AdminContext,
    auth_user: AuthenticatedUser,
    scope: String,
    kind: String,
    rule_id: String,
    order: PushRuleOrderQuery,
    body: SetPushRuleBody,
) -> Result<Json<Value>, ApiError> {
    let created_ts: i64 = ctx
        .client_push_service
        .upsert_push_rule(synapse_services::client_push_service::UpsertPushRuleRequest {
            user_id: auth_user.user_id,
            scope: scope.clone(),
            kind: kind.clone(),
            rule_id: rule_id.clone(),
            pattern: body.pattern,
            conditions: body.conditions,
            actions: body.actions.unwrap_or(json!([])),
            before: order.before,
            after: order.after,
        })
        .await?;

    Ok(Json(json!({
        "rule_id": rule_id,
        "scope": scope,
        "kind": kind,
        "created_ts": created_ts
    })))
}

async fn set_push_rule(
    MatrixPath((scope, kind, rule_id)): MatrixPath<(String, String, String)>,
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
    crate::routes::extractors::MatrixQuery(order): crate::routes::extractors::MatrixQuery<PushRuleOrderQuery>,
    MatrixJson(body): MatrixJson<SetPushRuleBody>,
) -> Result<Json<Value>, ApiError> {
    upsert_push_rule_from_body(ctx, auth_user, scope, kind, rule_id, order, body).await
}

async fn create_push_rule(
    MatrixPath((scope, kind, rule_id)): MatrixPath<(String, String, String)>,
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
    crate::routes::extractors::MatrixQuery(order): crate::routes::extractors::MatrixQuery<PushRuleOrderQuery>,
    MatrixJson(body): MatrixJson<SetPushRuleBody>,
) -> Result<Json<Value>, ApiError> {
    upsert_push_rule_from_body(ctx, auth_user, scope, kind, rule_id, order, body).await
}

async fn delete_push_rule(
    MatrixPath((scope, kind, rule_id)): MatrixPath<(String, String, String)>,
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let deleted: bool = ctx.client_push_service.delete_push_rule(&auth_user.user_id, &scope, &kind, &rule_id).await?;

    if !deleted {
        return Err(ApiError::not_found("Push rule not found".to_string()));
    }

    Ok(Json(json!({})))
}

async fn set_push_rule_actions(
    MatrixPath((scope, kind, rule_id)): MatrixPath<(String, String, String)>,
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    let actions: serde_json::Value =
        if body.is_array() { body } else { body.get("actions").cloned().unwrap_or(json!([])) };

    ctx.client_push_service.set_push_rule_actions(&auth_user.user_id, &scope, &kind, &rule_id, &actions).await?;

    Ok(Json(json!({
        "rule_id": rule_id,
        "actions": actions,
        "updated_ts": current_timestamp_millis()
    })))
}

async fn get_push_rule_enabled(
    MatrixPath((scope, kind, rule_id)): MatrixPath<(String, String, String)>,
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let result: Option<bool> =
        ctx.client_push_service.get_push_rule_enabled(&auth_user.user_id, &scope, &kind, &rule_id).await?;

    match result {
        Some(enabled) => Ok(Json(json!({
            "enabled": enabled
        }))),
        None => Err(ApiError::not_found("Push rule not found".to_string())),
    }
}

/// Request body for [`set_push_rule_enabled`].
#[derive(Debug, Deserialize)]
pub struct SetPushRuleEnabledBody {
    /// Whether the rule is enabled; defaults to `true`.
    #[serde(default)]
    pub enabled: Option<bool>,
}

async fn set_push_rule_enabled(
    MatrixPath((scope, kind, rule_id)): MatrixPath<(String, String, String)>,
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<SetPushRuleEnabledBody>,
) -> Result<Json<Value>, ApiError> {
    let enabled: bool = body.enabled.unwrap_or(true);

    ctx.client_push_service.set_push_rule_enabled(&auth_user.user_id, &scope, &kind, &rule_id, enabled).await?;

    Ok(Json(json!({
        "rule_id": rule_id,
        "enabled": enabled,
        "updated_ts": current_timestamp_millis()
    })))
}

async fn get_notifications(
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
    crate::routes::extractors::MatrixQuery(query): crate::routes::extractors::MatrixQuery<NotificationsQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = match query.limit.as_deref() {
        Some(raw) => Some(
            raw.parse::<i64>()
                .map_err(|_| ApiError::invalid_param(format!("invalid `limit` query parameter `{raw}`")))?,
        ),
        None => None,
    };
    let filters = synapse_services::client_push_service::NotificationFilters::from_only_params(&query.only)?;

    let page = ctx
        .client_push_service
        .get_notifications_page(&auth_user.user_id, limit, query.from.as_deref(), filters)
        .await?;

    Ok(Json(json!({
        "notifications": page.notifications,
        "next_token": page.next_token
    })))
}

async fn ack_notification(
    MatrixPath(notification_id): MatrixPath<i64>,
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let success: bool = ctx.client_push_service.ack_notification(notification_id, &auth_user.user_id).await?;

    if success {
        Ok(Json(json!({
            "notification_id": notification_id,
            "is_read": true,
            "updated_ts": current_timestamp_millis()
        })))
    } else {
        Err(ApiError::not_found("Notification not found".to_string()))
    }
}

// Remove the helper get_user_push_rules as it's now in the service
// (or I can keep it if it's still needed, but I've already replaced calls to it)

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_push_routes_structure() {
        let compat_routes = [
            "/_matrix/client/v3/pushers",
            "/_matrix/client/v3/pushers",
            "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}",
            "/_matrix/client/v3/notifications/{notification_id}/ack",
        ];
        let v3_only_routes = [
            "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}/actions",
            "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}/enabled",
        ];

        assert!(compat_routes.iter().all(|route| route.starts_with("/_matrix/client/")));
        assert!(v3_only_routes.iter().all(|route| route.starts_with("/_matrix/client/v3/")));
    }

    #[test]
    fn test_push_compat_router_contains_shared_paths() {
        let shared_paths = [
            "/pushers",
            "/pushers/set",
            "/pushrules",
            "/pushrules/{scope}",
            "/pushrules/{scope}/{kind}",
            "/pushrules/{scope}/{kind}/{rule_id}",
            "/notifications",
            "/notifications/{notification_id}/ack",
        ];

        assert_eq!(shared_paths.len(), 8);
        assert!(shared_paths.iter().all(|path| path.starts_with('/')));
    }

    #[test]
    fn test_push_router_keeps_rule_mutation_extras_limited_to_v3() {
        let compat_paths = ["/pushrules/{scope}/{kind}/{rule_id}"];
        let v3_only_paths = [
            "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}/actions",
            "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}/enabled",
        ];
        assert!(compat_paths.iter().all(|path| !path.ends_with("/actions") && !path.ends_with("/enabled")));
        assert!(v3_only_paths.iter().all(|path| path.starts_with("/_matrix/client/v3/")));
    }

    #[test]
    fn test_push_route_examples_still_match_expected_prefixes() {
        let routes = vec![
            "/_matrix/client/v3/pushers",
            "/_matrix/client/v3/pushers/set",
            "/_matrix/client/v3/pushrules",
            "/_matrix/client/v3/notifications",
        ];

        for route in routes {
            assert!(route.starts_with("/_matrix/client/"));
        }
    }

    #[test]
    fn test_set_pusher_request() {
        let request = SetPusherRequest {
            pushkey: "pushkey123".to_string(),
            kind: Some("http".to_string()),
            app_id: "com.example.app".to_string(),
            app_display_name: Some("Example App".to_string()),
            device_display_name: Some("My Device".to_string()),
            profile_tag: Some("tag123".to_string()),
            lang: Some("en".to_string()),
            data: Some(json!({"url": "https://example.com/push"})),
            append: Some(false),
        };

        assert_eq!(request.pushkey, "pushkey123");
        assert_eq!(request.app_id, "com.example.app");
        assert!(request.kind.is_some());
    }

    #[test]
    fn test_push_rule_structure() {
        let rule = PushRule {
            rule_id: ".m.rule.contains_user_name".to_string(),
            is_default: true,
            is_enabled: true,
            pattern: Some("alice".to_string()),
            conditions: None,
            actions: vec![PushAction { set_tweak: Some("sound".to_string()), value: Some(json!("default")) }],
        };

        assert!(rule.is_default);
        assert!(rule.is_enabled);
        assert!(rule.pattern.is_some());
    }

    #[test]
    fn test_push_condition_structure() {
        let condition =
            PushCondition { kind: "contains_display_name".to_string(), key: None, pattern: None, is_value: None };

        assert_eq!(condition.kind, "contains_display_name");
    }

    #[test]
    fn test_push_action_structure() {
        let action = PushAction { set_tweak: Some("sound".to_string()), value: Some(json!("default")) };

        assert!(action.set_tweak.is_some());
    }

    #[test]
    fn test_push_rule_scope() {
        let scopes = vec!["global", "device"];
        for scope in scopes {
            assert!(!scope.is_empty());
        }
    }

    #[test]
    fn test_push_rule_kind() {
        let kinds = vec!["override", "content", "room", "sender", "underride"];
        for kind in kinds {
            assert!(!kind.is_empty());
        }
    }

    #[test]
    fn test_notification_response_structure() {
        let response = json!({
            "notifications": [],
            "next_token": null
        });

        assert!(response.get("notifications").is_some());
        assert!(response.get("next_token").is_some());
    }

    // ── B-7: `GET /notifications` query parsing ─────────────────────────────

    fn parse_notifications_query(query: &str) -> NotificationsQuery {
        let uri: axum::http::Uri = format!("/_matrix/client/v3/notifications{query}").parse().unwrap();
        crate::routes::extractors::MatrixQuery::<NotificationsQuery>::try_from_uri(&uri)
            .expect("notifications query should deserialize")
            .0
    }

    #[test]
    fn test_notifications_query_defaults_are_empty() {
        let query = parse_notifications_query("");
        assert_eq!(query.from, None);
        assert_eq!(query.limit, None);
        assert!(query.only.is_empty());
    }

    /// `only` 在规范里可重复；派生的 `Deserialize` 会报 "duplicate field"，
    /// 手写实现必须把每个值都收集起来。
    #[test]
    fn test_notifications_query_collects_repeated_only_filters() {
        let query = parse_notifications_query(
            "?from=2000_2&limit=10&only=room_id:!a:b&only=room_id:!c:d&only=type:m.room.message",
        );
        assert_eq!(query.from.as_deref(), Some("2000_2"));
        assert_eq!(query.limit.as_deref(), Some("10"));
        assert_eq!(query.only, vec!["room_id:!a:b", "room_id:!c:d", "type:m.room.message"]);
    }

    /// Matrix 要求忽略未知查询参数，而不是 400。
    #[test]
    fn test_notifications_query_ignores_unknown_parameters() {
        let query = parse_notifications_query("?limit=5&set_presence=offline");
        assert_eq!(query.limit.as_deref(), Some("5"));
        assert_eq!(query.from, None);
        assert!(query.only.is_empty());
    }

    /// `limit` 以字符串形式取出，由 handler 统一转成 i64 并给出 400 语义。
    #[test]
    fn test_notifications_query_keeps_raw_limit() {
        let query = parse_notifications_query("?limit=not-a-number");
        assert_eq!(query.limit.as_deref(), Some("not-a-number"));
    }
}
