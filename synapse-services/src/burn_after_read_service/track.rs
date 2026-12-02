//! E2EE 消息级 TTL 登记（Task 3）。
//!
//! 加密消息的服务端看不到正文，客户端在发送成功后再调用
//! `POST /_matrix/vendor/v1/rooms/{room_id}/burn/track` 把 `event_id` 与 TTL
//! 登记进来。服务端只用 `sender` 校验归属，不解析 `content`，因此对 E2EE 房间
//! 同样可用。

use serde::Deserialize;
use synapse_common::ApiError;

use super::ports::BurnMediaDeleter;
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
            self.register_media_for_event(user_id, event_id, media).await?;
        }
        Ok(())
    }

    /// 登记客户端上报的媒体引用。
    ///
    /// 只接受本服务器、且 `uploader_user_id` 等于调用者的 `mxc://` 地址：
    /// 否则客户端可以把别人的媒体挂到自己的焚毁事件上，借焚毁流程删掉它。
    /// 非法条目跳过并告警，不让一条坏数据拒绝整次登记。
    async fn register_media_for_event(
        &self,
        user_id: &str,
        event_id: &str,
        media: Vec<BurnMediaInput>,
    ) -> ApiResult<()> {
        let Some(deleter) = self.media_deleter.as_ref() else {
            // 单测/未接线环境：保持旧行为，仅登记不校验。
            tracing::warn!(event_id, "媒体清理端口未接线，跳过媒体归属校验");
            for item in media {
                self.storage
                    .add_burn_media(event_id, &item.url, item.thumbnail_url.as_deref(), user_id)
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to register burn media", e))?;
            }
            return Ok(());
        };

        for item in media {
            if !is_media_owned_by(deleter.as_ref(), user_id, event_id, &item.url, "media").await {
                continue;
            }

            // B6：缩略图同样是媒体引用，必须做与主媒体相同的归属校验；不合法时
            // 只丢弃缩略图，不连带拒绝整条主媒体（否则一条坏缩略图会让消息无法登记）。
            let thumbnail = match item.thumbnail_url.as_deref() {
                Some(url) if is_media_owned_by(deleter.as_ref(), user_id, event_id, url, "thumbnail").await => {
                    Some(url.to_owned())
                }
                Some(_) => None,
                None => None,
            };

            self.storage
                .add_burn_media(event_id, &item.url, thumbnail.as_deref(), user_id)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to register burn media", e))?;
        }

        Ok(())
    }
}

/// 校验 `url` 是本服务器、且上传者就是调用者的 `mxc://` 地址。
///
/// 否则客户端可以把别人的媒体挂到自己的焚毁事件上，借焚毁流程删掉它。
async fn is_media_owned_by(
    deleter: &dyn BurnMediaDeleter,
    user_id: &str,
    event_id: &str,
    url: &str,
    kind: &str,
) -> bool {
    if !url.starts_with("mxc://") {
        tracing::warn!(event_id, url = %url, kind, "跳过非 mxc:// 的焚毁媒体地址");
        return false;
    }

    match deleter.media_uploader(url).await {
        Ok(Some(uploader)) if uploader == user_id => true,
        Ok(Some(uploader)) => {
            tracing::warn!(event_id, url = %url, kind, uploader = %uploader, "跳过非本人上传的焚毁媒体");
            false
        }
        Ok(None) => {
            tracing::warn!(event_id, url = %url, kind, "跳过无法确认归属的焚毁媒体");
            false
        }
        Err(e) => {
            tracing::warn!(error = %e, event_id, url = %url, kind, "查询焚毁媒体归属失败，跳过");
            false
        }
    }
}
