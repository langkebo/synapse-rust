//! E2EE 消息级 TTL 登记（Task 3）。
//!
//! 加密消息的服务端看不到正文，客户端在发送成功后再调用
//! `POST /_matrix/vendor/v1/rooms/{room_id}/burn/track` 把 `event_id` 与 TTL
//! 登记进来。服务端只用 `sender` 校验归属，不解析 `content`，因此对 E2EE 房间
//! 同样可用。

use serde::Deserialize;
use synapse_common::ApiError;

use super::*;

/// 客户端在 `track` 请求里上报的一条媒体引用。
#[derive(Debug, Clone, Deserialize)]
pub struct BurnMediaInput {
    /// `mxc://` 媒体地址。
    pub url: String,
    /// 缩略图地址（可选）。
    #[serde(default)]
    pub thumbnail_url: Option<String>,
}

impl BurnAfterReadService {
    /// 登记一条阅后即焚事件。
    ///
    /// 顺序：TTL 校验 → 1:1 私密好友准入 → 事件存在且作者是调用者 → 幂等写入。
    pub async fn track_burn(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        ttl_ms: i64,
        media: Vec<BurnMediaInput>,
    ) -> ApiResult<()> {
        validate_burn_after_ms(ttl_ms)?;
        self.ensure_burn_eligible(room_id, user_id).await?;

        let Some(reader) = self.event_reader.as_ref() else {
            tracing::warn!(room_id, event_id, "阅后即焚事件读取端口未接线，无法登记 track");
            return Err(ApiError::internal("Burn event reader is not wired"));
        };
        let event = reader
            .get_event(room_id, event_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Event not found".to_string()))?;
        let sender = event.get("sender").and_then(serde_json::Value::as_str).unwrap_or_default();
        if sender != user_id {
            return Err(ApiError::forbidden("burn_track_only_by_sender".to_string()));
        }

        // `register_burn_event` 本身是幂等的（保留首次 TTL），媒体写入同样去重。
        let existed = self
            .storage
            .get_burn_event(event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read burn event registry", e))?
            .is_some();
        self.storage
            .register_burn_event(event_id, room_id, sender, ttl_ms)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to register burn event", e))?;
        if !existed {
            for item in media {
                self.storage
                    .add_burn_media(event_id, &item.url, item.thumbnail_url.as_deref(), user_id)
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to register burn media", e))?;
            }
        }
        Ok(())
    }
}
