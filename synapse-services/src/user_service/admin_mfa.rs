//! SEC-02: 管理员 per-user TOTP 密钥与重放计数的服务层透传。

use super::UserService;
use synapse_common::ApiError;

impl UserService {
    /// See [`synapse_storage::user::UserStore::get_admin_totp_secret`].
    pub async fn get_admin_totp_secret(&self, user_id: &str) -> Result<Option<String>, ApiError> {
        self.user_storage.get_admin_totp_secret(user_id).await.map_err(Self::db_error)
    }

    /// See [`synapse_storage::user::UserStore::claim_admin_totp_step`].
    pub async fn claim_admin_totp_step(&self, user_id: &str, step: i64) -> Result<bool, ApiError> {
        self.user_storage.claim_admin_totp_step(user_id, step).await.map_err(Self::db_error)
    }
}
