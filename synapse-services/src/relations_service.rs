use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use synapse_common::error::ApiError;
use synapse_storage::relations::{EventRelation, RelationQueryParams, RelationsStoreApi};
use synapse_storage::CreateEventParams;
use tracing::{debug, info};

use crate::room::messaging::service::MessagingService;

/// The `SendAnnotationRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendAnnotationRequest {
    /// The `room_id` field.
    pub room_id: String,
    /// The `relates_to_event_id` field.
    pub relates_to_event_id: String,
    /// The `sender` field.
    pub sender: String,
    /// The `key` field.
    pub key: String,
    /// The `origin_server_ts` field.
    pub origin_server_ts: i64,
    /// 可选的客户端 `txn_id`：`Some` 时走耐久去重（幂等重放返回同一事件）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub txn_id: Option<String>,
}

/// The `SendReferenceRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendReferenceRequest {
    /// The `room_id` field.
    pub room_id: String,
    /// The `relates_to_event_id` field.
    pub relates_to_event_id: String,
    /// The `sender` field.
    pub sender: String,
    /// The `content` field.
    pub content: Value,
    /// The `origin_server_ts` field.
    pub origin_server_ts: i64,
    /// The `relation_type` field.
    pub relation_type: Option<String>,
    /// 可选的客户端 `txn_id`：`Some` 时走耐久去重（幂等重放返回同一事件）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub txn_id: Option<String>,
}

/// The `SendReplacementRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendReplacementRequest {
    /// The `room_id` field.
    pub room_id: String,
    /// The `relates_to_event_id` field.
    pub relates_to_event_id: String,
    /// The `sender` field.
    pub sender: String,
    /// The `new_content` field.
    pub new_content: Value,
    /// The `origin_server_ts` field.
    pub origin_server_ts: i64,
    /// 可选的客户端 `txn_id`：`Some` 时走耐久去重（幂等重放返回同一事件）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub txn_id: Option<String>,
}

/// `/relations` 查询的可选旋钮（`room_id` / `relates_to_event_id` 之外的参数）。
///
/// `recurse` 的 `None` 与 `Some(false)` 语义不同：MSC3981 要求**传了** `recurse`
/// （无论取值）就必须在响应里回 `recursion_depth`，没传则必须缺席，所以这里
/// 保留 `Option<bool>` 而不是折成 bool。
#[derive(Debug, Clone, Default)]
pub struct RelationQuery {
    /// `rel_type` 过滤；`None` ＝ 不过滤。
    pub rel_type: Option<String>,
    /// 被关联事件的 `type` 过滤（spec 的 `/{relType}/{eventType}` 路由）；`None` ＝ 不过滤。
    pub event_type: Option<String>,
    /// 单页上限（服务端再夹到 100）。
    pub limit: Option<i32>,
    /// 键集分页游标，形如 `<ordering key>:<event_id>`。
    pub from: Option<String>,
    /// 分页方向：`"f"`（缺省）/ `"b"`。
    pub direction: Option<String>,
    /// MSC3981 递归开关；`None` ＝ 客户端没传该参数。
    pub recurse: Option<bool>,
}

/// The `RelationsResponse` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelationsResponse {
    /// The `chunk` field.
    pub chunk: Vec<Value>,
    /// The `next_batch` field.
    pub next_batch: Option<String>,
    /// The `prev_batch` field.
    pub prev_batch: Option<String>,
    /// 规范未强制，但 SDK `getRelationCount` 依赖此字段；缺省时 SDK 永远读到 0。
    /// 递归（MSC3981）请求下不计算：`total` 只统计**直接**关系，返回一个偏小的
    /// 数字比不做声更糟，因此递归路径置空。
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `total` field.
    pub total: Option<i64>,
    /// MSC3981: 服务端实际使用的递归深度上限。客户端传了 `recurse`（无论
    /// true/false）就必须返回该字段，未传时必须缺席 —— 这是 MSC 的硬性要求，
    /// 也是客户端判断"递归是否被截断"的唯一依据。
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `recursion_depth` field.
    pub recursion_depth: Option<i32>,
}

