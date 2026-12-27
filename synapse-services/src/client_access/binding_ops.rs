//! Token 绑定清理操作：按用户/设备维度删除绑定并失效缓存。

use super::*;

impl ClientAccessService {
    async fn invalidate_binding_hashes(&self, hashes: Vec<String>) -> u64 {
        let keys: Vec<String> = hashes.iter().map(|hash| format!("{BINDING_CACHE_PREFIX}{hash}")).collect();
        self.cache.delete_batch(&keys).await;
        hashes.len() as u64
    }

    /// 清理某用户的全部 Token 绑定（logout_all / 账号注销），并立即失效对应绑定缓存。
    ///
    /// 仅删除该账号自身的绑定，不影响同设备上其他账号。
    pub async fn clear_user_bindings(&self, user_id: &str) -> Result<u64, ClientAccessError> {
        let hashes = self
            .storage
            .delete_bindings_for_user(user_id)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("clear user bindings failed: {e}")))?;
        Ok(self.invalidate_binding_hashes(hashes).await)
    }

    /// 清理某用户除指定设备外的全部绑定（改密但保留当前设备会话）。
    pub async fn clear_user_bindings_except_device(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> Result<u64, ClientAccessError> {
        let hashes = self
            .storage
            .delete_bindings_for_user_except_device(user_id, device_id)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("clear user bindings except device failed: {e}")))?;
        Ok(self.invalidate_binding_hashes(hashes).await)
    }

    /// 清理某用户在指定设备上的全部绑定（单设备登出、设备删除）。
    pub async fn clear_device_bindings(&self, user_id: &str, device_id: &str) -> Result<u64, ClientAccessError> {
        let hashes = self
            .storage
            .delete_bindings_for_device(user_id, device_id)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("clear device bindings failed: {e}")))?;
        Ok(self.invalidate_binding_hashes(hashes).await)
    }
}
