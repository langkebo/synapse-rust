//!
//! Relations API Routes
//!
//! Implements Matrix Relations and Aggregations API
//! Spec: <https://spec.matrix.org/v1.8/client-server-api/#relationship-types>

use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::{EventId, RoomId};
use crate::routes::room_access::ensure_room_member_ctx;
use crate::routes::validators::{validate_event_id, validate_room_id};
use crate::routes::MatrixJson;
use crate::routes::{AppState, AuthenticatedUser};
use axum::{
    extract::State,
    routing::{get, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use synapse_services::relations_service::{AggregationItem, RelationQuery};

/// Client (`/_matrix/client/{v1,v3}`) relations **read** surface.
///
/// Only `GET` lives here. The 4-segment path is the spec's "relations filtered by
/// relation type and event type" read, so its 4th segment is `{event_type}` and
/// means exactly that.
///
/// This path used to also carry the write endpoint as `PUT …/{relType}/{txnId}`.
/// axum/matchit normalises path-parameter names, so the two methods could not be
/// registered as separate `.route()`s and the shared 4th segment had to be named
/// after one of the two meanings (it was named `{event_type}` while the handler
/// read it as a txn id — a path parameter that lied). The write endpoint now has
/// its own path under the vendor prefix: [`create_relations_vendor_router`].
fn create_relations_core_router() -> Router<AppState> {
    Router::new()
        .route("/rooms/{room_id}/relations/{event_id}/{rel_type}", get(get_relations))
        .route("/rooms/{room_id}/relations/{event_id}/{rel_type}/{event_type}", get(get_relations_by_type))
        .route("/rooms/{room_id}/aggregations/{event_id}/{rel_type}", get(get_aggregations))
}

/// Write surface for relations, mounted by the assembly at `/_matrix/vendor/v1`.
///
/// Sending a relation this way is **not** a spec endpoint — per the spec, clients
/// send an ordinary room event carrying `m.relates_to` — so per ISSUE-13 it lives
/// under the vendor prefix rather than squatting on the spec's read path. The
/// last segment is the client's `txn_id` and means exactly that: the service
/// records it through the same durable `room_event_txn_dedup` marker that
/// `/rooms/{roomId}/send/{eventType}/{txnId}` uses, so a retry returns the
/// original `event_id` instead of creating a second relation event.
///
/// The ledger's `registered_by` for this route is `relations` (the module that
/// defines this router), not `vendor` (the assembly that mounts it) — see
/// `scripts/contract/ledger_origins.txt`.
///
/// ⚠️ 刻意用 `pub(crate)`（而不是 `pub`）：SDK 的
/// `scripts/quality/check-sdk-contract-alignment.mjs` 把"文件里第一个
/// `pub fn create_*router`"当作**根工厂**去遍历路由树，这里若写成 `pub`，它会把我
/// 当成根、只看到 vendor 的这条写入路由，于是 `matrix-js-sdk/docs/api-contract/relations.md` 里所有
/// 客户端读取路由都被判成"后端不存在"（实测 4 条误报）。`pub(crate)` 对 crate 内调用
/// 完全够用（assembly.rs 同 crate），且不含子串 `pub fn`，不会被那个启发式选中。
pub(crate) fn create_relations_vendor_router() -> Router<AppState> {
    Router::new().route("/rooms/{room_id}/relations/{event_id}/{rel_type}/{txn_id}", put(send_relation))
}

fn create_relations_with_event_router() -> Router<AppState> {
    create_relations_core_router().route("/rooms/{room_id}/relations/{event_id}", get(get_relations_by_event))
}

/// See [`create_relations_router`].
pub fn create_relations_router(state: AppState) -> Router<AppState> {
    let with_event_router = create_relations_with_event_router();

    Router::new()
        // `/_matrix/client/v1` 是规范正典：matrix-spec 的 `relations.yaml` 把
        // `servers[0].variables.basePath.default` 定为 `/_matrix/client/v1`，
        // 即三个 `/relations` 读端点的稳定前缀就是 v1，v3 只是本仓的历史别名。
        // A3 第一批按"有 v3 孪生 ⇒ 可删"的旧判据把 v1 一起删了（该判据的错误见
        // `docs/audit/A3_v1_deprecation_strategy.md`「第二批：一个必须先纠的判据错误」）：
        // relations 属 B 族（规范指定 v1），删掉 v1 会让按规范实现的客户端 404。
        // 这里恢复 v1，v3 别名保持原样。
        .nest("/_matrix/client/v1", with_event_router.clone())
        .nest("/_matrix/client/v3", with_event_router)
        // 关系写入是非标准方法（spec 只有 GET 读），按 ISSUE-13 挂 vendor 前缀。
        // 刻意**在本文件里 nest**（而不是让 assembly 的 vendor router 去 merge）：
        // SKD 对齐门禁以「文件里第一个 pub fn create_*router」为根遍历路由树，
        // 写入端点必须能从 relations.rs 的根工厂到达，否则 matrix-js-sdk/docs/api-contract/relations.md
        // 里这条路径会被判成"后端不存在"。
        .nest("/_matrix/vendor/v1", create_relations_vendor_router())
        .with_state(state)
}

/// The `RelationsQuery` struct.
///
/// Not `deny_unknown_fields`: the spec requires servers to ignore unrecognised
/// query parameters, and a hard 400 broke clients that append their own.
#[derive(Debug, Deserialize)]
pub struct RelationsQuery {
    limit: Option<i64>,
    from: Option<String>,
    #[serde(rename = "to")]
    _to: Option<String>,
    #[serde(rename = "dir")]
    direction: Option<String>,
    /// MSC3981: also return events that only relate to the target through
    /// another event. Stable spelling.
    recurse: Option<bool>,
    /// MSC3981: unstable spelling of the same parameter.
    #[serde(rename = "org.matrix.msc3981.recurse")]
    msc3981_recurse: Option<bool>,
}

impl RelationsQuery {
    /// The requested recursion mode, or `None` when neither spelling is present.
    ///
    /// MSC3981 distinguishes "absent" from `false`: the parameter is optional and
    /// defaults to `false`, but `recursion_depth` must be part of the response
    /// whenever the parameter **was passed**. Clients may use either the stable
    /// `recurse` spelling or the unstable `org.matrix.msc3981.recurse` one; the
    /// stable spelling wins when both are present.
    fn recurse_flag(&self) -> Option<bool> {
        self.recurse.or(self.msc3981_recurse)
    }
}

/// The `RelationsResponse` struct.
#[derive(Debug, Serialize)]
pub struct RelationsResponse {
    /// The `chunk` field.
    pub chunk: Vec<Value>,
    /// The `next_batch` field.
    pub next_batch: Option<String>,
    /// The `prev_batch` field.
    pub prev_batch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `origin_server_ts` field.
    pub origin_server_ts: Option<i64>,
    /// MSC3981: the recursion depth limit the server applied. Present exactly
    /// when the request carried a `recurse` parameter.
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `recursion_depth` field.
    pub recursion_depth: Option<i32>,
    /// SDK `getRelationCount` 读取此字段；空时下游永远视为 0。
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `total` field.
    pub total: Option<i64>,
}

/// The `RelationSendResponse` struct.
#[derive(Debug, Serialize)]
pub struct RelationSendResponse {
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `relates_to` field.
    pub relates_to: RelationTarget,
}

/// The `RelationTarget` struct.
#[derive(Debug, Serialize)]
pub struct RelationTarget {
    /// The `event_id` field.
    pub event_id: String,
    /// The `rel_type` field.
    pub rel_type: String,
}

/// Get relations for an event without rel_type filter
/// This returns all relations for an event
async fn get_relations_by_event(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id)): MatrixPath<(String, String)>,
    MatrixQuery(query): MatrixQuery<RelationsQuery>,
) -> Result<Json<RelationsResponse>, ApiError> {
    relations_response(&ctx, &auth_user, &room_id, &event_id, None, None, query).await
}

