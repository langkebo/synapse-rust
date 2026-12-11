//! SEC-06 / MSC3916：房间媒体的成员校验数据来源。
//!
//! 媒体是否「属于房间」没有独立元数据（见 `synapse_storage::media::room_access`
//! 的模块文档），只能从事件内容反查。这里只负责取数，策略在
//! [`super::MediaDomainService::ensure_media_room_membership`] 里做判定。

use super::*;

impl MediaService {
    /// 查询媒体是否被房间引用，以及 `user_id` 是否为引用房间的 `join` 成员。
    ///
    /// 返回 `None` 表示该实例没有接入数据库（单元测试、未配置 pool 的部署），
    /// 调用方应跳过成员校验。
    pub async fn media_room_access(
        &self,
        server_name: &str,
        media_id: &str,
        user_id: Option<&str>,
    ) -> ApiResult<Option<MediaRoomAccess>> {
        let Some(storage) = self.room_access_storage.as_ref() else {
            return Ok(None);
        };
        storage
            .lookup(server_name, media_id, user_id)
            .await
            .map(Some)
            .map_err(|e| ApiError::internal_with_cause("Failed to check room media access", e))
    }
}