/// The `AggregationResponse` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AggregationResponse {
    /// The `chunk` field.
    pub chunk: Vec<AggregationItem>,
}

/// The `AggregationItem` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AggregationItem {
    #[serde(rename = "type")]
    /// The `event_type` field.
    pub event_type: String,
    /// The `key` field.
    pub key: Option<String>,
    /// The `count` field.
    pub count: i64,
    /// The `sender` field.
    pub sender: Option<String>,
    /// The `origin_server_ts` field.
    pub origin_server_ts: Option<i64>,
}

/// The `RelationSendResponse` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelationSendResponse {
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `relates_to` field.
    pub relates_to: RelationTarget,
}

/// The `RelationTarget` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelationTarget {
    /// The `event_id` field.
    pub event_id: String,
    /// The `rel_type` field.
    pub rel_type: String,
}

/// The `RelationsService` struct.
#[derive(Clone)]
pub struct RelationsService {
    storage: Arc<dyn RelationsStoreApi>,
    server_name: String,
    /// The single local event write entry (`MessagingService::create_event`).
    ///
    /// Relation senders must persist a real `events` row: `event_relations` is
    /// only an index, while the MSC3912 cascade and `/sync` read the event
    /// itself. Sharing the write entry (rather than re-implementing graph
    /// resolution, id finalization, summary and broadcast here) is the whole
    /// point — see AGENTS.md iron rule 2.
    messaging: Arc<MessagingService>,
}

impl RelationsService {
    /// See [`new`].
    pub fn new(storage: Arc<dyn RelationsStoreApi>, server_name: String, messaging: Arc<MessagingService>) -> Self {
        Self { storage, server_name, messaging }
    }

    /// Persist a relation as a real room event through the same write entry
    /// every other locally-produced event uses, and return the stored row.
    ///
    /// The returned `event_id` is the finalized one (reference hash for v3+
    /// rooms, the server-assigned id for v1/v2), so callers must use it for the
    /// `event_relations` index instead of minting their own placeholder.
    async fn persist_relation_event(
        &self,
        room_id: &str,
        sender: &str,
        event_type: &str,
        content: Value,
        origin_server_ts: i64,
    ) -> Result<synapse_storage::RoomEvent, ApiError> {
        self.messaging
            .create_event(
                CreateEventParams {
                    // Placeholder: the write entry replaces it with the final id
                    // for room versions where the id is derived from the event.
                    event_id: synapse_common::crypto::generate_event_id(&self.server_name),
                    room_id: room_id.to_string(),
                    user_id: sender.to_string(),
                    event_type: event_type.to_string(),
                    content,
                    state_key: None,
                    origin_server_ts,
                    redacts: None,
                },
                None,
            )
            .await
    }

    /// See [`send_annotation`].
    /// 关系写入的去重包装：复用 `MessagingService::{begin_txn, finish_txn}`。
    ///
    /// `txn_id` 为空即普通写入；非空时命中既有 marker 就返回既有关系行（幂等重放，
    /// 不产生第二个房间事件），并发落败时返回获胜方那条。协议本体只有一份
    /// （`/rooms/{roomId}/send/{eventType}/{txnId}` 用的是同一对方法）。
    async fn with_txn_dedup<F, Fut>(
        &self,
        sender: &str,
        room_id: &str,
        txn_id: Option<&str>,
        produce: F,
    ) -> Result<EventRelation, ApiError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<EventRelation, ApiError>>,
    {
        let txn_id = txn_id.filter(|txn| !txn.is_empty());
        if let Some(txn) = txn_id {
            if let Some(existing) = self.messaging.begin_txn(sender, room_id, txn).await? {
                return self.relation_by_event_id(room_id, &existing).await;
            }
        }

        let relation = produce().await?;

        if let Some(txn) = txn_id {
            let final_event_id = self.messaging.finish_txn(sender, room_id, txn, &relation.event_id).await?;
            if final_event_id != relation.event_id {
                return self.relation_by_event_id(room_id, &final_event_id).await;
            }
        }

        Ok(relation)
    }

