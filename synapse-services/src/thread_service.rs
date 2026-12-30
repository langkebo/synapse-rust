use std::collections::HashMap;
use std::sync::Arc;
use synapse_common::error::ApiError;
use synapse_common::MAX_PAGINATION_LIMIT;
use synapse_storage::thread::{
    CreateThreadReplyParams, CreateThreadRootParams, ThreadListParams, ThreadSearchCursor, ThreadSearchParams,
    ThreadStoreApi,
};
pub use synapse_storage::thread::{
    ThreadReadReceipt, ThreadReply, ThreadRoot, ThreadStatistics, ThreadSubscription, ThreadSummary,
};
use tracing::{debug, info, warn};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

use crate::relations_service::{RelationsService, SendReferenceRequest};
use crate::room::messaging::service::MessagingService;

/// The `CreateThreadRequest` struct.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CreateThreadRequest {
    /// The `room_id` field.
    pub room_id: String,
    /// The `root_event_id` field.
    pub root_event_id: String,
}

/// The `CreateReplyRequest` struct.
///
/// 注意：请求里**没有** `event_id` —— 回复事件的 id 由服务端写入口在落库时定稿
/// （v3+ 房间是引用哈希）。调用方拿响应里的 `event_id`。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CreateReplyRequest {
    /// The `room_id` field.
    pub room_id: String,
    /// The `thread_id` field.
    pub thread_id: String,
    /// The `content` field.
    pub content: serde_json::Value,
    /// The `in_reply_to_event_id` field.
    pub in_reply_to_event_id: Option<String>,
    /// The `origin_server_ts` field.
    pub origin_server_ts: i64,
}

/// The `GetThreadRequest` struct.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GetThreadRequest {
    /// The `room_id` field.
    pub room_id: String,
    /// The `thread_id` field.
    pub thread_id: String,
    /// The `include_replies` field.
    pub include_replies: bool,
    /// The `reply_limit` field.
    pub reply_limit: Option<i32>,
}

/// The `ListThreadsRequest` struct.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ListThreadsRequest {
    /// The `room_id` field.
    pub room_id: String,
    /// The `limit` field.
    pub limit: Option<i32>,
    /// The `from` field.
    pub from: Option<String>,
    /// `include=participated` 时的过滤用户（`None` = `include=all`，不限制参与者）。
    ///
    /// 语义：只返回该用户参与过的话题（发过根事件或回复）。过滤必须留在 SQL 里，
    /// 否则 `limit` 会先截断再过滤，分页结果与 `total` 都会失真。
    pub participated_by: Option<String>,
}

/// The `SearchThreadsRequest` struct.
///
/// 与 `ListThreadsRequest` 的关键差别：搜索**按相关性排序**，所以 `from` 是"排序键游标"
/// （见 `encode_thread_search_cursor` / `decode_thread_search_cursor`），
/// 语义与列表的 `thread_id` 游标**不同、不可互换**。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SearchThreadsRequest {
    /// The `room_id` field.
    pub room_id: String,
    /// The `query` field.
    pub query: String,
    /// The `limit` field.
    pub limit: Option<i32>,
    /// The `from` field.
    pub from: Option<String>,
}

/// 编码搜索分页游标：`base64url_no_pad("{search_relevance}|{sort_ts}|{thread_id}")`。
///
/// 与 `/search` 的 `encode_postgres_search_cursor` 同法（同样是"排序键三元组"、同样
/// base64url 不透明令牌）。`f64` 走 `Display` 输出 —— Rust 保证是**最短且可精确往返**的
/// 十进制形式，解析回来与写入前的位模式一致，所以 SQL 里 `search_relevance = $4` 是精确比较。
fn encode_thread_search_cursor(cursor: &ThreadSearchCursor) -> String {
    let raw = format!("{}|{}|{}", cursor.search_relevance, cursor.sort_ts, cursor.thread_id);
    URL_SAFE_NO_PAD.encode(raw.as_bytes())
}

/// 解码搜索分页游标；格式不符 / 任一字段不可解析即 `None`。
///
/// ⚠️ 调用方必须把它转成 **400**，不可当成"没有游标" —— 那会静默返回第一页，
/// 而客户端以为这是第 N 页的续读（"静默返回错的一页"比报错难查得多）。
fn decode_thread_search_cursor(cursor: &str) -> Option<ThreadSearchCursor> {
    let decoded = URL_SAFE_NO_PAD.decode(cursor).ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    let (relevance, rest) = decoded.split_once('|')?;
    let (sort_ts, thread_id) = rest.split_once('|')?;
    if thread_id.is_empty() {
        return None;
    }
    Some(ThreadSearchCursor {
        search_relevance: relevance.parse().ok()?,
        sort_ts: sort_ts.parse().ok()?,
        thread_id: thread_id.to_string(),
    })
}

/// The `SubscribeRequest` struct.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SubscribeRequest {
    /// The `room_id` field.
    pub room_id: String,
    /// The `thread_id` field.
    pub thread_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `notification_level` field.
    pub notification_level: String,
}

