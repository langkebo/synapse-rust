use std::sync::Arc;
use synapse_common::ApiError;
use synapse_storage::media_quota::*;
use tracing::{info, instrument};

/// The `MediaQuotaService` struct.
pub struct MediaQuotaService {
    storage: Arc<synapse_storage::media_quota::MediaQuotaStorage>,
}

impl MediaQuotaService {
    /// See [`new`].
    pub fn new(storage: Arc<synapse_storage::media_quota::MediaQuotaStorage>) -> Self {
        Self { storage }
    }

    /// See [`check_upload_quota`].
    #[instrument(skip(self))]
    pub async fn check_upload_quota(&self, user_id: &str, file_size: i64) -> Result<QuotaCheckResult, ApiError> {
        self.check_upload_quota_with_reserved(user_id, file_size, 0).await
    }

    /// Same check as [`check_upload_quota`], but also accounts for `reserved_bytes`
    /// already held by in-flight uploads.
    ///
    /// The per-file cap still applies to `file_size` alone — a reservation must
    /// not make a legitimate file look too large.
    #[instrument(skip(self))]
    pub async fn check_upload_quota_with_reserved(
        &self,
        user_id: &str,
        file_size: i64,
        reserved_bytes: i64,
    ) -> Result<QuotaCheckResult, ApiError> {
        info!(user_id = %user_id, file_size, reserved_bytes, "Checking upload quota");

        let server_quota = self.storage.get_server_quota().await?;

        if let Some(max_file_size) = server_quota.max_file_size_bytes {
            if file_size > max_file_size {
                return Ok(QuotaCheckResult {
                    is_allowed: false,
                    reason: Some(format!("File size {file_size} exceeds maximum allowed size {max_file_size}")),
                    current_usage: 0,
                    quota_limit: max_file_size,
                    usage_percent: 0.0,
                    rejection: Some(QuotaRejection::FileTooLarge),
                });
            }
        }

        if let Some(max_storage) = server_quota.max_storage_bytes {
            if max_storage > 0 {
                let new_total = server_quota.current_storage_bytes + reserved_bytes + file_size;
                if new_total > max_storage {
                    return Ok(QuotaCheckResult {
                        is_allowed: false,
                        reason: Some("Server storage quota exceeded".to_string()),
                        current_usage: server_quota.current_storage_bytes,
                        quota_limit: max_storage,
                        usage_percent: (server_quota.current_storage_bytes as f64 / max_storage as f64) * 100.0,
                        rejection: Some(QuotaRejection::StorageExceeded),
                    });
                }
            }
        }

        let result = self.storage.check_quota(user_id, file_size + reserved_bytes).await?;

        if result.usage_percent >= 80.0 && result.usage_percent < 100.0 {
            drop(
                self.storage
                    .create_alert(
                        user_id,
                        "warning",
                        80,
                        result.current_usage,
                        result.quota_limit,
                        Some("You are approaching your storage quota limit"),
                    )
                    .await,
            );
        }

        Ok(result)
    }

    /// See [`record_upload`].
    #[instrument(skip(self))]
    pub async fn record_upload(
        &self,
        user_id: &str,
        media_id: &str,
        file_size: i64,
        mime_type: Option<&str>,
    ) -> Result<(), ApiError> {
        info!(
            user_id = %user_id,
            media_id = %media_id,
            file_size,
            mime_type = ?mime_type,
            "Recording media upload"
        );

        self.storage
            .update_usage(UpdateUsageRequest {
                user_id: user_id.to_string(),
                media_id: media_id.to_string(),
                file_size_bytes: file_size,
                mime_type: mime_type.map(|s| s.to_string()),
                operation: "upload".to_string(),
            })
            .await
    }