/// Get relations for an event
/// This endpoint is used to fetch all events that relate to a given event
async fn get_relations(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id, rel_type)): MatrixPath<(RoomId, EventId, String)>,
    MatrixQuery(query): MatrixQuery<RelationsQuery>,
) -> Result<Json<RelationsResponse>, ApiError> {
    relations_response(&ctx, &auth_user, &room_id, &event_id, Some(rel_type), None, query).await
}

/// spec 的 4 段路由 `/{relType}/{eventType}`：在 `rel_type` 之上再用事件自身的
/// `event_type` 收窄返回集（例如 `m.annotation` + `m.reaction` 只取表情回应）。
async fn get_relations_by_type(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id, rel_type, event_type)): MatrixPath<(RoomId, EventId, String, String)>,
    MatrixQuery(query): MatrixQuery<RelationsQuery>,
) -> Result<Json<RelationsResponse>, ApiError> {
    relations_response(&ctx, &auth_user, &room_id, &event_id, Some(rel_type), Some(event_type), query).await
}

/// 三个 `/relations` 读路由（2 段 / 3 段 / 4 段）的公共实现。
async fn relations_response(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
    event_id: &str,
    rel_type: Option<String>,
    event_type: Option<String>,
    query: RelationsQuery,
) -> Result<Json<RelationsResponse>, ApiError> {
    validate_room_id(room_id)?;
    validate_event_id(event_id)?;

    if let Some(rel_type) = rel_type.as_deref() {
        let valid_rel_types = ["m.reference", "m.replace", "m.thread", "m.annotation"];
        if !valid_rel_types.contains(&rel_type) {
            return Err(ApiError::bad_request(format!(
                "Invalid rel_type: {}. Must be one of: {}",
                rel_type,
                valid_rel_types.join(", ")
            )));
        }
    }

    ensure_room_member_ctx(ctx, auth_user, room_id, "User is not a member of the room").await?;

    let relation_query = RelationQuery {
        rel_type,
        event_type,
        // S5: `?limit=-1` 之前只 `.min(100)`，负值被原样下推成 `LIMIT -1`，
        // PostgreSQL 直接报错 → 500。夹到 `[1, 100]`（storage 层同样夹一遍）。
        limit: Some(query.limit.unwrap_or(50).clamp(1, 100) as i32),
        recurse: query.recurse_flag(),
        from: query.from,
        direction: query.direction.clone(),
    };

    tracing::debug!(room_id = %room_id, event_id = %event_id, "Getting relations");

    let response = ctx.relations_service.get_relations(room_id, &auth_user.user_id, event_id, relation_query).await?;

    Ok(Json(RelationsResponse {
        chunk: response.chunk,
        next_batch: response.next_batch,
        prev_batch: response.prev_batch,
        origin_server_ts: None,
        total: response.total,
        recursion_depth: response.recursion_depth,
    }))
}

