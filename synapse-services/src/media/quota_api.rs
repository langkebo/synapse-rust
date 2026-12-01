//! `MediaDomainService` 的配额读取转发。
//!
//! 从 `mod.rs` 拆出（文件体量棘轮 `file_size` 要求）：这里只把
//! [`MediaQuotaService`](crate::media_quota_service::MediaQuotaService) 的只读查询
//! 原样转发给路由层，不持有状态、不做业务判断。

use serde_json::Value;
use synapse_common::ApiError;

use super::MediaDomainService;

impl MediaDomainService {
    /// See [`get_user_quota`].
    pub async fn get_user_quota(&self, user_id: &str) -> Result<crate::media_quota_service::UserQuotaInfo, ApiError> {
        self.media_quota_service.get_user_quota(user_id).await
    }

    /// 合成用户级与服务端级配额，返回真正会拦住上传的有效上限。
    ///
    /// See [`get_effective_quota`](crate::media_quota_service::MediaQuotaService::get_effective_quota).
    pub async fn get_effective_quota(
        &self,
        user_id: &str,
    ) -> Result<crate::media_quota_service::EffectiveQuotaInfo, ApiError> {
        self.media_quota_service.get_effective_quota(user_id).await
    }

    /// See [`get_usage_stats`].
    pub async fn get_usage_stats(&self, user_id: &str) -> Result<Value, ApiError> {
        self.media_quota_service.get_usage_stats(user_id).await
    }

    /// See [`get_user_alerts`].
    pub async fn get_user_alerts(
        &self,
        user_id: &str,
        unread_only: bool,
    ) -> Result<Vec<synapse_storage::media_quota::MediaQuotaAlert>, ApiError> {
        self.media_quota_service.get_user_alerts(user_id, unread_only).await
    }
}
