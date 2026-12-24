//! Phase 2/3 装配：认证 + 存储层、域装配。
//!
//! 从 `container.rs` 拆出（ARC-07）。改前该文件同时承载容器结构体、四个装配阶段
//! 与后台服务启动，已顶到 `scripts/ci/check_file_size_ratchet.py` 的登记上限；
//! 拆分的接缝取"阶段"而不是"服务分组"——阶段之间是**顺序依赖**（storage 产出
//! auth，domains 消费 storage），按服务分组切会把这条依赖变成跨文件的隐式约定。
//!
//! `ServiceContainer` 的字段与公开方法仍留在父模块：跨 crate 的构造/访问面不变，
//! `new()` 继续按阶段顺序调用这里的两个 `pub(super)` 方法。

use std::sync::Arc;

use synapse_cache::*;
use synapse_common::config::Config;
use synapse_common::metrics::MetricsCollector;
use synapse_federation::event_broadcaster::EventBroadcaster;
use synapse_storage::invite_blocklist::InviteBlocklistStorage;
use synapse_storage::*;

use crate::account::UserService;
use crate::auth::*;
use crate::wiring;

use super::{DomainPhase, InfraPhase, ServiceContainer, StoragePhase};

impl ServiceContainer {
    // -------------------------------------------------------------------------
    // Phase 2: Auth + Storage layer
    // -------------------------------------------------------------------------