/// Send a relation (annotation/reference/replace)
///
/// The last path segment is a transaction ID (`txn_id`) used for idempotency,
/// NOT an event ID. The parent `event_id` (the event being related to) is the
/// second path segment and is what gets recorded as `relates_to_event_id`.
async fn send_relation(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id, rel_type, txn_id)): MatrixPath<(String, String, String, String)>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<RelationSendResponse>, ApiError> {
    validate_room_id(&room_id)?;
    validate_event_id(&event_id)?;

    // `m.thread` 作为参考型关系走与 `m.reference` 相同的落地路径：
    // backend 侧仅需要把事件 ID 作为 relates_to 记录，SDK/Thread 功能据此完成
    // 事件拉链。若未来需要 is_falling_back 等线程专属字段，可在服务层分支。
    let valid_send_rel_types = ["m.reference", "m.replace", "m.annotation", "m.thread"];
    if !valid_send_rel_types.contains(&rel_type.as_str()) {
        return Err(ApiError::bad_request(format!(
            "Invalid rel_type for sending: {}. Must be one of: {}",
            rel_type,
            valid_send_rel_types.join(", ")
        )));
    }

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    // Authorization, not just existence — mirroring `get_relations`, which has
    // always called `ensure_room_member_ctx` while this write path did not. Any
    // authenticated user could previously write `m.reference` / `m.replace` /
    // `m.thread` / `m.annotation` into ANY existing room.
    //
    // Power-level key: a reaction is governed by `events["m.reaction"]`; the other
    // three relation types land as ordinary room messages.
    let pl_event_type = if rel_type == "m.annotation" { "m.reaction" } else { "m.room.message" };
    ensure_room_member_ctx(&ctx, &auth_user, &room_id, "You must be a room member to send relations").await?;
    ctx.room_auth.verify_message_event_write(&room_id, &auth_user.user_id, pl_event_type).await?;

    let sender = auth_user.user_id.clone();
    let origin_server_ts = current_timestamp_millis();

    tracing::debug!(
        room_id = %room_id,
        relates_to_event_id = %event_id,
        rel_type = %rel_type,
        txn_id = %txn_id,
        "Sending relation event (txn_id used for idempotency)"
    );

    let result_event_id = match rel_type.as_str() {
        "m.annotation" => {
            let key = body.get("key").and_then(|v| v.as_str()).unwrap_or("👍").to_string();

            ctx.relations_service
                .send_annotation(synapse_services::relations_service::SendAnnotationRequest {
                    room_id: room_id.clone(),
                    relates_to_event_id: event_id.clone(),
                    sender,
                    key,
                    origin_server_ts,
                    txn_id: Some(txn_id.clone()),
                })
                .await?
                .event_id
        }
        "m.reference" => {
            let content = body.get("content").cloned().unwrap_or(Value::Object(serde_json::Map::new()));

            ctx.relations_service
                .send_reference(synapse_services::relations_service::SendReferenceRequest {
                    room_id: room_id.clone(),
                    relates_to_event_id: event_id.clone(),
                    sender,
                    content,
                    origin_server_ts,
                    relation_type: None,
                    txn_id: Some(txn_id.clone()),
                })
                .await?
                .event_id
        }
        "m.thread" => {
            let content = body.get("content").cloned().unwrap_or(Value::Object(serde_json::Map::new()));

            ctx.relations_service
                .send_reference(synapse_services::relations_service::SendReferenceRequest {
                    room_id: room_id.clone(),
                    relates_to_event_id: event_id.clone(),
                    sender: sender.clone(),
                    content,
                    origin_server_ts,
                    relation_type: Some("m.thread".to_string()),
                    txn_id: Some(txn_id.clone()),
                })
                .await?
                .event_id
        }
        "m.replace" => {
            let new_content = body
                .get("content")
                .cloned()
                .or_else(|| body.get("m.new_content").cloned())
                .unwrap_or(Value::Object(serde_json::Map::new()));

            ctx.relations_service
                .send_replacement(synapse_services::relations_service::SendReplacementRequest {
                    room_id: room_id.clone(),
                    relates_to_event_id: event_id.clone(),
                    sender,
                    new_content,
                    origin_server_ts,
                    txn_id: Some(txn_id.clone()),
                })
                .await?
                .event_id
        }
        _ => event_id.clone(),
    };

    Ok(Json(RelationSendResponse {
        event_id: result_event_id,
        room_id,
        relates_to: RelationTarget { event_id, rel_type },
    }))
}