    /// See [`record_delete`].
    #[instrument(skip(self))]
    pub async fn record_delete(&self, user_id: &str, media_id: &str, file_size: i64) -> Result<(), ApiError> {
        info!(user_id = %user_id, media_id = %media_id, file_size, "Recording media delete");

        self.storage
            .update_usage(UpdateUsageRequest {
                user_id: user_id.to_string(),
                media_id: media_id.to_string(),
                file_size_bytes: file_size,
                mime_type: None,
                operation: "delete".to_string(),
            })
            .await
    }

    /// See [`get_user_quota`].
    #[instrument(skip(self))]
    pub async fn get_user_quota(&self, user_id: &str) -> Result<UserQuotaInfo, ApiError> {
        let user_quota = self.storage.get_or_create_user_quota(user_id).await?;
        let config = if let Some(config_id) = user_quota.quota_config_id {
            self.storage.get_config(config_id).await?
        } else {
            self.storage.get_default_config().await?
        };

        let max_storage =
            user_quota.custom_max_storage_bytes.or(config.as_ref().map(|c| c.max_storage_bytes)).unwrap_or(0);

        let max_file_size =
            user_quota.custom_max_file_size_bytes.or(config.as_ref().map(|c| c.max_file_size_bytes)).unwrap_or(0);

        let max_files = user_quota.custom_max_files_count.or(config.as_ref().map(|c| c.max_files_count)).unwrap_or(0);

        let usage_percent =
            if max_storage > 0 { (user_quota.current_storage_bytes as f64 / max_storage as f64) * 100.0 } else { 0.0 };

        Ok(UserQuotaInfo {
            current_storage_bytes: user_quota.current_storage_bytes,
            current_files_count: user_quota.current_files_count,
            max_storage_bytes: max_storage,
            max_file_size_bytes: max_file_size,
            max_files_count: max_files,
            usage_percent,
        })
    }

    /// See [`get_server_quota`].
    #[instrument(skip(self))]
    pub async fn get_server_quota(&self) -> Result<ServerMediaQuota, ApiError> {
        self.storage.get_server_quota().await
    }

    /// See [`get_user_quota`] and `get_server_quota` combined.
    ///
    /// `/quota/check` 与 `/quota/stats` 必须反映**真正会拦住上传的那条上限**：
    /// 上传时 `check_upload_quota` 先校验 `server_media_quota`（全站 + 单文件），
    /// 再校验用户配额。若对外只报用户配额，用户配额为 0（不限）而服务端有上限时，
    /// 前端会显示"不限"，上传却会被服务端拒掉，且拿不到任何提前提示。
    #[instrument(skip(self))]
    pub async fn get_effective_quota(&self, user_id: &str) -> Result<EffectiveQuotaInfo, ApiError> {
        let user = self.get_user_quota(user_id).await?;
        let server = self.storage.get_server_quota().await?;
        Ok(EffectiveQuotaInfo::combine(&user, &server))
    }

    /// See [`get_user_alerts`].
    #[instrument(skip(self))]
    pub async fn get_user_alerts(&self, user_id: &str, unread_only: bool) -> Result<Vec<MediaQuotaAlert>, ApiError> {
        self.storage.get_user_alerts(user_id, unread_only).await
    }

    /// See [`get_usage_stats`].
    #[instrument(skip(self))]
    pub async fn get_usage_stats(&self, user_id: &str) -> Result<serde_json::Value, ApiError> {
        self.storage.get_usage_stats(user_id).await
    }
}

/// The `UserQuotaInfo` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserQuotaInfo {
    /// The `current_storage_bytes` field.
    pub current_storage_bytes: i64,
    /// The `current_files_count` field.
    pub current_files_count: i32,
    /// The `max_storage_bytes` field.
    pub max_storage_bytes: i64,
    /// The `max_file_size_bytes` field.
    pub max_file_size_bytes: i64,
    /// The `max_files_count` field.
    pub max_files_count: i32,
    /// The `usage_percent` field.
    pub usage_percent: f64,
}

