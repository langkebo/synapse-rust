//! 线程路由的响应 DTO（从 `thread.rs` 拆出，见 CQ-04 文件体积棘轮）。
//!
//! 这些结构体就是对外 JSON 契约本身；改动形状前请先对照
//! `docs/synapse-rust/ROUTE_CONTRACT.md` 与 SDK 侧的解析代码。

use serde::Serialize;

#[derive(Debug, Serialize)]
pub(super) struct ThreadResponse {
    thread_id: Option<String>,
    root_event_id: String,
    room_id: String,
    sender: String,
    reply_count: i64,
    last_reply_event_id: Option<String>,
    last_reply_sender: Option<String>,
    last_reply_ts: Option<i64>,
    participants: Option<serde_json::Value>,
    is_fetched: bool,
    created_ts: i64,
}

impl From<synapse_services::thread_service::ThreadRoot> for ThreadResponse {
    fn from(root: synapse_services::thread_service::ThreadRoot) -> Self {
        Self {
            thread_id: root.thread_id,
            root_event_id: root.root_event_id,
            room_id: root.room_id,
            sender: root.sender,
            reply_count: root.reply_count.unwrap_or(0),
            last_reply_event_id: root.last_reply_event_id,
            last_reply_sender: root.last_reply_sender,
            last_reply_ts: root.last_reply_ts,
            participants: root.participants,
            is_fetched: root.is_fetched,
            created_ts: root.created_ts,
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct ReplyResponse {
    event_id: String,
    thread_id: String,
    room_id: String,
    sender: String,
    content: serde_json::Value,
    origin_server_ts: i64,
    in_reply_to_event_id: Option<String>,
    is_edited: bool,
    is_redacted: bool,
}

impl From<synapse_services::thread_service::ThreadReply> for ReplyResponse {
    fn from(reply: synapse_services::thread_service::ThreadReply) -> Self {
        Self {
            event_id: reply.event_id,
            thread_id: reply.thread_id,
            room_id: reply.room_id,
            sender: reply.sender,
            content: reply.content,
            origin_server_ts: reply.origin_server_ts,
            in_reply_to_event_id: reply.in_reply_to_event_id,
            is_edited: reply.is_edited,
            is_redacted: reply.is_redacted,
        }
    }
}

/// 线程内回复列表响应：**不再**返回裸数组。
///
/// 与 `ThreadListResponse` 同形（列表 + `next_batch` 游标）；SDK 按
/// `{replies, next_batch?}` 解析，裸数组会让 `.replies` 恒为 `undefined`
/// （ROUTE_CONTRACT 附录 B R-01）。
#[derive(Debug, Serialize)]
pub(super) struct ThreadRepliesResponse {
    pub(super) replies: Vec<ReplyResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) next_batch: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回复列表必须是 `{replies: [...], next_batch?}`，而不是裸数组（附录 B R-01）。
    #[test]
    fn test_thread_replies_response_shape() {
        let without_cursor = ThreadRepliesResponse { replies: vec![], next_batch: None };
        let value = serde_json::to_value(without_cursor).expect("serialize replies page");
        assert_eq!(value, serde_json::json!({ "replies": [] }));

        let with_cursor = ThreadRepliesResponse { replies: vec![], next_batch: Some("$event".to_string()) };
        let value = serde_json::to_value(with_cursor).expect("serialize replies page");
        assert_eq!(value, serde_json::json!({ "replies": [], "next_batch": "$event" }));
    }
}
