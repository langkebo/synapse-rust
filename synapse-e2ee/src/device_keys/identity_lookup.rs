//! Single-key identity lookups on [`DeviceKeyService`].

use super::models::DeviceKey;
use super::service::DeviceKeyService;
use synapse_common::ApiError;

impl DeviceKeyService {
    /// Look up a single stored device key (for example the `ed25519` identity
    /// key used to bind post-quantum hybrid uploads to an existing device).
    pub async fn get_device_key(
        &self,
        user_id: &str,
        device_id: &str,
        algorithm: &str,
    ) -> Result<Option<DeviceKey>, ApiError> {
        self.storage.get_device_key(user_id, device_id, algorithm).await
    }
}