/// 用户配额与服务端全站配额合并后的有效配额。
///
/// 语义：
/// - `limit == 0`（且 `limit_source == "none"`）表示**真正不限**；`remaining` 由调用方
///   序列化为 `null`，客户端应读显式的 `unlimited` 而不是把 0 当"不可用"；
/// - `limit_source` 说明是哪条上限在生效：`"user"` / `"server"` / `"none"`；
/// - `used` 是**与生效上限同维度**的用量：服务端上限生效时是全站用量，否则是用户用量；
/// - `max_file_size == 0` 表示单文件不限。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectiveQuotaInfo {
    /// The `limit` field.
    pub limit: i64,
    /// The `used` field.
    pub used: i64,
    /// The `limit_source` field.
    pub limit_source: &'static str,
    /// The `max_file_size` field.
    pub max_file_size: i64,
    /// The `user_limit` field.
    pub user_limit: i64,
    /// The `user_used` field.
    pub user_used: i64,
    /// The `user_files_count` field.
    pub user_files_count: i32,
    /// The `user_max_file_size` field.
    pub user_max_file_size: i64,
    /// The `server_limit` field.
    pub server_limit: i64,
    /// The `server_used` field.
    pub server_used: i64,
    /// The `server_max_file_size` field.
    pub server_max_file_size: i64,
}

impl EffectiveQuotaInfo {
    /// Combine the user allowance with the server-wide cap.
    ///
    /// 0 在两个层面都表示"不限"（`repository::check_quota` 与
    /// `check_upload_quota` 都跳过 0），因此取"已配置且最小的"那条。
    pub fn combine(user: &UserQuotaInfo, server: &ServerMediaQuota) -> Self {
        let user_limit = (user.max_storage_bytes > 0).then_some(user.max_storage_bytes);
        let server_limit = server.max_storage_bytes.filter(|v| *v > 0);

        let (limit, used, limit_source) = match (user_limit, server_limit) {
            (Some(u), Some(s)) if s < u => (s, server.current_storage_bytes, "server"),
            (Some(u), _) => (u, user.current_storage_bytes, "user"),
            (None, Some(s)) => (s, server.current_storage_bytes, "server"),
            (None, None) => (0, user.current_storage_bytes, "none"),
        };

        let server_file_size = server.max_file_size_bytes.unwrap_or(0);
        let max_file_size = match (user.max_file_size_bytes > 0, server_file_size > 0) {
            (true, true) => user.max_file_size_bytes.min(server_file_size),
            (true, false) => user.max_file_size_bytes,
            (false, true) => server_file_size,
            (false, false) => 0,
        };

        Self {
            limit,
            used,
            limit_source,
            max_file_size,
            user_limit: user.max_storage_bytes,
            user_used: user.current_storage_bytes,
            user_files_count: user.current_files_count,
            user_max_file_size: user.max_file_size_bytes,
            server_limit: server.max_storage_bytes.unwrap_or(0),
            server_used: server.current_storage_bytes,
            server_max_file_size: server_file_size,
        }
    }
}

