//! Presence 订阅者查询（供长轮询唤醒复用）。

use super::PresenceService;
use synapse_common::error::{ApiError, ApiResult};

impl PresenceService {
    /// 查询订阅了指定用户在线状态的全部订阅者（本地长轮询唤醒与联邦广播共用）。
    #[tracing::instrument(skip(self))]
    pub async fn get_subscribers(&self, target_id: &str) -> ApiResult<Vec<String>> {
        self.storage
            .get_subscribers(target_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get presence subscribers", e))
    }
}