    /// 重放/并发落败路径取既有关系行；行缺失说明事件与索引不一致，按内部错误报出。
    async fn relation_by_event_id(&self, room_id: &str, event_id: &str) -> Result<EventRelation, ApiError> {
        self.storage
            .get_relation(room_id, event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to load relation for txn replay", e))?
            .ok_or_else(|| ApiError::internal("Relation row missing for txn replay"))
    }

    /// 关系写入入口（annotation）：`txn_id` 非空时带耐久去重。
    pub async fn send_annotation(&self, request: SendAnnotationRequest) -> Result<EventRelation, ApiError> {
        let (sender, room_id, txn_id) = (request.sender.clone(), request.room_id.clone(), request.txn_id.clone());
        self.with_txn_dedup(&sender, &room_id, txn_id.as_deref(), || self.send_annotation_inner(request)).await
    }

    async fn send_annotation_inner(&self, request: SendAnnotationRequest) -> Result<EventRelation, ApiError> {
        info!(
            room_id = %request.room_id,
            relates_to = %request.relates_to_event_id,
            sender = %request.sender,
            key = %request.key,
            "Sending annotation"
        );

        // Spec shape (MSC2677, stable in spec v1.18): the emoji is the
        // `m.relates_to.key`. The local aggregation read path
        // (`RelationsStorage::aggregate_annotations`) groups by
        // `content->>'body'`, so `body` is kept in lockstep for reads.
        let content = serde_json::json!({
            "body": request.key,
            "m.relates_to": {
                "rel_type": "m.annotation",
                "event_id": request.relates_to_event_id,
                "key": request.key
            }
        });

        let event = self
            .persist_relation_event(
                &request.room_id,
                &request.sender,
                "m.reaction",
                content.clone(),
                request.origin_server_ts,
            )
            .await?;

        let params = synapse_storage::relations::CreateRelationParams {
            room_id: request.room_id,
            event_id: event.event_id,
            relates_to_event_id: request.relates_to_event_id,
            relation_type: "m.annotation".to_string(),
            sender: request.sender,
            origin_server_ts: request.origin_server_ts,
            content,
        };

        self.storage
            .create_relation(params)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create annotation", e))
    }

    /// See [`send_reference`].
    /// 关系写入入口（reference/thread）：`txn_id` 非空时带耐久去重。
    pub async fn send_reference(&self, request: SendReferenceRequest) -> Result<EventRelation, ApiError> {
        let (sender, room_id, txn_id) = (request.sender.clone(), request.room_id.clone(), request.txn_id.clone());
        self.with_txn_dedup(&sender, &room_id, txn_id.as_deref(), || self.send_reference_inner(request)).await
    }

    async fn send_reference_inner(&self, request: SendReferenceRequest) -> Result<EventRelation, ApiError> {
        info!(
            room_id = %request.room_id,
            relates_to = %request.relates_to_event_id,
            sender = %request.sender,
            "Sending reference"
        );

        let mut content = request.content;
        let effective_relation_type = request.relation_type.clone().unwrap_or_else(|| "m.reference".to_string());

        if let Some(obj) = content.as_object_mut() {
            obj.insert(
                "m.relates_to".to_string(),
                serde_json::json!({
                    "rel_type": effective_relation_type,
                    "event_id": request.relates_to_event_id
                }),
            );
        } else {
            content = serde_json::json!({
                "m.relates_to": {
                    "rel_type": effective_relation_type,
                    "event_id": request.relates_to_event_id
                }
            });
        }

        // References and threads are ordinary message events carrying
        // `m.relates_to`; the relations route authorizes them against
        // `events["m.room.message"]`.
        let event = self
            .persist_relation_event(
                &request.room_id,
                &request.sender,
                "m.room.message",
                content.clone(),
                request.origin_server_ts,
            )
            .await?;

        let params = synapse_storage::relations::CreateRelationParams {
            room_id: request.room_id,
            event_id: event.event_id,
            relates_to_event_id: request.relates_to_event_id,
            relation_type: effective_relation_type,
            sender: request.sender,
            origin_server_ts: request.origin_server_ts,
            content,
        };

        self.storage
            .create_relation(params)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create reference", e))
    }

    /// See [`send_replacement`].
    /// 关系写入入口（replacement/edit）：`txn_id` 非空时带耐久去重。
    pub async fn send_replacement(&self, request: SendReplacementRequest) -> Result<EventRelation, ApiError> {
        let (sender, room_id, txn_id) = (request.sender.clone(), request.room_id.clone(), request.txn_id.clone());
        self.with_txn_dedup(&sender, &room_id, txn_id.as_deref(), || self.send_replacement_inner(request)).await
    }

    async fn send_replacement_inner(&self, request: SendReplacementRequest) -> Result<EventRelation, ApiError> {
        info!(
            room_id = %request.room_id,
            relates_to = %request.relates_to_event_id,
            sender = %request.sender,
            "Sending replacement"
        );

        let content = serde_json::json!({
            "m.new_content": request.new_content,
            "m.relates_to": {
                "rel_type": "m.replace",
                "event_id": request.relates_to_event_id
            }
        });

        // Each edit is its own event, exactly like any other client event. The
        // previous "reuse the first edit's event id" branch only existed because
        // this service minted ids locally and never persisted anything; with the
        // shared write entry the id is produced *by the write*, so reusing it
        // would collide on the `events` primary key.
        let event = self
            .persist_relation_event(
                &request.room_id,
                &request.sender,
                "m.room.message",
                content.clone(),
                request.origin_server_ts,
            )
            .await?;

        let params = synapse_storage::relations::CreateRelationParams {
            room_id: request.room_id,
            event_id: event.event_id,
            relates_to_event_id: request.relates_to_event_id,
            relation_type: "m.replace".to_string(),
            sender: request.sender,
            origin_server_ts: request.origin_server_ts,
            content,
        };

        self.storage
            .create_relation(params)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create replacement", e))
    }

    /// See [`get_relations`].
    ///
    /// `user_id` is required (rather than optional) on purpose: the visibility
    /// rule must not be skippable by *forgetting* to pass a caller. There is no
    /// un-enforced sibling of this method.
    pub async fn get_relations(
        &self,
        room_id: &str,
        user_id: &str,
        relates_to_event_id: &str,
        query: RelationQuery,
    ) -> Result<RelationsResponse, ApiError> {
        let RelationQuery { rel_type, event_type, limit, from, direction, recurse } = query;
        debug!(
            room_id = %room_id,
            relates_to = %relates_to_event_id,
            rel_type = ?rel_type,
            event_type = ?event_type,
            "Getting relations"
        );

        // 游标由本服务签发（`encode_keyset_cursor`）；解析不了的 token 说明客户端
        // 自己拼了一个：宁可 400，也不要静默退回首页 —— 那会让分页在最后一页
        // 之后无限循环。
        if from.as_deref().is_some_and(|token| synapse_storage::relations::parse_keyset_cursor(token).is_none()) {
            return Err(ApiError::bad_request("Invalid `from` cursor"));
        }

        let has_from = from.is_some();
        let recurse_requested = recurse;
        let recurse = recurse.unwrap_or(false);
        let params = RelationQueryParams {
            room_id: room_id.to_string(),
            relates_to_event_id: relates_to_event_id.to_string(),
            relation_type: rel_type,
            event_type,
            limit,
            from,
            direction,
            recurse,
        };

        let rel_type_for_count = params.relation_type.clone();
        let event_type_for_count = params.event_type.clone();
        let relations = self
            .storage
            .get_relations(params)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get relations", e))?;

        // `m.room.history_visibility`: a relation is an event in this room like any
        // other, so one created before the caller was involved must not be served.
        // The cut is applied **before** the cursors below are derived, so `next_batch`
        // / `prev_batch` describe the visible slice — paginating past a hidden
        // relation must not skip a visible one.
        let cut = self.messaging.history_cut(room_id, user_id).await?;
        let relations: Vec<_> =
            relations.into_iter().filter(|relation| cut.allows(Some(relation.stream_ordering))).collect();

        // 递归路径不统计 `total`：`count_relations` 只数**直接**关系，而递归返回集
        // 是它的超集，报这个偏小的数字比不报更糟。
        let total = if recurse {
            None
        } else {
            Some(
                self.storage
                    .count_relations(
                        room_id,
                        relates_to_event_id,
                        rel_type_for_count.as_deref(),
                        event_type_for_count.as_deref(),
                    )
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to count relations", e))?,
            )
        };

        // 键集分页游标：格式 `<stream_ordering>:<event_id>`，行值比较始终匹配 ORDER BY。
        // 排序键是拓扑序（MSC3981：与同 `dir` 的 `/messages` 一致），不是
        // `origin_server_ts`。
        // - next_batch：当返回满 limit 时（可能还有更多）返回末条游标。
        // - prev_batch：当 from 已指定（非首页）且有数据时返回首条游标。
        let limit_val = limit.unwrap_or(50).min(100);
        let next_batch = relations
            .last()
            .filter(|_| relations.len() as i32 >= limit_val)
            .map(|r| synapse_storage::relations::encode_keyset_cursor(r.stream_ordering, &r.event_id));
        let prev_batch = relations
            .first()
            .filter(|_| has_from)
            .map(|r| synapse_storage::relations::encode_keyset_cursor(r.stream_ordering, &r.event_id));

        let chunk: Vec<Value> = relations
            .into_iter()
            .map(|r| {
                serde_json::json!({
                    // spec：`chunk[].type` 是**事件自身**的类型，不是关系类型。
                    // 硬编码 `m.relates_to` 会让客户端按 `getType()` 做的分类
                    // （matrix-js-sdk 的 reaction 聚合就把 event type 当分桶键）
                    // 全部失效，只能退化成读 `content["m.relates_to"].rel_type`。
                    "type": r.event_type,
                    "event_id": r.event_id,
                    "sender": r.sender,
                    "origin_server_ts": r.origin_server_ts,
                    "content": r.content,
                })
            })
            .collect();

        Ok(RelationsResponse {
            chunk,
            next_batch,
            prev_batch,
            total,
            // MSC3981：传了 `recurse` 就**必须**回该字段（false 也回），没传则缺席。
            recursion_depth: recurse_requested.map(|_| synapse_storage::relations::MSC3981_RECURSION_DEPTH),
        })
    }

    /// See [`get_aggregations`].
    pub async fn get_aggregations(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
    ) -> Result<AggregationResponse, ApiError> {
        debug!(
            room_id = %room_id,
            relates_to = %relates_to_event_id,
            "Getting aggregations"
        );

        let aggregations = self
            .storage
            .aggregate_annotations(room_id, relates_to_event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get aggregations", e))?;

        let chunk: Vec<AggregationItem> = aggregations
            .into_iter()
            .map(|agg| AggregationItem {
                event_type: "m.annotation".to_string(),
                key: agg.key,
                count: agg.count,
                sender: agg.sender,
                origin_server_ts: None,
            })
            .collect();

        Ok(AggregationResponse { chunk })
    }

    /// See [`redact_relation`].
    pub async fn redact_relation(&self, room_id: &str, event_id: &str, sender: &str) -> Result<(), ApiError> {
        let relation = self
            .storage
            .get_relation(room_id, event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get relation", e))?;

        if let Some(relation) = relation {
            if relation.sender != sender {
                return Err(ApiError::forbidden("Cannot redact another user's relation".to_string()));
            }
        }

        self.storage
            .redact_relation(room_id, event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to redact relation", e))?;

        Ok(())
    }

    /// See [`annotation_exists`].
    pub async fn annotation_exists(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        sender: &str,
        _key: &str,
    ) -> Result<bool, ApiError> {
        self.storage
            .relation_exists(room_id, relates_to_event_id, "m.annotation", sender)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check annotation", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::messaging::service::{MessagingService, MessagingServiceConfig};
    use crate::room::summary::RoomSummaryService;
    use synapse_cache::{CacheConfig, CacheManager};
    use synapse_storage::relations::CreateRelationParams;
    use synapse_storage::test_mocks::{
        InMemoryEventStore, InMemoryMemberStore, InMemoryRelationsStore, InMemoryRoomStore, InMemoryRoomSummaryStore,
    };

    /// A `RelationsService` whose write entry is a `MessagingService` backed by
    /// in-memory stores, mirroring the production wiring.
    fn test_service() -> RelationsService {
        let event_store = Arc::new(InMemoryEventStore::new());
        let room_summary_service = Arc::new(RoomSummaryService {
            storage: Arc::new(InMemoryRoomSummaryStore::new()),
            event_reader: event_store.clone(),
            member_storage: Some(Arc::new(InMemoryMemberStore::new())),
        });
        let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
        let messaging = Arc::new(MessagingService::new(MessagingServiceConfig {
            event_reader: event_store.clone(),
            event_writer: event_store,
            room_storage: Arc::new(InMemoryRoomStore::new()),
            member_storage: Arc::new(InMemoryMemberStore::new()),
            server_name: "example.com".to_string(),
            beacon_service: None,
            relations_storage: Arc::new(InMemoryRelationsStore::new()),
            event_broadcaster: None,
            app_service_manager: None,
            key_rotation_manager: None,
            room_summary_service,
            cache,
            resolution_cache: crate::room::state_record::ResolutionCache::default(),
            event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
        }));
        RelationsService::new(Arc::new(InMemoryRelationsStore::new()), "example.com".to_string(), messaging)
    }

    fn annotation_params(room_id: &str, event_id: &str, sender: &str, key: &str) -> CreateRelationParams {
        CreateRelationParams {
            room_id: room_id.to_string(),
            event_id: event_id.to_string(),
            relates_to_event_id: "$original:example.com".to_string(),
            relation_type: "m.annotation".to_string(),
            sender: sender.to_string(),
            origin_server_ts: 1_700_000_000_000,
            content: serde_json::json!({"body": key}),
        }
    }

    // ── send_annotation ─────────────────────────────────────────────

    #[tokio::test]
    async fn send_annotation_creates_and_returns_relation() {
        let svc = test_service();
        let result = svc
            .send_annotation(SendAnnotationRequest {
                room_id: "!r:example.com".to_string(),
                relates_to_event_id: "$original:example.com".to_string(),
                sender: "@alice:example.com".to_string(),
                key: "👍".to_string(),
                origin_server_ts: 1_700_000_000_000,
                txn_id: None,
            })
            .await
            .unwrap();

        assert_eq!(result.relation_type, "m.annotation");
        assert_eq!(result.sender, "@alice:example.com");
        assert!(!result.event_id.is_empty());
    }

    // ── send_reference ──────────────────────────────────────────────

    /// Every generated relation ID must be a normal Matrix event ID: exactly
    /// one leading `$` and the generating server as its origin.  The previous
    /// code built them with `format!("${}", generate_event_id(room_id))`, which
    /// produced `$$…:!room:server`.
    #[tokio::test]
    async fn relation_event_ids_are_well_formed() {
        let svc = test_service();

        let reference = svc
            .send_reference(SendReferenceRequest {
                room_id: "!r:example.com".to_string(),
                relates_to_event_id: "$original:example.com".to_string(),
                sender: "@bob:example.com".to_string(),
                content: serde_json::json!({"body": "check this out"}),
                origin_server_ts: 1_700_000_000_000,
                relation_type: None,
                txn_id: None,
            })
            .await
            .unwrap();
        assert!(reference.event_id.starts_with('$'), "got {}", reference.event_id);
        assert!(!reference.event_id.starts_with("$$"), "got {}", reference.event_id);
        assert!(reference.event_id.ends_with(":example.com"), "got {}", reference.event_id);
        assert!(!reference.event_id.contains('!'), "must not embed the room id: {}", reference.event_id);

        let replacement = svc
            .send_replacement(SendReplacementRequest {
                room_id: "!r:example.com".to_string(),
                relates_to_event_id: "$original:example.com".to_string(),
                sender: "@alice:example.com".to_string(),
                new_content: serde_json::json!({"body": "edited", "msgtype": "m.text"}),
                origin_server_ts: 1_700_000_000_000,
                txn_id: None,
            })
            .await
            .unwrap();
        assert!(replacement.event_id.starts_with('$'), "got {}", replacement.event_id);
        assert!(!replacement.event_id.starts_with("$$"), "got {}", replacement.event_id);
        assert!(replacement.event_id.ends_with(":example.com"), "got {}", replacement.event_id);
    }

    #[tokio::test]
    async fn send_reference_adds_relates_to_content() {
        let svc = test_service();
        let result = svc
            .send_reference(SendReferenceRequest {
                room_id: "!r:example.com".to_string(),
                relates_to_event_id: "$original:example.com".to_string(),
                sender: "@bob:example.com".to_string(),
                content: serde_json::json!({"body": "check this out"}),
                origin_server_ts: 1_700_000_000_000,
                relation_type: Some("m.reference".to_string()),
                txn_id: None,
            })
            .await
            .unwrap();

        assert_eq!(result.relation_type, "m.reference");
        assert!(result.content["m.relates_to"]["event_id"].as_str() == Some("$original:example.com"));
    }

    #[tokio::test]
    async fn send_reference_defaults_relation_type() {
        let svc = test_service();
        let result = svc
            .send_reference(SendReferenceRequest {
                room_id: "!r:example.com".to_string(),
                relates_to_event_id: "$original:example.com".to_string(),
                sender: "@bob:example.com".to_string(),
                content: serde_json::json!({"body": "note"}),
                origin_server_ts: 1_700_000_000_000,
                relation_type: None,
                txn_id: None,
            })
            .await
            .unwrap();

        assert_eq!(result.relation_type, "m.reference");
    }

    // ── send_replacement ────────────────────────────────────────────

    #[tokio::test]
    async fn send_replacement_creates_new_for_first_edit() {
        let svc = test_service();
        let result = svc
            .send_replacement(SendReplacementRequest {
                room_id: "!r:example.com".to_string(),
                relates_to_event_id: "$original:example.com".to_string(),
                sender: "@alice:example.com".to_string(),
                new_content: serde_json::json!({"body": "edited", "msgtype": "m.text"}),
                origin_server_ts: 1_700_000_000_000,
                txn_id: None,
            })
            .await
            .unwrap();

        assert_eq!(result.relation_type, "m.replace");
        assert!(result.content["m.new_content"]["body"].as_str() == Some("edited"));
    }

    #[tokio::test]
    async fn send_replacement_persists_a_new_event_per_edit() {
        let svc = test_service();

        // First replacement
        let first = svc
            .send_replacement(SendReplacementRequest {
                room_id: "!r:example.com".to_string(),
                relates_to_event_id: "$event:example.com".to_string(),
                sender: "@alice:example.com".to_string(),
                new_content: serde_json::json!({"body": "v1"}),
                origin_server_ts: 1_700_000_000_000,
                txn_id: None,
            })
            .await
            .unwrap();

        // Second replacement — each edit is its own persisted event, so the id
        // differs and the previous index row is not overwritten.
        let second = svc
            .send_replacement(SendReplacementRequest {
                room_id: "!r:example.com".to_string(),
                relates_to_event_id: "$event:example.com".to_string(),
                sender: "@alice:example.com".to_string(),
                new_content: serde_json::json!({"body": "v2"}),
                origin_server_ts: 1_700_000_000_001,
                txn_id: None,
            })
            .await
            .unwrap();

        assert_ne!(second.event_id, first.event_id, "each edit must be a distinct persisted event");
        let latest = svc
            .storage
            .get_replacement("!r:example.com", "$event:example.com", "@alice:example.com")
            .await
            .unwrap()
            .expect("the latest replacement must be indexed");
        assert_eq!(latest.event_id, second.event_id);
    }

    /// U-20: relation senders must persist a real event through the shared write
    /// entry and index it under the id the write produced.
    #[tokio::test]
    async fn send_annotation_persists_event_and_indexes_its_final_id() {
        let svc = test_service();
        let result = svc
            .send_annotation(SendAnnotationRequest {
                room_id: "!r:example.com".to_string(),
                relates_to_event_id: "$original:example.com".to_string(),
                sender: "@alice:example.com".to_string(),
                key: "👍".to_string(),
                origin_server_ts: 1_700_000_000_000,
                txn_id: None,
            })
            .await
            .unwrap();

        // The index row carries the persisted id...
        assert_eq!(
            result.event_id,
            svc.storage.get_relation("!r:example.com", &result.event_id).await.unwrap().unwrap().event_id
        );
        // ...and the event itself exists with the right type and relation fields.
        let event = svc.messaging.get_event_record(&result.event_id).await.unwrap().expect("event must be persisted");
        assert_eq!(event.event_type, "m.reaction");
        assert_eq!(event.content["m.relates_to"]["rel_type"], "m.annotation");
        assert_eq!(event.content["m.relates_to"]["event_id"], "$original:example.com");
        assert_eq!(event.content["m.relates_to"]["key"], "👍");
    }

    // ── redact_relation (ACL) ───────────────────────────────────────

    #[tokio::test]
    async fn redact_own_relation_succeeds() {
        let svc = test_service();
        // Pre-seed a relation by the same sender
        svc.storage
            .create_relation(annotation_params("!r:example.com", "$ev:example.com", "@alice:example.com", "👍"))
            .await
            .unwrap();

        let result = svc.redact_relation("!r:example.com", "$ev:example.com", "@alice:example.com").await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn redact_another_users_relation_is_forbidden() {
        let svc = test_service();
        // Pre-seed a relation by Alice
        svc.storage
            .create_relation(annotation_params("!r:example.com", "$ev:example.com", "@alice:example.com", "👍"))
            .await
            .unwrap();

        // Bob tries to redact Alice's relation
        let result = svc.redact_relation("!r:example.com", "$ev:example.com", "@bob:example.com").await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("Cannot redact another user"));
    }

    #[tokio::test]
    async fn redact_nonexistent_relation_still_calls_redact() {
        // Even if relation doesn't exist, redact proceeds (no ACL violation)
        let svc = test_service();
        let result = svc.redact_relation("!r:example.com", "$nonexistent:example.com", "@alice:example.com").await;
        assert!(result.is_ok());
    }

    // ── annotation_exists ───────────────────────────────────────────

    #[tokio::test]
    async fn annotation_exists_returns_true_when_present() {
        let svc = test_service();
        svc.storage
            .create_relation(annotation_params("!r:example.com", "$ev:example.com", "@alice:example.com", "👍"))
            .await
            .unwrap();

        let exists =
            svc.annotation_exists("!r:example.com", "$original:example.com", "@alice:example.com", "👍").await.unwrap();
        assert!(exists);
    }

    #[tokio::test]
    async fn annotation_exists_returns_false_when_not_present() {
        let svc = test_service();
        let exists =
            svc.annotation_exists("!r:example.com", "$original:example.com", "@alice:example.com", "👍").await.unwrap();
        assert!(!exists);
    }

    // ── get_aggregations ────────────────────────────────────────────

    #[tokio::test]
    async fn get_aggregations_returns_empty_for_no_annotations() {
        let svc = test_service();
        let agg = svc.get_aggregations("!r:example.com", "$event:example.com").await.unwrap();
        assert!(agg.chunk.is_empty());
    }

    #[tokio::test]
    async fn get_aggregations_groups_annotations() {
        let svc = test_service();
        svc.storage
            .create_relation(annotation_params("!r:example.com", "$a1:example.com", "@u1:example.com", "👍"))
            .await
            .unwrap();
        svc.storage
            .create_relation(annotation_params("!r:example.com", "$a2:example.com", "@u2:example.com", "👍"))
            .await
            .unwrap();
        svc.storage
            .create_relation(annotation_params("!r:example.com", "$a3:example.com", "@u3:example.com", "👎"))
            .await
            .unwrap();

        let agg = svc.get_aggregations("!r:example.com", "$original:example.com").await.unwrap();
        assert_eq!(agg.chunk.len(), 2); // 👍 and 👎
        assert!(agg.chunk.iter().any(|a| a.key.as_deref() == Some("👍") && a.count == 2));
        assert!(agg.chunk.iter().any(|a| a.key.as_deref() == Some("👎") && a.count == 1));
    }
}
