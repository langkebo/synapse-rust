//! Federation assembly — key rotation, federation client.

use std::sync::Arc;

use synapse_common::config::Config;
use synapse_e2ee::key_rotation::KeyRotationStorage;
use synapse_federation::client_api::FederationClientApi;
use synapse_federation::{FederationClient, KeyRotationManager, PgDeadLetterQueue};

/// The `FederationServices` struct.
#[derive(Clone)]
pub struct FederationServices {
    /// The `key_rotation_manager` field.
    pub key_rotation_manager: KeyRotationManager,
    /// The `key_rotation_service` field.
    pub key_rotation_service: Arc<crate::federation_key_rotation_service::FederationKeyRotationService>,
    /// The `federation_client` field.
    pub federation_client: Arc<dyn FederationClientApi>,
}

impl FederationServices {
    /// 装配联邦服务。返回 `Err` 表示配置自相矛盾（例如 `federation.signing_key`
    /// 与 `server.signing_key_path` 指向不同的密钥），调用方应让启动失败。
    pub fn new(pool: &Arc<sqlx::PgPool>, config: &Config) -> Result<Self, String> {
        let server_name = if config.federation.server_name.is_empty() {
            config.server.name.clone()
        } else {
            config.federation.server_name.clone()
        };

        let mut key_rotation_manager = KeyRotationManager::with_key_path_and_master_key(
            pool,
            &server_name,
            config.server.signing_key_path.clone(),
            config.federation.signing_key_master_key.as_ref().map(|k| k.as_bytes().to_vec()),
        )
        .with_allow_plaintext_signing_keys(config.federation.allow_plaintext_signing_keys);

        // `federation.signing_key` 是签名的唯一入口：交给密钥管理器后，出站 PDU 与
        // `/_matrix/key/v2/server` 用的是同一把密钥，而不是表里遗留的另一把。
        if let Some(signing_key) = config.federation.signing_key.as_ref().filter(|k| !k.trim().is_empty()) {
            key_rotation_manager =
                key_rotation_manager.with_static_signing_key(config.federation.key_id.clone(), signing_key.clone());
        }
        key_rotation_manager.validate_static_signing_key()?;

        let key_rotation_service = Arc::new(crate::federation_key_rotation_service::FederationKeyRotationService::new(
            Arc::new(key_rotation_manager.clone()),
            Arc::new(KeyRotationStorage::new(pool.clone())),
        ));

        // FED-07: Wire the dead letter queue into the federation client so
        // that failed transactions are persisted for audit and manual retry.
        let dlq = Arc::new(PgDeadLetterQueue::new(pool.clone()));
        let federation_client =
            Arc::new(FederationClient::new(server_name, Arc::new(key_rotation_manager.clone())).with_dlq(dlq));

        Ok(Self { key_rotation_manager, key_rotation_service, federation_client })
    }
}