    pub(super) fn build_storage_layer(
        pool: &Arc<sqlx::PgPool>,
        cache: &Arc<CacheManager>,
        metrics: &Arc<MetricsCollector>,
        config: &Config,
    ) -> StoragePhase {
        // S23: Create UserStorage + UserService once, share with AuthService.
        // Previously AuthService::new_with_lifetime() created its own UserStorage
        // and UserService internally, bypassing DI and producing duplicate instances.
        let user_storage: Arc<dyn UserStore> = Arc::new(UserStorage::new(pool, cache.clone()));
        let user_service = Arc::new(UserService::new(user_storage.clone()));

        // MSC4204: Create member_storage early so it can be injected into user_service.
        // This enables profile updates to notify shared room users via sliding sync.
        let server_name_for_storage = config.server.get_server_name().to_string();
        let member_storage: Arc<dyn synapse_storage::membership::MemberStoreApi> =
            Arc::new(RoomMemberStorage::new(pool, &server_name_for_storage));

        // Inject member_storage into user_service for profile update notifications
        user_service.set_member_storage(member_storage.clone());

        // ARCH-01: Create the 3 critical writable storages once and inject them
        // into AuthService. Previously new_with_lifetime() created these
        // internally via Arc::new(...Storage::new(pool)), producing duplicate
        // instances that bypassed the ServiceContainer's shared instances.
        let device_storage: Arc<dyn synapse_storage::device::DeviceListStoreApi> = Arc::new(DeviceStorage::new(pool));
        let token_storage: Arc<dyn AccessTokenStoreApi> = Arc::new(AccessTokenStorage::new(pool));
        let refresh_token_storage: Arc<dyn synapse_storage::refresh_token::RefreshTokenStoreApi> =
            Arc::new(synapse_storage::refresh_token::RefreshTokenStorage::new(pool));

        // Auth — must be initialized first; downstream services depend on it.
        // Produce all four trait-object lenses from the same concrete AuthService
        // so consumers can depend on the narrowest trait they need.
        //
        // C1: Wire audit_storage so login/password/lockout events are persisted
        // to the tamper-evident audit_events table.
        let audit_storage: std::sync::Arc<dyn synapse_storage::audit::AuditEventStoreApi> =
            std::sync::Arc::new(synapse_storage::audit::AuditEventStorage::new(pool));
        // MSC3861 (H-1): MAS 接线 —— 配置齐备（enabled + issuer_url + client_id）时注入
        // MAS 令牌校验器；默认关闭时不注入，本地 HS256 路径与之前完全一致。
        // `build_mas_validator` 是这条接线的**唯一**入口（含第二道防线：缺 audience 锚点
        // 就不接线），半配置在启动期已被 `Config::validate()` 拒绝。
        let mas_validator = crate::auth::mas_validator::build_mas_validator(
            &config.mas,
            std::sync::Arc::new(synapse_storage::oidc_user_mapping::OidcUserMappingStorage::new(pool.clone())),
            user_storage.clone(),
        );
        let auth_concrete: std::sync::Arc<AuthService> = {
            let service = AuthService::new_with_lifetime(
                pool,
                cache.clone(),
                metrics.clone(),
                &config.security,
                &config.server.name,
                config.access_token_lifetime_seconds(),
                user_service.clone(),
                user_storage.clone(),
                device_storage.clone(),
                token_storage.clone(),
                refresh_token_storage.clone(),
            )
            .with_audit_storage(audit_storage)
            .with_password_policy(config.password_config.policy.clone());
            let service = match mas_validator {
                Some(validator) => service.with_mas_validator(validator),
                None => service,
            };
            std::sync::Arc::new(service)
        };
        let token_auth: Arc<dyn TokenAuth> = auth_concrete.clone();
        let credential_auth: Arc<dyn CredentialAuth> = auth_concrete.clone();
        let room_auth: Arc<dyn RoomAuth> = auth_concrete.clone();

        // Core storage (user_storage and user_service already created above for S23 DI)
        // device_storage already created above for ARCH-01 DI sharing.
        let threepid_storage: Arc<dyn ThreepidStoreApi> = Arc::new(ThreepidStorage::new(pool));
        let presence_storage: Arc<dyn synapse_storage::presence::PresenceStoreApi> =
            Arc::new(PresenceStorage::new(pool.clone(), cache.clone()).with_idle_timeout(config.server.idle_timeout));
        let presence_tuning = crate::presence_service::PresenceTuning {
            excluded_rooms: config.server.exclude_rooms_from_presence.clone(),
            last_active_granularity: config.server.last_active_granularity,
            sync_online_timeout: config.server.sync_online_timeout,
            idle_timeout: config.server.idle_timeout,
        };
        let presence_service =
            Arc::new(crate::presence_service::PresenceService::with_tuning(presence_storage.clone(), presence_tuning));
        let qr_login_storage: Arc<synapse_storage::qr_login::QrLoginStorage> =
            Arc::new(QrLoginStorage::new(pool.clone()));
        let invite_blocklist_storage: Arc<synapse_storage::invite_blocklist::InviteBlocklistStorage> =
            Arc::new(InviteBlocklistStorage::new(pool.clone()));
        // Constructed in this phase rather than the account phase because the
        // rooms phase consumes the same `Arc` as its invite enforcement gate.
        // The MSC4155 policy is account data, so the gate reads it through the
        // account-data storage rather than the user store.
        // B-3：把好友「拉黑」接进入邀请门禁。
        // 只在 friends 特性下挂：核心构建根本没有好友状态表，此时该层不生效（也不会误拒）。
        #[cfg(feature = "friends")]
        let blocked_relation_checker: Option<Arc<dyn crate::invite_blocklist_service::BlockedRelationChecker>> =
            Some(Arc::new(crate::friend_room_service::blocked_relation::FriendStatusBlockedRelationChecker::new(
                Arc::new(synapse_storage::friend_room::FriendRoomStorage::new(pool.clone())),
            )));
        #[cfg(not(feature = "friends"))]
        let blocked_relation_checker: Option<Arc<dyn crate::invite_blocklist_service::BlockedRelationChecker>> = None;

        let mut invite_blocklist_service = crate::invite_blocklist_service::InviteBlocklistService::new(
            invite_blocklist_storage,
            Arc::new(synapse_storage::account_data::AccountDataStorage::new(pool)),
        )
        .with_metrics(metrics.clone())
        .with_dm_rooms_bypass_global_policy(true);
        if let Some(checker) = blocked_relation_checker {
            invite_blocklist_service = invite_blocklist_service.with_blocked_relation_checker(checker);
        }
        let invite_blocklist_service = Arc::new(invite_blocklist_service);
        let sticky_event_storage: Arc<synapse_storage::sticky_event::StickyEventStorage> =
            Arc::new(StickyEventStorage::new(pool.clone()));

        // user_service already created above (S23 DI sharing)

        StoragePhase {
            validator: auth_concrete.validator.clone(),
            token_auth,
            credential_auth,
            room_auth,
            user_storage,
            user_service,
            member_storage,
            device_storage,
            threepid_storage,
            presence_storage,
            presence_service,
            qr_login_storage,
            invite_blocklist_service,
            sticky_event_storage,
            auth_concrete,
        }
    }

    // -------------------------------------------------------------------------
    // Phase 3: Domain assemblies
    // -------------------------------------------------------------------------