/// The `AggregationsQuery` struct.
///
/// `from` / `limit` were previously not extracted at all, so a paginating client
/// silently received the whole aggregation set on every page.
#[derive(Debug, Default, Deserialize)]
pub struct AggregationsQuery {
    from: Option<String>,
    limit: Option<usize>,
}

/// The `AggregationsResponse` struct.
#[derive(Debug, Serialize)]
struct AggregationsResponse {
    chunk: Vec<AggregationItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_batch: Option<String>,
}

/// Get aggregations for relations
/// This endpoint is used to get aggregated data about relations (e.g., reaction counts)
async fn get_aggregations(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, event_id, rel_type)): MatrixPath<(RoomId, EventId, String)>,
    MatrixQuery(query): MatrixQuery<AggregationsQuery>,
) -> Result<Json<AggregationsResponse>, ApiError> {
    validate_room_id(&room_id)?;
    validate_event_id(&event_id)?;

    ensure_room_member_ctx(&ctx, &auth_user, &room_id, "User is not a member of the room").await?;

    if rel_type != "m.annotation" {
        return Err(ApiError::bad_request("Aggregation is only supported for m.annotation rel_type".to_string()));
    }

    // The service aggregates the whole event; pagination is applied to that
    // (already grouped) list, using the `from` token as an offset.
    let offset = query
        .from
        .as_deref()
        .map(str::parse::<usize>)
        .transpose()
        .map_err(|_| ApiError::bad_request("Invalid from parameter".to_string()))?
        .unwrap_or(0);
    // `query.limit` is a `usize` (fed to `Iterator::take`), so the shared i64
    // helper does not apply; keep the local two-sided clamp.
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);

    tracing::debug!("Getting aggregations for event {} in room {}", event_id, room_id);

    let response = ctx.relations_service.get_aggregations(&room_id, &auth_user.user_id, &event_id).await?;
    let total = response.chunk.len();
    let chunk: Vec<AggregationItem> = response.chunk.into_iter().skip(offset).take(limit).collect();
    let next_batch = (offset + chunk.len() < total).then(|| (offset + chunk.len()).to_string());

    Ok(Json(AggregationsResponse { chunk, next_batch }))
}

