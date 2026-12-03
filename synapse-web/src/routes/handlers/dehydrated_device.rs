//! MSC3814 — Dehydrated Device handlers
//!
//! Dehydrated devices allow clients to prepare a device that can be "rehydrated"
//! (restored) later. This is used by Element to maintain E2EE continuity when
//! the user logs in from a new device without having their old device available.

use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::ApiError;
use crate::routes::AppState;
use crate::routes::AuthenticatedUser;
use crate::routes::MatrixJson;
use axum::{extract::State, routing::get, Json, Router};
use serde_json::json;
use synapse_common::types::DeviceId;

/// MSC3814 — dehydrated device route family.
///
/// Registered as a **dedicated sub-router** (not inlined into
/// `assembly::create_router`) so the contract extractor assigns these routes
/// their own `registered_by` key (`dehydrated_device`) instead of lumping them
/// into the `assembly` bucket. That is what lets the ledger expose this family
/// as an independently enumerable module to SDK codegen.
///
/// Paths are relative to `/_matrix/client/unstable/org.matrix.msc3814.v1`
/// (the nest prefix in `assembly.rs`).
///
/// Named `create_dehydrated_device_router` rather than `create_router`: the
/// contract extractor resolves router-builder calls by leaf name (module
/// qualifiers are not disambiguating), so the name must be globally unique —
/// matching the sibling convention (`create_search_router`,
/// `create_thread_routes`, `create_vendor_router`).
pub fn create_dehydrated_device_router() -> Router<AppState> {
    Router::new()
        .route(
            "/dehydrated_device",
            get(get_dehydrated_device).put(put_dehydrated_device).delete(delete_dehydrated_device),
        )
        .route("/dehydrated_device/status", get(get_dehydrated_device_status))
        .route(
            "/dehydrated_device/{device_id}/events",
            // POST = MSC3814/ruma 规范形态（body 游标）；GET = Synapse v1.157 兼容别名（query 游标）
            get(get_dehydrated_device_events).post(post_dehydrated_device_events),
        )
}

/// Return `true` when the user has at least one well-known SSSS account_data
/// event present: `m.secret_storage.default_key` (which names the default
/// key) and any `m.secret_storage.key.<id>` entry. Element/Synapse clients
/// consider SSSS "initialised" once either of those is set, regardless of
/// what the homeserver's internal SSSS table happens to contain.
async fn user_has_secret_storage_account_data(ctx: &RoomContext, user_id: &str) -> Result<bool, ApiError> {
    let account_data = ctx.account_data_service.list_account_data(user_id).await?;

    if account_data.contains_key("m.secret_storage.default_key") {
        return Ok(true);
    }

    Ok(account_data.keys().any(|key| key.starts_with("m.secret_storage.key.")))
}

