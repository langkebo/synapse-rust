//! Room & Sync assembly — room, member, event, summary, space, sync, sliding_sync.
//!
//! ARCH-07/08 (2026-08-10): The storage fields below are "backing storage" —
//! constructed here and injected into the corresponding service. Only
//! `room_storage`, `event_writer`, `event_reader` and `event_admission_gate`
//! are retained on the struct because other wiring modules (`extensions.rs`)
//! read them after construction; the remaining storage fields are consumed
//! during service construction and their stored copies were never read, so
//! they were removed (审查 #23).

use std::sync::Arc;

use synapse_storage::*;

use crate::auth::RoomAuth;
use crate::container::SharedInfra;

/// The `RoomSyncServices` struct.
#[derive(Clone)]
pub struct RoomSyncServices {
    /// The `room_storage` field.
    pub room_storage: Arc<dyn synapse_storage::room::RoomStoreApi>,
    /// The `event_writer` field.
    pub event_writer: Arc<dyn synapse_storage::event::EventWriter>,
    /// The `event_reader` field.
    pub event_reader: Arc<dyn synapse_storage::event::EventReader>,
    /// The third-party event admission gate (`check_event_allowed`). Read by
    /// `extensions.rs` so the burn redaction path enforces the same rules as
    /// the messaging path (same `Arc`, so the surfaces cannot diverge).
    pub event_admission_gate: Arc<dyn crate::module_service::EventAdmissionGate>,
    /// The `event_redaction_service` field.
    pub event_redaction_service: Arc<crate::event_redaction_service::EventRedactionService>,
    /// The `room_summary_service` field.
    pub room_summary_service: Arc<crate::room::summary::RoomSummaryService>,
    #[cfg(feature = "beacons")]
    /// The `beacon_service` field.
    pub beacon_service: Arc<crate::beacon_service::BeaconService>,
    /// The `room_service` field.
    pub room_service: Arc<crate::room::RoomService>,
    /// The `sync_service` field.
    pub sync_service: Arc<crate::sync_service::SyncService>,
    /// The `sliding_sync_service` field.
    pub sliding_sync_service: Arc<crate::sliding_sync_service::SlidingSyncService>,
    /// The `typing_service` field.
    pub typing_service: Arc<crate::typing_service::TypingService>,
    /// The `space_service` field.
    pub space_service: Arc<crate::room::space::SpaceService>,
    /// The `relations_service` field.
    pub relations_service: Arc<crate::relations_service::RelationsService>,
    /// The `thread_service` field.
    pub thread_service: Arc<crate::thread_service::ThreadService>,
    /// `kind: "http"` pusher 的投递器。投递本身挂在通知管道上（事件提交时触发），
    /// 这里保留同一份 `Arc` 给后台重投任务用：失败通知的重投走
    /// [`crate::push::retry_worker`]，必须和首次投递共用同一个网关策略。
    pub http_pusher: Arc<crate::push::http_pusher::HttpPusher>,
}