/// The `MarkReadRequest` struct.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MarkReadRequest {
    /// The `room_id` field.
    pub room_id: String,
    /// The `thread_id` field.
    pub thread_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `event_id` field.
    pub event_id: String,
    /// The `origin_server_ts` field.
    pub origin_server_ts: i64,
}

/// The `ThreadListResponse` struct.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ThreadListResponse {
    /// The `threads` field.
    pub threads: Vec<ThreadSummary>,
    /// The `next_batch` field.
    pub next_batch: Option<String>,
    /// The `total` field.
    pub total: i32,
}

/// The `ThreadDetailResponse` struct.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ThreadDetailResponse {
    /// The `root` field.
    pub root: ThreadRoot,
    /// The `replies` field.
    pub replies: Vec<ThreadReply>,
    /// The `reply_count` field.
    pub reply_count: i32,
    /// The `participants` field.
    pub participants: Vec<String>,
    /// The `summary` field.
    pub summary: Option<ThreadSummary>,
    /// The `user_receipt` field.
    pub user_receipt: Option<ThreadReadReceipt>,
    /// The `user_subscription` field.
    pub user_subscription: Option<ThreadSubscription>,
}

/// The `UnreadThreadsResponse` struct.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UnreadThreadsResponse {
    /// The `threads` field.
    pub threads: Vec<ThreadReadReceipt>,
    /// The `total_unread` field.
    pub total_unread: i32,
    /// The `total_threads` field.
    pub total_threads: i32,
}

/// The `SubscribedThreadsResponse` struct.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SubscribedThreadsResponse {
    /// The `threads` field.
    pub threads: Vec<ThreadSummary>,
    /// The `subscribed` field.
    pub subscribed: Vec<ThreadSubscription>,
    /// `thread_id` keyset cursor for the next page; `None` when the page is
    /// the last one. Matches the cursor contract used by `list_threads`.
    pub next_batch: Option<String>,
}

/// 一条线程回复最终落成的规范事件。
///
/// `content` 是**落库后**的内容（已注入 `m.relates_to`），影子表照着它抄，
/// 才能保证索引与事件逐字节一致。
#[derive(Debug, Clone)]
pub struct CanonicalThreadEvent {
    /// 定稿后的 `event_id`。
    pub event_id: String,
    /// 落库后的 `content`。
    pub content: serde_json::Value,
}

/// 线程服务对事件层的唯一依赖。
///
/// 线程在协议上不是新对象：根就是那条既有事件，回复是携带
/// `m.relates_to: {rel_type: "m.thread", event_id: <root>}` 的普通 `m.room.message`。
/// 因此 `thread_roots` / `thread_replies` 只能是这些规范事件的**索引**，
/// 服务层需要事件层提供的也只有三件事：根是否存在、回复落成哪条事件、
/// 既有事件（标准 `/send` 已经写进 `events` 的那条）的时间戳是多少。
#[async_trait::async_trait]
pub trait ThreadEventPort: Send + Sync {
    /// 确认线程根是房间里真实存在的事件；不存在时返回 404。
    async fn ensure_canonical_root(&self, room_id: &str, root_event_id: &str) -> Result<(), ApiError>;

    /// 已落库事件的 `origin_server_ts`；事件不存在或不属于该房间时回 `Ok(None)`。
    ///
    /// `thread_replies` 是事件的**索引**，时间戳必须抄事件本体上的那个值：读侧按
    /// `(origin_server_ts, event_id)` 排序与翻页（`get_thread_replies_page` 的复合游标），
    /// 且客户端会拿它和 `/sync` 时间线比顺序。抄本地时钟会得到"线程内顺序与房间时间线不一致"。
    ///
    /// 回 `None` 而不是报错：调用点（标准 `/send` 的索引补写）是 best-effort，
    /// 事件读不到时跳过索引即可，不能让一次索引补写把一条已经发出去的消息判成失败。
    async fn canonical_event_origin_server_ts(&self, room_id: &str, event_id: &str) -> Result<Option<i64>, ApiError>;

    /// 把一条回复写成规范 `m.thread` 事件，返回定稿后的事件。
    async fn send_thread_reply(
        &self,
        room_id: &str,
        sender: &str,
        root_event_id: &str,
        content: serde_json::Value,
        origin_server_ts: i64,
    ) -> Result<CanonicalThreadEvent, ApiError>;
}

/// 生产实现：走与其它本地事件同一个写入口
/// （`RelationsService::send_reference` 内部即 `MessagingService::create_event`），
/// 因此 id 定稿、房间摘要、广播、`event_relations` 索引都只有一份实现。
pub struct CanonicalThreadEvents {
    relations: Arc<RelationsService>,
    messaging: Arc<MessagingService>,
}

impl CanonicalThreadEvents {
    /// See [`new`].
    pub fn new(relations: Arc<RelationsService>, messaging: Arc<MessagingService>) -> Self {
        Self { relations, messaging }
    }
}

#[async_trait::async_trait]
impl ThreadEventPort for CanonicalThreadEvents {
    async fn ensure_canonical_root(&self, room_id: &str, root_event_id: &str) -> Result<(), ApiError> {
        // `get_event` 在事件缺失或不属于该房间时都回 404，正是这里要的语义。
        self.messaging.get_event(room_id, root_event_id).await?;
        Ok(())
    }

