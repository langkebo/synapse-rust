//! `FederationContext` — the `FromRef` view of [`AppState`] used by the
//! inbound federation router (signing checks, EDU dispatch, media relay).

use super::*;

// ── FederationContext ─────────────────────────────────────────────────────

/// The `FederationContext` struct.
#[derive(Clone)]
pub struct FederationContext {
    /// The `validator` field.
    pub validator: Arc<synapse_common::validation::Validator>,
    /// The `token_auth` field.
    pub token_auth: Arc<dyn synapse_services::auth::TokenAuth>,
    /// The `credential_auth` field.
    pub credential_auth: Arc<dyn synapse_services::auth::CredentialAuth>,
    /// The `room_auth` field.
    pub room_auth: Arc<dyn synapse_services::auth::RoomAuth>,
    /// The `user_service` field.
    pub user_service: Arc<synapse_services::account::UserService>,
    /// The `config` field.
    pub config: Arc<synapse_common::config::Config>,
    /// The `server_name` field.
    pub server_name: String,
    /// The `cache` field.
    pub cache: Arc<CacheManager>,
    /// The `metrics` field.
    pub metrics: Arc<synapse_common::metrics::MetricsCollector>,
    /// The `room_service` field.
    pub room_service: Arc<synapse_services::room::RoomService>,
    /// The `space_service` field.
    pub space_service: Arc<synapse_services::room::space::SpaceService>,
    /// The `registration_service` field.
    pub registration_service: Arc<synapse_services::registration_service::RegistrationService>,
    /// The `account_identity_service` field.
    pub account_identity_service: Arc<synapse_services::account_identity_service::AccountIdentityService>,
    /// The `account_device_list_service` field.
    pub account_device_list_service: Arc<synapse_services::account_device_list_service::AccountDeviceListService>,
    /// The `key_rotation_manager` field.
    pub key_rotation_manager: synapse_federation::KeyRotationManager,
    /// The `federation_client` field.
    pub federation_client: Arc<dyn synapse_federation::client_api::FederationClientApi>,
    /// The `admin_audit_service` field.
    pub admin_audit_service: Option<Arc<synapse_services::admin::AdminAuditService>>,
    /// The `worker_manager` field.
    pub worker_manager: Arc<synapse_services::worker::WorkerManager>,
    /// The `media_service` field.
    pub media_service: synapse_services::media_service::MediaService,
    /// BE-16: 联邦媒体下载复用统一的流式接口。
    pub media_domain_service: Arc<synapse_services::media::MediaDomainService>,
    /// The `account_data_service` field.
    pub account_data_service: Arc<synapse_services::account_data_service::AccountDataService>,
    /// The `federation_signature_cache` field.
    pub federation_signature_cache: Arc<FederationSignatureCache>,
    /// S1 修复：联邦重放保护缓存。
    pub replay_protection_cache: Arc<synapse_common::security::ReplayProtectionCache>,
    /// The `federation_key_fetch_general_semaphore` field.
    pub federation_key_fetch_general_semaphore: Arc<Semaphore>,
    /// The `federation_key_fetch_priority_semaphore` field.
    pub federation_key_fetch_priority_semaphore: Arc<Semaphore>,
    /// The `admin_federation_service` field.
    pub admin_federation_service: Arc<synapse_services::admin_federation_service::AdminFederationService>,
    /// The `device_keys_service` field.
    pub device_keys_service: synapse_e2ee::device_keys::DeviceKeyService,
    /// The `cross_signing_service` field.
    pub cross_signing_service: synapse_e2ee::cross_signing::CrossSigningService,
    /// The `to_device_service` field.
    pub to_device_service: synapse_e2ee::to_device::ToDeviceService,
    /// The `federation_inbound_edu_semaphore` field.
    pub federation_inbound_edu_semaphore: Arc<Semaphore>,
    /// The `federation_inbound_edu_origin_semaphores` field.
    pub federation_inbound_edu_origin_semaphores: Arc<Mutex<HashMap<String, Arc<Semaphore>>>>,
    /// The `federation_presence_backoff_until` field.
    pub federation_presence_backoff_until: Arc<RwLock<HashMap<String, i64>>>,
    /// The `federation_join_semaphore` field.
    pub federation_join_semaphore: Arc<Semaphore>,
    /// The `presence_service` field.
    pub presence_service: Arc<synapse_services::presence_service::PresenceService>,
    /// The `typing_service` field. Inbound `m.typing` EDUs land here so remote
    /// typing state is visible through the same cache the client-facing API reads.
    pub typing_service: Arc<synapse_services::typing_service::TypingService>,
    #[cfg(feature = "friends")]
    /// The `friend_room_service` field (friends opt-in inbound federation).
    pub friend_room_service: Arc<synapse_services::friend_room_service::models::FriendRoomService>,
    #[cfg(feature = "burn-after-read")]
    /// B13: 入站联邦回执（`m.receipt` EDU）需要与本地回执一样驱动焚毁倒计时。
    pub burn_after_read: Arc<synapse_services::burn_after_read_service::BurnAfterReadService>,
}

