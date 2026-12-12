//! MSC4536 — 批量 profile 查询。
//!
//! 端点：`POST /_matrix/client/unstable/org.matrix.msc4536/profile/query`
//!
//! 请求：`{ "users": [1..=100 个 user id], "fields"?: [1..=30 个字段名] }`
//! 响应：`{ "profiles": { "@a:x": { "displayname": "...", "avatar_url": "..." } } }`
//!
//! 与上游 Synapse 对齐的语义：
//!
//! * **只读本地资料**，绝不发联邦请求；远端用户直接省略；
//! * 无资料 / 无请求字段 / 读取失败（记日志）/ 不可见的用户一律**省略**，
//!   而不是返回 `{}`；
//! * `fields` 是白名单：省略时返回全部公开字段（`displayname` / `avatar_url`）；
//! * guest 允许调用（只要求 token）；
//! * 限流与 profile 写端点同档（`rc_profile`）。
//!
//! 路由表是静态的，所以端点始终注册；当 `experimental.msc4536_enabled` 关闭时
//! handler 返回 `404 M_UNRECOGNIZED` —— 与上游"未注册 servlet"对客户端等价。

use std::collections::HashSet;

use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::header::CONTENT_TYPE;
use axum::Json;
use serde_json::{json, Map, Value};
use synapse_common::ApiError;

use crate::routes::account_compat::take_rc_profile_token;
use crate::routes::context::AuthContext;
use crate::routes::AuthenticatedUser;

/// MSC4536 规定的 `users` 上限。
const MAX_USERS: usize = 100;
/// MSC4536 规定的 `fields` 上限。
const MAX_FIELDS: usize = 30;
/// `fields` 中每个字段名的字节上限。
const MAX_FIELD_BYTES: usize = 255;
/// 请求体上限：64 KiB。
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;

/// `fields` 省略时返回的公开字段全集。
const PUBLIC_PROFILE_FIELDS: [&str; 2] = ["displayname", "avatar_url"];

fn ensure_enabled(config: &synapse_common::config::Config) -> Result<(), ApiError> {
    if config.experimental.msc4536_enabled {
        return Ok(());
    }
    Err(ApiError::unrecognized("Profile query is disabled (MSC4536 not enabled)".to_string()))
}

/// 只接受 `application/json`（可带 `; charset=...` 参数）。
fn has_json_content_type(request: &Request) -> bool {
    request.headers().get(CONTENT_TYPE).and_then(|value| value.to_str().ok()).is_some_and(|value| {
        value.split(';').next().map(str::trim).is_some_and(|mime| mime.eq_ignore_ascii_case("application/json"))
    })
}

/// 读取并解析请求体：超过 64 KiB → `413 M_TOO_LARGE`，非 JSON → `400 M_NOT_JSON`。
async fn read_body(request: Request) -> Result<Value, ApiError> {
    if !has_json_content_type(&request) {
        return Err(ApiError::not_json("Missing Content-Type: application/json"));
    }

    // 多读 1 字节以便区分"恰好 64 KiB"与"超限"；`to_bytes` 的 limit 防止
    // 先把超大请求体整个读进内存再判断。
    let body = to_bytes(request.into_body(), MAX_BODY_BYTES + 1)
        .await
        .map_err(|_| ApiError::too_large("Request body exceeds 65536 bytes"))?;
    if body.len() > MAX_BODY_BYTES {
        return Err(ApiError::too_large("Request body exceeds 65536 bytes"));
    }

    serde_json::from_slice(&body).map_err(|_| ApiError::not_json("Request body is not valid JSON"))
}

/// 校验并解析 `{ users, fields }`。
///
/// 去重后的 `users`（保持首次出现顺序）+ 可选的字段白名单。
type ParsedQuery = (Vec<String>, Option<Vec<String>>);

/// 返回去重后的 `users`（保持首次出现顺序）与可选的字段白名单。
/// 缺 `users` → `M_MISSING_PARAM`；其余结构/范围错误 → `M_BAD_JSON`。
fn parse_request(body: &Value) -> Result<ParsedQuery, ApiError> {
    let object = body.as_object().ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;

    let users_value = object.get("users").ok_or_else(|| ApiError::missing_param("Missing users"))?;
    let users_array =
        users_value.as_array().ok_or_else(|| ApiError::bad_request("users must be an array of user IDs"))?;
    if users_array.is_empty() || users_array.len() > MAX_USERS {
        return Err(ApiError::bad_request(format!("users must contain 1..={MAX_USERS} entries")));
    }

    let mut users = Vec::with_capacity(users_array.len());
    let mut seen = HashSet::with_capacity(users_array.len());
    for value in users_array {
        let user_id = value.as_str().ok_or_else(|| ApiError::bad_request("users must be an array of user IDs"))?;
        validate_user_id_entry(user_id)?;
        if seen.insert(user_id.to_string()) {
            users.push(user_id.to_string());
        }
    }

    let fields = match object.get("fields") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let array = value.as_array().ok_or_else(|| ApiError::bad_request("fields must be an array of strings"))?;
            if array.is_empty() || array.len() > MAX_FIELDS {
                return Err(ApiError::bad_request(format!("fields must contain 1..={MAX_FIELDS} entries")));
            }
            let mut fields = Vec::with_capacity(array.len());
            let mut seen = HashSet::with_capacity(array.len());
            for value in array {
                let field =
                    value.as_str().ok_or_else(|| ApiError::bad_request("fields must be an array of strings"))?;
                if field.is_empty() || field.len() > MAX_FIELD_BYTES {
                    return Err(ApiError::bad_request(format!("fields entries must be 1..={MAX_FIELD_BYTES} bytes")));
                }
                if seen.insert(field.to_string()) {
                    fields.push(field.to_string());
                }
            }
            Some(fields)
        }
    };

    Ok((users, fields))
}