    async fn canonical_event_origin_server_ts(&self, room_id: &str, event_id: &str) -> Result<Option<i64>, ApiError> {
        // 按 id 单查（不额外校验房间），房间归属在本地比较：`get_event_record` 只回
        // `Option`，缺事件时是 `None` 而不是 404 —— 正好映射成本方法的 `Ok(None)`。
        let Some(event) = self.messaging.get_event_record(event_id).await? else {
            return Ok(None);
        };
        if event.room_id != room_id {
            return Ok(None);
        }
        Ok(Some(event.origin_server_ts))
    }

    async fn send_thread_reply(
        &self,
        room_id: &str,
        sender: &str,
        root_event_id: &str,
        content: serde_json::Value,
        origin_server_ts: i64,
    ) -> Result<CanonicalThreadEvent, ApiError> {
        let relation = self
            .relations
            .send_reference(SendReferenceRequest {
                room_id: room_id.to_string(),
                relates_to_event_id: root_event_id.to_string(),
                sender: sender.to_string(),
                content,
                origin_server_ts,
                relation_type: Some("m.thread".to_string()),
                txn_id: None,
            })
            .await?;

        Ok(CanonicalThreadEvent { event_id: relation.event_id, content: relation.content })
    }
}

/// 标准 `/send` 的线程回复里，`thread_replies.in_reply_to_event_id` 该抄哪个值。
///
/// 取 `m.relates_to.m.in_reply_to.event_id`（MSC3440 的 fallback 结构）：没有它就是
/// `None` —— 线程回复**不必**同时是一条回复（`is_falling_back` 只是给老客户端的兼容层），
/// 所以这里不能拿根事件 id 顶替。
fn threaded_in_reply_to(content: &serde_json::Value) -> Option<String> {
    content
        .get("m.relates_to")
        .and_then(|relates_to| relates_to.get("m.in_reply_to"))
        .and_then(|in_reply_to| in_reply_to.get("event_id"))
        .and_then(|event_id| event_id.as_str())
        .map(str::to_string)
}

/// `true` 表示这次 `thread_replies` 插入撞了 `uq_thread_replies_room_event`。
///
/// 撞它就是"这条回复已经索引过"（客户端重试同一 txn 会带着同一个 `event_id` 再走一遍
/// `ensure_thread_root_for_reply`），不是错误；其它任何数据库错误都必须上报，
/// 否则真故障会被当成"重复"静默吞掉。
fn is_duplicate_thread_reply(err: &sqlx::Error) -> bool {
    err.as_database_error().is_some_and(|e| e.is_unique_violation())
}

/// The `ThreadService` struct.
#[derive(Clone)]
pub struct ThreadService {
    storage: Arc<dyn ThreadStoreApi>,
    events: Arc<dyn ThreadEventPort>,
}

impl ThreadService {
    /// See [`new`].
    pub fn new(storage: Arc<dyn ThreadStoreApi>, events: Arc<dyn ThreadEventPort>) -> Self {
        Self { storage, events }
    }