impl FromRef<AppState> for FederationContext {
    fn from_ref(state: &AppState) -> Self {
        Self {
            validator: state.services.core.validator.clone(),
            token_auth: state.services.core.token_auth.clone(),
            credential_auth: state.services.core.credential_auth.clone(),
            room_auth: state.services.core.room_auth.clone(),
            user_service: state.services.account.user_service.clone(),
            config: state.services.core.config.clone(),
            server_name: state.services.core.server_name.clone(),
            cache: state.cache.clone(),
            metrics: state.services.core.metrics.clone(),
            room_service: state.services.rooms.room_service.clone(),
            space_service: state.services.rooms.space_service.clone(),
            registration_service: state.services.core.registration_service.clone(),
            account_identity_service: state.services.account.account_identity_service.clone(),
            account_device_list_service: state.services.account.account_device_list_service.clone(),
            key_rotation_manager: state.services.federation.key_rotation_manager.clone(),
            federation_client: state.services.federation.federation_client.clone(),
            admin_audit_service: state.services.admin.security.admin_audit_service.clone().into(),
            worker_manager: state.services.admin.modules.worker_manager.clone(),
            media_service: state.services.core.media_service.clone(),
            media_domain_service: state.services.extensions.media_domain_service.clone(),
            account_data_service: state.services.core.account_data_service.clone(),
            federation_signature_cache: state.federation_signature_cache.clone(),
            replay_protection_cache: state.replay_protection_cache.clone(),
            federation_key_fetch_general_semaphore: state.federation_key_fetch_general_semaphore.clone(),
            federation_key_fetch_priority_semaphore: state.federation_key_fetch_priority_semaphore.clone(),
            admin_federation_service: state.services.admin.federation.admin_federation_service.clone(),
            device_keys_service: state.services.e2ee.device_keys_service.clone(),
            cross_signing_service: state.services.e2ee.cross_signing_service.clone(),
            to_device_service: state.services.e2ee.to_device_service.clone(),
            presence_service: state.services.account.presence_service.clone(),
            typing_service: state.services.rooms.typing_service.clone(),
            federation_inbound_edu_semaphore: state.federation_inbound_edu_semaphore.clone(),
            federation_inbound_edu_origin_semaphores: state.federation_inbound_edu_origin_semaphores.clone(),
            federation_presence_backoff_until: state.federation_presence_backoff_until.clone(),
            federation_join_semaphore: state.federation_join_semaphore.clone(),
            #[cfg(feature = "friends")]
            friend_room_service: state.services.extensions.friend_room_service.clone(),
            #[cfg(feature = "burn-after-read")]
            burn_after_read: state.services.extensions.burn_after_read.clone(),
        }
    }
}
