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

use super::ports::{BurnEligibilitySource, BurnRoomFacts};
use super::ports::{BurnEventReader, BurnMediaDeleter, BurnRedactor, BurnStateEventPublisher};
use crate::event::CreateEventParams;
#[cfg(feature = "friends")]
use crate::friend_room_service::models::FriendRoomService;
#[cfg(feature = "friends")]
use crate::friend_room_service::FRIENDSHIP_PROOF_EVENT_TYPE;
use crate::media_service::MediaService;
use crate::room::RoomService;
use synapse_storage::admin_media::AdminMediaStorage;

/// 未启用 `friends` feature 时的准入端口（B3）。
///
/// 准入依赖好友关系，没有好友数据就无法判定「互为好友」。缺端口时必须
/// **fail-closed**：显式拒绝所有阅后即焚请求，而不是静默放行。
#[cfg(not(feature = "friends"))]
pub struct DenyAllEligibility;

#[cfg(not(feature = "friends"))]
#[async_trait]
impl BurnEligibilitySource for DenyAllEligibility {
    async fn gather(&self, _room_id: &str, _user_id: &str) -> ApiResult<BurnRoomFacts> {
        Err(ApiError::forbidden("burn_after_read_requires_friends_feature".to_string()))
    }
}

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

/// 生产版房间级焚毁开关状态事件发布适配器。
pub struct RoomStateEventPublisher {
    room_service: Arc<RoomService>,
}

impl RoomStateEventPublisher {
    /// 构造生产适配器。
    pub fn new(room_service: Arc<RoomService>) -> Self {
        Self { room_service }
    }
}

#[async_trait]
impl BurnStateEventPublisher for RoomStateEventPublisher {
    async fn publish_burn_state(
        &self,
        room_id: &str,
        user_id: &str,
        enabled: bool,
        burn_after_ms: i64,
    ) -> ApiResult<()> {
        let messaging = self.room_service.messaging();
        let params = CreateEventParams {
            event_id: synapse_common::generate_event_id(&messaging.server_name),
            room_id: room_id.to_string(),
            user_id: user_id.to_string(),
            event_type: "m.room.burn_after_read".to_string(),
            content: serde_json::json!({
                "enabled": enabled,
                "burn_after_ms": burn_after_ms
            }),
            state_key: Some(String::new()),
            origin_server_ts: synapse_common::current_timestamp_millis(),
            redacts: None,
        };
        messaging.create_event(params, None).await?;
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

/// 校验房间状态里是否存在**双向**好友证明（B18）。
///
/// 每条证明必须满足 `sender == state_key == 所属用户`、`content.peer`
/// 指向对方，且 `certified_at` 仍在 [`FRIENDSHIP_PROOF_MAX_AGE_MS`] 之内
/// （B20）。两份互相指向的**新鲜**证明才算通过。缺少 `sender == state_key`
/// 校验时，任意成员都能伪造「对方加了我」这一条；缺少有效期校验时，解除
/// 好友后残留的旧证明会永久放行。
#[cfg(feature = "friends")]
pub(crate) fn has_mutual_friendship_proofs(events: &[Value], user_id: &str, peer_user_id: &str, now_ms: i64) -> bool {
    if user_id == peer_user_id {
        return false;
    }
    let certified_by = |owner: &str, other: &str| {
        events.iter().any(|event| {
            event.get("state_key").and_then(Value::as_str) == Some(owner)
                && event.get("sender").and_then(Value::as_str) == Some(owner)
                && event.get("content").and_then(|content| content.get("peer")).and_then(Value::as_str) == Some(other)
                && crate::friend_room_service::is_fresh_friendship_proof(
                    event.get("content").and_then(|content| content.get("certified_at")).and_then(Value::as_i64),
                    now_ms,
                )
        })
    };
    certified_by(user_id, peer_user_id) && certified_by(peer_user_id, user_id)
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

        // B20：证明必须仍在有效期内；解除好友时写侧的撤销事件也会让
        // `peer` 不再匹配，从而让这里的双向证明判定失败。
        let has_mutual_proofs = match peer.as_deref() {
            Some(peer_id) => {
                let proof_events = self
                    .room_service
                    .messaging()
                    .get_state_events_by_type(room_id, FRIENDSHIP_PROOF_EVENT_TYPE)
                    .await?;
                has_mutual_friendship_proofs(
                    &proof_events,
                    user_id,
                    peer_id,
                    synapse_common::current_timestamp_millis(),
                )
            }
            None => false,
        };

        let is_mutual_friend = has_mutual_proofs
            || match peer.as_deref() {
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

    async fn is_joined(&self, room_id: &str, user_id: &str) -> ApiResult<bool> {
        let membership = self
            .room_service
            .membership()
            .get_room_membership(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read room membership", e))?;
        Ok(matches!(membership.as_deref(), Some("join")))
    }

    async fn is_mutual_friend(&self, a: &str, b: &str) -> ApiResult<bool> {
        self.friend_room_service
            .is_mutual_friend(a, b)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check mutual friendship", e))
    }
}

/// 生产版媒体清理端口：校验 MXC 归属后删除本地文件与元数据。
///
/// `MediaService` 自身不持有数据库连接池：上传者校验与元数据行清理都经
/// `AdminMediaStorage` 完成，适配器不再直接持有 `PgPool` 或内联 SQL（ARC-03）。
pub struct RoomMediaDeleter {
    media_service: Arc<MediaService>,
    media_storage: Arc<AdminMediaStorage>,
}

impl RoomMediaDeleter {
    /// 构造生产适配器。
    pub fn new(media_service: Arc<MediaService>, media_storage: Arc<AdminMediaStorage>) -> Self {
        Self { media_service, media_storage }
    }

    /// 解析 `mxc://server/media_id`；格式非法或指向远端服务器时返回 `None`。
    fn parse_local_mxc<'a>(&self, mxc_url: &'a str) -> Option<(&'a str, &'a str)> {
        let rest = mxc_url.strip_prefix("mxc://")?;
        let (server, media_id) = rest.split_once('/')?;
        if server != self.media_service.server_name() || media_id.is_empty() || media_id.contains('/') {
            return None;
        }
        Some((server, media_id))
    }

    async fn metadata_uploader(&self, media_id: &str) -> ApiResult<Option<String>> {
        let info = self.media_storage.get_media_info(media_id).await?;

        Ok(info.and_then(|info| info.uploader_user_id))
    }
}

#[async_trait]
impl BurnMediaDeleter for RoomMediaDeleter {
    async fn media_uploader(&self, mxc_url: &str) -> ApiResult<Option<String>> {
        let Some((_, media_id)) = self.parse_local_mxc(mxc_url) else {
            return Ok(None);
        };
        self.metadata_uploader(media_id).await
    }

    async fn delete_media_if_unreferenced(&self, mxc_url: &str, uploader: &str) -> ApiResult<bool> {
        let Some((server, media_id)) = self.parse_local_mxc(mxc_url) else {
            return Ok(false);
        };

        // 只允许上传者本人触发的删除，避免把别人的媒体一起带走。
        match self.metadata_uploader(media_id).await? {
            Some(owner) if owner == uploader => {}
            _ => return Ok(false),
        }

        match self.media_service.delete_media(server, media_id).await {
            Ok(()) => {}
            // 文件已不存在（例如上一轮删了一半）视为已删除，继续清理元数据。
            Err(e) if e.is_not_found() => return Ok(false),
            Err(e) => return Err(e),
        }

        self.media_storage.delete_media(media_id).await?;

        Ok(true)
    }
}