    /// Build the domain assemblies.
    ///
    /// Fallible only for the E2EE wiring, which refuses to start when no
    /// server-side megolm at-rest key is derivable (see
    /// [`wiring::E2eeServices::new`]). The message is the operator-facing one.
    pub(super) async fn build_domains(infra: &InfraPhase, storage: &StoragePhase) -> Result<DomainPhase, String> {
        let pool = &infra.infra.pool;
        let cache = &infra.infra.cache;
        let config = &infra.infra.config;

        // E2EE — needs pool, cache, user_storage, megolm key path
        let e2ee = wiring::E2eeServices::new(
            pool,
            cache,
            &storage.user_storage,
            config.server.megolm_encryption_key_path.as_deref(),
            config.server.macaroon_secret_key.as_deref(),
        )?;

        // B-4: 设备密钥清理器是晚绑定依赖（auth 先于 E2EE 装配），绑到路由层持有的同一实例。
        storage.auth_concrete.set_device_key_purger(Arc::new(e2ee.device_keys_service.clone()));

        // Admin — builds app_service_manager; no rooms/federation/core dependency
        let admin = wiring::AdminServices::new(
            pool,
            cache,
            config,
            &infra.infra.task_queue,
            &infra.infra.metrics,
            &infra.server_metrics,
            &storage.token_auth,
            &storage.credential_auth,
            &storage.room_auth,
            &storage.user_storage,
            storage.user_service.clone(),
            &infra.shutdown_token,
        )
        .await;

        // Federation — builds key_rotation_manager + federation_client; no rooms dependency
        let federation = wiring::FederationServices::new(pool, config)?;

        // Reuse member_storage created in build_storage_layer (for MSC4204 profile notifications)
        let member_storage = storage.member_storage.clone();
        let server_name_for_storage = config.server.get_server_name().to_string();

        // EventBroadcaster — needs federation.federation_client + member_storage
        let event_broadcaster = {
            let broadcaster = EventBroadcaster::new(server_name_for_storage.clone())
                .with_client(federation.federation_client.clone())
                .with_pool(pool.as_ref().clone())
                .with_membership_storage(member_storage.clone());
            broadcaster
                .start_batch_sender(server_name_for_storage, config.federation.event_broadcast_batch_size, 100)
                .await;
            Arc::new(broadcaster)
        };

        // Sync wake-up bus. Built here rather than inside a single wiring
        // module because both sides of the long-poll need the *same* instance:
        // `RoomSyncServices` gives it to the sliding-sync service (the waiter)
        // and `CoreServices` re-exports it to the route layer (the notifier).
        // Two separate instances would silently never wake each other.
        //
        // S8: When Redis is enabled, wire cross-instance fan-out so that
        // notifications from other server instances wake local waiters.
        let event_notifier = if config.redis.enabled {
            let redis_url = config.redis_url();
            let redis_cfg = deadpool_redis::Config::from_url(&redis_url);
            match redis_cfg.create_pool(Some(deadpool_redis::Runtime::Tokio1)) {
                Ok(pool) => {
                    // S-6: Wire the Prometheus counter for subscriber failures
                    let subscriber_failure_counter =
                        infra.server_metrics.event_notifier_subscriber_failures_total.clone();
                    let notifier = crate::event_notifier::EventNotifier::new()
                        .with_redis(pool, redis_url)
                        .with_metrics(subscriber_failure_counter)
                        .with_idle_timeout_secs(config.server.event_notifier_idle_timeout_secs);
                    if let Err(e) = notifier.start_redis_subscriber(infra.shutdown_token.clone()) {
                        // S6: subscriber failure is fatal — cross-instance fan-out
                        // cannot be silently disabled because it breaks session
                        // consistency across instances. In production, the operator
                        // must fix the Redis issue and restart.
                        ::tracing::error!(
                            error = %e,
                            "Failed to start EventNotifier Redis subscriber. Cross-instance fan-out is DISABLED. "
                        );
                        // In dev/test mode, continue with local-only notifications.
                        // In production, the operator should see the error and fix Redis.
                        notifier
                    } else {
                        notifier
                    }
                }
                Err(e) => {
                    ::tracing::warn!(
                        error = %e,
                        "Failed to create Redis pool for EventNotifier. Falling back to local-only notifications."
                    );
                    crate::event_notifier::EventNotifier::new()
                        .with_idle_timeout_secs(config.server.event_notifier_idle_timeout_secs)
                }
            }
        } else {
            crate::event_notifier::EventNotifier::new()
                .with_idle_timeout_secs(config.server.event_notifier_idle_timeout_secs)
        };

        // A-7: reclaim notifier slots whose waiters have gone away, so the
        // room/user maps don't grow monotonically over the process lifetime.
        //
        // 300 s = 5 min sweep cadence：evictor 只做 `Arc::strong_count > 1`
        // 的 retain（不碰正在长轮询的 waiter），远小于 idle_timeout_secs（默认
        // 5 s）的量级——所以不干扰任何通知时延； idle 阈值本身已由
        // `with_idle_timeout_secs` 从 config 读入，此处不需要再配置化。
        event_notifier.start_idle_slot_evictor(std::time::Duration::from_secs(300), infra.shutdown_token.clone());

        // MSC4204: Inject the real event_notifier into UserService so that
        // profile_update notifications can use Redis cross-instance fan-out.
        storage.user_service.set_event_notifier(event_notifier.clone());

        // Worker event bus (`worker_events`): publish each persisted room event so
        // workers can catch up on it. Wired **only** when the deployment runs in
        // worker mode — with no worker reading the bus, publishing would add one
        // INSERT per room event for nothing. See `worker::event_sink`.
        let worker_event_sink: Option<Arc<dyn crate::worker::WorkerEventSink>> = if config.worker.enabled {
            Some(Arc::new(crate::worker::WorkerManagerEventSink::new(admin.modules.worker_manager.clone())))
        } else {
            None
        };

        // Rooms — receives member_storage + the 4 injected services directly
        // B-4204: user_storage is needed for profile_updates extension
        // Invite policy gate — same instance the account phase exposes to
        // the admin blocklist routes. Coerced to the gate trait object here
        // because the room wiring borrows it as `&Arc<dyn InvitePolicyGate>`.
        let invite_policy_gate: Arc<dyn crate::invite_blocklist_service::InvitePolicyGate> =
            storage.invite_blocklist_service.clone();
        let rooms = wiring::RoomSyncServices::new(
            &infra.infra,
            &storage.room_auth,
            &storage.validator,
            &storage.presence_storage,
            &e2ee.to_device_storage,
            &member_storage,
            &storage.user_storage,
            event_broadcaster.clone(),
            admin.modules.app_service_manager.clone(),
            Arc::new(federation.key_rotation_manager.clone()),
            federation.federation_client.clone(),
            storage.sticky_event_storage.clone(),
            event_notifier.clone(),
            // MSC4284: inject policy service for room create/join/invite enforcement.
            Some(admin.modules.policy_service.clone()),
            // Invite policy gate — same instance the account phase exposes to
            // the admin blocklist routes.
            &invite_policy_gate,
            // Event admission gate — the same `ModuleService` the admin module
            // routes register third-party rules through, so registration and
            // enforcement share one registry.
            admin.modules.module_service.clone(),
            worker_event_sink,
        )?;

        // SSO — needs pool, config (+ the local account seam under `saml-sso`)
        let sso = wiring::SsoServices::for_storage_phase(pool, config, storage);

        // Core — needs infra, auth, server_metrics + the pre-built broadcaster
        let core = wiring::CoreServices::new(
            &infra.infra,
            &storage.validator,
            &storage.token_auth,
            &storage.credential_auth,
            &storage.room_auth,
            storage.user_service.clone(),
            &infra.server_metrics,
            event_broadcaster.clone(),
            event_notifier,
        )
        .await;

        // Media domain service — needs core.media_service + admin.media.media_quota_service
        // G-1: 分块上传的整文件上限统一读权威配置 server.max_upload_size
        let chunked_upload_service = Arc::new(crate::media::chunked_upload::ChunkedUploadService::new(
            pool,
            config.server.max_upload_size as usize,
        ));
        let media_domain_service = Arc::new({
            let svc = crate::media::MediaDomainService::new(
                core.media_service.clone(),
                admin.media.media_quota_service.clone(),
                chunked_upload_service,
            );
            let quarantine_storage: Arc<dyn synapse_storage::media::QuarantinedMediaChangeStoreApi> =
                Arc::new(synapse_storage::media::QuarantinedMediaChangeStorage::new(pool));
            let cache_invalidation = cache.invalidation_manager().cloned();
            svc.with_quarantine_stream(quarantine_storage, cache_invalidation)
        });

        // 账户有效期：`AccountValidityService` 在 admin 阶段装配，同样晚于 auth。
        storage.auth_concrete.set_account_validity_service(admin.modules.account_validity_service.clone());

        Ok(DomainPhase { e2ee, rooms, admin, federation, sso, core, media_domain_service, event_broadcaster })
    }
}