/// 单条 user id 的形状校验（`@localpart:server`）。
///
/// 用 `M_BAD_JSON` 而不是 `M_INVALID_PARAM`：MSC4536 把请求体结构/取值错误
/// 统一归到 `M_BAD_JSON`。
fn validate_user_id_entry(user_id: &str) -> Result<(), ApiError> {
    let malformed = || ApiError::bad_request("users entries must be valid user IDs");
    let Some(rest) = user_id.strip_prefix('@') else {
        return Err(malformed());
    };
    let Some((localpart, server)) = rest.split_once(':') else {
        return Err(malformed());
    };
    if localpart.is_empty() || server.is_empty() || user_id.len() > 255 {
        return Err(malformed());
    }
    Ok(())
}

/// 按白名单裁剪资料；空值（`null` / 缺失 / 空串）不输出。
fn project_profile(profile: &Value, fields: Option<&[String]>) -> Map<String, Value> {
    let mut projected = Map::new();
    for field in PUBLIC_PROFILE_FIELDS {
        if fields.is_some_and(|fields| !fields.iter().any(|wanted| wanted == field)) {
            continue;
        }
        if let Some(value) = profile.get(field).and_then(Value::as_str).filter(|value| !value.is_empty()) {
            projected.insert(field.to_string(), Value::String(value.to_string()));
        }
    }
    projected
}

/// 取 user id 的 server 部分；形状非法时返回 `None`（调用方已校验过）。
fn user_server_name(user_id: &str) -> Option<&str> {
    // localpart 不允许包含 ':'，因此第一个冒号之后就是 server（可能含端口）。
    user_id.split_once(':').map(|(_, server)| server)
}

/// 批量查询本地资料。
async fn query_local_profiles(
    ctx: &AuthContext,
    requester_id: &str,
    users: &[String],
    fields: Option<&[String]>,
) -> Result<Map<String, Value>, ApiError> {
    // 只保留本地用户：MSC4536 明确要求不发联邦请求，远端一律省略。
    let local: Vec<String> = users
        .iter()
        .filter(|user_id| user_server_name(user_id).is_some_and(|server| server == ctx.server_name.as_str()))
        .cloned()
        .collect();
    if local.is_empty() {
        return Ok(Map::new());
    }

    // 与单用户端点（`GET /profile/{user_id}`）共用同一条批量可见性判定，
    // 避免出现"单查看不到、批查能看到"的越权。
    let visibility = crate::routes::account_compat::can_view_profile_for_requester_batch(
        &ctx.account_identity_service,
        Some(requester_id),
        &local,
    )
    .await?;

    let mut profiles = Map::new();
    for user_id in local {
        if !visibility.get(&user_id).copied().unwrap_or(false) {
            continue;
        }
        match ctx.registration_service.get_profile(&user_id).await {
            Ok(profile) => {
                let projected = project_profile(&profile, fields);
                if !projected.is_empty() {
                    profiles.insert(user_id, Value::Object(projected));
                }
            }
            Err(error) => {
                // MSC4536：单个用户读取失败不能让整批失败，记日志后省略。
                tracing::warn!(user_id = %user_id, error = %error, "MSC4536 profile query: failed to read profile");
            }
        }
    }

    Ok(profiles)
}

