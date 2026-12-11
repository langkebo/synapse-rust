//! Pusher 订阅的读写，以及安全审计留痕（OBS-01）。

use std::sync::Arc;

use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;
use synapse_storage::push::PushStoreApi;

use super::{ClientPushService, UpsertPusherRequest};

impl ClientPushService {
    /// See [`new`].
    pub fn new(push_storage: Arc<dyn PushStoreApi>) -> Self {
        Self { push_storage }
    }

    /// See [`get_pushers`].
    pub async fn get_pushers(&self, user_id: &str, device_id: Option<&str>) -> Result<Vec<Value>, ApiError> {
        let pushers = self
            .push_storage
            .get_pushers(user_id, device_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(pushers
            .into_iter()
            .map(|row| {
                let data = row.data.unwrap_or_else(|| json!({}));
                json!({
                    "pushkey": row.pushkey,
                    "kind": row.kind,
                    "app_id": row.app_id,
                    "app_display_name": row.app_display_name,
                    "device_display_name": row.device_display_name,
                    "profile_tag": row.profile_tag,
                    "lang": row.lang,
                    "data": data
                })
            })
            .collect())
    }

    /// See [`upsert_pusher`].
    pub async fn upsert_pusher(&self, request: UpsertPusherRequest) -> Result<i64, ApiError> {
        let now = current_timestamp_millis();
        self.push_storage
            .upsert_pusher(
                &request.user_id,
                &request.device_id,
                &request.pushkey,
                &request.kind,
                &request.app_id,
                &request.app_display_name,
                &request.device_display_name,
                &request.profile_tag,
                &request.lang,
                &request.data,
                now,
            )
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to save pusher", e))?;
        // OBS-01 (P1): Pusher 订阅是用户可控的安全敏感通道（攻击者可通过 pushkey
        // 关联获得推送送达能力）。成功路径必须留痕：包含 user_id、device_id、
        // kind、app_id，但**不**打印 pushkey/data（data 可能含 gateway URL 等配置）。
        ::tracing::info!(
            target: "security_audit",
            event = "pusher_upserted",
            user_id = %request.user_id,
            device_id = %request.device_id,
            kind = %request.kind,
            app_id = %request.app_id,
            "Pusher subscription upserted"
        );
        Ok(now)
    }

    /// See [`delete_pusher`].
    pub async fn delete_pusher(&self, user_id: &str, device_id: &str, pushkey: &str) -> Result<(), ApiError> {
        self.push_storage
            .delete_pusher(user_id, device_id, pushkey)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete pusher", e))?;
        // OBS-01 (P1): 删除 pusher 同样留痕。注意 pushkey 已通过路径参数获得，
        // 仅记录其存在与长度，不打印值（pushkey 可能是 APNs device token 等敏感字段）。
        ::tracing::info!(
            target: "security_audit",
            event = "pusher_deleted",
            user_id = %user_id,
            device_id = %device_id,
            pushkey_len = pushkey.len(),
            "Pusher subscription deleted"
        );
        Ok(())
    }
}