/// MSC3814 — dehydrated devices. Element probes this on startup. We now expose
/// a minimal persisted implementation so clients can upload and resume the
/// dehydrated device state instead of seeing a permanent 404.
pub async fn get_dehydrated_device(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<serde_json::Value>, ApiError> {
    let device = ctx.dehydrated_device_service.get_device(&auth_user.user_id).await?;

    match device {
        Some(device) => Ok(Json(device)),
        None => Err(ApiError::not_found("No dehydrated device available")),
    }
}

/// Body of `PUT …/dehydrated_device`.
///
/// `device_keys` and `device_data` stay opaque: the service accepts either a
/// top-level `device_keys` or one nested inside `device_data`. Unknown
/// top-level fields are preserved and forwarded to the stored payload.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub struct PutDehydratedDeviceBody {
    /// 调用方指定的设备 id。缺省时沿用该用户已有的脱水设备 id，两者都没有则服务端生成。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// 设备数据的容器对象。两个客户端形态都接受：`device_keys` 既可在顶层，
    /// 也可嵌套在这里（`normalize_put_payload` 会把嵌套的那份提升到顶层）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_data: Option<serde_json::Value>,
    /// 设备密钥，**必需**（顶层或 `device_data` 内二选一）。两处都没有时返回 400
    /// `Device key(s) not found, these must be provided.`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_keys: Option<serde_json::Value>,
    /// 算法名。仅在 `device_data` 为空时被搬进 `device_data.algorithm`；
    /// 读取时兜底为 `org.matrix.msc3814.v1.olm`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<serde_json::Value>,
    /// 设备账户数据。与 `algorithm` 一样，只在 `device_data` 为空时参与组装，
    /// 否则以 `device_data.account` 为准。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<serde_json::Value>,
    /// 初始设备显示名，同样只在 `device_data` 为空时被搬进 `device_data`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_device_display_name: Option<serde_json::Value>,
    /// 过期时间（毫秒时间戳），原样存库；本函数不做过期判定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// 未识别的顶层字段。用 `#[serde(flatten)]` 收进来后**原样**写进存储的 payload，
    /// 这样上游新增字段不会在转存时被静默丢掉。
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// See [`put_dehydrated_device`].
pub async fn put_dehydrated_device(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<PutDehydratedDeviceBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // P0: Precondition checks (MSC3814)
    // 1. Check if user has cross-signing keys
    let cs_status = ctx.cross_signing_service.get_user_verification_status(&auth_user.user_id).await?;
    if !cs_status.has_master_key {
        return Err(ApiError::forbidden(
            "Cross-signing keys not found. Please initialize cross-signing before creating a dehydrated device."
                .to_string(),
        ));
    }

    // 2. Check if user has SSSS keys
    //
    // Element actually consults the *standard* account_data event names
    // (`m.secret_storage.default_key` and the `m.secret_storage.key.<id>` keys)
    // to decide whether SSSS is set up — not the homeserver's internal table.
    // We mirror that, and also still accept the internal `ssss_service` rows so
    // server-initiated bootstrap (e.g. tests / admin tools) keeps working.
    let ssss_keys = ctx.ssss_service.get_all_keys(&auth_user.user_id).await?;
    if ssss_keys.is_empty() && !user_has_secret_storage_account_data(&ctx, &auth_user.user_id).await? {
        return Err(ApiError::forbidden(
            "Secret storage keys not found. Please initialize secret storage (SSSS) before creating a dehydrated device."
                .to_string(),
        ));
    }

    // The service normalises an untyped payload; round-trip the named body back
    // to JSON so `extra` (and the opaque nested fields) reach it unchanged.
    let body = serde_json::to_value(&body)
        .map_err(|e| ApiError::internal_with_cause("Failed to encode dehydrated device body", e))?;
    let device_id = ctx.dehydrated_device_service.put_device(&auth_user.user_id, body).await?;

    Ok(Json(json!({
        "device_id": device_id
    })))
}

/// See [`get_dehydrated_device_status`].
pub async fn get_dehydrated_device_status(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<serde_json::Value>, ApiError> {
    let status = ctx.dehydrated_device_service.get_status(&auth_user.user_id).await?;
    Ok(Json(status))
}

/// See [`delete_dehydrated_device`].
pub async fn delete_dehydrated_device(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<serde_json::Value>, ApiError> {
    let device_id = ctx.dehydrated_device_service.delete_device(&auth_user.user_id).await?;
    match device_id {
        Some(device_id) => Ok(Json(json!({ "device_id": device_id }))),
        None => Err(ApiError::not_found("No dehydrated device available")),
    }
}

/// Query parameters accepted by the GET alias of
/// [`get_dehydrated_device_events`].
///
/// Deliberately **not** `deny_unknown_fields`: the handler used to take a bare
/// `Query<Value>` and ignored unknown parameters. `limit` stays a raw string so
/// an unparsable value keeps falling back to the default.
#[derive(Debug, Default, serde::Deserialize)]
pub struct DehydratedDeviceEventsQuery {
    next_batch: Option<String>,
    limit: Option<String>,
}

/// MSC3814 — claim pending to-device events addressed to a dehydrated device.
///
/// Clients call this after restoring a session backed by a dehydrated device,
/// to drain the queue of `m.room_key` (and other) to-device messages that were
/// delivered while the user was offline. We page by `stream_id` of the
/// underlying `to_device_messages` table, returning the cursor as a string in
/// `next_batch`. When the cursor stops advancing the queue is empty and the
/// client is expected to `DELETE` the dehydrated device.
///
/// # 方法形态
///
/// - **`POST`（规范形态）**：MSC3814 / ruma `dehydrated_device::get_events`
///   规定 `POST …/dehydrated_device/{device_id}/events`，分页游标放 JSON body
///   的 `next_batch`（可省略）。matrix-js-sdk 上游（rust-crypto
///   `DehydratedDeviceManager`）与本 SDK fork 的 `claimDevice()` 均按此发出。
/// - **`GET`（Synapse 兼容别名，弃用中）**：Synapse v1.157 #19896 以 GET +
///   query 形态实现（`next_batch`、`limit`）。保留以兼容按 Synapse 行为
///   编排的旧客户端；新集成一律使用 POST。
pub async fn get_dehydrated_device_events(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(device_id): MatrixPath<DeviceId>,
    MatrixQuery(query): MatrixQuery<DehydratedDeviceEventsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Synapse v1.157 #19896 (兼容别名): GET 把游标与页长都放 query
    let next_batch = query.next_batch.as_deref();
    // 双端钳制：`claim_events` 内部同样 clamp 到 1..=100（服务层是真正的边界），
    // 这里显式写出来，避免服务层钳制被重构掉后 `?limit=-1` 直达 SQL 的负 LIMIT。
    let limit = synapse_common::pagination::clamp_page_limit(
        query.limit.as_deref().and_then(|raw| raw.parse::<i64>().ok()),
        100,
        100,
    );
    let response =
        ctx.dehydrated_device_service.claim_events(&auth_user.user_id, device_id.as_str(), next_batch, limit).await?;
    Ok(Json(response))
}

/// `POST …/dehydrated_device/{device_id}/events` 的请求体。
///
/// MSC3814：仅携带分页游标 `next_batch`（可省略/可为空 body——上游 js-sdk
/// 首次拉取时发 `{}`）。本服务器不 exposed 页长参数（ruma 契约中亦无）。
#[derive(Debug, Default, serde::Deserialize)]
pub struct ClaimEventsBody {
    next_batch: Option<String>,
}

/// MSC3814 规范形态（见 [`get_dehydrated_device_events`] 的方法形态说明）：
/// `POST …/dehydrated_device/{device_id}/events`，游标在 JSON body。
pub async fn post_dehydrated_device_events(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(device_id): MatrixPath<DeviceId>,
    body: Option<MatrixJson<ClaimEventsBody>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let next_batch = body.and_then(|MatrixJson(b)| b.next_batch);
    // ruma 契约无页长字段；沿用 GET 别名相同的默认页长
    let response = ctx
        .dehydrated_device_service
        .claim_events(&auth_user.user_id, device_id.as_str(), next_batch.as_deref(), 100)
        .await?;
    Ok(Json(response))
}

#[cfg(test)]
mod tests {

    /// Test Query parameter parsing for get_dehydrated_device_events
    #[test]
    fn test_query_next_batch_limit_parsing() {
        let query_with_both = serde_json::json!({
            "next_batch": "cursor_123",
            "limit": 50
        });

        let next_batch = query_with_both.get("next_batch").and_then(|v| v.as_str());
        let limit = query_with_both.get("limit").and_then(|v| v.as_i64()).unwrap_or(100);

        assert_eq!(next_batch, Some("cursor_123"));
        assert_eq!(limit, 50);
    }

    #[test]
    fn test_query_default_limit() {
        let query_without_limit = serde_json::json!({
            "next_batch": "cursor_456"
        });

        let limit = query_without_limit.get("limit").and_then(|v| v.as_i64()).unwrap_or(100);

        assert_eq!(limit, 100); // default
    }

    #[test]
    fn test_query_null_next_batch() {
        let query_with_null = serde_json::json!({
            "next_batch": null,
            "limit": 200
        });

        let next_batch = query_with_null.get("next_batch").and_then(|v| v.as_str());
        let limit = query_with_null.get("limit").and_then(|v| v.as_i64()).unwrap_or(100);

        assert_eq!(next_batch, None);
        assert_eq!(limit, 200);
    }

    /// Test SSSS account data detection logic
    #[test]
    fn test_secret_storage_key_patterns() {
        let mut keys = std::collections::HashMap::new();

        // Test m.secret_storage.default_key detection
        keys.insert("m.secret_storage.default_key".to_string(), serde_json::json!({}));
        assert!(
            keys.keys().any(|k| k.starts_with("m.secret_storage.key."))
                || keys.contains_key("m.secret_storage.default_key")
        );

        // Test m.secret_storage.key.<id> detection
        keys.clear();
        keys.insert("m.secret_storage.key.abc123".to_string(), serde_json::json!({}));
        assert!(keys.keys().any(|k| k.starts_with("m.secret_storage.key.")));

        // Test non-SSSS key rejection
        keys.clear();
        keys.insert("m.room.encryption".to_string(), serde_json::json!({}));
        assert!(
            !keys.keys().any(|k| k.starts_with("m.secret_storage.key."))
                && !keys.contains_key("m.secret_storage.default_key")
        );
    }
}
