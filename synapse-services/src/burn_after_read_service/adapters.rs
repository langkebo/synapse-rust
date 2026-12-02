//! Production adapters for the burn-after-read ports.
//!
//! The burn service only knows the narrow traits in [`super::ports`]; this
//! module is the single place that translates `RoomService` /
//! `FriendRoomService` facts into them. Keeping the translation here means the
//! admission rule stays a pure function that unit tests can exercise without a
//! database or a live room.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use synapse_common::{ApiError, ApiResult};

#[cfg(feature = "friends")]
use super::ports::{BurnEligibilitySource, BurnRoomFacts};
use super::ports::{BurnEventReader, BurnRedactor};
use crate::event::CreateEventParams;
#[cfg(feature = "friends")]
use crate::friend_room_service::models::FriendRoomService;
use crate::room::RoomService;

/// `com.hula.privacy` 状态事件类型，必须与写侧
/// `synapse-web/src/routes/room.rs` 使用同一个字符串。
#[cfg(feature = "friends")]
const PRIVACY_EVENT_TYPE: &str = "com.hula.privacy";

/// 生产版事件读取端口：用于 `track` 校验事件作者。
pub struct RoomEventReader {
    room_service: Arc<RoomService>,
}

impl RoomEventReader {
    /// 构造生产适配器。
    pub fn new(room_service: Arc<RoomService>) -> Self {
        Self { room_service }
    }
}

#[async_trait]
impl BurnEventReader for RoomEventReader {
    async fn get_event(&self, room_id: &str, event_id: &str) -> ApiResult<Option<Value>> {
        // `MessagingService::get_event` 已经校验事件属于该房间，缺失时返回 404。
        let event = self.room_service.messaging().get_event(room_id, event_id).await?;
        Ok(Some(event))
    }
}

/// 生产版 redaction 端口：以事件原作者身份写入并广播 `m.room.redaction`。
pub struct RoomRedactor {
    room_service: Arc<RoomService>,
}

impl RoomRedactor {
    /// 构造生产适配器。
    pub fn new(room_service: Arc<RoomService>) -> Self {
        Self { room_service }
    }
}

#[async_trait]
impl BurnRedactor for RoomRedactor {
    async fn redact_as_author(&self, room_id: &str, event_id: &str, author_user_id: &str) -> ApiResult<()> {
        let messaging = self.room_service.messaging();

        // 1. 读事件并核对作者：绝不替别人撤回消息。`get_event` 同时保证事件
        //    确实属于该房间，跨房 event_id 直接 404。
        let target = messaging.get_event(room_id, event_id).await?;
        if target.get("sender").and_then(Value::as_str) != Some(author_user_id) {
            return Err(ApiError::forbidden("burn_redaction_author_mismatch"));
        }
        if target.get("redacted_by").and_then(Value::as_str).is_some() {
            // 已撤回则视为幂等成功，不再写第二个 redaction 事件。
            return Ok(());
        }

        // 2. 以作者身份创建 `m.room.redaction`。`create_event` 会做
        //    `normalize_redaction_placement`（v11+ 写 content，旧版本写顶层）
        //    并发完成签名与广播。
        let params = CreateEventParams {
            event_id: synapse_common::generate_event_id(&messaging.server_name),
            room_id: room_id.to_string(),
            user_id: author_user_id.to_string(),
            event_type: "m.room.redaction".to_string(),
            content: serde_json::json!({ "redacts": event_id, "reason": "burn_after_read" }),
            state_key: None,
            origin_server_ts: synapse_common::current_timestamp_millis(),
            redacts: Some(event_id.to_string()),
        };
        let redaction = messaging.create_event(params, None).await?;

        // 3. 真正把目标事件内容替换为 redacted 版本（create_event 本身只写
        //    redaction 事件，不修改被撤回事件的 content）。
        messaging.redact_event_content(event_id, room_id, Some(&redaction.event_id)).await?;
        Ok(())
    }
}

/// 生产版准入事实来源：房间元数据 + 成员 + 隐私状态 + 双向好友 + 加密标记。
#[cfg(feature = "friends")]
pub struct RoomEligibilitySource {
    room_service: Arc<RoomService>,
    friend_room_service: Arc<FriendRoomService>,
}

#[cfg(feature = "friends")]
impl RoomEligibilitySource {
    /// 构造生产适配器。
    pub fn new(room_service: Arc<RoomService>, friend_room_service: Arc<FriendRoomService>) -> Self {
        Self { room_service, friend_room_service }
    }
}

#[cfg(feature = "friends")]
#[async_trait]
impl BurnEligibilitySource for RoomEligibilitySource {
    async fn gather(&self, room_id: &str, user_id: &str) -> ApiResult<BurnRoomFacts> {
        let summary = self
            .room_service
            .room_summary_service()
            .get_summary(room_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Room not found"))?;

        let members = self.room_service.membership().get_room_members_by_membership(room_id, "join").await?;
        let joined_member_count = members.len() as i64;

        // 请求者必须自己在房间里，否则「唯一的另一个成员」不成立：
        // 一个未加入的人不能靠猜 room_id 开启焚毁。
        let peer = if joined_member_count == 2 && members.iter().any(|m| m.user_id == user_id) {
            members.iter().find(|m| m.user_id != user_id).map(|m| m.user_id.clone())
        } else {
            None
        };

        let privacy_events =
            self.room_service.messaging().get_state_events_by_type(room_id, PRIVACY_EVENT_TYPE).await?;
        let is_private = privacy_events
            .iter()
            .find(|event| event.get("state_key").and_then(Value::as_str).unwrap_or_default().is_empty())
            .and_then(|event| event.get("content"))
            .and_then(|content| content.get("is_private"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let is_mutual_friend = match peer.as_deref() {
            Some(peer_id) => self
                .friend_room_service
                .is_mutual_friend(user_id, peer_id)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to check mutual friendship", e))?,
            None => false,
        };

        Ok(BurnRoomFacts {
            is_direct: summary.is_direct,
            joined_member_count,
            is_private,
            peer,
            is_mutual_friend,
            is_encrypted: summary.is_encrypted,
        })
    }
}