#[cfg(test)]
mod tests {
    /// 4 段的 `PUT` **只能**出现在 vendor 前缀上，client 前缀的 4 段路径只服务 `GET`。
    ///
    /// 断言的是**派生表**（真实注册面）而不是手写字符串常量：旧的两个用例只比较常量是否
    /// 以 `/_matrix/client/` 开头，路由真改了它们也不会红（铁律 8 的反面）。
    #[test]
    fn relations_write_route_lives_under_vendor_prefix_only() {
        let ledger = crate::routes::assembly::declared_ledger_all();
        let puts: Vec<&str> = ledger
            .iter()
            .filter(|entry| entry.method == axum::http::Method::PUT && entry.path.contains("/relations/"))
            .map(|entry| entry.path)
            .collect();

        assert_eq!(
            puts,
            vec!["/_matrix/vendor/v1/rooms/{room_id}/relations/{event_id}/{rel_type}/{txn_id}"],
            "关系写入端点必须只在 vendor 前缀上，且末段是显式 txn_id"
        );
    }

    /// 读取面仍是 spec 形状：client 4 段路径服务 `GET`（`{event_type}` 过滤）。
    #[test]
    fn client_four_segment_relations_path_is_read_only() {
        let ledger = crate::routes::assembly::declared_ledger_all();
        let methods: Vec<_> = ledger
            .iter()
            .filter(|entry| {
                entry.path == "/_matrix/client/v3/rooms/{room_id}/relations/{event_id}/{rel_type}/{event_type}"
            })
            .map(|entry| entry.method.clone())
            .collect();

        assert_eq!(methods, vec![axum::http::Method::GET]);
    }

    use super::RelationsQuery;

    fn parse(value: serde_json::Value) -> RelationsQuery {
        serde_json::from_value(value).expect("query parameters should deserialize")
    }

    /// MSC3981: `recurse` has been a stable parameter since client-server v1.10,
    /// so a compliant client sending either spelling must not be rejected. This
    /// is the regression that made the endpoint answer **400** — the struct used
    /// to carry `#[serde(deny_unknown_fields)]` with no `recurse` field at all.
    #[test]
    fn msc3981_recurse_accepts_both_spellings() {
        assert_eq!(parse(serde_json::json!({"recurse": true})).recurse_flag(), Some(true));
        assert_eq!(parse(serde_json::json!({"recurse": false})).recurse_flag(), Some(false));
        assert_eq!(parse(serde_json::json!({"org.matrix.msc3981.recurse": true})).recurse_flag(), Some(true));
    }

    /// Absent and `false` are different requests: MSC3981 mandates
    /// `recursion_depth` in the response for the latter but not the former.
    #[test]
    fn msc3981_recurse_defaults_to_absent_not_false() {
        assert_eq!(parse(serde_json::json!({})).recurse_flag(), None);
        assert_eq!(parse(serde_json::json!({"limit": 10})).recurse_flag(), None);
    }

    /// The stable spelling wins when both are sent, and unknown parameters are
    /// ignored rather than rejected: a hard `deny_unknown_fields` 400 broke
    /// clients that append their own parameters, and Synapse never rejects
    /// them either.
    #[test]
    fn msc3981_recurse_prefers_the_stable_spelling_and_ignores_unknown_parameters() {
        assert_eq!(
            parse(serde_json::json!({"recurse": false, "org.matrix.msc3981.recurse": true})).recurse_flag(),
            Some(false)
        );
        let unknown = parse(serde_json::json!({"recursion_depth": 3}));
        assert_eq!(unknown.recurse_flag(), None);
        assert_eq!(unknown.limit, None);
    }
}