impl RoomSyncServices {
    /// See [`new`].
    // reason: `new` 是依赖注入构造器：参数就是该类型的全部依赖，改 builder 只是把同一份列表挪到另一处
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        infra: &SharedInfra,
        room_auth: &Arc<dyn RoomAuth>,
        validator: &Arc<synapse_common::validation::Validator>,
        presence_storage: &Arc<dyn synapse_storage::presence::PresenceStoreApi>,
        to_device_storage: &synapse_e2ee::to_device::ToDeviceStorage,
        member_storage: &Arc<dyn synapse_storage::membership::MemberStoreApi>,
        user_storage: &Arc<dyn synapse_storage::user::UserStore>,
        event_broadcaster: Arc<synapse_federation::event_broadcaster::EventBroadcaster>,
        app_service_manager: Arc<crate::application_service::ApplicationServiceManager>,
        key_rotation_manager: Arc<synapse_federation::KeyRotationManager>,
        federation_client: Arc<dyn synapse_federation::client_api::FederationClientApi>,
        sticky_event_storage: Arc<synapse_storage::sticky_event::StickyEventStorage>,
        event_notifier: crate::event_notifier::EventNotifier,
        // MSC4284: policy server service, injected into room service so that
        // create/join/invite consult the policy server on the business path.
        policy_service: Option<Arc<crate::policy_service::PolicyService>>,
        // The invite policy gate (room lists + invitee account policy). The
        // same `Arc` is handed to `AccountServices` so the admin routes and the
        // enforcement path can never diverge onto two different instances.
        invite_policy_gate: &Arc<dyn crate::invite_blocklist_service::InvitePolicyGate>,
        // The third-party event admission gate (`check_event_allowed`). The same
        // `Arc<ModuleService>` that the admin routes register rules through, so
        // the registration surface and the enforcement path can never diverge.
        event_admission_gate: Arc<dyn crate::module_service::EventAdmissionGate>,
        // Worker event bus sink. `Some` only when `worker.enabled` — see
        // `crate::worker::event_sink` for the contract (best effort, idempotent).
        worker_event_sink: Option<Arc<dyn crate::worker::WorkerEventSink>>,
    ) -> Result<Self, String> {
        let server_name_for_storage = infra.config.server.get_server_name().to_string();
        let room_storage = Arc::new(RoomStorage::new(&infra.pool));
        let event_storage_concrete = Arc::new(EventStorage::new(&infra.pool, server_name_for_storage));
        let event_reader: Arc<dyn synapse_storage::event::EventReader> = event_storage_concrete.clone();
        let event_redaction_service = Arc::new(crate::event_redaction_service::EventRedactionService::new(
            event_storage_concrete.clone(),
            room_auth.clone(),
        ));
        // Every room mutation — messages, state, membership, moderation,
        // federation backfill — persists through this trait object. Decorating
        // it here is what releases long-polling sliding-sync clients, and it is
        // the only place that has to remember to do so.
        //
        // The outermost layer resolves `depth` / `prev_events` / `auth_events`
        // for locally-produced events: without them the federation PDU
        // projector refuses to sign the event (see `graph_metadata`). The
        // notifying writer stays inside it so that every write — resolved or
        // supplied — still wakes parked sync clients.
        let notifying_writer_inner = crate::notifying_event_writer::NotifyingEventWriter::new(
            event_storage_concrete.clone(),
            event_notifier.clone(),
        );
        // Worker mode only: with no worker reading the bus, publishing would cost
        // one extra INSERT per room event for nothing.
        let notifying_writer_inner = match worker_event_sink {
            Some(sink) => notifying_writer_inner.with_worker_events(sink),
            None => notifying_writer_inner,
        };
        // D16: `/notifications` reads the `notifications` table, but recording
        // used to depend on a pusher existing (delivery path). Attach the
        // recorder here so a committed message produces an inbox row for every
        // notifiable local member regardless of push registration.
        //
        // The HTTP pusher dispatcher is attached to the same pipeline so the
        // `kind: "http"` pushers registered through `POST /pushers/set` are
        // actually delivered to, instead of only being stored.
        let notification_push_storage = Arc::new(synapse_storage::push::PushStorage::new(infra.pool.clone()));
        let local_server_name = infra.config.server.get_server_name().to_string();
        // P-2: the delivery path must use the same gateway policy as
        // registration (`POST /pushers/set` validates `data.url` against
        // `push.gateway_allowlist`).
        let push_gateway_config = crate::push::gateway::PushGatewayConfig {
            allowlist: infra.config.push.gateway_allowlist.clone(),
            ..Default::default()
        };
        let http_pusher = Arc::new(crate::push::http_pusher::HttpPusher::new(
            notification_push_storage.clone(),
            local_server_name.clone(),
            &push_gateway_config,
        ));
        let notifying_writer_inner = notifying_writer_inner.with_notification_recorder(Arc::new(
            crate::notification_pipeline::NotificationPipeline::new(notification_push_storage, local_server_name)
                .with_http_pusher(http_pusher.clone()),
        ));
        let notifying_writer: Arc<dyn synapse_storage::event::EventWriter> = Arc::new(notifying_writer_inner);
        let graph_metadata_resolver = Arc::new(crate::graph_metadata::GraphMetadataResolver::new(Arc::new(
            crate::graph_metadata::StorageGraphMetadataSource::new(event_storage_concrete, room_storage.clone()),
        )));
        let event_writer: Arc<dyn synapse_storage::event::EventWriter> =
            Arc::new(crate::graph_metadata::GraphMetadataWriter::new(
                notifying_writer,
                graph_metadata_resolver,
                infra.config.server.name.clone(),
            ));
        let device_storage: Arc<dyn synapse_storage::device::DeviceListStoreApi> =
            Arc::new(DeviceStorage::new(&infra.pool));
        let relations_storage: Arc<dyn synapse_storage::relations::RelationsStoreApi> =
            Arc::new(synapse_storage::relations::RelationsStorage::new(&infra.pool));
        let room_summary_storage: Arc<dyn synapse_storage::room_summary::RoomSummaryStoreApi> =
            Arc::new(synapse_storage::room_summary::RoomSummaryStorage::new(&infra.pool));
        let room_tag_storage: Arc<dyn synapse_storage::room_tag::RoomTagStoreApi> =
            Arc::new(synapse_storage::room_tag::RoomTagStorage::new(infra.pool.clone()));

        let room_summary_service = Arc::new(crate::room::summary::RoomSummaryService::new(
            room_summary_storage.clone(),
            event_reader.clone(),
            Some(member_storage.clone()),
        ));

        #[cfg(feature = "beacons")]
        let beacon_storage: Arc<synapse_storage::beacon::BeaconStorage> =
            Arc::new(BeaconStorage::new(infra.pool.clone()));
        #[cfg(feature = "beacons")]
        let beacon_service = Arc::new(crate::beacon_service::BeaconService::new(beacon_storage, infra.cache.clone()));

        let room_service = Arc::new(
            crate::room::service::RoomService::new(crate::room::service::RoomServiceConfig {
                room_storage: room_storage.clone(),
                member_storage: member_storage.clone(),
                event_reader: Some(event_reader.clone()),
                event_writer: Some(event_writer.clone()),
                room_tag_storage: room_tag_storage.clone(),
                user_storage: Arc::new(UserStorage::new(&infra.pool, infra.cache.clone())),
                room_auth: room_auth.clone(),
                room_summary_service: room_summary_service.clone(),
                validator: validator.clone(),
                server_name: infra.config.server.name.clone(),
                // Single-writer gate for the MSC4354 catch-up tick: only the `events` write
                // owner may run it (duplicate runs race on the shared per-destination cursors).
                worker: infra.config.worker.clone(),
                task_queue: infra.task_queue.clone(),
                relations_storage: relations_storage.clone(),
                event_broadcaster: Some(event_broadcaster),
                app_service_manager: Some(app_service_manager),
                key_rotation_manager: Some(key_rotation_manager),
                federation_client: Some(federation_client),
                #[cfg(feature = "beacons")]
                beacon_service: Some(beacon_service.clone()),
                #[cfg(not(feature = "beacons"))]
                beacon_service: None,
                sticky_event_storage: sticky_event_storage.clone(),
                cache: infra.cache.clone(),
                key_rotation_storage: Some(Arc::new(synapse_e2ee::key_rotation::KeyRotationStorage::new(
                    infra.pool.clone(),
                ))
                    as Arc<dyn synapse_e2ee::key_rotation::KeyRotationStorageApi>),
                db_pool: Some(infra.pool.as_ref().clone()),
                device_list_storage: Some(device_storage.clone()),
                policy_service,
                invite_policy_gate: invite_policy_gate.clone(),
                event_admission_gate: event_admission_gate.clone(),
            })
            .map_err(|e| e.to_string())?,
        );

        let sync_room_account_data_storage: Arc<dyn RoomAccountDataStoreApi> =
            Arc::new(RoomAccountDataStorage::new(&infra.pool));
        let sync_account_data_storage: Arc<dyn synapse_storage::account_data::AccountDataStoreApi> =
            Arc::new(synapse_storage::account_data::AccountDataStorage::new(&infra.pool));
        let sync_device_key_storage: Arc<dyn synapse_e2ee::device_keys::DeviceKeyStoreApi> =
            Arc::new(synapse_e2ee::device_keys::DeviceKeyStorage::new(&infra.pool));
        let sync_key_rotation_storage = synapse_e2ee::key_rotation::KeyRotationStorage::new(infra.pool.clone());
        let sync_service =
            Arc::new(crate::sync_service::SyncService::from_deps(crate::sync_service::SyncServiceDeps {
                presence_storage: presence_storage.clone(),
                member_storage: member_storage.clone(),
                event_reader: event_reader.clone(),
                room_account_data_storage: sync_room_account_data_storage,
                account_data_storage: sync_account_data_storage,
                filter_storage: Arc::new(FilterStorage::new(&infra.pool))
                    as Arc<dyn synapse_storage::filter::FilterStoreApi>,
                device_storage: device_storage.clone(),
                device_key_storage: sync_device_key_storage.clone(),
                key_rotation_storage: sync_key_rotation_storage,
                to_device_storage: to_device_storage.clone(),
                metrics: infra.metrics.clone(),
                performance: infra.config.performance.clone(),
                cache: infra.cache.clone(),
                // S6: wire the same EventNotifier instance used by sliding sync
                // so that v2 /sync long-polling is woken by the same producers
                // (NotifyingEventWriter) that already call notify_room/notify_user.
                event_notifier: Some(event_notifier.clone()),
                // MSC4354: inject sticky_event_storage so that v2 /sync responses
                // include a `sticky_events` array per-room.
                sticky_event_storage: Some(sticky_event_storage.clone()),
                // I.2: the `push_rules` table is the single authority for the synced
                // `m.push_rules` account-data event.
                push_storage: Some(Arc::new(synapse_storage::push::PushStorage::new(infra.pool.clone()))
                    as Arc<dyn synapse_storage::push::PushStoreApi>),
                // MSC4210: hide the legacy mention rules unless the operator
                // opted back in — must match `GET /pushrules`.
                msc4210_enabled: infra.config.experimental.msc4210_enabled,
                // MSC4075: RTC invite/ring rules — must match `GET /pushrules`.
                msc4075_enabled: infra.config.experimental.msc4075_enabled,
            }));

        let typing_service = Arc::new(crate::typing_service::TypingService::new(infra.cache.clone()));

        let sliding_sync_storage = Arc::new(synapse_storage::sliding_sync::SlidingSyncStorage::new(infra.pool.clone()));
        let sliding_sync_service = Arc::new(
            crate::sliding_sync_service::SlidingSyncService::new(
            sliding_sync_storage,
            infra.cache.clone(),
            event_reader.clone(),
            sync_device_key_storage,
            typing_service.clone(),
            presence_storage.clone(),
            member_storage.clone(),
            device_storage.clone(),
            to_device_storage.clone(),
            user_storage.clone(),
            infra.metrics.clone(),
            &infra.config.performance,
            Some(sticky_event_storage),
        )
        // Enables sliding-sync long-polling: an idle incremental sync parks
        // here and is woken the moment an event is written for the user or one
        // of their rooms.
        .with_event_notifier(event_notifier),
        );

        let space_storage: Arc<synapse_storage::space::SpaceStorage> =
            Arc::new(SpaceStorage::new(&infra.pool, infra.config.server.get_server_name()));
        let space_service = Arc::new(crate::room::space::SpaceService::new(
            space_storage,
            room_storage.clone(),
            Arc::new(room_service.messaging.clone()),
            infra.config.server.name.clone(),
        ));

        // Relation senders persist through the room service's messaging write
        // entry (same graph resolution / id finalization / summary / broadcast
        // as any other event); `event_relations` stays a pure index. Sharing the
        // already-constructed `MessagingService` is what keeps that a single
        // implementation (AGENTS.md iron rule 2).
        let relations_service = Arc::new(crate::relations_service::RelationsService::new(
            relations_storage.clone(),
            infra.config.server.server_name.clone().unwrap_or_default(),
            Arc::new(room_service.messaging.clone()),
        ));

        let thread_storage: Arc<dyn synapse_storage::thread::ThreadStoreApi> =
            Arc::new(synapse_storage::thread::ThreadStorage::new(&infra.pool));
        // Thread replies are ordinary `m.thread` room messages: the shadow tables
        // are only indexes, so the service writes through the same event entry as
        // everything else (see `ThreadEventPort`).
        let thread_events = Arc::new(crate::thread_service::CanonicalThreadEvents::new(
            relations_service.clone(),
            Arc::new(room_service.messaging.clone()),
        ));
        let thread_service = Arc::new(crate::thread_service::ThreadService::new(thread_storage.clone(), thread_events));

        Ok(Self {
            room_storage,
            event_writer,
            event_reader,
            event_admission_gate,
            event_redaction_service,
            room_summary_service,
            #[cfg(feature = "beacons")]
            beacon_service,
            room_service,
            sync_service,
            sliding_sync_service,
            typing_service,
            space_service,
            relations_service,
            thread_service,
            http_pusher,
        })
    }
}