use serde::{Deserialize, Serialize};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_user_quota_info() {
        let info = UserQuotaInfo {
            current_storage_bytes: 1000,
            current_files_count: 10,
            max_storage_bytes: 10000,
            max_file_size_bytes: 1000,
            max_files_count: 100,
            usage_percent: 10.0,
        };

        assert_eq!(info.current_storage_bytes, 1000);
        assert_eq!(info.usage_percent, 10.0);
    }

    #[test]
    fn test_user_quota_info_usage_percent() {
        let info = UserQuotaInfo {
            current_storage_bytes: 5000,
            current_files_count: 50,
            max_storage_bytes: 10000,
            max_file_size_bytes: 1000,
            max_files_count: 100,
            usage_percent: 50.0,
        };

        assert_eq!(info.usage_percent, 50.0);
    }

    #[test]
    fn test_user_quota_info_full() {
        let info = UserQuotaInfo {
            current_storage_bytes: 10000,
            current_files_count: 100,
            max_storage_bytes: 10000,
            max_file_size_bytes: 1000,
            max_files_count: 100,
            usage_percent: 100.0,
        };

        assert_eq!(info.usage_percent, 100.0);
    }

    #[test]
    fn test_user_quota_info_zero_limit() {
        let info = UserQuotaInfo {
            current_storage_bytes: 100,
            current_files_count: 5,
            max_storage_bytes: 0,
            max_file_size_bytes: 0,
            max_files_count: 0,
            usage_percent: 0.0,
        };

        assert_eq!(info.usage_percent, 0.0);
    }

    #[test]
    fn test_user_quota_info_serialization() {
        let info = UserQuotaInfo {
            current_storage_bytes: 1000,
            current_files_count: 10,
            max_storage_bytes: 10000,
            max_file_size_bytes: 1000,
            max_files_count: 100,
            usage_percent: 10.0,
        };

        let json = serde_json::to_string(&info).expect("Failed to serialize UserQuotaInfo");
        let parsed: UserQuotaInfo = serde_json::from_str(&json).expect("Failed to deserialize UserQuotaInfo");

        assert_eq!(parsed.current_storage_bytes, info.current_storage_bytes);
        assert_eq!(parsed.usage_percent, info.usage_percent);
    }

    fn user(used: i64, limit: i64, file: i64) -> UserQuotaInfo {
        UserQuotaInfo {
            current_storage_bytes: used,
            current_files_count: 1,
            max_storage_bytes: limit,
            max_file_size_bytes: file,
            max_files_count: 0,
            usage_percent: 0.0,
        }
    }

    fn server(used: i64, limit: Option<i64>, file: Option<i64>) -> ServerMediaQuota {
        ServerMediaQuota {
            id: 1,
            max_storage_bytes: limit,
            max_file_size_bytes: file,
            max_files_count: None,
            current_storage_bytes: used,
            current_files_count: 0,
            alert_threshold_percent: 80,
            updated_ts: 0,
        }
    }

    #[test]
    fn effective_quota_reports_unlimited_only_when_neither_side_caps() {
        let info = EffectiveQuotaInfo::combine(&user(100, 0, 0), &server(0, None, None));
        assert_eq!(info.limit, 0);
        assert_eq!(info.limit_source, "none");
        assert_eq!(info.max_file_size, 0);
        assert_eq!(info.used, 100);
    }

    #[test]
    fn effective_quota_user_limit_binds_when_tighter() {
        let info = EffectiveQuotaInfo::combine(&user(100, 1_000, 50), &server(700, Some(10_000), Some(500)));
        assert_eq!(info.limit, 1_000);
        assert_eq!(info.limit_source, "user");
        // used 取与生效上限同维度的用户用量，而不是服务端全站用量
        assert_eq!(info.used, 100);
        assert_eq!(info.max_file_size, 50);
    }

    #[test]
    fn effective_quota_server_limit_binds_when_tighter() {
        let info = EffectiveQuotaInfo::combine(&user(100, 1_000_000, 0), &server(9_000, Some(10_000), Some(600)));
        assert_eq!(info.limit, 10_000);
        assert_eq!(info.limit_source, "server");
        assert_eq!(info.used, 9_000);
        assert_eq!(info.max_file_size, 600);
    }

    #[test]
    fn effective_quota_server_caps_when_user_is_unlimited() {
        let info = EffectiveQuotaInfo::combine(&user(100, 0, 0), &server(7_000, Some(8_192), None));
        assert_eq!(info.limit, 8_192);
        assert_eq!(info.limit_source, "server");
        assert_eq!(info.user_limit, 0);
        assert_eq!(info.server_limit, 8_192);
    }

    #[test]
    fn effective_quota_treats_zero_server_limit_as_unlimited() {
        let info = EffectiveQuotaInfo::combine(&user(0, 0, 0), &server(0, Some(0), Some(0)));
        assert_eq!(info.limit, 0);
        assert_eq!(info.limit_source, "none");
        assert_eq!(info.max_file_size, 0);
    }
}