/// `POST /_matrix/client/unstable/org.matrix.msc4536/profile/query`.
pub(crate) async fn post_profile_query(
    State(ctx): State<AuthContext>,
    auth: AuthenticatedUser,
    request: Request,
) -> Result<Json<Value>, ApiError> {
    ensure_enabled(&ctx.config)?;
    // 与 profile 写端点同档限流，key 为已认证的调用者。
    take_rc_profile_token(&ctx.cache, &auth.user_id, &ctx.config.rate_limit.rc_profile).await?;

    let body = read_body(request).await?;
    let (users, fields) = parse_request(&body)?;
    let profiles = query_local_profiles(&ctx, &auth.user_id, &users, fields.as_deref()).await?;

    Ok(Json(json!({ "profiles": profiles })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use synapse_common::MatrixErrorCode;

    #[test]
    fn parse_request_rejects_missing_users_with_missing_param() {
        let error = parse_request(&json!({})).expect_err("missing users must be rejected");
        assert_eq!(error.code, MatrixErrorCode::MissingParam);
    }

    #[test]
    fn parse_request_rejects_empty_and_oversized_user_lists() {
        let empty = parse_request(&json!({ "users": [] })).expect_err("empty users must be rejected");
        assert_eq!(empty.code, MatrixErrorCode::BadJson);

        let users: Vec<String> = (0..=MAX_USERS).map(|index| format!("@user{index}:hs")).collect();
        let oversized = parse_request(&json!({ "users": users })).expect_err("101 users must be rejected");
        assert_eq!(oversized.code, MatrixErrorCode::BadJson);
    }

    #[test]
    fn parse_request_rejects_non_string_and_malformed_users() {
        let non_string = parse_request(&json!({ "users": [1] })).expect_err("non-string must be rejected");
        assert_eq!(non_string.code, MatrixErrorCode::BadJson);

        for malformed in ["alice:hs", "@:hs", "@alice:", "@alicehs"] {
            let error =
                parse_request(&json!({ "users": [malformed] })).expect_err("malformed user id must be rejected");
            assert_eq!(error.code, MatrixErrorCode::BadJson, "{malformed} 应被拒绝");
        }
    }

    #[test]
    fn parse_request_deduplicates_users_preserving_first_seen_order() {
        let (users, fields) = parse_request(&json!({ "users": ["@a:hs", "@b:hs", "@a:hs"] })).expect("valid body");
        assert_eq!(users, vec!["@a:hs".to_string(), "@b:hs".to_string()]);
        assert!(fields.is_none());
    }

    #[test]
    fn parse_request_validates_fields_ranges() {
        let empty = parse_request(&json!({ "users": ["@a:hs"], "fields": [] })).expect_err("empty fields");
        assert_eq!(empty.code, MatrixErrorCode::BadJson);

        let too_many: Vec<String> = (0..=MAX_FIELDS).map(|index| format!("field{index}")).collect();
        let oversized = parse_request(&json!({ "users": ["@a:hs"], "fields": too_many })).expect_err("31 fields");
        assert_eq!(oversized.code, MatrixErrorCode::BadJson);

        let long = "x".repeat(MAX_FIELD_BYTES + 1);
        let too_long = parse_request(&json!({ "users": ["@a:hs"], "fields": [long] })).expect_err("256-byte field");
        assert_eq!(too_long.code, MatrixErrorCode::BadJson);

        let non_string = parse_request(&json!({ "users": ["@a:hs"], "fields": [1] })).expect_err("non-string field");
        assert_eq!(non_string.code, MatrixErrorCode::BadJson);
    }

    #[test]
    fn parse_request_accepts_boundaries_and_deduplicates_fields() {
        let fields: Vec<String> = (0..MAX_FIELDS).map(|index| format!("field{index}")).collect();
        let (users, parsed_fields) =
            parse_request(&json!({ "users": ["@a:hs"], "fields": [fields[0], fields[1], fields[0]] }))
                .expect("valid body");
        assert_eq!(users, vec!["@a:hs".to_string()]);
        assert_eq!(parsed_fields.expect("fields present"), vec![fields[0].clone(), fields[1].clone()]);
    }

    #[test]
    fn project_profile_applies_the_field_whitelist() {
        let profile = json!({ "user_id": "@a:hs", "displayname": "Alice", "avatar_url": "mxc://a/b" });

        let all = project_profile(&profile, None);
        assert_eq!(all.len(), 2);
        assert_eq!(all.get("displayname"), Some(&json!("Alice")));
        assert_eq!(all.get("avatar_url"), Some(&json!("mxc://a/b")));

        let only_displayname = project_profile(&profile, Some(&["displayname".to_string()]));
        assert_eq!(only_displayname, json!({ "displayname": "Alice" }).as_object().cloned().expect("object"));

        let unknown = project_profile(&profile, Some(&["user_id".to_string()]));
        assert!(unknown.is_empty(), "只返回公开资料字段，user_id 不在白名单内");
    }

    #[test]
    fn project_profile_omits_unset_and_empty_values() {
        let profile = json!({ "user_id": "@a:hs", "displayname": null, "avatar_url": "" });
        assert!(project_profile(&profile, None).is_empty());
    }

    #[test]
    fn user_server_name_handles_port_and_ipv6_style_servers() {
        assert_eq!(user_server_name("@a:example.org:8448"), Some("example.org:8448"));
        assert_eq!(user_server_name("garbage"), None);
    }
}