    /// See [`get_thread_root`].
    pub async fn get_thread_root(&self, room_id: &str, thread_id: &str) -> Result<Option<ThreadRoot>, ApiError> {
        self.storage
            .get_thread_root(room_id, thread_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get thread root", e))
    }

    /// See [`get_thread_root_by_event`].
    pub async fn get_thread_root_by_event(
        &self,
        room_id: &str,
        event_id: &str,
    ) -> Result<Option<ThreadRoot>, ApiError> {
        self.storage
            .get_thread_root_by_event(room_id, event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get thread root", e))
    }

    /// O-05：把客户端传入的线程标识归一成 `thread_roots.thread_id`。
    ///
    /// MSC3440 客户端会把**根事件 id** 当作 `thread_id` 传入；`get_thread` 早已按
    /// 「先查 thread_id，再回退按根事件 id 查」兼容，但 replies/stats 直接查子表，
    /// 传根事件 id 时会得到空列表或 `null`。统一在此归一，避免各端点口径漂移。
    async fn resolve_canonical_thread_id(&self, room_id: &str, thread_id: &str) -> Result<Option<String>, ApiError> {
        if let Some(root) = self.get_thread_root(room_id, thread_id).await? {
            return Ok(Some(root.thread_id.unwrap_or_else(|| thread_id.to_string())));
        }
        if let Some(root) = self.get_thread_root_by_event(room_id, thread_id).await? {
            return Ok(Some(root.thread_id.unwrap_or_else(|| thread_id.to_string())));
        }
        Ok(None)
    }

    /// See [`get_thread_replies`].
    pub async fn get_thread_replies(
        &self,
        room_id: &str,
        thread_id: &str,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<Vec<ThreadReply>, ApiError> {
        let canonical =
            self.resolve_canonical_thread_id(room_id, thread_id).await?.unwrap_or_else(|| thread_id.to_string());
        self.storage
            .get_thread_replies(room_id, &canonical, limit, from)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get replies", e))
    }

    /// See [`get_thread_replies_page`].
    ///
    /// 返回 `None` 表示 `from` 锚点在该线程内不存在，调用方应回 400 `M_INVALID_PARAM`。
    pub async fn get_thread_replies_page(
        &self,
        room_id: &str,
        thread_id: &str,
        direction: &str,
        limit: Option<i32>,
        from: Option<&str>,
    ) -> Result<Option<Vec<ThreadReply>>, ApiError> {
        let canonical =
            self.resolve_canonical_thread_id(room_id, thread_id).await?.unwrap_or_else(|| thread_id.to_string());
        self.storage
            .get_thread_replies_page(room_id, &canonical, direction, limit, from)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get replies", e))
    }

    /// See [`get_thread_participants`].
    pub async fn get_thread_participants(&self, room_id: &str, thread_id: &str) -> Result<Vec<String>, ApiError> {
        self.storage
            .get_thread_participants(room_id, thread_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get participants", e))
    }

    /// See [`create_thread`].
    /// NEW-13① + NEW-19：标准 `/send` 带 `m.relates_to.rel_type = m.thread` 时，
    /// **幂等**登记线程根、关系行，以及回复本体在 `thread_replies` 里的索引。
    ///
    /// 本仓此前只有 vendor 的 `POST /_matrix/vendor/v1/threads`（建根）与
    /// `POST /_matrix/client/v1/.../replies`（建回复）会写这几张表，于是"用标准 `/send`
    /// 发线程回复"的客户端**写得进事件、却读不到线程**（`GET /threads/{root}` 404，
    /// 或者能读到根但 `replies` 永远是空）。
    ///
    /// 这里补三件事：① 确保 `thread_roots` 有根（按根事件查，缺了才建，撞唯一约束就重读确认）；
    /// ② 把本条回复登记进 `thread_relations`；③ 把本条回复登记进 `thread_replies`
    /// —— ③ 需要 `content` 与 `origin_server_ts`：前者就是客户端发上来的 body，
    /// 后者从**刚落库的事件**回查（`ThreadEventPort::canonical_event_origin_server_ts`），
    /// 不用本地时钟替代，否则线程内顺序会与房间时间线不一致。
    ///
    /// 三处写都是幂等的：`/send` 的 txn 去重保证正常路径只走一次，而客户端**重试**
    /// 同一 txn 时会带着同一个 `reply_event_id` 再进来一次 —— 那时 ③ 会撞
    /// `uq_thread_replies_room_event`，按"已经索引过"处理（debug），不能升级成错误。
    /// 撞约束时 `create_thread_reply` 的第二个语句（`thread_roots.reply_count + 1`）
    /// 与 INSERT 同事务、未执行即随事务回滚，所以计数不会被重复累加。
    pub async fn ensure_thread_root_for_reply(
        &self,
        sender: &str,
        room_id: &str,
        root_event_id: &str,
        reply_event_id: &str,
        content: &serde_json::Value,
    ) -> Result<(), ApiError> {
        let root = match self.get_thread_root_by_event(room_id, root_event_id).await? {
            Some(root) => root,
            None => {
                let request =
                    CreateThreadRequest { room_id: room_id.to_string(), root_event_id: root_event_id.to_string() };
                match self.create_thread(sender, request).await {
                    Ok(root) => root,
                    Err(e) => {
                        // 并发：另一个回复刚刚建好 ⇒ 唯一约束拒了本请求。重读确认，确认到就继续。
                        match self.get_thread_root_by_event(room_id, root_event_id).await? {
                            Some(root) => root,
                            None => return Err(e),
                        }
                    }
                }
            }
        };

        if let Err(e) = self
            .storage
            .create_thread_relation(
                room_id,
                reply_event_id,
                root_event_id,
                "m.thread",
                root.thread_id.as_deref(),
                false,
            )
            .await
        {
            // 重复插入（约束冲突）在这里是良性的：关系行已经在，读路径不受影响。
            // 其它错误也只记 debug —— 调用方（`/send`）已经把事件写进去了，不能因此失败。
            debug!(error = %e, room_id = %room_id, reply_event_id = %reply_event_id,
                "Thread relation already recorded or could not be recorded for a threaded /send");
        }

        // ③ NEW-19：回复本体的索引。`thread_id` 取影子根行上的值，取不到时退回根事件 id
        // —— 与 `get_thread` 读侧的 `root.thread_id.unwrap_or(请求里的 thread_id)` 同一口径，
        // 否则写进 A、读按 B，仍然读不到。
        let thread_id = root.thread_id.clone().unwrap_or_else(|| root_event_id.to_string());

        let Some(origin_server_ts) = self.events.canonical_event_origin_server_ts(room_id, reply_event_id).await?
        else {
            // 事件查不到（极少见：刚 commit 的读，或房间归属不符）⇒ 跳过索引。
            // 下一次回复会再试一次，`/send` 已经把消息发出去了，不能因此失败。
            debug!(room_id = %room_id, reply_event_id = %reply_event_id,
                "Threaded /send reply is not resolvable; skipping the thread_replies index for now");
            return Ok(());
        };

        let params = CreateThreadReplyParams {
            room_id: room_id.to_string(),
            thread_id,
            event_id: reply_event_id.to_string(),
            root_event_id: root_event_id.to_string(),
            sender: sender.to_string(),
            in_reply_to_event_id: threaded_in_reply_to(content),
            content: content.clone(),
            origin_server_ts,
        };

        if let Err(e) = self.storage.create_thread_reply(params).await {
            if is_duplicate_thread_reply(&e) {
                // 客户端重试同一 txn ⇒ 同一个 event 又走到这里。索引已经在，什么都不用做。
                debug!(room_id = %room_id, reply_event_id = %reply_event_id,
                    "Thread reply is already indexed; the retry changed nothing");
            } else {
                return Err(ApiError::internal_with_cause("Failed to index thread reply", e));
            }
        }

        Ok(())
    }

    /// See [`create_thread`].
    pub async fn create_thread(&self, sender: &str, request: CreateThreadRequest) -> Result<ThreadRoot, ApiError> {
        info!(
            room_id = %request.room_id,
            root_event_id = %request.root_event_id,
            sender = %sender,
            "Creating new thread"
        );

        let thread_id = format!("${}", uuid::Uuid::new_v4().simple());

        // 线程根不是新建事件，而是那条既有事件；影子行只有在根真实存在时
        // 才有资格成为它的索引。
        self.events.ensure_canonical_root(&request.room_id, &request.root_event_id).await?;

        let params = CreateThreadRootParams {
            room_id: request.room_id,
            root_event_id: request.root_event_id,
            sender: sender.to_string(),
            thread_id: Some(thread_id.clone()),
        };

        let thread_root = self.storage.create_thread_root(params).await.map_err(|e| {
            warn!(error = %e, "Failed to create thread root");
            ApiError::internal_with_cause("Failed to create thread", e)
        })?;

        self.storage
            .create_thread_relation(
                &thread_root.room_id,
                &thread_root.root_event_id,
                &thread_root.root_event_id,
                "m.thread",
                thread_root.thread_id.as_deref(),
                false,
            )
            .await
            .map_err(|e| {
                warn!(error = %e, "Failed to create thread relation");
                ApiError::internal_with_cause("Failed to create thread relation", e)
            })?;

        debug!(thread_id = %thread_id, "Thread created successfully");
        Ok(thread_root)
    }

    /// See [`add_reply`].
    ///
    /// 先落规范事件、再写影子索引：影子表是事件的索引，索引可以落后，
    /// 但绝不能凭空造出 `events` 里不存在的事件。
    pub async fn add_reply(&self, sender: &str, request: CreateReplyRequest) -> Result<ThreadReply, ApiError> {
        info!(
            room_id = %request.room_id,
            thread_id = %request.thread_id,
            sender = %sender,
            "Adding reply to thread"
        );

        let thread_root = self
            .storage
            .get_thread_root(&request.room_id, &request.thread_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get thread root", e))?
            .ok_or_else(|| ApiError::not_found("Thread not found"))?;

        if thread_root.is_fetched {
            return Err(ApiError::bad_request("Thread is frozen and cannot accept new replies"));
        }

        // 关联目标取影子根行里的 `root_event_id`，而不是客户端传的值：
        // `thread_id` 已经唯一确定了线程，客户端无从改写 `m.thread` 的指向。
        let canonical = self
            .events
            .send_thread_reply(
                &request.room_id,
                sender,
                &thread_root.root_event_id,
                request.content,
                request.origin_server_ts,
            )
            .await?;

        let params = CreateThreadReplyParams {
            room_id: request.room_id,
            thread_id: request.thread_id,
            event_id: canonical.event_id,
            root_event_id: thread_root.root_event_id,
            sender: sender.to_string(),
            in_reply_to_event_id: request.in_reply_to_event_id,
            content: canonical.content,
            origin_server_ts: request.origin_server_ts,
        };

        let reply = self.storage.create_thread_reply(params).await.map_err(|e| {
            warn!(error = %e, "Failed to create thread reply");
            ApiError::internal_with_cause("Failed to create reply", e)
        })?;

        self.storage
            .create_thread_relation(
                &reply.room_id,
                &reply.event_id,
                &reply.root_event_id,
                "m.thread",
                Some(&reply.thread_id),
                false,
            )
            .await
            .map_err(|e| {
                warn!(error = %e, "Failed to create reply relation");
                ApiError::internal_with_cause("Failed to create reply relation", e)
            })?;

        debug!(event_id = %reply.event_id, "Reply added successfully");
        Ok(reply)
    }

    /// See [`get_thread`].
    pub async fn get_thread(
        &self,
        request: GetThreadRequest,
        user_id: Option<&str>,
    ) -> Result<ThreadDetailResponse, ApiError> {
        debug!(
            room_id = %request.room_id,
            thread_id = %request.thread_id,
            "Getting thread details"
        );

        // NEW-13②：MSC3440 客户端把**根事件 id** 当 `thread_id` 传（规范里两者就是同一个值）。
        // 本仓的 `thread_id` 是服务端生成的 `$<uuid>`，所以先按 thread_id 查，查不到再按
        // **根事件 id** 回退一次 —— 这是**读侧兼容**：不用迁移既有 `thread_roots.thread_id`
        // 的值，也不会让已存数据与规范二选一。
        let mut root_row = self
            .storage
            .get_thread_root(&request.room_id, &request.thread_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get thread root", e))?;
        if root_row.is_none() {
            root_row = self
                .storage
                .get_thread_root_by_event(&request.room_id, &request.thread_id)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to get thread root by event", e))?;
        }
        let root = root_row.ok_or_else(|| ApiError::not_found("Thread not found"))?;

        // 后面的 replies / receipt / subscription 都按**阴影行的 thread_id** 取；
        // 走到回退分支时它与请求里传的根事件 id 不是同一个值。
        let thread_id = root.thread_id.clone().unwrap_or_else(|| request.thread_id.clone());

        let replies = if request.include_replies {
            self.storage
                .get_thread_replies(&request.room_id, &thread_id, request.reply_limit, None)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to get replies", e))?
        } else {
            vec![]
        };

        let reply_count = self
            .storage
            .get_reply_count(&request.room_id, &thread_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get reply count", e))?;

        let participants = self
            .storage
            .get_thread_participants(&request.room_id, &thread_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get participants", e))?;

        let summary = self
            .storage
            .get_thread_summary(&request.room_id, &thread_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get summary", e))?;

        let (user_receipt, user_subscription) = if let Some(uid) = user_id {
            let receipt = self
                .storage
                .get_read_receipt(&request.room_id, &thread_id, uid)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to get receipt", e))?;

            let subscription = self
                .storage
                .get_thread_subscription(&request.room_id, &thread_id, uid)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to get subscription", e))?;

            (receipt, subscription)
        } else {
            (None, None)
        };

        Ok(ThreadDetailResponse { root, replies, reply_count, participants, summary, user_receipt, user_subscription })
    }

    /// See [`list_threads`].
    pub async fn list_threads(&self, request: ListThreadsRequest) -> Result<ThreadListResponse, ApiError> {
        debug!(
            room_id = %request.room_id,
            limit = ?request.limit,
            "Listing threads"
        );

        let params = ThreadListParams {
            room_id: request.room_id,
            limit: request.limit,
            from: request.from,
            participated_by: request.participated_by,
        };

        let roots = self
            .storage
            .list_thread_roots(params)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to list threads", e))?;

        let summaries = self.hydrate_summaries(&roots).await?;

        let next_batch = roots.last().and_then(|r| r.thread_id.clone());
        let total = summaries.len() as i32;

        Ok(ThreadListResponse { threads: summaries, next_batch, total })
    }

    /// 把一页 [`ThreadRoot`] 补全为 [`ThreadSummary`]：**按房间分组做批量摘要查询**
    /// （每页每个房间一条 SQL），再按 `roots` 的原顺序回填。
    ///
    /// 此前是"每个 root 调一次 `get_thread_summary`"的 N+1：`/threads` 每页最多扫
    /// 500 个 root，等于每页多出 500 次往返。批量查询缺失的行（`thread_id` 为 NULL
    /// 的 root 不参与查询）回落到 [`Self::fallback_summary`]，与逐条查询时代一致。
    async fn hydrate_summaries(&self, roots: &[ThreadRoot]) -> Result<Vec<ThreadSummary>, ApiError> {
        let mut ids_by_room: HashMap<&str, Vec<String>> = HashMap::new();
        for root in roots {
            if let Some(thread_id) = root.thread_id.as_deref() {
                ids_by_room.entry(root.room_id.as_str()).or_default().push(thread_id.to_string());
            }
        }

        let mut summaries_by_key: HashMap<(String, String), ThreadSummary> = HashMap::new();
        for (room_id, thread_ids) in ids_by_room {
            let rows = self
                .storage
                .get_thread_summaries(room_id, &thread_ids)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to get thread summaries", e))?;
            for row in rows {
                summaries_by_key.insert((row.room_id.clone(), row.thread_id.clone()), row);
            }
        }

        Ok(roots
            .iter()
            .map(|root| {
                let key = (root.room_id.clone(), root.thread_id.clone().unwrap_or_default());
                summaries_by_key.remove(&key).unwrap_or_else(|| Self::fallback_summary(root))
            })
            .collect())
    }

    /// 摘要查询缺失时的保底构造：只用 `thread_roots` 自带的列，不补 root 事件内容。
    fn fallback_summary(root: &ThreadRoot) -> ThreadSummary {
        ThreadSummary {
            id: root.id,
            room_id: root.room_id.clone(),
            thread_id: root.thread_id.clone().unwrap_or_default(),
            root_event_id: root.root_event_id.clone(),
            root_sender: root.sender.clone(),
            root_content: serde_json::json!({}),
            root_origin_server_ts: root.created_ts,
            latest_event_id: root.last_reply_event_id.clone(),
            latest_sender: root.last_reply_sender.clone(),
            latest_content: None,
            latest_origin_server_ts: root.last_reply_ts,
            reply_count: root.reply_count.unwrap_or(0) as i32,
            participants: root.participants.clone().unwrap_or(serde_json::json!([])),
            is_frozen: root.is_fetched,
            created_ts: root.created_ts,
            updated_ts: root.updated_ts.unwrap_or(root.created_ts),
        }
    }

    /// See [`subscribe`].
    pub async fn subscribe(&self, request: SubscribeRequest) -> Result<ThreadSubscription, ApiError> {
        let thread_root = self
            .storage
            .get_thread_root(&request.room_id, &request.thread_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get thread root", e))?
            .ok_or_else(|| ApiError::not_found("Thread not found"))?;

        if thread_root.is_fetched {
            return Err(ApiError::bad_request("Cannot subscribe to a frozen thread"));
        }

        let valid_levels = ["all", "mentions", "none"];
        if !valid_levels.contains(&request.notification_level.as_str()) {
            return Err(ApiError::bad_request("Invalid notification level"));
        }

        self.storage
            .subscribe_to_thread(&request.room_id, &request.thread_id, &request.user_id, &request.notification_level)
            .await
            .map_err(|e| {
                warn!(error = %e, "Failed to subscribe to thread");
                ApiError::internal_with_cause("Failed to subscribe", e)
            })
    }

    /// See [`unsubscribe`].
    pub async fn unsubscribe(&self, room_id: &str, thread_id: &str, user_id: &str) -> Result<(), ApiError> {
        self.storage.unsubscribe_from_thread(room_id, thread_id, user_id).await.map_err(|e| {
            warn!(error = %e, "Failed to unsubscribe from thread");
            ApiError::internal_with_cause("Failed to unsubscribe", e)
        })
    }

    /// See [`mute_thread`].
    pub async fn mute_thread(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<ThreadSubscription, ApiError> {
        self.storage.mute_thread(room_id, thread_id, user_id).await.map_err(|e| {
            warn!(error = %e, "Failed to mute thread");
            ApiError::internal_with_cause("Failed to mute thread", e)
        })
    }

    /// See [`mark_read`].
    pub async fn mark_read(&self, request: MarkReadRequest) -> Result<ThreadReadReceipt, ApiError> {
        self.storage
            .update_read_receipt(
                &request.room_id,
                &request.thread_id,
                &request.user_id,
                &request.event_id,
                request.origin_server_ts,
            )
            .await
            .map_err(|e| {
                warn!(error = %e, "Failed to mark thread as read");
                ApiError::internal_with_cause("Failed to mark as read", e)
            })
    }

    /// See [`get_unread_threads`].
    pub async fn get_unread_threads(
        &self,
        user_id: &str,
        room_id: Option<&str>,
    ) -> Result<UnreadThreadsResponse, ApiError> {
        let threads = self.storage.get_threads_with_unread(user_id, room_id).await.map_err(|e| {
            warn!(error = %e, "Failed to get unread threads");
            ApiError::internal_with_cause("Failed to get unread threads", e)
        })?;

        let total_unread = threads.len() as i32;
        let total_threads = threads.len() as i32;

        Ok(UnreadThreadsResponse { threads, total_unread, total_threads })
    }

    /// See [`get_subscribed_threads`].
    pub async fn get_subscribed_threads(
        &self,
        user_id: &str,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<SubscribedThreadsResponse, ApiError> {
        // Over-fetch by 1 to detect whether more pages exist. The extra row
        // is dropped before returning so callers always see a `limit`-sized
        // page (except for the final page which may be shorter).
        let fetch_limit = limit.unwrap_or(50) + 1;
        let subscriptions = self
            .storage
            .get_user_thread_subscriptions(user_id, Some(fetch_limit), from)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get subscriptions", e))?;

        let (page, has_more) = if subscriptions.len() as i32 > fetch_limit - 1 {
            let mut page = subscriptions;
            let extra = page.pop();
            debug_assert!(extra.is_some(), "over-fetch sentinel must exist when has_more is true");
            (page, true)
        } else {
            (subscriptions, false)
        };

        let next_batch = if has_more { page.last().map(|s| s.thread_id.clone()) } else { None };

        let mut ids_by_room: HashMap<&str, Vec<String>> = HashMap::new();
        for subscription in &page {
            ids_by_room.entry(subscription.room_id.as_str()).or_default().push(subscription.thread_id.clone());
        }

        let mut summaries_by_key: HashMap<(String, String), ThreadSummary> = HashMap::new();
        for (room_id, thread_ids) in ids_by_room {
            let rows = self
                .storage
                .get_thread_summaries(room_id, &thread_ids)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to get subscribed threads", e))?;
            for row in rows {
                summaries_by_key.insert((row.room_id.clone(), row.thread_id.clone()), row);
            }
        }

        // 与逐条查询语义一致：摘要缺失的订阅只保留在 `subscribed`，不进 `threads`。
        let threads = page
            .iter()
            .filter_map(|subscription| {
                summaries_by_key.remove(&(subscription.room_id.clone(), subscription.thread_id.clone()))
            })
            .collect();

        Ok(SubscribedThreadsResponse { threads, subscribed: page, next_batch })
    }

    /// See [`delete_thread`].
    pub async fn delete_thread(&self, room_id: &str, thread_id: &str) -> Result<(), ApiError> {
        self.storage.delete_thread(room_id, thread_id).await.map_err(|e| {
            warn!(error = %e, "Failed to delete thread");
            ApiError::internal_with_cause("Failed to delete thread", e)
        })
    }

    /// See [`get_thread_statistics`].
    pub async fn get_thread_statistics(
        &self,
        room_id: &str,
        thread_id: &str,
    ) -> Result<Option<synapse_storage::thread::ThreadStatistics>, ApiError> {
        let Some(canonical) = self.resolve_canonical_thread_id(room_id, thread_id).await? else {
            return Ok(None);
        };
        self.storage.get_thread_statistics(room_id, &canonical).await.map_err(|e| {
            warn!(error = %e, "Failed to get thread statistics");
            ApiError::internal_with_cause("Failed to get statistics", e)
        })
    }

    /// See [`search_threads`].
    ///
    /// 返回 `ThreadListResponse`（与 `list_threads` **同形**）：`threads` 是本页、
    /// `next_batch` 是续读游标（不透明）。
    ///
    /// ⚠️ 2026-10-16 契约修复：此前返回**裸数组** `Vec<ThreadSummary>` 且不认 `from`
    /// ⇒ 对接的 SDK 两头都错（发了一个后端不认的 `from`，又按信封读裸数组 ⇒
    /// `result.threads` 恒为 `undefined`，该方法完全不可用）。
    ///
    /// 分页用 **keyset**（不是 offset）：按相关性排序的结果集用位置分页会在"翻页途中
    /// 有新回复"时跳行/重复，而 keyset 只依赖上一页最后一行的排序键。取 `limit + 1` 行判
    /// `has_more`（与 `/search`、`get_subscribed_threads` 同法），避免"恰好取满"时多发一个
    /// 无用的 `next_batch`。
    pub async fn search_threads(&self, request: SearchThreadsRequest) -> Result<ThreadListResponse, ApiError> {
        // 页长夹在 [1, MAX_PAGINATION_LIMIT]：上界是必须的 —— 下面要取 `limit + 1` 判 `has_more`，
        // 不设上界时极大 limit 既撑爆内存、又让 `i32` 加法有机会溢出。
        let limit =
            synapse_common::pagination::clamp_page_limit(request.limit.map(i64::from), 20, MAX_PAGINATION_LIMIT) as i32;

        let cursor = match request.from.as_deref() {
            None => None,
            // 显式 400（不降级成"第一页"）：静默返回错的一页比报错难查得多。
            Some(token) => Some(
                decode_thread_search_cursor(token).ok_or_else(|| ApiError::bad_request("Invalid pagination cursor"))?,
            ),
        };

        let mut rows = self
            .storage
            .search_threads(ThreadSearchParams {
                room_id: request.room_id,
                query: request.query,
                limit: Some(limit + 1),
                cursor,
            })
            .await
            .map_err(|e| {
                warn!(error = %e, "Failed to search threads");
                ApiError::internal_with_cause("Failed to search threads", e)
            })?;

        let has_more = rows.len() as i32 > limit;
        if has_more {
            rows.truncate(limit as usize);
        }

        // `next_batch` 取**本页最后一行**的排序键；没有下一页时必须是 `None`
        // （客户端以它的有无判定是否继续翻页）。
        let next_batch = if has_more {
            rows.last().map(|row| {
                encode_thread_search_cursor(&ThreadSearchCursor {
                    search_relevance: row.search_relevance,
                    sort_ts: row.sort_ts,
                    thread_id: row.thread_id.clone(),
                })
            })
        } else {
            None
        };

        let threads: Vec<ThreadSummary> = rows.into_iter().map(|row| row.split().0).collect();
        // 与同族 `list_threads` 口径一致：`total` 是**本页条数**，不是全量命中数
        // （全量计数要额外一次 `COUNT(*)`，本族端点都不做）。
        let total = threads.len() as i32;

        Ok(ThreadListResponse { threads, next_batch, total })
    }

    /// See [`freeze_thread`].
    pub async fn freeze_thread(&self, room_id: &str, thread_id: &str) -> Result<(), ApiError> {
        self.storage.freeze_thread(room_id, thread_id).await.map_err(|e| {
            warn!(error = %e, "Failed to freeze thread");
            ApiError::internal_with_cause("Failed to freeze thread", e)
        })
    }

    /// See [`unfreeze_thread`].
    pub async fn unfreeze_thread(&self, room_id: &str, thread_id: &str) -> Result<(), ApiError> {
        self.storage.unfreeze_thread(room_id, thread_id).await.map_err(|e| {
            warn!(error = %e, "Failed to unfreeze thread");
            ApiError::internal_with_cause("Failed to unfreeze thread", e)
        })
    }

    /// See [`redact_reply`].
    pub async fn redact_reply(&self, room_id: &str, event_id: &str, reason: Option<&str>) -> Result<(), ApiError> {
        self.storage.mark_reply_redacted(room_id, event_id, reason).await.map_err(|e| {
            warn!(error = %e, "Failed to redact reply");
            ApiError::internal_with_cause("Failed to redact reply", e)
        })
    }
}

#[cfg(test)]
mod tests;
