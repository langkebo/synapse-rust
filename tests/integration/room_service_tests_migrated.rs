#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

use synapse_common::pdu::{build_pdu, PduParts};
use synapse_federation::event_broadcaster::EventBroadcaster;
use synapse_rust::cache::{CacheConfig, CacheManager};
use synapse_rust::common::Validator;
use synapse_services::application_service::{
    ApplicationServiceManager, ApplicationServiceScheduler, UpdateApplicationServiceRequest,
};
use synapse_services::room::service::{CreateRoomConfig, RoomService};
use synapse_services::room::summary::RoomSummaryService;
use synapse_services::room::UPGRADE_MIGRATED_STATE_TYPES;
use synapse_storage::application_service::{ApplicationServiceStorage, RegisterApplicationServiceRequest};
use synapse_storage::event::EventStorage;
use synapse_storage::membership::RoomMemberStorage;
use synapse_storage::relations::RelationsStorage;
use synapse_storage::room::RoomStorage;
use synapse_storage::room_summary::RoomSummaryStorage;
use synapse_storage::sticky_event::StickyEventStorage;
use synapse_storage::user::UserStorage;
use synapse_storage::CreateEventParams;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn unique_id() -> u64 {
    TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
}

async fn create_test_user(pool: &sqlx::PgPool, user_id: &str, username: &str) {
    sqlx::query(
        r#"
        INSERT INTO users (user_id, username, created_ts)
        VALUES ($1, $2, $3)
        ON CONFLICT (user_id) DO NOTHING
        "#,
    )
    .bind(user_id)
    .bind(username)
    .bind(current_timestamp_millis())
    .execute(pool)
    .await
    .expect("Failed to create test user");
}

fn create_room_service(pool: &Arc<sqlx::PgPool>, cache: Arc<CacheManager>) -> RoomService {
    build_room_service(pool, cache, None, false, None)
}

fn create_room_service_with_appservice(
    pool: &Arc<sqlx::PgPool>,
    cache: Arc<CacheManager>,
    app_service_manager: Arc<ApplicationServiceManager>,
) -> RoomService {
    build_room_service(pool, cache, Some(app_service_manager), false, None)
}

/// The production composition root decorates the event writer with
/// [`synapse_services::graph_metadata::GraphMetadataWriter`]
/// (`synapse-services/src/wiring/rooms.rs`), which is what assigns the v3+
/// reference-hash event ID. `create_room_service` deliberately passes the raw
/// `EventStorage`, so a test that must observe the *finalized* ID has to opt in
/// here — otherwise it silently exercises a write path production never uses.
fn create_room_service_with_finalizing_writer(pool: &Arc<sqlx::PgPool>, cache: Arc<CacheManager>) -> RoomService {
    build_room_service(pool, cache, None, true, None)
}

/// The production composition root **and** a write pool.
///
/// `db_pool: None` forces membership writes down the auto-commit path, which
/// the graph decorator can resolve itself — and therefore hides the fact that
/// production (`db_pool: Some`) takes the caller-transaction path, where the
/// decorator refuses a v3+ write it cannot derive an id for. A test that must
/// observe the real membership write path has to opt in here.
fn create_room_service_with_production_membership_writes(
    pool: &Arc<sqlx::PgPool>,
    cache: Arc<CacheManager>,
) -> RoomService {
    build_room_service(pool, cache, None, true, Some(pool.as_ref().clone()))
}

fn build_room_service(
    pool: &Arc<sqlx::PgPool>,
    cache: Arc<CacheManager>,
    app_service_manager: Option<Arc<ApplicationServiceManager>>,
    finalize_event_ids: bool,
    db_pool: Option<sqlx::PgPool>,
) -> RoomService {
    let member_storage = Arc::new(RoomMemberStorage::new(pool, "localhost"));
    let event_storage: Arc<synapse_storage::event::EventStorage> =
        Arc::new(EventStorage::new(pool, "localhost".to_string()));
    let canonical_cache = cache.clone();
    let room_summary_storage = Arc::new(RoomSummaryStorage::new(pool));
    let room_summary_service =
        Arc::new(RoomSummaryService::new(room_summary_storage, event_storage.clone(), Some(member_storage.clone())));
    let user_storage = Arc::new(UserStorage::new(pool, canonical_cache.clone()));
    // The real gate, not a test double: this builder already talks to Postgres,
    // and a permissive fake here would hide invite-policy regressions from
    // every test that goes through it.
    let invite_policy_gate = Arc::new(synapse_services::invite_blocklist_service::InviteBlocklistService::new(
        Arc::new(synapse_storage::invite_blocklist::InviteBlocklistStorage::new(pool.clone())),
        Arc::new(synapse_storage::account_data::AccountDataStorage::new(pool)),
    ));

    let event_writer: Arc<dyn synapse_storage::event::EventWriter> = if finalize_event_ids {
        Arc::new(synapse_services::graph_metadata::GraphMetadataWriter::new(
            event_storage.clone(),
            Arc::new(synapse_services::graph_metadata::GraphMetadataResolver::new(Arc::new(
                synapse_services::graph_metadata::StorageGraphMetadataSource::new(
                    event_storage.clone(),
                    Arc::new(RoomStorage::new(pool)),
                ),
            ))),
            "localhost".to_string(),
        ))
    } else {
        event_storage.clone()
    };

    RoomService::new(synapse_services::room::service::RoomServiceConfig {
        room_storage: Arc::new(RoomStorage::new(pool)),
        member_storage,
        event_reader: Some(event_storage),
        event_writer: Some(event_writer),
        room_tag_storage: Arc::new(synapse_storage::room_tag::RoomTagStorage::new(pool.clone())),
        user_storage,
        room_auth: Arc::new(synapse_services::auth::AuthService::new(
            pool,
            canonical_cache,
            Arc::new(synapse_rust::common::metrics::MetricsCollector::new()),
            &synapse_rust::common::config::SecurityConfig::default(),
            "localhost",
        )),
        room_summary_service,
        validator: Arc::new(Validator::default()),
        server_name: "localhost".to_string(),
        worker: Default::default(),
        task_queue: None,
        relations_storage: Arc::new(RelationsStorage::new(pool)),
        event_broadcaster: Some(Arc::new(EventBroadcaster::new("localhost".to_string()))),
        app_service_manager,
        key_rotation_manager: None,
        federation_client: None,
        beacon_service: None,
        sticky_event_storage: Arc::new(StickyEventStorage::new(pool.clone())),
        cache,
        key_rotation_storage: None,
        db_pool,
        // P2-3: real storage, so the join path's device-list bump is exercised
        // rather than silently skipped by a `None` seam.
        device_list_storage: Some(Arc::new(synapse_storage::device::DeviceStorage::new(pool))),
        policy_service: None,
        invite_policy_gate,
        // No third-party rules are registered in these tests, so the gate takes
        // its zero-cost fast path on every write.
        event_admission_gate: Arc::new(synapse_services::test_mocks::FakeEventAdmissionGate::new()),
    })
    .expect("RoomService::new")
}

async fn register_test_appservice(pool: &Arc<sqlx::PgPool>, as_id: &str) -> Arc<ApplicationServiceManager> {
    register_test_appservice_with(
        pool,
        RegisterApplicationServiceRequest {
            as_id: as_id.to_string(),
            url: Some("http://localhost:9999".to_string()),
            as_token: format!("as_token_{as_id}"),
            hs_token: format!("hs_token_{as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("room-service test bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [{"exclusive": false, "regex": "@.*:localhost"}],
                "aliases": [],
                "rooms": []
            })),
            api_key: None,
            config: None,
        },
    )
    .await
}

async fn register_test_appservice_with(
    pool: &Arc<sqlx::PgPool>,
    request: RegisterApplicationServiceRequest,
) -> Arc<ApplicationServiceManager> {
    let manager = create_test_appservice_manager(pool);
    manager.register(request).await.expect("Failed to register test application service");
    manager
}

fn create_test_appservice_manager(pool: &Arc<sqlx::PgPool>) -> Arc<ApplicationServiceManager> {
    Arc::new(ApplicationServiceManager::new(
        Arc::new(ApplicationServiceStorage::new(pool)),
        Arc::new(EventStorage::new(pool, "localhost".to_string())),
        "localhost".to_string(),
    ))
}

#[tokio::test]
async fn test_room_service_creation() {
    let pool = crate::require_test_pool().await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache);

    assert_eq!(room_service.server_name, "localhost");
}

#[tokio::test]
async fn test_create_room_success() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig {
        name: Some("Test Room".to_string()),
        topic: Some("Test Topic".to_string()),
        visibility: Some("public".to_string()),
        ..Default::default()
    };

    let result = room_service.lifecycle.create_room(&alice_id, config).await;
    assert!(result.is_ok());
    let val = result.unwrap();
    assert!(val["room_id"].as_str().unwrap().starts_with('!'));

    let room_id = val["room_id"].as_str().unwrap();
    let room = room_service.get_room(room_id).await.unwrap();
    assert_eq!(room["name"], "Test Room");
    assert_eq!(room["topic"], "Test Topic");
    assert_eq!(room["is_public"], true);
    assert_eq!(room["creator"], alice_id);
}

#[tokio::test]
async fn test_create_room_enqueues_appservice_events_after_commit() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let as_id = format!("room-create-bridge-{id}");
    let storage = ApplicationServiceStorage::new(&pool);
    let manager = register_test_appservice(&pool, &as_id).await;
    let room_service = create_room_service_with_appservice(&pool, cache, manager);

    let room_val = room_service
        .lifecycle
        .create_room(
            &alice_id,
            CreateRoomConfig {
                name: Some("Appservice Create Room".to_string()),
                topic: Some("Initial metadata should enqueue".to_string()),
                visibility: Some("public".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("room creation should succeed");

    let room_id = room_val["room_id"].as_str().expect("room_id should be present");
    let pending = storage.get_pending_events(&as_id, 64).await.expect("pending events should load");
    let pending_types: Vec<&str> = pending.iter().map(|event| event.event_type.as_str()).collect();

    assert!(pending.iter().all(|event| event.room_id == room_id));
    assert!(pending_types.contains(&"m.room.create"));
    assert!(pending_types.contains(&"m.room.member"));
    assert!(pending_types.contains(&"m.room.power_levels"));
    assert!(pending_types.contains(&"m.room.join_rules"));
    assert!(pending_types.contains(&"m.room.history_visibility"));
    assert!(pending_types.contains(&"m.room.guest_access"));
    assert!(pending_types.contains(&"m.room.name"));
    assert!(pending_types.contains(&"m.room.topic"));
}

#[tokio::test]
async fn test_create_room_ignores_protected_creation_content_fields() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig {
        room_version: Some("12".to_string()),
        creation_content: Some(json!({
            "creator": "@mallory:localhost",
            "room_version": "1",
            "m.federate": false,
        })),
        ..Default::default()
    };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();

    let event_storage = EventStorage::new(&pool, "localhost".to_string());
    let create_events = event_storage.get_state_events_by_type(room_id, "m.room.create").await.unwrap();
    let create_event = create_events
        .iter()
        .find(|event| event.state_key.as_deref() == Some(""))
        .expect("room should have create state");

    assert_eq!(create_event.content["creator"].as_str(), Some(alice_id.as_str()));
    assert_eq!(create_event.content["room_version"].as_str(), Some("12"));
    assert_eq!(create_event.content["m.federate"].as_bool(), Some(false));
}

#[tokio::test]
async fn test_join_room_success() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    let bob_id = format!("@bob_{id}:localhost");
    let bob_name = format!("bob_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;
    create_test_user(&pool, &bob_id, &bob_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig { visibility: Some("public".to_string()), ..Default::default() };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();

    let result = room_service.membership.join_room(room_id, &bob_id).await;
    assert!(result.is_ok(), "join_room failed: {:?}", result.err());

    let members = room_service.membership.get_room_members(room_id, &alice_id).await.unwrap();
    let chunk = members["chunk"].as_array().unwrap();
    assert!(chunk.iter().any(|m| m["state_key"] == bob_id || m["user_id"] == bob_id));
}

/// Read back the authoritative `m.room.member` row for `user_id` and assert the
/// DAG graph columns production requires are present.
async fn assert_member_event_has_graph_metadata(pool: &sqlx::PgPool, room_id: &str, user_id: &str, membership: &str) {
    let row: (Option<i64>, Option<serde_json::Value>, Option<serde_json::Value>) = sqlx::query_as(
        r#"
        SELECT depth, prev_events, auth_events
        FROM events
        WHERE room_id = $1
          AND event_type = 'm.room.member'
          AND state_key = $2
          AND content->>'membership' = $3
        ORDER BY origin_server_ts DESC, stream_ordering DESC
        LIMIT 1
        "#,
    )
    .bind(room_id)
    .bind(user_id)
    .bind(membership)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("no {membership} m.room.member row for {user_id}: {e}"));

    assert!(row.0.unwrap_or(0) > 0, "{membership} event persisted without depth");
    assert!(
        row.1.as_ref().and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty()),
        "{membership} event persisted without prev_events"
    );
    assert!(
        row.2.as_ref().and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty()),
        "{membership} event persisted without auth_events"
    );
}

/// Regression guard for the production 500: with the real composition
/// (`db_pool: Some` + `GraphMetadataWriter`) membership writes run inside a
/// BUS-03 transaction, where the graph decorator refuses a v3+ write it cannot
/// derive an id for. `db_pool: None` fixtures hid this; this case exercises the
/// join, leave and moderation paths end-to-end and checks the persisted graph
/// columns.
#[tokio::test]
async fn test_membership_writes_finalize_graph_metadata_on_the_production_transaction_path() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    let bob_id = format!("@bob_{id}:localhost");
    let bob_name = format!("bob_{id}");
    let carol_id = format!("@carol_{id}:localhost");
    let carol_name = format!("carol_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;
    create_test_user(&pool, &bob_id, &bob_name).await;
    create_test_user(&pool, &carol_id, &carol_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service_with_production_membership_writes(&pool, cache);

    let config = CreateRoomConfig { visibility: Some("public".to_string()), ..Default::default() };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap().to_string();

    let join = room_service.membership.join_room(&room_id, &bob_id).await;
    assert!(join.is_ok(), "production-path join failed: {:?}", join.err());
    assert_member_event_has_graph_metadata(&pool, &room_id, &bob_id, "join").await;

    let leave = room_service.membership.leave_room(&room_id, &bob_id).await;
    assert!(leave.is_ok(), "production-path leave failed: {:?}", leave.err());
    assert_member_event_has_graph_metadata(&pool, &room_id, &bob_id, "leave").await;

    let join_carol = room_service.membership.join_room(&room_id, &carol_id).await;
    assert!(join_carol.is_ok(), "production-path join for ban target failed: {:?}", join_carol.err());
    let ban = room_service.membership.ban_user(&room_id, &carol_id, &alice_id, Some("test")).await;
    assert!(ban.is_ok(), "production-path ban failed: {:?}", ban.err());
    assert_member_event_has_graph_metadata(&pool, &room_id, &carol_id, "ban").await;
}

#[tokio::test]
async fn test_join_room_enqueues_appservice_membership_event() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    let bob_id = format!("@bob_{id}:localhost");
    let bob_name = format!("bob_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;
    create_test_user(&pool, &bob_id, &bob_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let as_id = format!("join-bridge-{id}");
    let storage = ApplicationServiceStorage::new(&pool);
    let manager = register_test_appservice(&pool, &as_id).await;
    let room_service = create_room_service_with_appservice(&pool, cache, manager);

    let room_val = room_service
        .lifecycle
        .create_room(&alice_id, CreateRoomConfig { visibility: Some("public".to_string()), ..Default::default() })
        .await
        .expect("room creation should succeed");
    let room_id = room_val["room_id"].as_str().expect("room_id should be present");

    let before_member_events = storage
        .get_pending_events(&as_id, 64)
        .await
        .expect("pending events should load")
        .into_iter()
        .filter(|event| event.event_type == "m.room.member")
        .count();

    room_service.membership.join_room(room_id, &bob_id).await.expect("join_room should succeed");

    let after_member_events = storage
        .get_pending_events(&as_id, 64)
        .await
        .expect("pending events should load")
        .into_iter()
        .filter(|event| event.event_type == "m.room.member")
        .count();

    assert_eq!(after_member_events, before_member_events + 1);
}

/// P2-3: a member transitioning to `join` must bump their `device_lists_stream`
/// entry. `/sync` filters that table by shared rooms, so without the bump a user
/// who uploaded keys *before* joining is invisible to peers whose sync tokens
/// are already past the upload — their clients never fetch the new member's keys
/// and E2EE messages from the joiner cannot be decrypted (upstream #20487).
#[tokio::test]
async fn test_join_records_device_list_change_for_new_member() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    let bob_id = format!("@bob_{id}:localhost");
    let bob_name = format!("bob_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;
    create_test_user(&pool, &bob_id, &bob_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache);

    let room_val = room_service
        .lifecycle
        .create_room(&alice_id, CreateRoomConfig { visibility: Some("public".to_string()), ..Default::default() })
        .await
        .expect("room creation should succeed");
    let room_id = room_val["room_id"].as_str().expect("room_id should be present");

    let device_storage = synapse_storage::device::DeviceStorage::new(&pool);
    let before = device_storage
        .get_max_device_list_stream_id_for_user(&bob_id)
        .await
        .expect("device list stream id should load");

    room_service.membership.join_room(room_id, &bob_id).await.expect("join_room should succeed");

    let after = device_storage
        .get_max_device_list_stream_id_for_user(&bob_id)
        .await
        .expect("device list stream id should load");
    assert!(after > before, "the join must record a new device-list change for the joiner");

    let changed = device_storage
        .get_device_list_changed_users(before, after, &alice_id)
        .await
        .expect("changed users should load");
    assert!(changed.contains(&bob_id), "alice's sync must report bob's device list as changed: {changed:?}");
}

#[tokio::test]
async fn test_send_message_success() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig::default();
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();

    let content = json!({"msgtype": "m.text", "body": "Hello world"});
    let result = room_service.messaging.send_message(room_id, &alice_id, "m.room.message", &content).await;
    assert!(result.is_ok());
    let val = result.unwrap();
    assert!(val["event_id"].as_str().unwrap().starts_with('$'));

    let messages = room_service.messaging.get_room_messages(room_id, &alice_id, None, 10, "b").await.unwrap();
    let chunk = messages["chunk"].as_array().unwrap();
    let event = chunk
        .iter()
        .find(|event| event["type"] == "m.room.message")
        .expect("timeline should include m.room.message event");
    assert_eq!(event["content"]["body"], "Hello world");
    assert_eq!(event["sender"], alice_id);
}

#[tokio::test]
async fn test_get_room_messages_supports_sync_prev_batch_token() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig::default();
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();
    let base_ts = current_timestamp_millis() + 10_000;

    for ts in [base_ts + 1000, base_ts + 2000, base_ts + 3000] {
        room_service
            .messaging
            .create_event(
                CreateEventParams {
                    event_id: format!("$timeline_{id}_{ts}:localhost"),
                    room_id: room_id.to_string(),
                    user_id: alice_id.clone(),
                    event_type: "m.room.message".to_string(),
                    content: json!({"msgtype": "m.text", "body": format!("msg-{ts}")}),
                    state_key: None,
                    origin_server_ts: ts,
                    redacts: None,
                },
                None,
            )
            .await
            .unwrap();
    }

    let messages = room_service
        .messaging
        .get_room_messages(room_id, &alice_id, Some((base_ts + 3000, None)), 2, "b")
        .await
        .unwrap();

    assert_eq!(messages["start"], format!("t{}", base_ts + 3000));
    // ISSUE-06：end token 为复合游标 t{ts}_{stream}，ts 部分与页尾事件一致
    let end_token = messages["end"].as_str().unwrap();
    assert!(
        end_token.starts_with(&format!("t{}_", base_ts + 1000)),
        "end token should be composite with ts={}, got {end_token}",
        base_ts + 1000
    );

    let chunk = messages["chunk"].as_array().unwrap();
    assert_eq!(chunk.len(), 2);
    assert_eq!(chunk[0]["origin_server_ts"], base_ts + 2000);
    assert_eq!(chunk[1]["origin_server_ts"], base_ts + 1000);
    assert_eq!(chunk[0]["content"]["body"], format!("msg-{}", base_ts + 2000));
    assert_eq!(chunk[1]["content"]["body"], format!("msg-{}", base_ts + 1000));
}

/// ISSUE-03: 相同 txn_id 的重试必须返回同一 event_id，且房间内只产生一条事件。
/// 去重由 DB 唯一约束兜底（room_event_txn_dedup），不再依赖 1h TTL 缓存。
#[tokio::test]
async fn test_send_message_with_txn_dedups_retries() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig::default();
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();

    let content = json!({"msgtype": "m.text", "body": "dedup me"});
    let first = room_service
        .messaging
        .send_message_with_txn(room_id, &alice_id, "m.room.message", &content, "txn-dedup-1")
        .await
        .unwrap();
    let second = room_service
        .messaging
        .send_message_with_txn(room_id, &alice_id, "m.room.message", &content, "txn-dedup-1")
        .await
        .unwrap();

    assert_eq!(first["event_id"], second["event_id"], "same txn_id must return the same event_id");

    let messages = room_service.messaging.get_room_messages(room_id, &alice_id, None, 50, "b").await.unwrap();
    let message_events: Vec<_> =
        messages["chunk"].as_array().unwrap().iter().filter(|event| event["type"] == "m.room.message").collect();
    assert_eq!(message_events.len(), 1, "room must contain exactly one m.room.message, got {message_events:?}");

    // 不同 txn_id 正常产生新事件
    let third = room_service
        .messaging
        .send_message_with_txn(room_id, &alice_id, "m.room.message", &content, "txn-dedup-2")
        .await
        .unwrap();
    assert_ne!(first["event_id"], third["event_id"], "different txn_id must create a new event");
}

/// BE-08：同一 `txn_id` 的**并发**重发必须全部返回 200 与同一个 `event_id`。
///
/// v3+ 房间的 event_id 由内容哈希（reference hash）决定；两个并发请求读到同一个
/// `prev_events` / `depth` / `origin_server_ts` 时会算出同一个 event_id，后到者在
/// `events` 主键上冲突。修复前这个冲突会以 500 `M_UNKNOWN` 冒出去（本机复现率约
/// 11%），尽管数据本身幂等。修复后必须回放已提交胜者的 event_id。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_concurrent_same_txn_returns_committed_winner() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    create_test_user(&pool, &alice_id, &format!("alice_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = Arc::new(create_room_service_with_finalizing_writer(&pool, cache));

    let config = CreateRoomConfig { room_version: Some("12".to_string()), ..Default::default() };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.expect("create_room must succeed");
    let room_id = room_val["room_id"].as_str().unwrap().to_string();

    // 暖场消息：让所有并发请求读到同一个 prev_events / depth，从而算出同一个
    // reference-hash event_id —— 这正是 BE-08 的触发条件。
    let warmup = room_service
        .messaging
        .send_message_with_txn(
            &room_id,
            &alice_id,
            "m.room.message",
            &json!({"msgtype": "m.text", "body": "warmup"}),
            "txn-be08-warmup",
        )
        .await
        .expect("warm-up send must succeed");
    let warmup_event_id = warmup["event_id"].as_str().expect("warm-up event_id").to_string();

    // 确定性触发 `pk_events` 冲突（而不是只撞 dedup marker）：`send_message` 用
    // `next_event_ts(now, max_ts) = now.max(max_ts + 1)` 决定新事件的 `origin_server_ts`。
    // 把暖场事件的 ts 推到未来后，`max_ts + 1` 恒大于墙上时钟 ⇒ 所有并发请求算出
    // **同一个** `origin_server_ts` ⇒ 同一个 reference-hash event_id ⇒ 后到者必定在
    // `events` 主键上相撞。否则每个请求各取自己的时钟毫秒，冲突只是偶发（生产 11%）。
    let future_ts = current_timestamp_millis() + 10 * 60 * 1000;
    sqlx::query("UPDATE events SET origin_server_ts = $1 WHERE event_id = $2")
        .bind(future_ts)
        .bind(&warmup_event_id)
        .execute(pool.as_ref())
        .await
        .expect("failed to bump the warm-up event origin_server_ts");

    // 并发数刻意远低于测试池容量（默认 10 条连接）：每个请求在同一时刻要占用两条
    // 连接（事务一条 + 元数据读一条），并发一高就会在池上排队，导致部分请求在胜者
    // 提交后才读 `max_ts`，从而算出**不同**的 `origin_server_ts` 并绕过 `pk_events`
    // 冲突。4 条并发 ≤ 8 条连接，能保证所有请求都在任何提交之前完成 `max_ts` 读取。
    const CONCURRENT: usize = 4;
    let barrier = Arc::new(tokio::sync::Barrier::new(CONCURRENT));
    let mut handles = Vec::with_capacity(CONCURRENT);
    for _ in 0..CONCURRENT {
        let service = room_service.clone();
        let barrier = barrier.clone();
        let room_id = room_id.clone();
        let alice_id = alice_id.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            service
                .messaging
                .send_message_with_txn(
                    &room_id,
                    &alice_id,
                    "m.room.message",
                    &json!({"msgtype": "m.text", "body": "concurrent dedup"}),
                    "txn-be08-race",
                )
                .await
        }));
    }

    let mut event_ids = Vec::with_capacity(CONCURRENT);
    for handle in handles {
        let result = handle.await.expect("concurrent send task panicked");
        let value = result.expect("concurrent duplicate txn must not return an error");
        event_ids.push(value["event_id"].as_str().expect("event_id must be a string").to_string());
    }

    let winner = event_ids.first().expect("at least one result").clone();
    assert!(
        event_ids.iter().all(|event_id| *event_id == winner),
        "all concurrent duplicates must return the same event_id, got {event_ids:?}"
    );

    let messages = room_service.messaging.get_room_messages(&room_id, &alice_id, None, 50, "b").await.unwrap();
    let matched: Vec<_> = messages["chunk"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "m.room.message" && event["content"]["body"] == "concurrent dedup")
        .collect();
    assert_eq!(matched.len(), 1, "concurrent duplicates must persist exactly one event, got {matched:?}");
}

#[tokio::test]
async fn test_get_room_messages_supports_forward_pagination_from_stream_token() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig::default();
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();
    let base_ts = current_timestamp_millis() + 10_000;

    for ts in [base_ts + 1000, base_ts + 2000, base_ts + 3000] {
        room_service
            .messaging
            .create_event(
                CreateEventParams {
                    event_id: format!("$forward_timeline_{id}_{ts}:localhost"),
                    room_id: room_id.to_string(),
                    user_id: alice_id.clone(),
                    event_type: "m.room.message".to_string(),
                    content: json!({"msgtype": "m.text", "body": format!("msg-{ts}")}),
                    state_key: None,
                    origin_server_ts: ts,
                    redacts: None,
                },
                None,
            )
            .await
            .unwrap();
    }

    let messages = room_service
        .messaging
        .get_room_messages(room_id, &alice_id, Some((base_ts + 1000, None)), 2, "f")
        .await
        .unwrap();

    assert_eq!(messages["start"], format!("t{}", base_ts + 1000));
    // ISSUE-06：end token 为复合游标 t{ts}_{stream}，ts 部分与页尾事件一致
    let end_token = messages["end"].as_str().unwrap();
    assert!(
        end_token.starts_with(&format!("t{}_", base_ts + 3000)),
        "end token should be composite with ts={}, got {end_token}",
        base_ts + 3000
    );

    let chunk = messages["chunk"].as_array().unwrap();
    assert_eq!(chunk.len(), 2);
    assert_eq!(chunk[0]["origin_server_ts"], base_ts + 2000);
    assert_eq!(chunk[1]["origin_server_ts"], base_ts + 3000);
    assert_eq!(chunk[0]["content"]["body"], format!("msg-{}", base_ts + 2000));
    assert_eq!(chunk[1]["content"]["body"], format!("msg-{}", base_ts + 3000));
}

#[tokio::test]
async fn test_invite_user_success() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    let bob_id = format!("@bob_{id}:localhost");
    let bob_name = format!("bob_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;
    create_test_user(&pool, &bob_id, &bob_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig::default();
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();

    let result = room_service.membership.invite_user(room_id, &alice_id, &bob_id, None).await;
    assert!(result.is_ok(), "invite_user failed: {:?}", result.err());

    let member_storage = RoomMemberStorage::new(&pool, "localhost");
    let member = member_storage.get_member(room_id, &bob_id).await.unwrap().unwrap();
    assert_eq!(member.membership, "invite");
}

#[tokio::test]
async fn test_invite_user_service_layer_enforces_space_creator() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let creator_id = format!("@space_creator_{id}:localhost");
    let member_id = format!("@space_member_{id}:localhost");
    let target_id = format!("@space_target_{id}:localhost");
    create_test_user(&pool, &creator_id, &format!("space_creator_{id}")).await;
    create_test_user(&pool, &member_id, &format!("space_member_{id}")).await;
    create_test_user(&pool, &target_id, &format!("space_target_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service_with_production_membership_writes(&pool, cache);
    let room_val = room_service.lifecycle.create_room(&creator_id, CreateRoomConfig::default()).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();

    // 普通成员拥有房间邀请权限，但不是空间创建者。
    room_service.membership.invite_user(room_id, &creator_id, &member_id, None).await.unwrap();
    room_service.membership.join_room(room_id, &member_id).await.unwrap();

    sqlx::query(
        "INSERT INTO spaces (space_id, room_id, creator, join_rule, visibility, is_public, created_ts) \
         VALUES ($1, $1, $2, 'invite', 'private', FALSE, $3)",
    )
    .bind(room_id)
    .bind(&creator_id)
    .bind(current_timestamp_millis())
    .execute(pool.as_ref())
    .await
    .unwrap();

    let result = room_service.membership.invite_user(room_id, &member_id, &target_id, None).await;
    let err = result.expect_err("non-creator must not bypass the space invite guard at the service layer");
    assert!(
        err.message.contains("space creator"),
        "service-layer rejection must come from the space creator guard, got: {}",
        err.message
    );

    let member_storage = RoomMemberStorage::new(&pool, "localhost");
    assert!(
        member_storage.get_member(room_id, &target_id).await.unwrap().is_none(),
        "rejected service-layer invite must not persist a membership"
    );
}

#[tokio::test]
async fn test_invite_user_enqueues_appservice_membership_event() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    let bob_id = format!("@bob_{id}:localhost");
    let bob_name = format!("bob_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;
    create_test_user(&pool, &bob_id, &bob_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let as_id = format!("invite-bridge-{id}");
    let storage = ApplicationServiceStorage::new(&pool);
    let manager = register_test_appservice(&pool, &as_id).await;
    let room_service = create_room_service_with_appservice(&pool, cache, manager);

    let room_val = room_service
        .lifecycle
        .create_room(&alice_id, CreateRoomConfig::default())
        .await
        .expect("room creation should succeed");
    let room_id = room_val["room_id"].as_str().expect("room_id should be present");

    let before_member_events = storage
        .get_pending_events(&as_id, 64)
        .await
        .expect("pending events should load")
        .into_iter()
        .filter(|event| event.event_type == "m.room.member")
        .count();

    room_service.membership.invite_user(room_id, &alice_id, &bob_id, None).await.expect("invite_user should succeed");

    let after_member_events = storage
        .get_pending_events(&as_id, 64)
        .await
        .expect("pending events should load")
        .into_iter()
        .filter(|event| event.event_type == "m.room.member")
        .count();

    assert_eq!(after_member_events, before_member_events + 1);
}

#[tokio::test]
async fn test_ban_user_success() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    let bob_id = format!("@bob_{id}:localhost");
    let bob_name = format!("bob_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;
    create_test_user(&pool, &bob_id, &bob_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig::default();
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();

    let result = room_service.membership.ban_user(room_id, &bob_id, &alice_id, Some("Spam")).await;
    assert!(result.is_ok(), "ban_user failed: {:?}", result.err());

    let member_storage = RoomMemberStorage::new(&pool, "localhost");
    let member = member_storage.get_member(room_id, &bob_id).await.unwrap().unwrap();
    assert_eq!(member.membership, "ban");
    assert_eq!(member.banned_by, Some(alice_id));
}

/// AUDIT-2026-07 S5 缺口3: inviting a currently-banned user must be rejected by
/// the membership-transition rulebook (previously allowed).
#[tokio::test]
async fn test_invite_banned_user_is_rejected() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let bob_id = format!("@bob_{id}:localhost");
    create_test_user(&pool, &alice_id, &format!("alice_{id}")).await;
    create_test_user(&pool, &bob_id, &format!("bob_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());
    let room_val = room_service.lifecycle.create_room(&alice_id, CreateRoomConfig::default()).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();

    room_service.membership.ban_user(room_id, &bob_id, &alice_id, Some("spam")).await.expect("ban should succeed");

    let result = room_service.membership.invite_user(room_id, &alice_id, &bob_id, None).await;
    assert!(result.is_err(), "inviting a banned user must be rejected, got: {result:?}");
}

/// AUDIT-2026-07 S5 缺口4: kicking a user who is not currently in the room
/// (never joined) must be rejected (previously a silent no-op success).
#[tokio::test]
async fn test_kick_non_member_is_rejected() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let bob_id = format!("@bob_{id}:localhost");
    create_test_user(&pool, &alice_id, &format!("alice_{id}")).await;
    create_test_user(&pool, &bob_id, &format!("bob_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());
    let room_val = room_service.lifecycle.create_room(&alice_id, CreateRoomConfig::default()).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();

    let result = room_service.membership.kick_user(room_id, &bob_id, &alice_id, Some("bye")).await;
    let err = result.expect_err("kicking a non-member must be rejected");
    // BIZ-02：与 Synapse 对齐，权限语义错误返回 403 而不是 400。
    assert!(err.is_forbidden(), "kicking a non-member must be M_FORBIDDEN, got: {err:?}");
}

/// BIZ-03：`/forget` 对齐 Synapse——join 状态必须拒绝；leave / ban / 已 forget
/// 都要能成功（含幂等重复调用），无投影时按幂等成功处理而不是 404。
/// 上游 #20501 起 pending `invite` 也必须拒绝（见
/// `api_room_access_semantics_tests::room_access_semantics_forget_rejected_with_pending_invite_off_room`）。
#[tokio::test]
async fn test_forget_room_matches_synapse_semantics() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let bob_id = format!("@bob_{id}:localhost");
    create_test_user(&pool, &alice_id, &format!("alice_{id}")).await;
    create_test_user(&pool, &bob_id, &format!("bob_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache);
    let config = CreateRoomConfig { visibility: Some("public".to_string()), ..Default::default() };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap().to_string();

    room_service.membership.join_room(&room_id, &bob_id).await.expect("bob join");

    let joined_forget = room_service.membership.forget_room(&room_id, &bob_id).await;
    let err = joined_forget.expect_err("forgetting a joined room must be rejected");
    assert!(err.is_bad_request(), "joined forget must be 400, got: {err:?}");

    room_service.membership.leave_room(&room_id, &bob_id).await.expect("bob leave");
    room_service.membership.forget_room(&room_id, &bob_id).await.expect("leave-state forget must succeed");
    room_service.membership.forget_room(&room_id, &bob_id).await.expect("repeated forget must be idempotent");

    // 被 ban 的房间也必须允许 forget；用独立房间避免依赖 forget 后的 rejoin 语义。
    let ban_room_val = room_service
        .lifecycle
        .create_room(&alice_id, CreateRoomConfig { visibility: Some("public".to_string()), ..Default::default() })
        .await
        .unwrap();
    let ban_room_id = ban_room_val["room_id"].as_str().unwrap().to_string();
    room_service.membership.join_room(&ban_room_id, &bob_id).await.expect("bob join ban room");
    room_service.membership.ban_user(&ban_room_id, &bob_id, &alice_id, Some("spam")).await.expect("ban bob");
    room_service.membership.forget_room(&ban_room_id, &bob_id).await.expect("banned-state forget must succeed");
}

/// AUDIT-2026-07 S5 缺口4: unbanning a user who is not currently banned must be
/// rejected (previously a silent no-op success).
#[tokio::test]
async fn test_unban_non_banned_user_is_rejected() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let bob_id = format!("@bob_{id}:localhost");
    create_test_user(&pool, &alice_id, &format!("alice_{id}")).await;
    create_test_user(&pool, &bob_id, &format!("bob_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());
    let room_val = room_service.lifecycle.create_room(&alice_id, CreateRoomConfig::default()).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap();

    let result = room_service.membership.unban_user(room_id, &bob_id, &alice_id, None).await;
    assert!(result.is_err(), "unbanning a non-banned user must be rejected, got: {result:?}");
}

/// Regression test for B-1.3: `upgrade_room` must invite former local members
/// to the replacement room concurrently. With N=50 former members the upgrade
/// must complete and produce an `m.room.member` invite event for each one.
///
/// Pre-fix: serial `for invitee_id in &members_to_invite { invite_user() }` loop
/// meant a large room's upgrade wall-clock time grew linearly with member count.
/// Post-fix: `futures::future::join_all` over local invitees + `buffer_unordered`
/// over remote invitees. The wall-clock invariant here is correctness — every
/// former member must end up invited — not raw throughput (timing tests are
/// flaky in CI).
#[tokio::test]
async fn test_upgrade_room_invites_all_former_local_members() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    // Create the old room and have Alice join it.
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig { room_version: Some("12".to_string()), ..Default::default() };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let old_room_id = room_val["room_id"].as_str().unwrap().to_string();

    // Create N former local members and have each join the old room directly
    // (bypassing the join-rules check by inserting the membership rows).
    let mut former_member_ids: Vec<String> = Vec::new();
    for i in 0..50 {
        let uid = format!("@former_{i}_{id}:localhost");
        let uname = format!("former_{i}_{id}");
        create_test_user(&pool, &uid, &uname).await;
        // Insert a join membership row directly so the old room's joined
        // member set includes these users when upgrade_room reads them.
        sqlx::query(
            r#"
            INSERT INTO room_memberships (room_id, user_id, membership, event_id)
            VALUES ($1, $2, 'join', $3)
            ON CONFLICT (room_id, user_id) DO NOTHING
            "#,
        )
        .bind(&old_room_id)
        .bind(&uid)
        .bind(format!("$fake-join-{i}-{id}:localhost"))
        .execute(pool.as_ref())
        .await
        .expect("Failed to seed former-member join row");
        former_member_ids.push(uid);
    }

    // Upgrade the room. With the concurrent path, the upgrade completes
    // and all former local members end up invited to the replacement room.
    let new_room_id =
        room_service.upgrade_room(&old_room_id, "12", &alice_id, &[]).await.expect("upgrade_room should succeed");

    let pool_arc = Arc::clone(&pool);
    let member_storage = RoomMemberStorage::new(&pool_arc, "localhost");
    for former in &former_member_ids {
        let memberships = member_storage
            .get_room_members(&new_room_id, "invite")
            .await
            .expect("get_room_members(invite) should succeed");
        assert!(
            memberships.iter().any(|m| m.user_id == *former),
            "former member {former} should be invited to replacement room {new_room_id}"
        );
    }
}

/// PRF-08: `upgrade_room` must carry the old room's **local aliases** onto the
/// replacement. This is also the invariant the tombstone-failure rollback in
/// `upgrade_room` relies on: rolling back is the same "list the room's aliases,
/// move them" pass in the opposite direction, and the replacement starts with no
/// alias rows of its own (`create_room` copies `m.room.canonical_alias` state
/// only), so the reverse pass can only touch aliases this upgrade moved.
#[tokio::test]
async fn test_upgrade_room_moves_local_aliases_to_replacement() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig { room_version: Some("12".to_string()), ..Default::default() };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let old_room_id = room_val["room_id"].as_str().unwrap().to_string();

    let storage = RoomStorage::new(&pool);
    let alias = format!("#upgrade-alias-{id}:localhost");
    storage.set_room_alias(&old_room_id, &alias, &alice_id).await.expect("set_room_alias should succeed");

    let new_room_id =
        room_service.upgrade_room(&old_room_id, "12", &alice_id, &[]).await.expect("upgrade_room should succeed");

    let old_aliases = storage.get_room_aliases(&old_room_id).await.expect("listing the old room's aliases");
    assert!(old_aliases.is_empty(), "old room must not keep its aliases after the upgrade, got {old_aliases:?}");
    let new_aliases = storage.get_room_aliases(&new_room_id).await.expect("listing the replacement's aliases");
    assert_eq!(new_aliases, vec![alias], "the replacement room must own the old room's alias");
}

/// Regression test for P1-1 (`D-100` deleted the old `copy_room_state` and
/// nothing replaced it): the replacement room must inherit the old room's
/// user-visible state. Pre-fix every upgrade passed `preset: private_chat` and
/// copied nothing, so a public room came back invite-only and space type /
/// avatar / guest access were lost.
#[tokio::test]
async fn test_upgrade_room_inherits_join_rules_and_state() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let config = CreateRoomConfig {
        room_version: Some("12".to_string()),
        preset: Some("public_chat".to_string()),
        name: Some("Old Name".to_string()),
        initial_state: Some(vec![
            json!({
                "type": "m.room.avatar",
                "state_key": "",
                "content": { "url": "mxc://localhost/old-avatar" },
            }),
            json!({
                "type": "m.room.guest_access",
                "state_key": "",
                "content": { "guest_access": "can_join" },
            }),
        ]),
        ..Default::default()
    };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let old_room_id = room_val["room_id"].as_str().unwrap().to_string();

    let new_room_id =
        room_service.upgrade_room(&old_room_id, "12", &alice_id, &[]).await.expect("upgrade_room should succeed");

    // `rooms.join_rule` follows the copied `m.room.join_rules` (create.rs's
    // `initial_join_rule`), so both the state event and the row agree.
    let new_room = room_service.get_room(&new_room_id).await.expect("new room should exist");
    assert_eq!(new_room["join_rule"], "public", "a public room must not become invite-only on upgrade, got {new_room}");

    let event_storage = EventStorage::new(&pool, "localhost".to_string());
    let state = event_storage.get_state_events(&new_room_id).await.expect("state read");
    let content_of = |event_type: &str| {
        state.iter().find(|e| e.event_type.as_deref() == Some(event_type)).map(|e| e.content.clone())
    };

    assert_eq!(
        content_of("m.room.join_rules").and_then(|c| c.get("join_rule").cloned()),
        Some(json!("public")),
        "join rules must be copied"
    );
    assert_eq!(
        content_of("m.room.avatar").and_then(|c| c.get("url").cloned()),
        Some(json!("mxc://localhost/old-avatar")),
        "avatar must be copied"
    );
    assert_eq!(
        content_of("m.room.guest_access").and_then(|c| c.get("guest_access").cloned()),
        Some(json!("can_join")),
        "guest access must be copied"
    );
}

/// §10.3-2 防回归：`UPGRADE_MIGRATED_STATE_TYPES` 是「房间升级要转移哪些状态」的
/// 单一真相源。本用例遍历该清单，为每一种类型在原房间写一条带唯一探针的状态，
/// 升级后逐条断言新房间里该类型仍存在、且内容就是原房间那一条。
///
/// 这样新增一个类型而 `upgrade_room` 没有真的复制它 ⇒ 这里直接红；反之从清单里
/// 删掉某一项，覆盖也随之少一项，判据不会静默缩小。
#[tokio::test]
async fn test_upgrade_transfers_every_listed_state_type() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    // Production wires the event writer through `GraphMetadataWriter`, which is
    // what persists `prev_events` (the DAG source of truth since STO-34a). The
    // raw `EventStorage` writer does not, so every event would look like a DAG
    // tip and `upgrade_room`'s join would appear to fork the creation chain —
    // an artifact of the test harness.
    let room_service = create_room_service_with_finalizing_writer(&pool, cache.clone());

    // 每种类型都带同一个探针字段，用来证明复制的是「原房间那一条」而不是默认值。
    let seeded: Vec<serde_json::Value> = UPGRADE_MIGRATED_STATE_TYPES
        .iter()
        .map(|event_type| {
            let mut content = json!({ "com.hula.upgrade_probe": event_type });
            let state_key = match *event_type {
                // 带状态键的类型给出非空键，其余用空串。
                "m.space.child" | "m.space.parent" | "m.rtc.slot" => format!("key-{event_type}"),
                _ => String::new(),
            };
            match *event_type {
                // create 路径会读取 join_rule 回写 `rooms.join_rule`，给一个合法值。
                "m.room.join_rules" => content["join_rule"] = json!("public"),
                "m.room.guest_access" => content["guest_access"] = json!("can_join"),
                "m.room.history_visibility" => content["history_visibility"] = json!("world_readable"),
                "m.room.encryption" => content["algorithm"] = json!("m.megolm.v1.aes-sha2"),
                "m.room.server_acl" => content["allow"] = json!(["*"]),
                "m.room.avatar" => content["url"] = json!("mxc://localhost/upgrade-avatar"),
                "m.space.child" | "m.space.parent" => content["via"] = json!(["localhost"]),
                _ => {}
            }
            json!({ "type": event_type, "state_key": state_key, "content": content })
        })
        .collect();

    let config = CreateRoomConfig {
        room_version: Some("12".to_string()),
        preset: Some("public_chat".to_string()),
        initial_state: Some(seeded),
        ..Default::default()
    };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let old_room_id = room_val["room_id"].as_str().unwrap().to_string();

    let new_room_id =
        room_service.upgrade_room(&old_room_id, "12", &alice_id, &[]).await.expect("upgrade_room should succeed");

    let event_storage = EventStorage::new(&pool, "localhost".to_string());
    let state = event_storage.get_state_events(&new_room_id).await.expect("state read");

    for event_type in UPGRADE_MIGRATED_STATE_TYPES {
        let event = state.iter().find(|e| e.event_type.as_deref() == Some(event_type)).unwrap_or_else(|| {
            panic!("upgrade dropped `{event_type}`: UPGRADE_MIGRATED_STATE_TYPES 列了它，新房间里却没有")
        });
        assert_eq!(
            event.content.get("com.hula.upgrade_probe").and_then(|v| v.as_str()),
            Some(event_type),
            "`{event_type}` 被复制了，但内容不是原房间那一条"
        );
    }
}

#[tokio::test]
async fn test_upgrade_room_enqueues_tombstone_and_replacement_create_events() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let as_id = format!("upgrade-bridge-{id}");
    let storage = ApplicationServiceStorage::new(&pool);
    let manager = register_test_appservice(&pool, &as_id).await;
    let room_service = create_room_service_with_appservice(&pool, cache, manager);

    let room_val = room_service
        .lifecycle
        .create_room(&alice_id, CreateRoomConfig::default())
        .await
        .expect("room creation should succeed");
    let old_room_id = room_val["room_id"].as_str().expect("room_id should be present").to_string();

    let before_pending = storage.get_pending_events(&as_id, 256).await.expect("pending events should load");
    let before_create_events = before_pending.iter().filter(|event| event.event_type == "m.room.create").count();
    let before_tombstone_events = before_pending.iter().filter(|event| event.event_type == "m.room.tombstone").count();

    let new_room_id =
        room_service.upgrade_room(&old_room_id, "12", &alice_id, &[]).await.expect("upgrade_room should succeed");

    let after_pending = storage.get_pending_events(&as_id, 256).await.expect("pending events should load");
    let after_create_events = after_pending.iter().filter(|event| event.event_type == "m.room.create").count();
    let after_tombstone_events = after_pending.iter().filter(|event| event.event_type == "m.room.tombstone").count();

    assert_eq!(after_create_events, before_create_events + 1);
    assert_eq!(after_tombstone_events, before_tombstone_events + 1);
    assert!(after_pending.iter().any(|event| event.event_type == "m.room.tombstone" && event.room_id == old_room_id));
    assert!(after_pending.iter().any(|event| event.event_type == "m.room.create" && event.room_id == new_room_id));
}

#[tokio::test]
async fn test_appservice_successful_delivery_completes_transaction_and_marks_event_processed() {
    let pool = crate::require_test_pool().await;

    let mock_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&mock_server).await;

    let manager = create_test_appservice_manager(&pool);

    let as_id = format!("successful-delivery-bridge-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: as_id.clone(),
            url: Some(mock_server.uri()),
            as_token: format!("as_token_{as_id}"),
            hs_token: format!("hs_token_{as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("successful bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [{"exclusive": false, "regex": "^@alice:localhost$"}],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!background-test:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("appservice registration should succeed");

    manager
        .push_event(
            &as_id,
            "!success-test:localhost",
            "m.room.message",
            "@alice:localhost",
            json!({
                "msgtype": "m.text",
                "body": "successful delivery should complete transaction"
            }),
            None,
        )
        .await
        .expect("event enqueue should succeed");

    let dispatched = manager.process_pending_for_service(&as_id, 16).await.expect("delivery should succeed");
    assert_eq!(dispatched, 1);

    let pending_transactions = ApplicationServiceStorage::new(&pool)
        .get_pending_transactions(&as_id)
        .await
        .expect("pending transactions should load");
    assert!(pending_transactions.is_empty(), "successful delivery should complete the transaction");

    let pending_events =
        ApplicationServiceStorage::new(&pool).get_pending_events(&as_id, 10).await.expect("pending events should load");
    assert!(pending_events.is_empty(), "successful delivery should mark pending events as processed");

    let delivery_status = manager
        .get_state(&as_id, "delivery_status")
        .await
        .expect("delivery status lookup should succeed")
        .expect("delivery status should be persisted");
    assert_eq!(delivery_status.state_value, "up");

    let service =
        manager.get(&as_id).await.expect("service lookup should succeed").expect("service should still exist");
    assert!(service.is_enabled, "successful delivery should keep service enabled");

    let requests = mock_server.received_requests().await.expect("wiremock requests should be available");
    assert_eq!(requests.len(), 1, "sender should emit exactly one HTTP transaction");
    assert_eq!(requests[0].method.as_str(), "PUT");
    assert!(requests[0].url.path().starts_with("/transactions/"));

    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).expect("request body should be valid json");
    let events = body["events"].as_array().expect("events payload should be an array");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["room_id"], "!success-test:localhost");
    assert_eq!(events[0]["type"], "m.room.message");
}

#[tokio::test]
async fn test_bridge_e2e_send_message_delivers_real_room_event_payload() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());
    let room_val = room_service
        .lifecycle
        .create_room(&alice_id, CreateRoomConfig::default())
        .await
        .expect("room creation should succeed");
    let room_id = room_val["room_id"].as_str().expect("room_id should be present").to_string();

    let mock_server = MockServer::start().await;
    let bridge_as_id = format!("bridge-e2e-{id}");
    let manager = register_test_appservice_with(
        &pool,
        RegisterApplicationServiceRequest {
            as_id: bridge_as_id.clone(),
            url: Some(mock_server.uri()),
            as_token: format!("as_token_{bridge_as_id}"),
            hs_token: format!("hs_token_{bridge_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("bridge e2e".to_string()),
            is_rate_limited: Some(false),
            protocols: Some(vec!["example-bridge".to_string()]),
            namespaces: Some(json!({
                "users": [{"exclusive": false, "regex": format!("^{}$", regex::escape(&alice_id))}],
                "aliases": [],
                "rooms": []
            })),
            api_key: None,
            config: None,
        },
    )
    .await;
    let bridge_room_service = create_room_service_with_appservice(&pool, cache, manager.clone());
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&mock_server).await;

    let content = json!({
        "msgtype": "m.text",
        "body": format!("bridge-e2e-body-{id}")
    });
    let send_result = bridge_room_service
        .messaging
        .send_message(&room_id, &alice_id, "m.room.message", &content)
        .await
        .expect("send_message should succeed");
    let source_event_id = send_result["event_id"].as_str().expect("event id should be returned").to_string();

    let scheduler = Arc::new(ApplicationServiceScheduler::with_options(manager.clone(), 16, 1_000));
    let _ = scheduler.start(tokio_util::sync::CancellationToken::new());

    crate::common::wait_until("appservice bridge 收到一条 transaction", std::time::Duration::from_secs(3), || async {
        let requests = mock_server.received_requests().await.expect("wiremock requests should be available");
        !requests.is_empty()
    })
    .await
    .expect("bridge should receive appservice transaction");

    let requests = mock_server.received_requests().await.expect("wiremock requests should be available");
    assert_eq!(requests.len(), 1, "bridge should receive exactly one transaction");

    let request_body: serde_json::Value =
        serde_json::from_slice(&requests[0].body).expect("request body should be valid json");
    let events = request_body["events"].as_array().expect("events payload should be an array");
    assert_eq!(events.len(), 1);

    let bridge_event = &events[0];
    assert_eq!(bridge_event["event_id"], source_event_id);
    assert_eq!(bridge_event["room_id"], room_id);
    assert_eq!(bridge_event["type"], "m.room.message");
    assert_eq!(bridge_event["sender"], alice_id);
    assert_eq!(bridge_event["content"]["body"], format!("bridge-e2e-body-{id}"));
    assert!(bridge_event["queue_event_id"].as_str().is_some());

    // Transaction completion and queue-event marking are asynchronous steps
    // in the appservice sender. Under parallel-test pressure the second step
    // can lag behind the first (transaction cleared but events not yet marked
    // processed), so retry briefly until both clear.
    crate::common::wait_until(
        "bridge 投递完成后 transaction 清空且队列事件标记为已处理",
        std::time::Duration::from_secs(3),
        || async {
            let pending_transactions = ApplicationServiceStorage::new(&pool)
                .get_pending_transactions(&bridge_as_id)
                .await
                .expect("pending transactions should load");
            let pending_events = ApplicationServiceStorage::new(&pool)
                .get_pending_events(&bridge_as_id, 10)
                .await
                .expect("pending events should load");
            pending_transactions.is_empty() && pending_events.is_empty()
        },
    )
    .await
    .expect("successful bridge delivery should complete transaction and mark queue events processed within 3s");

    let delivery_status = manager
        .get_state(&bridge_as_id, "delivery_status")
        .await
        .expect("delivery status lookup should succeed")
        .expect("delivery status should be persisted");
    assert_eq!(delivery_status.state_value, "up");
}

#[tokio::test]
async fn test_bridge_e2e_membership_events_deliver_real_room_member_payloads() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    let bob_id = format!("@bob_{id}:localhost");
    let bob_name = format!("bob_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;
    create_test_user(&pool, &bob_id, &bob_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());
    let room_val = room_service
        .lifecycle
        .create_room(&alice_id, CreateRoomConfig::default())
        .await
        .expect("room creation should succeed");
    let room_id = room_val["room_id"].as_str().expect("room_id should be present").to_string();

    let mock_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&mock_server).await;

    let bridge_as_id = format!("bridge-membership-e2e-{id}");
    let manager = register_test_appservice_with(
        &pool,
        RegisterApplicationServiceRequest {
            as_id: bridge_as_id.clone(),
            url: Some(mock_server.uri()),
            as_token: format!("as_token_{bridge_as_id}"),
            hs_token: format!("hs_token_{bridge_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("bridge membership e2e".to_string()),
            is_rate_limited: Some(false),
            protocols: Some(vec!["example-bridge".to_string()]),
            namespaces: Some(json!({
                "users": [{"exclusive": false, "regex": format!("^{}$", regex::escape(&bob_id))}],
                "aliases": [],
                "rooms": []
            })),
            api_key: None,
            config: None,
        },
    )
    .await;
    let bridge_room_service = create_room_service_with_appservice(&pool, cache, manager.clone());

    bridge_room_service
        .membership
        .invite_user(&room_id, &alice_id, &bob_id, None)
        .await
        .expect("invite_user should succeed");
    bridge_room_service.membership.join_room(&room_id, &bob_id).await.expect("join_room should succeed");

    let dispatched =
        manager.process_pending_for_service(&bridge_as_id, 16).await.expect("membership delivery should succeed");
    assert_eq!(dispatched, 2, "invite and join membership events should be dispatched in one batch");

    let requests = mock_server.received_requests().await.expect("wiremock requests should be available");
    assert_eq!(requests.len(), 1, "membership batch should produce exactly one transaction");

    let request_body: serde_json::Value =
        serde_json::from_slice(&requests[0].body).expect("request body should be valid json");
    let events = request_body["events"].as_array().expect("events payload should be an array");
    let membership_events: Vec<&serde_json::Value> = events
        .iter()
        .filter(|event| event["type"] == "m.room.member" && event["room_id"] == room_id && event["state_key"] == bob_id)
        .collect();
    assert_eq!(membership_events.len(), 2, "bridge should receive invite and join member events");
    assert!(membership_events
        .iter()
        .any(|event| { event["sender"] == alice_id && event["content"]["membership"] == "invite" }));
    assert!(membership_events
        .iter()
        .any(|event| { event["sender"] == bob_id && event["content"]["membership"] == "join" }));
    assert!(
        membership_events.iter().all(|event| event["queue_event_id"].as_str().is_some()),
        "membership payload should keep queue_event_id"
    );

    let pending_events = ApplicationServiceStorage::new(&pool)
        .get_pending_events(&bridge_as_id, 16)
        .await
        .expect("pending events should load");
    assert!(pending_events.is_empty(), "successful bridge delivery should drain membership pending queue");

    let delivery_status = manager
        .get_state(&bridge_as_id, "delivery_status")
        .await
        .expect("delivery status lookup should succeed")
        .expect("delivery status should be persisted");
    assert_eq!(delivery_status.state_value, "up");
}

#[tokio::test]
async fn test_appservice_background_sender_flushes_pending_queue() {
    let pool = crate::require_test_pool().await;

    let mock_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&mock_server).await;

    let manager = Arc::new(ApplicationServiceManager::new(
        Arc::new(ApplicationServiceStorage::new(&pool)),
        Arc::new(EventStorage::new(&pool, "localhost".to_string())),
        "localhost".to_string(),
    ));

    let as_id = format!("background-sender-bridge-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: as_id.clone(),
            url: Some(mock_server.uri()),
            as_token: format!("as_token_{as_id}"),
            hs_token: format!("hs_token_{as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("background sender bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [{"exclusive": false, "regex": "@.*:localhost"}],
                "aliases": [],
                "rooms": [{"exclusive": false, "regex": "!.*:localhost"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("appservice registration should succeed");

    manager
        .push_event(
            &as_id,
            "!background-test:localhost",
            "m.room.message",
            "@alice:localhost",
            json!({
                "msgtype": "m.text",
                "body": "background sender should flush pending queue"
            }),
            None,
        )
        .await
        .expect("event enqueue should succeed");

    let scheduler = Arc::new(ApplicationServiceScheduler::with_options(manager.clone(), 16, 1_000));
    let _ = scheduler.start(tokio_util::sync::CancellationToken::new());

    crate::common::wait_until(
        "后台 sender 清空队列并真的发出了请求",
        std::time::Duration::from_secs(3),
        || async {
            let pending = ApplicationServiceStorage::new(&pool)
                .get_pending_events(&as_id, 10)
                .await
                .expect("pending events should load");
            let requests = mock_server.received_requests().await.expect("wiremock requests should be available");
            pending.is_empty() && !requests.is_empty()
        },
    )
    .await
    .expect("background sender should flush queue within timeout");

    let pending_transactions = ApplicationServiceStorage::new(&pool)
        .get_pending_transactions(&as_id)
        .await
        .expect("pending transactions should load");
    assert!(pending_transactions.is_empty(), "background sender should complete transactions");

    let pending_events =
        ApplicationServiceStorage::new(&pool).get_pending_events(&as_id, 10).await.expect("pending events should load");
    assert!(pending_events.is_empty(), "background sender should clear pending events");

    let requests = mock_server.received_requests().await.expect("wiremock requests should be available");
    assert_eq!(requests.len(), 1, "background sender should emit exactly one HTTP transaction");

    let delivery_status = manager
        .get_state(&as_id, "delivery_status")
        .await
        .expect("delivery status lookup should succeed")
        .expect("delivery status should be persisted");
    assert_eq!(delivery_status.state_value, "up");
}

#[tokio::test]
async fn test_appservice_fatal_delivery_failures_disable_service_and_persist_state() {
    let pool = crate::require_test_pool().await;

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(401)).mount(&failing_server).await;

    let manager = Arc::new(ApplicationServiceManager::new(
        Arc::new(ApplicationServiceStorage::new(&pool)),
        Arc::new(EventStorage::new(&pool, "localhost".to_string())),
        "localhost".to_string(),
    ));

    let as_id = format!("fatal-disable-bridge-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{as_id}"),
            hs_token: format!("hs_token_{as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("failing bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [{"exclusive": false, "regex": "@.*:localhost"}],
                "aliases": [],
                "rooms": [{"exclusive": false, "regex": "!.*:localhost"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("appservice registration should succeed");

    manager
        .push_event(
            &as_id,
            "!fatal-test:localhost",
            "m.room.message",
            "@alice:localhost",
            json!({
                "msgtype": "m.text",
                "body": "fatal delivery should disable bridge"
            }),
            None,
        )
        .await
        .expect("event enqueue should succeed");

    let pending_events =
        ApplicationServiceStorage::new(&pool).get_pending_events(&as_id, 10).await.expect("pending events should load");
    assert_eq!(pending_events.len(), 1);

    for attempt in 1..=3 {
        let result = manager.process_pending_for_service(&as_id, 16).await;
        assert!(result.is_err(), "attempt {attempt} should fail");

        if attempt < 3 {
            sqlx::query(
                r"
                UPDATE application_service_transactions
                SET sent_ts = 0
                WHERE as_id = $1 AND completed_ts IS NULL
                ",
            )
            .bind(&as_id)
            .execute(pool.as_ref())
            .await
            .expect("transaction sent_ts rewind should succeed");
        }
    }

    let pending_transactions = ApplicationServiceStorage::new(&pool)
        .get_pending_transactions(&as_id)
        .await
        .expect("pending transactions should load");

    let delivery_status = manager
        .get_state(&as_id, "delivery_status")
        .await
        .expect("delivery status lookup should succeed")
        .expect("delivery status should be persisted");

    let service =
        manager.get(&as_id).await.expect("service lookup should succeed").expect("service should still exist");
    assert!(!service.is_enabled, "service should be disabled after repeated fatal failures");

    let active_services = manager.get_all_active().await.expect("active services lookup should succeed");
    assert!(!active_services.iter().any(|service| service.as_id == as_id));

    assert_eq!(delivery_status.state_value, "disabled");

    let failure_kind = manager
        .get_state(&as_id, "delivery_last_failure_kind")
        .await
        .expect("delivery failure kind lookup should succeed")
        .expect("delivery failure kind should be persisted");
    assert_eq!(failure_kind.state_value, "fatal");

    let disabled_reason = manager
        .get_state(&as_id, "delivery_disabled_reason")
        .await
        .expect("disabled reason lookup should succeed")
        .expect("disabled reason should be persisted");
    assert!(disabled_reason.state_value.contains("threshold reached"));
    assert!(disabled_reason.state_value.contains("401 Unauthorized"));

    assert_eq!(pending_transactions.len(), 1);
    assert_eq!(pending_transactions[0].retry_count, 3);
    assert_eq!(pending_transactions[0].last_error.as_deref(), Some("HTTP 401 Unauthorized: "));
}

#[tokio::test]
async fn test_appservice_scheduler_does_not_block_healthy_service_during_retry_backoff() {
    let pool = crate::require_test_pool().await;

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(503)).mount(&failing_server).await;

    let healthy_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::new(manager.clone());

    let failing_as_id = format!("scheduler-backoff-failing-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: failing_as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{failing_as_id}"),
            hs_token: format!("hs_token_{failing_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("failing bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!scheduler-failing.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("failing appservice registration should succeed");

    let healthy_as_id = format!("scheduler-backoff-healthy-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_as_id.clone(),
            url: Some(healthy_server.uri()),
            as_token: format!("as_token_{healthy_as_id}"),
            hs_token: format!("hs_token_{healthy_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("healthy bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!scheduler-healthy.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy appservice registration should succeed");

    manager
        .push_event(
            &failing_as_id,
            "!scheduler-failing-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "fail once"}),
            None,
        )
        .await
        .expect("failing event enqueue should succeed");
    manager
        .push_event(
            &healthy_as_id,
            "!scheduler-healthy-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "healthy first"}),
            None,
        )
        .await
        .expect("healthy event enqueue should succeed");

    scheduler.run_once().await.expect("first scheduler tick should complete");

    let failing_transactions = ApplicationServiceStorage::new(&pool)
        .get_pending_transactions(&failing_as_id)
        .await
        .expect("failing transactions should load");
    assert_eq!(failing_transactions.len(), 1);
    assert_eq!(failing_transactions[0].retry_count, 1);

    manager
        .push_event(
            &healthy_as_id,
            "!scheduler-healthy-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "healthy second"}),
            None,
        )
        .await
        .expect("second healthy event enqueue should succeed");

    scheduler.run_once().await.expect("second scheduler tick should complete");

    let failing_requests = failing_server.received_requests().await.expect("failing server requests should load");
    let healthy_requests = healthy_server.received_requests().await.expect("healthy server requests should load");
    assert_eq!(failing_requests.len(), 1, "backoff should prevent an immediate second retry");
    assert_eq!(healthy_requests.len(), 2, "healthy AS should continue progressing while another AS is backing off");

    let failing_result = manager
        .get_state(&failing_as_id, "scheduler_last_result")
        .await
        .expect("failing result lookup should succeed")
        .expect("failing result should be persisted");
    assert_eq!(failing_result.state_value, "backoff");

    let failing_txn_state = manager
        .get_state(&failing_as_id, "scheduler_transaction_state")
        .await
        .expect("failing transaction state lookup should succeed")
        .expect("failing transaction state should be persisted");
    assert_eq!(failing_txn_state.state_value, "retry_backoff");

    let failing_backoff_count = manager
        .get_state(&failing_as_id, "scheduler_total_backoff_count")
        .await
        .expect("failing backoff count lookup should succeed")
        .expect("failing backoff count should be persisted");
    assert_eq!(failing_backoff_count.state_value, "1");

    let healthy_success_count = manager
        .get_state(&healthy_as_id, "scheduler_total_success_count")
        .await
        .expect("healthy success count lookup should succeed")
        .expect("healthy success count should be persisted");
    assert_eq!(healthy_success_count.state_value, "2");

    let remaining_healthy_pending = ApplicationServiceStorage::new(&pool)
        .get_pending_events(&healthy_as_id, 10)
        .await
        .expect("healthy pending events should load");
    assert!(remaining_healthy_pending.is_empty(), "healthy AS queue should be drained despite failing peer");
}

/// L1：连续失败达到阈值后，禁用必须落在 `application_services.is_enabled` 上，
/// 而不是进程内的 map——这样重启不会把故障服务静默复活，admin 也能看到。
#[tokio::test]
async fn test_appservice_scheduler_persists_disable_after_consecutive_failures() {
    let pool = crate::require_test_pool().await;

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(503)).mount(&failing_server).await;

    let manager = create_test_appservice_manager(&pool);
    let as_id = format!("scheduler-disable-persist-{}-{}", unique_id(), current_timestamp_millis());

    manager
        .register(RegisterApplicationServiceRequest {
            as_id: as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{as_id}"),
            hs_token: format!("hs_token_{as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("disable persistence bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!scheduler-disable.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("appservice registration should succeed");

    // 模拟「上一个进程已经连续失败 9 次」的持久化现场（阈值是 10）。
    manager
        .set_state(&as_id, "scheduler_consecutive_failures", "9")
        .await
        .expect("seeding the persisted failure count should succeed");

    manager
        .push_event(
            &as_id,
            "!scheduler-disable-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "push over the threshold"}),
            None,
        )
        .await
        .expect("event enqueue should succeed");

    let scheduler = ApplicationServiceScheduler::new(manager.clone());
    scheduler.run_once().await.expect("failing scheduler tick should complete");

    let counter = manager
        .get_state(&as_id, "scheduler_consecutive_failures")
        .await
        .expect("failure count lookup should succeed")
        .expect("failure count should be persisted");
    assert_eq!(counter.state_value, "10", "the counter must be persisted, not kept in memory only");

    let service =
        manager.get(&as_id).await.expect("service lookup should succeed").expect("service should still exist");
    assert!(!service.is_enabled, "hitting the threshold must disable the persisted service row");

    let reason = manager
        .get_state(&as_id, "delivery_disabled_reason")
        .await
        .expect("disabled reason lookup should succeed")
        .expect("a disable reason should be persisted for admins");
    assert!(reason.state_value.contains("disabled by scheduler"), "unexpected reason: {}", reason.state_value);

    let active = manager.get_all_active().await.expect("active services lookup should succeed");
    assert!(!active.iter().any(|service| service.as_id == as_id), "a disabled service must leave the dispatch set");

    // 新进程（新 scheduler 实例，内存状态全空）不得把已禁用的服务重新拉起。
    manager
        .push_event(
            &as_id,
            "!scheduler-disable-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "queued after disable"}),
            None,
        )
        .await
        .expect("post-disable enqueue should succeed");
    let restarted = ApplicationServiceScheduler::new(manager.clone());
    restarted.run_once().await.expect("restarted scheduler tick should complete");

    let received = failing_server.received_requests().await.expect("request log should load");
    assert_eq!(received.len(), 1, "a restarted scheduler must not deliver to a disabled AS");
}

/// B45：持久化禁用写失败时必须退回进程内兜底（B44）。用触发器让该服务的
/// `is_enabled = FALSE` 写入报错，验证三点：
/// 1) 写失败后服务仍在 `application_services`（持久化禁用没生效）；
/// 2) 下一轮 tick 不会继续向它投递，也不会立刻重试写；
/// 3) 管理员重新启用（行被 touch）后本地压制自动解除，计数被重置。
#[tokio::test]
async fn test_appservice_scheduler_falls_back_to_in_process_disable_when_persist_fails() {
    let pool = crate::require_test_pool().await;

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(503)).mount(&failing_server).await;

    let manager = create_test_appservice_manager(&pool);
    let as_id = format!("scheduler-local-fallback-{}-{}", unique_id(), current_timestamp_millis());

    manager
        .register(RegisterApplicationServiceRequest {
            as_id: as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{as_id}"),
            hs_token: format!("hs_token_{as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("local disable fallback bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!scheduler-fallback.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("appservice registration should succeed");

    // 注入一次「禁用写失败」：只拦截该 as_id 的 is_enabled = FALSE 更新，
    // 管理员把它改回 TRUE 时不拦，便于验证本地压制能正常解除。
    let function_name = format!("fn_disable_fail_{}", unique_id());
    let trigger_name = format!("trg_disable_fail_{}", unique_id());
    sqlx::query(sqlx::AssertSqlSafe(format!(
        r#"
        CREATE FUNCTION {function_name}() RETURNS trigger AS $$
        BEGIN
            IF NEW.as_id = '{as_id}' AND NEW.is_enabled = FALSE THEN
                RAISE EXCEPTION 'injected disable persistence failure';
            END IF;
            RETURN NEW;
        END
        $$ LANGUAGE plpgsql
        "#
    )))
    .execute(pool.as_ref())
    .await
    .expect("disable-failure function should be created");
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER {trigger_name} BEFORE UPDATE ON application_services \
         FOR EACH ROW EXECUTE FUNCTION {function_name}()"
    )))
    .execute(pool.as_ref())
    .await
    .expect("disable-failure trigger should be created");

    // 上一个进程已连续失败 9 次（阈值 10）。
    manager
        .set_state(&as_id, "scheduler_consecutive_failures", "9")
        .await
        .expect("seeding the persisted failure count should succeed");
    manager
        .push_event(
            &as_id,
            "!scheduler-fallback-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "push over the threshold"}),
            None,
        )
        .await
        .expect("event enqueue should succeed");

    let scheduler = ApplicationServiceScheduler::new(manager.clone());
    scheduler.run_once().await.expect("failing scheduler tick should complete");

    let counter = |manager: &Arc<ApplicationServiceManager>| {
        let manager = manager.clone();
        let as_id = as_id.clone();
        async move {
            manager
                .get_state(&as_id, "scheduler_consecutive_failures")
                .await
                .expect("failure count lookup should succeed")
                .expect("failure count should be persisted")
                .state_value
        }
    };
    assert_eq!(counter(&manager).await, "10", "the threshold must still be counted even when the disable write fails");

    let service =
        manager.get(&as_id).await.expect("service lookup should succeed").expect("service should still exist");
    assert!(service.is_enabled, "the injected failure must leave the persisted row enabled");

    // 第二轮 tick：本地兜底必须压住投递，不能因为写失败就继续打后端。
    scheduler.run_once().await.expect("suppressed scheduler tick should complete");
    let requests = failing_server.received_requests().await.expect("request log should load");
    assert_eq!(requests.len(), 1, "the local fallback must suppress delivery while the disable write keeps failing");

    // 解除注入，模拟管理员修复并重新启用（行被 touch）。
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP TRIGGER IF EXISTS {trigger_name} ON application_services")))
        .execute(pool.as_ref())
        .await
        .expect("disable-failure trigger should be dropped");
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP FUNCTION IF EXISTS {function_name}()")))
        .execute(pool.as_ref())
        .await
        .expect("disable-failure function should be dropped");
    manager
        .update(&as_id, UpdateApplicationServiceRequest::new().is_enabled(true))
        .await
        .expect("admin re-enable should succeed");

    scheduler.run_once().await.expect("post-reenable scheduler tick should complete");
    let released = counter(&manager).await;
    assert!(
        released == "0" || released == "1",
        "re-enabling must release the local suppression and reset the countdown, got {released}"
    );
}

/// L1：连续失败计数必须续接上一个进程写下的值，而不是从 1 重新开始。
#[tokio::test]
async fn test_appservice_scheduler_resumes_persisted_failure_count() {
    let pool = crate::require_test_pool().await;

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(503)).mount(&failing_server).await;

    let manager = create_test_appservice_manager(&pool);
    let as_id = format!("scheduler-resume-count-{}-{}", unique_id(), current_timestamp_millis());

    manager
        .register(RegisterApplicationServiceRequest {
            as_id: as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{as_id}"),
            hs_token: format!("hs_token_{as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("resume failure count bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!scheduler-resume.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("appservice registration should succeed");

    manager
        .set_state(&as_id, "scheduler_consecutive_failures", "3")
        .await
        .expect("seeding the persisted failure count should succeed");

    manager
        .push_event(
            &as_id,
            "!scheduler-resume-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "resume the countdown"}),
            None,
        )
        .await
        .expect("event enqueue should succeed");

    // 全新 scheduler：内存里没有任何该 AS 的失败记录，只能从存储续接。
    let scheduler = ApplicationServiceScheduler::new(manager.clone());
    scheduler.run_once().await.expect("failing scheduler tick should complete");

    let counter = manager
        .get_state(&as_id, "scheduler_consecutive_failures")
        .await
        .expect("failure count lookup should succeed")
        .expect("failure count should be persisted");
    assert_eq!(counter.state_value, "4", "a restart must resume the persisted count instead of restarting at 1");

    let service =
        manager.get(&as_id).await.expect("service lookup should succeed").expect("service should still exist");
    assert!(service.is_enabled, "4 consecutive failures are below the threshold and must not disable");
}

/// L1：重启后首次成功必须清掉上一进程遗留的失败计数（每个服务只写一次）。
#[tokio::test]
async fn test_appservice_scheduler_clears_stale_failure_count_on_success() {
    let pool = crate::require_test_pool().await;

    let healthy_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_server).await;

    let manager = create_test_appservice_manager(&pool);
    let as_id = format!("scheduler-clear-count-{}-{}", unique_id(), current_timestamp_millis());

    manager
        .register(RegisterApplicationServiceRequest {
            as_id: as_id.clone(),
            url: Some(healthy_server.uri()),
            as_token: format!("as_token_{as_id}"),
            hs_token: format!("hs_token_{as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("stale counter bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!scheduler-clear.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("appservice registration should succeed");

    // 上一个进程留下了 5 次连续失败，但服务其实已经恢复。
    manager
        .set_state(&as_id, "scheduler_consecutive_failures", "5")
        .await
        .expect("seeding the persisted failure count should succeed");

    manager
        .push_event(
            &as_id,
            "!scheduler-clear-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "recovered"}),
            None,
        )
        .await
        .expect("event enqueue should succeed");

    let scheduler = ApplicationServiceScheduler::new(manager.clone());
    scheduler.run_once().await.expect("healthy scheduler tick should complete");

    let counter = manager
        .get_state(&as_id, "scheduler_consecutive_failures")
        .await
        .expect("failure count lookup should succeed")
        .expect("the counter row should still exist after a reset");
    assert_eq!(counter.state_value, "0", "a success must clear the stale count left by the previous process");
}

/// B43：管理员重新启用服务后，旧的连续失败计数必须清零——否则启用后的
/// 第一次投递失败会立刻撞回旧阈值，又把服务禁用。
#[tokio::test]
async fn test_appservice_scheduler_resets_failure_count_on_admin_reenable() {
    let pool = crate::require_test_pool().await;

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(503)).mount(&failing_server).await;

    let manager = create_test_appservice_manager(&pool);
    let as_id = format!("scheduler-reenable-{}-{}", unique_id(), current_timestamp_millis());

    manager
        .register(RegisterApplicationServiceRequest {
            as_id: as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{as_id}"),
            hs_token: format!("hs_token_{as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("reenable reset bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!scheduler-reenable.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("appservice registration should succeed");

    // 模拟「服务已因连续失败被禁用、计数停在阈值 10」的现场。这里直接禁用而不
    // 先制造一次失败，是为了不在待投递队列里留下退避中的事务——否则重启后的
    // 第一个 tick 只会命中事务级退避，根本不会发起一次真实投递。
    manager
        .update(&as_id, UpdateApplicationServiceRequest::new().is_enabled(false))
        .await
        .expect("admin disable should succeed");
    manager
        .set_state(&as_id, "scheduler_consecutive_failures", "10")
        .await
        .expect("seeding the persisted failure count should succeed");

    // 管理员重新启用：计数必须被清零。
    manager
        .update(&as_id, UpdateApplicationServiceRequest::new().is_enabled(true))
        .await
        .expect("admin re-enable should succeed");

    let counter = manager
        .get_state(&as_id, "scheduler_consecutive_failures")
        .await
        .expect("failure count lookup should succeed")
        .expect("the counter row should exist");
    assert_eq!(counter.state_value, "0", "re-enabling must clear the failure count so it does not outlive the disable");

    // 启用后的第一次失败只能把计数推到 1，不能立刻再次禁用。
    manager
        .push_event(
            &as_id,
            "!scheduler-reenable-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "first failure after reenable"}),
            None,
        )
        .await
        .expect("post-reenable enqueue should succeed");

    let scheduler = ApplicationServiceScheduler::new(manager.clone());
    scheduler.run_once().await.expect("post-reenable scheduler tick should complete");

    let counter = manager
        .get_state(&as_id, "scheduler_consecutive_failures")
        .await
        .expect("failure count lookup should succeed")
        .expect("the counter row should still exist");
    assert_eq!(counter.state_value, "1", "a single failure after re-enable must not reach the old threshold again");

    let reenabled = manager.get(&as_id).await.expect("service lookup should succeed").expect("service should exist");
    assert!(reenabled.is_enabled, "the service must stay enabled after a single post-re-enable failure");
}

#[tokio::test]
async fn test_appservice_scheduler_keeps_single_pending_transaction_per_service() {
    let pool = crate::require_test_pool().await;

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(503)).mount(&failing_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::new(manager.clone());
    let as_id = format!("scheduler-txn-controller-{}", unique_id());

    manager
        .register(RegisterApplicationServiceRequest {
            as_id: as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{as_id}"),
            hs_token: format!("hs_token_{as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("txn controller bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!scheduler-controller.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("appservice registration should succeed");

    manager
        .push_event(
            &as_id,
            "!scheduler-controller-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "first"}),
            None,
        )
        .await
        .expect("first event enqueue should succeed");

    scheduler.run_once().await.expect("first scheduler tick should complete");

    manager
        .push_event(
            &as_id,
            "!scheduler-controller-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "second"}),
            None,
        )
        .await
        .expect("second event enqueue should succeed");

    scheduler.run_once().await.expect("second scheduler tick should complete");

    let pending_transactions = ApplicationServiceStorage::new(&pool)
        .get_pending_transactions(&as_id)
        .await
        .expect("pending transactions should load");
    assert_eq!(
        pending_transactions.len(),
        1,
        "scheduler should retry the existing transaction instead of creating a second one"
    );
    assert_eq!(pending_transactions[0].retry_count, 1, "backoff window should block immediate retry on second tick");

    let pending_events =
        ApplicationServiceStorage::new(&pool).get_pending_events(&as_id, 10).await.expect("pending events should load");
    assert_eq!(pending_events.len(), 2, "events should remain queued behind the single pending transaction");

    let requests = failing_server.received_requests().await.expect("failing server requests should load");
    assert_eq!(requests.len(), 1, "controller should avoid immediate duplicate sends for the same pending transaction");

    let txn_state = manager
        .get_state(&as_id, "scheduler_transaction_state")
        .await
        .expect("transaction state lookup should succeed")
        .expect("transaction state should be persisted");
    assert_eq!(txn_state.state_value, "retry_backoff");

    let failure_count = manager
        .get_state(&as_id, "scheduler_total_failure_count")
        .await
        .expect("failure count lookup should succeed")
        .expect("failure count should be persisted");
    assert_eq!(failure_count.state_value, "1");
}

#[tokio::test]
async fn test_appservice_scheduler_prioritizes_pending_transactions_over_pending_events() {
    let pool = crate::require_test_pool().await;

    let transaction_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&transaction_server).await;

    let event_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 16, 500, 1, 50, 2);
    let storage = ApplicationServiceStorage::new(&pool);

    let transaction_as_id = format!("scheduler-priority-txn-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: transaction_as_id.clone(),
            url: Some(transaction_server.uri()),
            as_token: format!("as_token_{transaction_as_id}"),
            hs_token: format!("hs_token_{transaction_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("priority transaction bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!scheduler-priority-txn.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("transaction-priority appservice registration should succeed");

    let event_as_id = format!("scheduler-priority-event-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_as_id.clone(),
            url: Some(event_server.uri()),
            as_token: format!("as_token_{event_as_id}"),
            hs_token: format!("hs_token_{event_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("priority event bridge".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!scheduler-priority-event.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event-priority appservice registration should succeed");

    storage
        .create_transaction(
            &transaction_as_id,
            &format!("scheduler-priority-existing-txn-{}", unique_id()),
            &[json!({"type": "m.room.message", "content": {"body": "existing transaction"}})],
        )
        .await
        .expect("existing transaction should be created");
    sqlx::query(
        r"
        UPDATE application_service_transactions
        SET sent_ts = 0
        WHERE as_id = $1 AND completed_ts IS NULL
        ",
    )
    .bind(&transaction_as_id)
    .execute(pool.as_ref())
    .await
    .expect("existing transaction should be rewound into ready-to-retry state");

    manager
        .push_event(
            &event_as_id,
            "!scheduler-priority-event-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "queued event"}),
            None,
        )
        .await
        .expect("pending event enqueue should succeed");

    scheduler.run_once().await.expect("priority scheduler tick should complete");

    let transaction_requests = transaction_server.received_requests().await.expect("transaction requests should load");
    let event_requests = event_server.received_requests().await.expect("event requests should load");
    assert_eq!(transaction_requests.len(), 1, "pending transaction should be dispatched first");
    assert_eq!(event_requests.len(), 0, "pending events service should be deferred when only one slot is available");

    let transaction_result = manager
        .get_state(&transaction_as_id, "scheduler_last_result")
        .await
        .expect("transaction result lookup should succeed")
        .expect("transaction result should be persisted");
    assert_eq!(transaction_result.state_value, "dispatched");

    let transaction_state = manager
        .get_state(&transaction_as_id, "scheduler_transaction_state")
        .await
        .expect("transaction state lookup should succeed")
        .expect("transaction state should be persisted");
    assert_eq!(transaction_state.state_value, "idle");

    let event_result = manager
        .get_state(&event_as_id, "scheduler_last_result")
        .await
        .expect("event result lookup should succeed")
        .expect("event result should be persisted");
    assert_eq!(event_result.state_value, "capacity_limited");

    let event_txn_state = manager
        .get_state(&event_as_id, "scheduler_transaction_state")
        .await
        .expect("event transaction state lookup should succeed")
        .expect("event transaction state should be persisted");
    assert_eq!(event_txn_state.state_value, "capacity_limited");

    let event_pending_events = manager
        .get_state(&event_as_id, "scheduler_pending_event_count")
        .await
        .expect("pending event count lookup should succeed")
        .expect("pending event count should be persisted");
    assert_eq!(event_pending_events.state_value, "1");
}

#[tokio::test]
async fn test_appservice_scheduler_keeps_pending_transactions_ahead_of_event_bucket_across_rotation() {
    let pool = crate::require_test_pool().await;

    let txn_a_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&txn_a_server).await;

    let txn_b_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&txn_b_server).await;

    let event_a_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_a_server).await;

    let event_b_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_b_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 16, 500, 1, 50, 2);
    let storage = ApplicationServiceStorage::new(&pool);

    let scenario_id = unique_id();

    let txn_a_as_id = format!("scheduler-rotation-txn-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: txn_a_as_id.clone(),
            url: Some(txn_a_server.uri()),
            as_token: format!("as_token_{txn_a_as_id}"),
            hs_token: format!("hs_token_{txn_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("rotation transaction bridge a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!scheduler-rotation-txn-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("transaction bridge a should register");

    let txn_b_as_id = format!("scheduler-rotation-txn-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: txn_b_as_id.clone(),
            url: Some(txn_b_server.uri()),
            as_token: format!("as_token_{txn_b_as_id}"),
            hs_token: format!("hs_token_{txn_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("rotation transaction bridge b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!scheduler-rotation-txn-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("transaction bridge b should register");

    let event_a_as_id = format!("scheduler-rotation-event-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_a_as_id.clone(),
            url: Some(event_a_server.uri()),
            as_token: format!("as_token_{event_a_as_id}"),
            hs_token: format!("hs_token_{event_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("rotation event bridge a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!scheduler-rotation-event-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event bridge a should register");

    let event_b_as_id = format!("scheduler-rotation-event-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_b_as_id.clone(),
            url: Some(event_b_server.uri()),
            as_token: format!("as_token_{event_b_as_id}"),
            hs_token: format!("hs_token_{event_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("rotation event bridge b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!scheduler-rotation-event-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event bridge b should register");

    for transaction_index in 0..2 {
        storage
            .create_transaction(
                &txn_a_as_id,
                &format!("scheduler-rotation-a-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("txn-a-{transaction_index}")}})],
            )
            .await
            .expect("transaction bridge a pending transaction should be created");
        storage
            .create_transaction(
                &txn_b_as_id,
                &format!("scheduler-rotation-b-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("txn-b-{transaction_index}")}})],
            )
            .await
            .expect("transaction bridge b pending transaction should be created");
    }

    sqlx::query(
        r"
        UPDATE application_service_transactions
        SET sent_ts = 0
        WHERE as_id = ANY($1) AND completed_ts IS NULL
        ",
    )
    .bind(vec![txn_a_as_id.clone(), txn_b_as_id.clone()])
    .execute(pool.as_ref())
    .await
    .expect("pending transactions should be rewound into ready-to-retry state");

    manager
        .push_event(
            &event_a_as_id,
            &format!("!scheduler-rotation-event-a-{scenario_id}:localhost"),
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "event-a"}),
            None,
        )
        .await
        .expect("event bridge a pending event should enqueue");
    manager
        .push_event(
            &event_b_as_id,
            &format!("!scheduler-rotation-event-b-{scenario_id}:localhost"),
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "event-b"}),
            None,
        )
        .await
        .expect("event bridge b pending event should enqueue");

    scheduler.run_once().await.expect("rotation tick one should complete");
    scheduler.run_once().await.expect("rotation tick two should complete");
    scheduler.run_once().await.expect("rotation tick three should complete");

    let txn_a_requests = txn_a_server.received_requests().await.expect("transaction bridge a requests should load");
    let txn_b_requests = txn_b_server.received_requests().await.expect("transaction bridge b requests should load");
    let event_a_requests = event_a_server.received_requests().await.expect("event bridge a requests should load");
    let event_b_requests = event_b_server.received_requests().await.expect("event bridge b requests should load");

    assert_eq!(
        txn_a_requests.len() + txn_b_requests.len(),
        3,
        "first three single-slot ticks should all be spent on pending-transaction services"
    );
    assert!(
        !txn_a_requests.is_empty() && !txn_b_requests.is_empty(),
        "round-robin should rotate across the pending-transaction bucket before considering pending-events-only services"
    );
    assert_eq!(
        event_a_requests.len() + event_b_requests.len(),
        0,
        "pending-events-only services should remain deferred while any pending transactions are still ready"
    );

    let event_a_limited_count = manager
        .get_state(&event_a_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("event bridge a capacity count lookup should succeed")
        .expect("event bridge a capacity count should be persisted");
    let event_b_limited_count = manager
        .get_state(&event_b_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("event bridge b capacity count lookup should succeed")
        .expect("event bridge b capacity count should be persisted");
    assert!(
        event_a_limited_count.state_value.parse::<i64>().unwrap_or(0) >= 1
            || event_b_limited_count.state_value.parse::<i64>().unwrap_or(0) >= 1,
        "event-only services should still be observed as capacity-limited while the transaction bucket drains"
    );
}

#[tokio::test]
async fn test_appservice_scheduler_capacity_limit_persists_state() {
    let pool = crate::require_test_pool().await;

    let first_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&first_server).await;

    let second_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&second_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 16, 500, 1, 1, 1);

    let first_as_id = format!("capacity-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: first_as_id.clone(),
            url: Some(first_server.uri()),
            as_token: format!("as_token_{first_as_id}"),
            hs_token: format!("hs_token_{first_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("capacity first".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!capacity-a.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("first appservice registration should succeed");

    let second_as_id = format!("capacity-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: second_as_id.clone(),
            url: Some(second_server.uri()),
            as_token: format!("as_token_{second_as_id}"),
            hs_token: format!("hs_token_{second_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("capacity second".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!capacity-b.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("second appservice registration should succeed");

    manager
        .push_event(
            &first_as_id,
            "!capacity-a-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "first"}),
            None,
        )
        .await
        .expect("first event enqueue should succeed");
    manager
        .push_event(
            &second_as_id,
            "!capacity-b-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "second"}),
            None,
        )
        .await
        .expect("second event enqueue should succeed");

    scheduler.run_once().await.expect("capacity-limited scheduler tick should complete");

    let first_requests = first_server.received_requests().await.expect("first requests should load");
    let second_requests = second_server.received_requests().await.expect("second requests should load");
    assert_eq!(
        first_requests.len() + second_requests.len(),
        1,
        "scheduler should only dispatch one service when max_services_per_tick=1"
    );

    let (dispatched_as_id, limited_as_id) = if first_requests.len() == 1 {
        (first_as_id.as_str(), second_as_id.as_str())
    } else {
        (second_as_id.as_str(), first_as_id.as_str())
    };

    let dispatched_result = manager
        .get_state(dispatched_as_id, "scheduler_last_result")
        .await
        .expect("dispatched result lookup should succeed")
        .expect("dispatched result should be persisted");
    assert_eq!(dispatched_result.state_value, "dispatched");

    let limited_result = manager
        .get_state(limited_as_id, "scheduler_last_result")
        .await
        .expect("limited result lookup should succeed")
        .expect("limited result should be persisted");
    assert_eq!(limited_result.state_value, "capacity_limited");

    let limited_txn_state = manager
        .get_state(limited_as_id, "scheduler_transaction_state")
        .await
        .expect("limited transaction state lookup should succeed")
        .expect("limited transaction state should be persisted");
    assert_eq!(limited_txn_state.state_value, "capacity_limited");

    let limited_pending_events = manager
        .get_state(limited_as_id, "scheduler_pending_event_count")
        .await
        .expect("pending event count lookup should succeed")
        .expect("pending event count should be persisted");
    assert_eq!(limited_pending_events.state_value, "1");

    let limited_backlog_state = manager
        .get_state(limited_as_id, "scheduler_backlog_state")
        .await
        .expect("backlog state lookup should succeed")
        .expect("backlog state should be persisted");
    assert_eq!(limited_backlog_state.state_value, "high");

    let limited_last_tick = manager
        .get_state(limited_as_id, "scheduler_last_tick_ts")
        .await
        .expect("last tick lookup should succeed")
        .expect("last tick should be persisted");
    assert!(
        limited_last_tick.state_value.parse::<i64>().is_ok(),
        "scheduler_last_tick_ts should persist a millisecond timestamp"
    );

    let limited_count = manager
        .get_state(limited_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("capacity limited count lookup should succeed")
        .expect("capacity limited count should be persisted");
    assert_eq!(limited_count.state_value, "1");

    let dispatched_success_count = manager
        .get_state(dispatched_as_id, "scheduler_total_success_count")
        .await
        .expect("success count lookup should succeed")
        .expect("success count should be persisted");
    assert_eq!(dispatched_success_count.state_value, "1");
}

#[tokio::test]
async fn test_appservice_scheduler_rotates_capacity_limited_service_under_sustained_backlog() {
    let pool = crate::require_test_pool().await;

    let first_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&first_server).await;

    let second_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&second_server).await;

    let third_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&third_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 1, 500, 2, 2, 2);

    let first_as_id = format!("sustained-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: first_as_id.clone(),
            url: Some(first_server.uri()),
            as_token: format!("as_token_{first_as_id}"),
            hs_token: format!("hs_token_{first_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("sustained first".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!sustained-a.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("first appservice registration should succeed");

    let second_as_id = format!("sustained-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: second_as_id.clone(),
            url: Some(second_server.uri()),
            as_token: format!("as_token_{second_as_id}"),
            hs_token: format!("hs_token_{second_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("sustained second".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!sustained-b.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("second appservice registration should succeed");

    let third_as_id = format!("sustained-c-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: third_as_id.clone(),
            url: Some(third_server.uri()),
            as_token: format!("as_token_{third_as_id}"),
            hs_token: format!("hs_token_{third_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("sustained third".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!sustained-c.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("third appservice registration should succeed");

    for event_index in 0..3 {
        manager
            .push_event(
                &first_as_id,
                "!sustained-a-room:localhost",
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("first-{event_index}")}),
                None,
            )
            .await
            .expect("first event enqueue should succeed");
        manager
            .push_event(
                &second_as_id,
                "!sustained-b-room:localhost",
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("second-{event_index}")}),
                None,
            )
            .await
            .expect("second event enqueue should succeed");
        manager
            .push_event(
                &third_as_id,
                "!sustained-c-room:localhost",
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("third-{event_index}")}),
                None,
            )
            .await
            .expect("third event enqueue should succeed");
    }

    scheduler.run_once().await.expect("first sustained-backlog tick should complete");

    let first_tick_counts = [
        first_server.received_requests().await.expect("first requests should load").len(),
        second_server.received_requests().await.expect("second requests should load").len(),
        third_server.received_requests().await.expect("third requests should load").len(),
    ];
    assert_eq!(
        first_tick_counts.iter().sum::<usize>(),
        2,
        "scheduler should only dispatch two services per tick when max_services_per_tick=2"
    );
    assert_eq!(
        first_tick_counts.iter().filter(|count| **count == 0).count(),
        1,
        "exactly one service should be deferred by the capacity limit on the first tick"
    );

    let (initially_limited_as_id, initially_limited_server) = if first_tick_counts[0] == 0 {
        (&first_as_id, &first_server)
    } else if first_tick_counts[1] == 0 {
        (&second_as_id, &second_server)
    } else {
        (&third_as_id, &third_server)
    };

    let limited_result = manager
        .get_state(initially_limited_as_id, "scheduler_last_result")
        .await
        .expect("limited result lookup should succeed")
        .expect("limited result should be persisted");
    assert_eq!(limited_result.state_value, "capacity_limited");

    let limited_pending_events = manager
        .get_state(initially_limited_as_id, "scheduler_pending_event_count")
        .await
        .expect("limited pending events lookup should succeed")
        .expect("limited pending events should be persisted");
    assert_eq!(limited_pending_events.state_value, "3");

    let limited_backlog_state = manager
        .get_state(initially_limited_as_id, "scheduler_backlog_state")
        .await
        .expect("limited backlog state lookup should succeed")
        .expect("limited backlog state should be persisted");
    assert_eq!(limited_backlog_state.state_value, "high");

    scheduler.run_once().await.expect("second sustained-backlog tick should complete");
    scheduler.run_once().await.expect("third sustained-backlog tick should complete");

    let first_final_requests = first_server.received_requests().await.expect("first final requests should load");
    let second_final_requests = second_server.received_requests().await.expect("second final requests should load");
    let third_final_requests = third_server.received_requests().await.expect("third final requests should load");
    let final_counts = [first_final_requests.len(), second_final_requests.len(), third_final_requests.len()];

    assert_eq!(
        final_counts.iter().sum::<usize>(),
        6,
        "three ticks with a two-service capacity should emit six total transactions"
    );
    assert!(
        final_counts.iter().all(|count| *count >= 1),
        "each service should eventually receive a dispatch under sustained backlog"
    );
    assert!(
        !initially_limited_server.received_requests().await.expect("limited server requests should load").is_empty(),
        "the service deferred by the first tick should be rotated back into dispatch"
    );
}

#[tokio::test]
async fn test_appservice_scheduler_rotates_capacity_limited_service_under_sustained_transaction_backlog() {
    let pool = crate::require_test_pool().await;

    let first_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&first_server).await;

    let second_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&second_server).await;

    let third_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&third_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 16, 500, 2, 50, 2);
    let storage = ApplicationServiceStorage::new(&pool);

    let scenario_id = unique_id();

    let first_as_id = format!("sustained-txn-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: first_as_id.clone(),
            url: Some(first_server.uri()),
            as_token: format!("as_token_{first_as_id}"),
            hs_token: format!("hs_token_{first_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("sustained txn first".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!sustained-txn-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("first appservice registration should succeed");

    let second_as_id = format!("sustained-txn-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: second_as_id.clone(),
            url: Some(second_server.uri()),
            as_token: format!("as_token_{second_as_id}"),
            hs_token: format!("hs_token_{second_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("sustained txn second".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!sustained-txn-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("second appservice registration should succeed");

    let third_as_id = format!("sustained-txn-c-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: third_as_id.clone(),
            url: Some(third_server.uri()),
            as_token: format!("as_token_{third_as_id}"),
            hs_token: format!("hs_token_{third_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("sustained txn third".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!sustained-txn-c-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("third appservice registration should succeed");

    for transaction_index in 0..2 {
        storage
            .create_transaction(
                &first_as_id,
                &format!("sustained-txn-a-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("first-{transaction_index}")}})],
            )
            .await
            .expect("first pending transaction should be created");
        storage
            .create_transaction(
                &second_as_id,
                &format!("sustained-txn-b-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("second-{transaction_index}")}})],
            )
            .await
            .expect("second pending transaction should be created");
        storage
            .create_transaction(
                &third_as_id,
                &format!("sustained-txn-c-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("third-{transaction_index}")}})],
            )
            .await
            .expect("third pending transaction should be created");
    }

    scheduler.run_once().await.expect("first sustained transaction-backlog tick should complete");

    let first_tick_counts = [
        first_server.received_requests().await.expect("first requests should load").len(),
        second_server.received_requests().await.expect("second requests should load").len(),
        third_server.received_requests().await.expect("third requests should load").len(),
    ];
    assert_eq!(
        first_tick_counts.iter().sum::<usize>(),
        2,
        "scheduler should only dispatch two services per tick when max_services_per_tick=2"
    );
    assert_eq!(
        first_tick_counts.iter().filter(|count| **count == 0).count(),
        1,
        "exactly one service should be deferred by the capacity limit on the first tick"
    );

    let initially_limited_as_id = if first_tick_counts[0] == 0 {
        &first_as_id
    } else if first_tick_counts[1] == 0 {
        &second_as_id
    } else {
        &third_as_id
    };

    let limited_result = manager
        .get_state(initially_limited_as_id, "scheduler_last_result")
        .await
        .expect("limited result lookup should succeed")
        .expect("limited result should be persisted");
    assert_eq!(limited_result.state_value, "capacity_limited");

    let limited_pending_transactions = manager
        .get_state(initially_limited_as_id, "scheduler_pending_transaction_count")
        .await
        .expect("limited pending transaction lookup should succeed")
        .expect("limited pending transaction count should be persisted");
    assert_eq!(limited_pending_transactions.state_value, "2");

    let limited_backlog_state = manager
        .get_state(initially_limited_as_id, "scheduler_backlog_state")
        .await
        .expect("limited backlog state lookup should succeed")
        .expect("limited backlog state should be persisted");
    assert_eq!(
        limited_backlog_state.state_value, "high",
        "default transaction threshold should classify two pending transactions as high backlog"
    );

    let limited_transaction_state = manager
        .get_state(initially_limited_as_id, "scheduler_transaction_state")
        .await
        .expect("limited transaction state lookup should succeed")
        .expect("limited transaction state should be persisted");
    assert_eq!(limited_transaction_state.state_value, "capacity_limited");

    scheduler.run_once().await.expect("second sustained transaction-backlog tick should complete");
    scheduler.run_once().await.expect("third sustained transaction-backlog tick should complete");
    scheduler.run_once().await.expect("fourth sustained transaction-backlog tick should complete");

    let first_final_requests = first_server.received_requests().await.expect("first final requests should load");
    let second_final_requests = second_server.received_requests().await.expect("second final requests should load");
    let third_final_requests = third_server.received_requests().await.expect("third final requests should load");
    let final_counts = [first_final_requests.len(), second_final_requests.len(), third_final_requests.len()];

    assert_eq!(
        final_counts.iter().sum::<usize>(),
        6,
        "four ticks should be enough to drain six seeded pending transactions under a two-service capacity"
    );
    assert!(
        final_counts.iter().all(|count| *count >= 1),
        "each service should eventually receive a dispatch under sustained transaction backlog"
    );

    for as_id in [&first_as_id, &second_as_id, &third_as_id] {
        let pending_transactions = storage
            .get_pending_transactions(as_id)
            .await
            .expect("pending transactions should load after sustained dispatch");
        assert!(pending_transactions.is_empty(), "all seeded pending transactions should be drained after three ticks");
    }
}

#[tokio::test]
async fn test_appservice_scheduler_handles_mixed_event_and_transaction_backlog_under_capacity_limit() {
    let pool = crate::require_test_pool().await;

    let transaction_heavy_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&transaction_heavy_server).await;

    let transaction_light_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&transaction_light_server).await;

    let event_heavy_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_heavy_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 100, 500, 2, 50, 2);
    let storage = ApplicationServiceStorage::new(&pool);

    let scenario_id = unique_id();

    let transaction_heavy_as_id = format!("mixed-txn-heavy-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: transaction_heavy_as_id.clone(),
            url: Some(transaction_heavy_server.uri()),
            as_token: format!("as_token_{transaction_heavy_as_id}"),
            hs_token: format!("hs_token_{transaction_heavy_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("mixed transaction heavy".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!mixed-txn-heavy-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("transaction-heavy appservice registration should succeed");

    let transaction_light_as_id = format!("mixed-txn-light-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: transaction_light_as_id.clone(),
            url: Some(transaction_light_server.uri()),
            as_token: format!("as_token_{transaction_light_as_id}"),
            hs_token: format!("hs_token_{transaction_light_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("mixed transaction light".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!mixed-txn-light-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("transaction-light appservice registration should succeed");

    let event_heavy_as_id = format!("mixed-event-heavy-{}", unique_id());
    let event_heavy_room_id = format!("!mixed-event-heavy-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_heavy_as_id.clone(),
            url: Some(event_heavy_server.uri()),
            as_token: format!("as_token_{event_heavy_as_id}"),
            hs_token: format!("hs_token_{event_heavy_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("mixed event heavy".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!mixed-event-heavy-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event-heavy appservice registration should succeed");

    for transaction_index in 0..2 {
        storage
            .create_transaction(
                &transaction_heavy_as_id,
                &format!("mixed-txn-heavy-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("heavy-{transaction_index}")}})],
            )
            .await
            .expect("transaction-heavy pending transaction should be created");
    }

    storage
        .create_transaction(
            &transaction_light_as_id,
            &format!("mixed-txn-light-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "light"}})],
        )
        .await
        .expect("transaction-light pending transaction should be created");

    for event_index in 0..60 {
        manager
            .push_event(
                &event_heavy_as_id,
                &event_heavy_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("event-heavy-{event_index}")}),
                None,
            )
            .await
            .expect("event-heavy enqueue should succeed");
    }

    scheduler.run_once().await.expect("first mixed-backlog tick should complete");

    let first_tick_transaction_heavy_requests =
        transaction_heavy_server.received_requests().await.expect("transaction-heavy requests should load");
    let first_tick_transaction_light_requests =
        transaction_light_server.received_requests().await.expect("transaction-light requests should load");
    let first_tick_event_heavy_requests =
        event_heavy_server.received_requests().await.expect("event-heavy requests should load");

    assert_eq!(
        first_tick_transaction_heavy_requests.len() + first_tick_transaction_light_requests.len(),
        2,
        "first tick should spend both slots on pending-transaction services"
    );
    assert_eq!(
        first_tick_event_heavy_requests.len(),
        0,
        "event-heavy service should be deferred while transaction backlog still exists"
    );

    let limited_result = manager
        .get_state(&event_heavy_as_id, "scheduler_last_result")
        .await
        .expect("limited result lookup should succeed")
        .expect("limited result should be persisted");
    assert_eq!(limited_result.state_value, "capacity_limited");

    let limited_pending_events = manager
        .get_state(&event_heavy_as_id, "scheduler_pending_event_count")
        .await
        .expect("limited pending events lookup should succeed")
        .expect("limited pending events should be persisted");
    assert_eq!(limited_pending_events.state_value, "60");

    let limited_backlog_state = manager
        .get_state(&event_heavy_as_id, "scheduler_backlog_state")
        .await
        .expect("limited backlog state lookup should succeed")
        .expect("limited backlog state should be persisted");
    assert_eq!(limited_backlog_state.state_value, "high");

    let limited_transaction_state = manager
        .get_state(&event_heavy_as_id, "scheduler_transaction_state")
        .await
        .expect("limited transaction state lookup should succeed")
        .expect("limited transaction state should be persisted");
    assert_eq!(limited_transaction_state.state_value, "capacity_limited");

    scheduler.run_once().await.expect("second mixed-backlog tick should complete");

    let final_transaction_heavy_requests =
        transaction_heavy_server.received_requests().await.expect("final transaction-heavy requests should load");
    let final_transaction_light_requests =
        transaction_light_server.received_requests().await.expect("final transaction-light requests should load");
    let final_event_heavy_requests =
        event_heavy_server.received_requests().await.expect("final event-heavy requests should load");

    assert_eq!(
        final_transaction_heavy_requests.len(),
        2,
        "transaction-heavy service should consume its second pending transaction on the second tick"
    );
    assert_eq!(final_transaction_light_requests.len(), 1, "transaction-light service should finish on the first tick");
    assert_eq!(
        final_event_heavy_requests.len(),
        1,
        "event-heavy service should be rotated back into dispatch once transaction pressure drops"
    );

    let event_pending_events =
        storage.get_pending_events(&event_heavy_as_id, 100).await.expect("event-heavy pending events should load");
    assert!(event_pending_events.is_empty(), "event-heavy backlog should be drained once it gets a dispatch slot");
}

#[tokio::test]
async fn test_appservice_scheduler_mixed_backlog_does_not_block_healthy_services_during_retry_backoff() {
    let pool = crate::require_test_pool().await;

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(503)).mount(&failing_server).await;

    let healthy_transaction_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_transaction_server).await;

    let healthy_event_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_event_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 100, 500, 2, 50, 2);
    let storage = ApplicationServiceStorage::new(&pool);

    let scenario_id = unique_id();

    let failing_as_id = format!("mixed-backoff-failing-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: failing_as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{failing_as_id}"),
            hs_token: format!("hs_token_{failing_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("mixed backoff failing".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!mixed-backoff-failing-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("failing appservice registration should succeed");

    let healthy_transaction_as_id = format!("mixed-backoff-healthy-txn-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_transaction_as_id.clone(),
            url: Some(healthy_transaction_server.uri()),
            as_token: format!("as_token_{healthy_transaction_as_id}"),
            hs_token: format!("hs_token_{healthy_transaction_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("mixed backoff healthy txn".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!mixed-backoff-healthy-txn-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy transaction appservice registration should succeed");

    let healthy_event_as_id = format!("mixed-backoff-healthy-event-{}", unique_id());
    let healthy_event_room_id = format!("!mixed-backoff-healthy-event-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_event_as_id.clone(),
            url: Some(healthy_event_server.uri()),
            as_token: format!("as_token_{healthy_event_as_id}"),
            hs_token: format!("hs_token_{healthy_event_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("mixed backoff healthy event".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!mixed-backoff-healthy-event-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy event appservice registration should succeed");

    storage
        .create_transaction(
            &failing_as_id,
            &format!("mixed-backoff-failing-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "fail"}})],
        )
        .await
        .expect("failing pending transaction should be created");

    storage
        .create_transaction(
            &healthy_transaction_as_id,
            &format!("mixed-backoff-healthy-txn-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "healthy"}})],
        )
        .await
        .expect("healthy pending transaction should be created");

    for event_index in 0..60 {
        manager
            .push_event(
                &healthy_event_as_id,
                &healthy_event_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("healthy-event-{event_index}")}),
                None,
            )
            .await
            .expect("healthy event enqueue should succeed");
    }

    scheduler.run_once().await.expect("first mixed backoff tick should complete");

    let failing_requests = failing_server.received_requests().await.expect("failing requests should load");
    let healthy_transaction_requests =
        healthy_transaction_server.received_requests().await.expect("healthy transaction requests should load");
    let healthy_event_requests =
        healthy_event_server.received_requests().await.expect("healthy event requests should load");

    assert_eq!(failing_requests.len(), 1, "failing service should consume one slot and enter backoff");
    assert_eq!(
        healthy_transaction_requests.len(),
        1,
        "healthy transaction service should still dispatch on the first tick"
    );
    assert_eq!(healthy_event_requests.len(), 0, "healthy event-heavy service should be deferred on the first tick");

    let limited_result = manager
        .get_state(&healthy_event_as_id, "scheduler_last_result")
        .await
        .expect("healthy event result lookup should succeed")
        .expect("healthy event result should be persisted");
    assert_eq!(limited_result.state_value, "capacity_limited");

    scheduler.run_once().await.expect("second mixed backoff tick should complete");

    let failing_requests_after_backoff =
        failing_server.received_requests().await.expect("failing requests after backoff should load");
    let healthy_transaction_requests_final =
        healthy_transaction_server.received_requests().await.expect("final healthy transaction requests should load");
    let healthy_event_requests_final =
        healthy_event_server.received_requests().await.expect("final healthy event requests should load");

    assert_eq!(
        failing_requests_after_backoff.len(),
        1,
        "retry backoff should suppress an immediate second retry for the failing service"
    );
    assert_eq!(
        healthy_transaction_requests_final.len(),
        1,
        "healthy transaction service should stay complete after its successful first dispatch"
    );
    assert_eq!(
        healthy_event_requests_final.len(),
        1,
        "healthy event-heavy service should progress on the second tick despite a peer being in backoff"
    );

    let failing_result = manager
        .get_state(&failing_as_id, "scheduler_last_result")
        .await
        .expect("failing result lookup should succeed")
        .expect("failing result should be persisted");
    assert_eq!(failing_result.state_value, "backoff");

    let failing_transaction_state = manager
        .get_state(&failing_as_id, "scheduler_transaction_state")
        .await
        .expect("failing transaction state lookup should succeed")
        .expect("failing transaction state should be persisted");
    assert_eq!(failing_transaction_state.state_value, "retry_backoff");

    let failing_backoff_count = manager
        .get_state(&failing_as_id, "scheduler_total_backoff_count")
        .await
        .expect("failing backoff count lookup should succeed")
        .expect("failing backoff count should be persisted");
    assert_eq!(failing_backoff_count.state_value, "1");

    let healthy_event_pending_events =
        storage.get_pending_events(&healthy_event_as_id, 100).await.expect("healthy event pending events should load");
    assert!(
        healthy_event_pending_events.is_empty(),
        "healthy event-heavy backlog should be drained despite another service being in retry backoff"
    );
}

#[tokio::test]
async fn test_appservice_scheduler_long_window_mixed_backlog_preserves_fairness_and_prevents_event_starvation() {
    let pool = crate::require_test_pool().await;

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(503)).mount(&failing_server).await;

    let healthy_txn_a_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_txn_a_server).await;

    let healthy_txn_b_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_txn_b_server).await;

    let event_heavy_a_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_heavy_a_server).await;

    let event_heavy_b_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_heavy_b_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 100, 500, 2, 50, 2);
    let storage = ApplicationServiceStorage::new(&pool);

    let scenario_id = unique_id();

    let failing_as_id = format!("long-window-failing-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: failing_as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{failing_as_id}"),
            hs_token: format!("hs_token_{failing_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("long-window failing".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!long-window-failing-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("failing appservice registration should succeed");

    let healthy_txn_a_as_id = format!("long-window-healthy-txn-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_txn_a_as_id.clone(),
            url: Some(healthy_txn_a_server.uri()),
            as_token: format!("as_token_{healthy_txn_a_as_id}"),
            hs_token: format!("hs_token_{healthy_txn_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("long-window healthy txn a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!long-window-healthy-txn-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy transaction appservice a registration should succeed");

    let healthy_txn_b_as_id = format!("long-window-healthy-txn-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_txn_b_as_id.clone(),
            url: Some(healthy_txn_b_server.uri()),
            as_token: format!("as_token_{healthy_txn_b_as_id}"),
            hs_token: format!("hs_token_{healthy_txn_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("long-window healthy txn b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!long-window-healthy-txn-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy transaction appservice b registration should succeed");

    let event_heavy_a_as_id = format!("long-window-event-heavy-a-{}", unique_id());
    let event_heavy_a_room_id = format!("!long-window-event-heavy-a-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_heavy_a_as_id.clone(),
            url: Some(event_heavy_a_server.uri()),
            as_token: format!("as_token_{event_heavy_a_as_id}"),
            hs_token: format!("hs_token_{event_heavy_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("long-window event heavy a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!long-window-event-heavy-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event-heavy appservice a registration should succeed");

    let event_heavy_b_as_id = format!("long-window-event-heavy-b-{}", unique_id());
    let event_heavy_b_room_id = format!("!long-window-event-heavy-b-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_heavy_b_as_id.clone(),
            url: Some(event_heavy_b_server.uri()),
            as_token: format!("as_token_{event_heavy_b_as_id}"),
            hs_token: format!("hs_token_{event_heavy_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("long-window event heavy b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!long-window-event-heavy-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event-heavy appservice b registration should succeed");

    storage
        .create_transaction(
            &failing_as_id,
            &format!("long-window-failing-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "fail"}})],
        )
        .await
        .expect("failing pending transaction should be created");

    for transaction_index in 0..2 {
        storage
            .create_transaction(
                &healthy_txn_a_as_id,
                &format!("long-window-healthy-a-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("healthy-a-{transaction_index}")}})],
            )
            .await
            .expect("healthy transaction a pending transaction should be created");
        storage
            .create_transaction(
                &healthy_txn_b_as_id,
                &format!("long-window-healthy-b-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("healthy-b-{transaction_index}")}})],
            )
            .await
            .expect("healthy transaction b pending transaction should be created");
    }

    for event_index in 0..60 {
        manager
            .push_event(
                &event_heavy_a_as_id,
                &event_heavy_a_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("event-heavy-a-{event_index}")}),
                None,
            )
            .await
            .expect("event-heavy a enqueue should succeed");
        manager
            .push_event(
                &event_heavy_b_as_id,
                &event_heavy_b_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("event-heavy-b-{event_index}")}),
                None,
            )
            .await
            .expect("event-heavy b enqueue should succeed");
    }

    scheduler.run_once().await.expect("long-window tick one should complete");
    scheduler.run_once().await.expect("long-window tick two should complete");
    scheduler.run_once().await.expect("long-window tick three should complete");
    scheduler.run_once().await.expect("long-window tick four should complete");

    let failing_requests = failing_server.received_requests().await.expect("failing requests should load");
    let healthy_txn_a_requests =
        healthy_txn_a_server.received_requests().await.expect("healthy transaction a requests should load");
    let healthy_txn_b_requests =
        healthy_txn_b_server.received_requests().await.expect("healthy transaction b requests should load");
    let event_heavy_a_requests =
        event_heavy_a_server.received_requests().await.expect("event-heavy a requests should load");
    let event_heavy_b_requests =
        event_heavy_b_server.received_requests().await.expect("event-heavy b requests should load");

    assert_eq!(
        failing_requests.len(),
        1,
        "failing service should attempt delivery once and then stay suppressed by retry_backoff during the long window"
    );
    assert_eq!(
        healthy_txn_a_requests.len() + healthy_txn_b_requests.len(),
        4,
        "healthy pending-transaction services should consume all four seeded transactions across the long window"
    );
    assert!(
        healthy_txn_a_requests.len() >= 2 && healthy_txn_b_requests.len() >= 2,
        "each healthy pending-transaction service should continue to make progress under sustained contention"
    );
    assert!(
        !event_heavy_a_requests.is_empty() && !event_heavy_b_requests.is_empty(),
        "both event-heavy services should eventually receive dispatch slots instead of starving behind retry_backoff and transaction pressure"
    );

    let healthy_txn_a_pending = storage
        .get_pending_transactions(&healthy_txn_a_as_id)
        .await
        .expect("healthy transaction a pending transactions should load");
    let healthy_txn_b_pending = storage
        .get_pending_transactions(&healthy_txn_b_as_id)
        .await
        .expect("healthy transaction b pending transactions should load");
    assert!(
        healthy_txn_a_pending.is_empty(),
        "healthy transaction a backlog should be drained by the end of the window"
    );
    assert!(
        healthy_txn_b_pending.is_empty(),
        "healthy transaction b backlog should be drained by the end of the window"
    );

    let event_heavy_a_pending =
        storage.get_pending_events(&event_heavy_a_as_id, 100).await.expect("event-heavy a pending events should load");
    let event_heavy_b_pending =
        storage.get_pending_events(&event_heavy_b_as_id, 100).await.expect("event-heavy b pending events should load");
    assert!(event_heavy_a_pending.is_empty(), "event-heavy a backlog should be drained once it eventually gets a slot");
    assert!(event_heavy_b_pending.is_empty(), "event-heavy b backlog should be drained once it eventually gets a slot");

    let failing_transaction_state = manager
        .get_state(&failing_as_id, "scheduler_transaction_state")
        .await
        .expect("failing transaction state lookup should succeed")
        .expect("failing transaction state should be persisted");
    assert_eq!(failing_transaction_state.state_value, "retry_backoff");

    let event_heavy_a_capacity_count = manager
        .get_state(&event_heavy_a_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("event-heavy a capacity count lookup should succeed")
        .expect("event-heavy a capacity count should be persisted");
    let event_heavy_b_capacity_count = manager
        .get_state(&event_heavy_b_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("event-heavy b capacity count lookup should succeed")
        .expect("event-heavy b capacity count should be persisted");
    assert!(
        event_heavy_a_capacity_count.state_value.parse::<i64>().unwrap_or(0) >= 1
            && event_heavy_b_capacity_count.state_value.parse::<i64>().unwrap_or(0) >= 1,
        "both event-heavy services should first be deferred under capacity pressure before later rotating into dispatch"
    );
}

#[tokio::test]
async fn test_appservice_scheduler_continuous_event_ingress_does_not_starve_event_bucket_after_transaction_backlog_drains(
) {
    let pool = crate::require_test_pool().await;

    let healthy_txn_a_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_txn_a_server).await;

    let healthy_txn_b_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_txn_b_server).await;

    let event_heavy_a_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_heavy_a_server).await;

    let event_heavy_b_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_heavy_b_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 25, 500, 2, 50, 2);
    let storage = ApplicationServiceStorage::new(&pool);

    let scenario_id = unique_id();

    let healthy_txn_a_as_id = format!("continuous-ingress-healthy-txn-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_txn_a_as_id.clone(),
            url: Some(healthy_txn_a_server.uri()),
            as_token: format!("as_token_{healthy_txn_a_as_id}"),
            hs_token: format!("hs_token_{healthy_txn_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("continuous ingress healthy txn a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!continuous-ingress-healthy-txn-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy transaction appservice a registration should succeed");

    let healthy_txn_b_as_id = format!("continuous-ingress-healthy-txn-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_txn_b_as_id.clone(),
            url: Some(healthy_txn_b_server.uri()),
            as_token: format!("as_token_{healthy_txn_b_as_id}"),
            hs_token: format!("hs_token_{healthy_txn_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("continuous ingress healthy txn b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!continuous-ingress-healthy-txn-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy transaction appservice b registration should succeed");

    let event_heavy_a_as_id = format!("continuous-ingress-event-heavy-a-{}", unique_id());
    let event_heavy_a_room_id = format!("!continuous-ingress-event-heavy-a-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_heavy_a_as_id.clone(),
            url: Some(event_heavy_a_server.uri()),
            as_token: format!("as_token_{event_heavy_a_as_id}"),
            hs_token: format!("hs_token_{event_heavy_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("continuous ingress event heavy a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!continuous-ingress-event-heavy-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event-heavy appservice a registration should succeed");

    let event_heavy_b_as_id = format!("continuous-ingress-event-heavy-b-{}", unique_id());
    let event_heavy_b_room_id = format!("!continuous-ingress-event-heavy-b-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_heavy_b_as_id.clone(),
            url: Some(event_heavy_b_server.uri()),
            as_token: format!("as_token_{event_heavy_b_as_id}"),
            hs_token: format!("hs_token_{event_heavy_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("continuous ingress event heavy b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!continuous-ingress-event-heavy-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event-heavy appservice b registration should succeed");

    for transaction_index in 0..4 {
        storage
            .create_transaction(
                &healthy_txn_a_as_id,
                &format!("continuous-ingress-healthy-a-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("healthy-a-{transaction_index}")}})],
            )
            .await
            .expect("healthy transaction a pending transaction should be created");
        storage
            .create_transaction(
                &healthy_txn_b_as_id,
                &format!("continuous-ingress-healthy-b-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("healthy-b-{transaction_index}")}})],
            )
            .await
            .expect("healthy transaction b pending transaction should be created");
    }

    for event_index in 0..25 {
        manager
            .push_event(
                &event_heavy_a_as_id,
                &event_heavy_a_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("continuous-ingress-event-a-initial-{event_index}")}),
                None,
            )
            .await
            .expect("event-heavy a initial enqueue should succeed");
        manager
            .push_event(
                &event_heavy_b_as_id,
                &event_heavy_b_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("continuous-ingress-event-b-initial-{event_index}")}),
                None,
            )
            .await
            .expect("event-heavy b initial enqueue should succeed");
    }

    for tick in 0..4 {
        scheduler
            .run_once()
            .await
            .unwrap_or_else(|_| panic!("continuous-ingress transaction-pressure tick {tick} should complete"));

        if tick < 3 {
            for event_index in 0..25 {
                manager
                    .push_event(
                        &event_heavy_a_as_id,
                        &event_heavy_a_room_id,
                        "m.room.message",
                        "@bridge:localhost",
                        json!({"msgtype": "m.text", "body": format!("continuous-ingress-event-a-tick-{tick}-{event_index}")}),
                        None,
                    )
                    .await
                    .expect("event-heavy a continuous enqueue should succeed");
                manager
                    .push_event(
                        &event_heavy_b_as_id,
                        &event_heavy_b_room_id,
                        "m.room.message",
                        "@bridge:localhost",
                        json!({"msgtype": "m.text", "body": format!("continuous-ingress-event-b-tick-{tick}-{event_index}")}),
                        None,
                    )
                    .await
                    .expect("event-heavy b continuous enqueue should succeed");
            }
        }
    }

    let event_heavy_a_requests_during_transaction_pressure =
        event_heavy_a_server.received_requests().await.expect("event-heavy a intermediate requests should load");
    let event_heavy_b_requests_during_transaction_pressure =
        event_heavy_b_server.received_requests().await.expect("event-heavy b intermediate requests should load");
    assert_eq!(
        event_heavy_a_requests_during_transaction_pressure.len()
            + event_heavy_b_requests_during_transaction_pressure.len(),
        0,
        "event bucket should remain deferred while both pending-transaction services still occupy all dispatch slots"
    );

    for tick in 4..8 {
        scheduler
            .run_once()
            .await
            .unwrap_or_else(|_| panic!("continuous-ingress recovery tick {tick} should complete"));
    }

    let healthy_txn_a_requests =
        healthy_txn_a_server.received_requests().await.expect("healthy transaction a requests should load");
    let healthy_txn_b_requests =
        healthy_txn_b_server.received_requests().await.expect("healthy transaction b requests should load");
    let event_heavy_a_requests =
        event_heavy_a_server.received_requests().await.expect("event-heavy a requests should load");
    let event_heavy_b_requests =
        event_heavy_b_server.received_requests().await.expect("event-heavy b requests should load");

    assert_eq!(healthy_txn_a_requests.len(), 4, "healthy transaction a should drain all four seeded transactions");
    assert_eq!(healthy_txn_b_requests.len(), 4, "healthy transaction b should drain all four seeded transactions");
    assert_eq!(
        event_heavy_a_requests.len(),
        4,
        "event-heavy a should later drain four 25-event batches after transaction pressure releases"
    );
    assert_eq!(
        event_heavy_b_requests.len(),
        4,
        "event-heavy b should later drain four 25-event batches after transaction pressure releases"
    );

    let healthy_txn_a_pending = storage
        .get_pending_transactions(&healthy_txn_a_as_id)
        .await
        .expect("healthy transaction a pending transactions should load");
    let healthy_txn_b_pending = storage
        .get_pending_transactions(&healthy_txn_b_as_id)
        .await
        .expect("healthy transaction b pending transactions should load");
    assert!(
        healthy_txn_a_pending.is_empty(),
        "healthy transaction a backlog should be drained by the end of the window"
    );
    assert!(
        healthy_txn_b_pending.is_empty(),
        "healthy transaction b backlog should be drained by the end of the window"
    );

    let event_heavy_a_pending =
        storage.get_pending_events(&event_heavy_a_as_id, 120).await.expect("event-heavy a pending events should load");
    let event_heavy_b_pending =
        storage.get_pending_events(&event_heavy_b_as_id, 120).await.expect("event-heavy b pending events should load");
    assert!(event_heavy_a_pending.is_empty(), "event-heavy a backlog should be drained after sustained ingestion");
    assert!(event_heavy_b_pending.is_empty(), "event-heavy b backlog should be drained after sustained ingestion");

    let event_heavy_a_capacity_count = manager
        .get_state(&event_heavy_a_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("event-heavy a capacity count lookup should succeed")
        .expect("event-heavy a capacity count should be persisted");
    let event_heavy_b_capacity_count = manager
        .get_state(&event_heavy_b_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("event-heavy b capacity count lookup should succeed")
        .expect("event-heavy b capacity count should be persisted");
    assert!(
        event_heavy_a_capacity_count.state_value.parse::<i64>().unwrap_or(0) >= 4
            && event_heavy_b_capacity_count.state_value.parse::<i64>().unwrap_or(0) >= 4,
        "event bucket services should record repeated capacity pressure across the sustained transaction-heavy window"
    );
}

#[tokio::test]
async fn test_appservice_scheduler_super_event_heavy_service_begins_dispatch_within_two_ticks_under_light_transaction_bursts(
) {
    let pool = crate::require_test_pool().await;

    let transaction_light_a_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&transaction_light_a_server).await;

    let transaction_light_b_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&transaction_light_b_server).await;

    let transaction_light_c_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&transaction_light_c_server).await;

    let super_event_heavy_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&super_event_heavy_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 50, 500, 2, 50, 2);
    let storage = ApplicationServiceStorage::new(&pool);

    let scenario_id = unique_id();

    let transaction_light_a_as_id = format!("super-event-heavy-light-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: transaction_light_a_as_id.clone(),
            url: Some(transaction_light_a_server.uri()),
            as_token: format!("as_token_{transaction_light_a_as_id}"),
            hs_token: format!("hs_token_{transaction_light_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("super event heavy light transaction a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!super-event-heavy-light-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("light transaction appservice a registration should succeed");

    let transaction_light_b_as_id = format!("super-event-heavy-light-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: transaction_light_b_as_id.clone(),
            url: Some(transaction_light_b_server.uri()),
            as_token: format!("as_token_{transaction_light_b_as_id}"),
            hs_token: format!("hs_token_{transaction_light_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("super event heavy light transaction b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!super-event-heavy-light-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("light transaction appservice b registration should succeed");

    let transaction_light_c_as_id = format!("super-event-heavy-light-c-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: transaction_light_c_as_id.clone(),
            url: Some(transaction_light_c_server.uri()),
            as_token: format!("as_token_{transaction_light_c_as_id}"),
            hs_token: format!("hs_token_{transaction_light_c_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("super event heavy light transaction c".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!super-event-heavy-light-c-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("light transaction appservice c registration should succeed");

    let super_event_heavy_as_id = format!("super-event-heavy-{}", unique_id());
    let super_event_heavy_room_id = format!("!super-event-heavy-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: super_event_heavy_as_id.clone(),
            url: Some(super_event_heavy_server.uri()),
            as_token: format!("as_token_{super_event_heavy_as_id}"),
            hs_token: format!("hs_token_{super_event_heavy_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("super event heavy".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!super-event-heavy-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("super event-heavy appservice registration should succeed");

    storage
        .create_transaction(
            &transaction_light_a_as_id,
            &format!("super-event-heavy-light-a-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "light-a-initial"}})],
        )
        .await
        .expect("light transaction a pending transaction should be created");
    storage
        .create_transaction(
            &transaction_light_b_as_id,
            &format!("super-event-heavy-light-b-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "light-b-initial"}})],
        )
        .await
        .expect("light transaction b pending transaction should be created");
    storage
        .create_transaction(
            &transaction_light_c_as_id,
            &format!("super-event-heavy-light-c-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "light-c-initial"}})],
        )
        .await
        .expect("light transaction c pending transaction should be created");

    for event_index in 0..160 {
        manager
            .push_event(
                &super_event_heavy_as_id,
                &super_event_heavy_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("super-event-heavy-{event_index}")}),
                None,
            )
            .await
            .expect("super event-heavy enqueue should succeed");
    }

    scheduler.run_once().await.expect("super event-heavy tick one should complete");

    let tick_one_light_request_count = transaction_light_a_server
        .received_requests()
        .await
        .expect("light transaction a requests should load")
        .len()
        + transaction_light_b_server.received_requests().await.expect("light transaction b requests should load").len()
        + transaction_light_c_server.received_requests().await.expect("light transaction c requests should load").len();
    let tick_one_super_event_heavy_requests =
        super_event_heavy_server.received_requests().await.expect("super event-heavy tick one requests should load");
    assert_eq!(
        tick_one_light_request_count, 2,
        "first tick should spend both slots on light pending-transaction services"
    );
    assert_eq!(
        tick_one_super_event_heavy_requests.len(),
        0,
        "super event-heavy service should be capacity-limited on the first tick"
    );

    let super_event_heavy_last_result = manager
        .get_state(&super_event_heavy_as_id, "scheduler_last_result")
        .await
        .expect("super event-heavy last result lookup should succeed")
        .expect("super event-heavy last result should be persisted");
    assert_eq!(super_event_heavy_last_result.state_value, "capacity_limited");

    let super_event_heavy_backlog_state = manager
        .get_state(&super_event_heavy_as_id, "scheduler_backlog_state")
        .await
        .expect("super event-heavy backlog state lookup should succeed")
        .expect("super event-heavy backlog state should be persisted");
    assert_eq!(super_event_heavy_backlog_state.state_value, "high");

    scheduler.run_once().await.expect("super event-heavy tick two should complete");

    let tick_two_super_event_heavy_requests =
        super_event_heavy_server.received_requests().await.expect("super event-heavy tick two requests should load");
    assert_eq!(
        tick_two_super_event_heavy_requests.len(),
        1,
        "super event-heavy service should begin dispatching by the second tick once one light transaction remains"
    );

    let pending_after_tick_two = storage
        .get_pending_events(&super_event_heavy_as_id, 200)
        .await
        .expect("super event-heavy pending events after tick two should load");
    assert_eq!(
        pending_after_tick_two.len(),
        110,
        "one 50-event batch should have drained by the second tick from the initial 160-event backlog"
    );

    storage
        .create_transaction(
            &transaction_light_a_as_id,
            &format!("super-event-heavy-light-a-follow-up-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "light-a-follow-up"}})],
        )
        .await
        .expect("light transaction a follow-up pending transaction should be created");

    scheduler.run_once().await.expect("super event-heavy tick three should complete");
    scheduler.run_once().await.expect("super event-heavy tick four should complete");
    scheduler.run_once().await.expect("super event-heavy tick five should complete");

    let final_light_a_requests =
        transaction_light_a_server.received_requests().await.expect("final light transaction a requests should load");
    let final_light_b_requests =
        transaction_light_b_server.received_requests().await.expect("final light transaction b requests should load");
    let final_light_c_requests =
        transaction_light_c_server.received_requests().await.expect("final light transaction c requests should load");
    let final_super_event_heavy_requests =
        super_event_heavy_server.received_requests().await.expect("final super event-heavy requests should load");

    assert_eq!(
        final_light_a_requests.len(),
        2,
        "light transaction a should deliver its initial and follow-up transactions"
    );
    assert_eq!(final_light_b_requests.len(), 1, "light transaction b should deliver its single burst transaction");
    assert_eq!(final_light_c_requests.len(), 1, "light transaction c should deliver its single burst transaction");
    assert_eq!(
        final_super_event_heavy_requests.len(),
        4,
        "super event-heavy service should drain four 50-event batches without being re-starved by the follow-up light burst"
    );

    let final_pending_events = storage
        .get_pending_events(&super_event_heavy_as_id, 200)
        .await
        .expect("final super event-heavy pending events should load");
    assert!(final_pending_events.is_empty(), "super event-heavy backlog should be fully drained by the fifth tick");

    let super_event_heavy_capacity_count = manager
        .get_state(&super_event_heavy_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("super event-heavy capacity count lookup should succeed")
        .expect("super event-heavy capacity count should be persisted");
    assert!(
        super_event_heavy_capacity_count.state_value.parse::<i64>().unwrap_or(0) >= 1,
        "super event-heavy service should record at least one real capacity-limited observation before it begins dispatching"
    );
}

#[tokio::test]
async fn test_appservice_scheduler_recovers_after_transient_failure_without_restarving_event_bucket() {
    let pool = crate::require_test_pool().await;

    let failing_server = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&failing_server)
        .await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&failing_server).await;

    let healthy_txn_a_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_txn_a_server).await;

    let healthy_txn_b_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_txn_b_server).await;

    let event_heavy_a_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_heavy_a_server).await;

    let event_heavy_b_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_heavy_b_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 30, 500, 2, 50, 2);
    let storage = ApplicationServiceStorage::new(&pool);

    let scenario_id = unique_id();

    let failing_as_id = format!("recovery-window-failing-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: failing_as_id.clone(),
            url: Some(failing_server.uri()),
            as_token: format!("as_token_{failing_as_id}"),
            hs_token: format!("hs_token_{failing_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("recovery-window failing".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!recovery-window-failing-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("failing appservice registration should succeed");

    let healthy_txn_a_as_id = format!("recovery-window-healthy-txn-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_txn_a_as_id.clone(),
            url: Some(healthy_txn_a_server.uri()),
            as_token: format!("as_token_{healthy_txn_a_as_id}"),
            hs_token: format!("hs_token_{healthy_txn_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("recovery-window healthy txn a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!recovery-window-healthy-txn-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy transaction appservice a registration should succeed");

    let healthy_txn_b_as_id = format!("recovery-window-healthy-txn-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_txn_b_as_id.clone(),
            url: Some(healthy_txn_b_server.uri()),
            as_token: format!("as_token_{healthy_txn_b_as_id}"),
            hs_token: format!("hs_token_{healthy_txn_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("recovery-window healthy txn b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!recovery-window-healthy-txn-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy transaction appservice b registration should succeed");

    let event_heavy_a_as_id = format!("recovery-window-event-heavy-a-{}", unique_id());
    let event_heavy_a_room_id = format!("!recovery-window-event-heavy-a-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_heavy_a_as_id.clone(),
            url: Some(event_heavy_a_server.uri()),
            as_token: format!("as_token_{event_heavy_a_as_id}"),
            hs_token: format!("hs_token_{event_heavy_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("recovery-window event heavy a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!recovery-window-event-heavy-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event-heavy appservice a registration should succeed");

    let event_heavy_b_as_id = format!("recovery-window-event-heavy-b-{}", unique_id());
    let event_heavy_b_room_id = format!("!recovery-window-event-heavy-b-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_heavy_b_as_id.clone(),
            url: Some(event_heavy_b_server.uri()),
            as_token: format!("as_token_{event_heavy_b_as_id}"),
            hs_token: format!("hs_token_{event_heavy_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("recovery-window event heavy b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!recovery-window-event-heavy-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event-heavy appservice b registration should succeed");

    storage
        .create_transaction(
            &failing_as_id,
            &format!("recovery-window-failing-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "failing-once-then-recovers"}})],
        )
        .await
        .expect("failing pending transaction should be created");

    for transaction_index in 0..2 {
        storage
            .create_transaction(
                &healthy_txn_a_as_id,
                &format!("recovery-window-healthy-a-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("healthy-a-{transaction_index}")}})],
            )
            .await
            .expect("healthy transaction a pending transaction should be created");
        storage
            .create_transaction(
                &healthy_txn_b_as_id,
                &format!("recovery-window-healthy-b-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("healthy-b-{transaction_index}")}})],
            )
            .await
            .expect("healthy transaction b pending transaction should be created");
    }

    for event_index in 0..60 {
        manager
            .push_event(
                &event_heavy_a_as_id,
                &event_heavy_a_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("recovery-event-a-{event_index}")}),
                None,
            )
            .await
            .expect("event-heavy a enqueue should succeed");
        manager
            .push_event(
                &event_heavy_b_as_id,
                &event_heavy_b_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("recovery-event-b-{event_index}")}),
                None,
            )
            .await
            .expect("event-heavy b enqueue should succeed");
    }

    scheduler.run_once().await.expect("recovery-window tick one should complete");
    scheduler.run_once().await.expect("recovery-window tick two should complete");
    scheduler.run_once().await.expect("recovery-window tick three should complete");

    // sleep-reason: 条件轮询的间隔（外层已有 timeout 与 break 条件）或产品语义的恢复窗口
    tokio::time::sleep(std::time::Duration::from_millis(5_200)).await;

    scheduler.run_once().await.expect("recovery-window tick four should complete");
    scheduler.run_once().await.expect("recovery-window tick five should complete");
    scheduler.run_once().await.expect("recovery-window tick six should complete");

    let failing_requests = failing_server.received_requests().await.expect("failing requests should load");
    let healthy_txn_a_requests =
        healthy_txn_a_server.received_requests().await.expect("healthy transaction a requests should load");
    let healthy_txn_b_requests =
        healthy_txn_b_server.received_requests().await.expect("healthy transaction b requests should load");
    let event_heavy_a_requests =
        event_heavy_a_server.received_requests().await.expect("event-heavy a requests should load");
    let event_heavy_b_requests =
        event_heavy_b_server.received_requests().await.expect("event-heavy b requests should load");

    assert_eq!(
        failing_requests.len(),
        2,
        "failing service should fail once and then succeed once after the backoff window expires"
    );
    assert_eq!(
        healthy_txn_a_requests.len() + healthy_txn_b_requests.len(),
        4,
        "healthy pending-transaction services should drain all four seeded transactions despite recovery retries"
    );
    assert!(
        !event_heavy_a_requests.is_empty() && !event_heavy_b_requests.is_empty(),
        "event-heavy services should still keep making progress after the failing service becomes ready again"
    );

    let healthy_txn_a_pending = storage
        .get_pending_transactions(&healthy_txn_a_as_id)
        .await
        .expect("healthy transaction a pending transactions should load");
    let healthy_txn_b_pending = storage
        .get_pending_transactions(&healthy_txn_b_as_id)
        .await
        .expect("healthy transaction b pending transactions should load");
    assert!(healthy_txn_a_pending.is_empty(), "healthy transaction a backlog should be drained");
    assert!(healthy_txn_b_pending.is_empty(), "healthy transaction b backlog should be drained");

    let event_heavy_a_pending =
        storage.get_pending_events(&event_heavy_a_as_id, 100).await.expect("event-heavy a pending events should load");
    let event_heavy_b_pending =
        storage.get_pending_events(&event_heavy_b_as_id, 100).await.expect("event-heavy b pending events should load");
    assert!(
        event_heavy_a_pending.is_empty(),
        "event-heavy a backlog should be drained by the end of the recovery window"
    );
    assert!(
        event_heavy_b_pending.is_empty(),
        "event-heavy b backlog should be drained by the end of the recovery window"
    );

    let failing_last_result = manager
        .get_state(&failing_as_id, "scheduler_last_result")
        .await
        .expect("failing last result lookup should succeed")
        .expect("failing last result should be persisted");
    assert!(
        matches!(failing_last_result.state_value.as_str(), "success" | "dispatched"),
        "failing service should leave backoff and return to a healthy dispatched/success state after recovery"
    );

    let failing_transaction_state = manager
        .get_state(&failing_as_id, "scheduler_transaction_state")
        .await
        .expect("failing transaction state lookup should succeed")
        .expect("failing transaction state should be persisted");
    assert_eq!(failing_transaction_state.state_value, "idle");

    let failing_success_count = manager
        .get_state(&failing_as_id, "scheduler_total_success_count")
        .await
        .expect("failing success count lookup should succeed")
        .expect("failing success count should be persisted");
    assert_eq!(failing_success_count.state_value, "1");

    let failing_failure_count = manager
        .get_state(&failing_as_id, "scheduler_total_failure_count")
        .await
        .expect("failing failure count lookup should succeed")
        .expect("failing failure count should be persisted");
    assert_eq!(failing_failure_count.state_value, "1");

    if let Some(failing_backoff_count) = manager
        .get_state(&failing_as_id, "scheduler_total_backoff_count")
        .await
        .expect("failing backoff count lookup should succeed")
    {
        assert!(
            failing_backoff_count.state_value.parse::<i64>().unwrap_or(0) >= 1,
            "failing service should record retry_backoff observations when the scheduler revisits it before the retry window expires"
        );
    }

    let event_heavy_a_capacity_count = manager
        .get_state(&event_heavy_a_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("event-heavy a capacity count lookup should succeed")
        .expect("event-heavy a capacity count should be persisted");
    let event_heavy_b_capacity_count = manager
        .get_state(&event_heavy_b_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("event-heavy b capacity count lookup should succeed")
        .expect("event-heavy b capacity count should be persisted");
    assert!(
        event_heavy_a_capacity_count.state_value.parse::<i64>().unwrap_or(0) >= 1
            && event_heavy_b_capacity_count.state_value.parse::<i64>().unwrap_or(0) >= 1,
        "event bucket services should first experience real capacity pressure before recovering dispatch opportunity"
    );

    let statistics = manager.get_statistics().await.expect("scheduler statistics should load");
    let failing_statistics = statistics
        .iter()
        .find(|entry| entry["as_id"] == failing_as_id)
        .expect("failing appservice should be present in statistics");
    assert_eq!(failing_statistics["pending_transaction_count"], 0);
    assert_eq!(failing_statistics["scheduler"]["available"], true);
    assert!(
        matches!(failing_statistics["scheduler"]["last_result"].as_str(), Some("success" | "dispatched")),
        "statistics should report the recovering service in a healthy dispatched/success state"
    );
    assert_eq!(failing_statistics["scheduler"]["transaction_state"], "idle");
    assert_eq!(failing_statistics["scheduler"]["total_success_count"], 1);
    assert_eq!(failing_statistics["scheduler"]["total_failure_count"], 1);
}

#[tokio::test]
async fn test_appservice_scheduler_recovers_multiple_retry_backoff_services_without_restarving_event_bucket() {
    let pool = crate::require_test_pool().await;

    let failing_a_server = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&failing_a_server)
        .await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&failing_a_server).await;

    let failing_b_server = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&failing_b_server)
        .await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&failing_b_server).await;

    let healthy_txn_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&healthy_txn_server).await;

    let event_heavy_a_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_heavy_a_server).await;

    let event_heavy_b_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&event_heavy_b_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 30, 500, 3, 50, 2);
    let storage = ApplicationServiceStorage::new(&pool);

    let scenario_id = unique_id();

    let failing_a_as_id = format!("multi-recovery-failing-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: failing_a_as_id.clone(),
            url: Some(failing_a_server.uri()),
            as_token: format!("as_token_{failing_a_as_id}"),
            hs_token: format!("hs_token_{failing_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("multi-recovery failing a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!multi-recovery-failing-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("failing appservice a registration should succeed");

    let failing_b_as_id = format!("multi-recovery-failing-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: failing_b_as_id.clone(),
            url: Some(failing_b_server.uri()),
            as_token: format!("as_token_{failing_b_as_id}"),
            hs_token: format!("hs_token_{failing_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("multi-recovery failing b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!multi-recovery-failing-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("failing appservice b registration should succeed");

    let healthy_txn_as_id = format!("multi-recovery-healthy-txn-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: healthy_txn_as_id.clone(),
            url: Some(healthy_txn_server.uri()),
            as_token: format!("as_token_{healthy_txn_as_id}"),
            hs_token: format!("hs_token_{healthy_txn_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("multi-recovery healthy txn".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!multi-recovery-healthy-txn-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("healthy transaction appservice registration should succeed");

    let event_heavy_a_as_id = format!("multi-recovery-event-heavy-a-{}", unique_id());
    let event_heavy_a_room_id = format!("!multi-recovery-event-heavy-a-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_heavy_a_as_id.clone(),
            url: Some(event_heavy_a_server.uri()),
            as_token: format!("as_token_{event_heavy_a_as_id}"),
            hs_token: format!("hs_token_{event_heavy_a_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("multi-recovery event heavy a".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!multi-recovery-event-heavy-a-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event-heavy appservice a registration should succeed");

    let event_heavy_b_as_id = format!("multi-recovery-event-heavy-b-{}", unique_id());
    let event_heavy_b_room_id = format!("!multi-recovery-event-heavy-b-{scenario_id}-room:localhost");
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: event_heavy_b_as_id.clone(),
            url: Some(event_heavy_b_server.uri()),
            as_token: format!("as_token_{event_heavy_b_as_id}"),
            hs_token: format!("hs_token_{event_heavy_b_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("multi-recovery event heavy b".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": format!("^!multi-recovery-event-heavy-b-{scenario_id}.*:localhost$")}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("event-heavy appservice b registration should succeed");

    storage
        .create_transaction(
            &failing_a_as_id,
            &format!("multi-recovery-failing-a-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "failing-a-once-then-recovers"}})],
        )
        .await
        .expect("failing a pending transaction should be created");
    storage
        .create_transaction(
            &failing_b_as_id,
            &format!("multi-recovery-failing-b-{scenario_id}"),
            &[json!({"type": "m.room.message", "content": {"body": "failing-b-once-then-recovers"}})],
        )
        .await
        .expect("failing b pending transaction should be created");

    for transaction_index in 0..2 {
        storage
            .create_transaction(
                &healthy_txn_as_id,
                &format!("multi-recovery-healthy-{scenario_id}-{transaction_index}"),
                &[json!({"type": "m.room.message", "content": {"body": format!("healthy-{transaction_index}")}})],
            )
            .await
            .expect("healthy transaction pending transaction should be created");
    }

    for event_index in 0..90 {
        manager
            .push_event(
                &event_heavy_a_as_id,
                &event_heavy_a_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("multi-recovery-event-a-{event_index}")}),
                None,
            )
            .await
            .expect("event-heavy a enqueue should succeed");
        manager
            .push_event(
                &event_heavy_b_as_id,
                &event_heavy_b_room_id,
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("multi-recovery-event-b-{event_index}")}),
                None,
            )
            .await
            .expect("event-heavy b enqueue should succeed");
    }

    scheduler.run_once().await.expect("multi-recovery tick one should complete");
    scheduler.run_once().await.expect("multi-recovery tick two should complete");

    // sleep-reason: 条件轮询的间隔（外层已有 timeout 与 break 条件）或产品语义的恢复窗口
    tokio::time::sleep(std::time::Duration::from_millis(5_200)).await;

    scheduler.run_once().await.expect("multi-recovery tick three should complete");
    scheduler.run_once().await.expect("multi-recovery tick four should complete");
    scheduler.run_once().await.expect("multi-recovery tick five should complete");

    let failing_a_requests = failing_a_server.received_requests().await.expect("failing a requests should load");
    let failing_b_requests = failing_b_server.received_requests().await.expect("failing b requests should load");
    let healthy_txn_requests =
        healthy_txn_server.received_requests().await.expect("healthy transaction requests should load");
    let event_heavy_a_requests =
        event_heavy_a_server.received_requests().await.expect("event-heavy a requests should load");
    let event_heavy_b_requests =
        event_heavy_b_server.received_requests().await.expect("event-heavy b requests should load");

    assert_eq!(
        failing_a_requests.len(),
        2,
        "failing service a should fail once and then succeed once after re-entering contention"
    );
    assert_eq!(
        failing_b_requests.len(),
        2,
        "failing service b should fail once and then succeed once after re-entering contention"
    );
    assert_eq!(
        healthy_txn_requests.len(),
        2,
        "healthy pending-transaction service should drain both seeded transactions despite two recovering contenders"
    );
    assert_eq!(
        event_heavy_a_requests.len(),
        3,
        "event-heavy a should still drain three batches instead of starving behind the recovering retry_backoff services"
    );
    assert_eq!(
        event_heavy_b_requests.len(),
        3,
        "event-heavy b should still drain three batches instead of starving behind the recovering retry_backoff services"
    );

    let healthy_txn_pending =
        storage.get_pending_transactions(&healthy_txn_as_id).await.expect("healthy pending transactions should load");
    assert!(healthy_txn_pending.is_empty(), "healthy transaction backlog should be drained");

    let event_heavy_a_pending =
        storage.get_pending_events(&event_heavy_a_as_id, 120).await.expect("event-heavy a pending events should load");
    let event_heavy_b_pending =
        storage.get_pending_events(&event_heavy_b_as_id, 120).await.expect("event-heavy b pending events should load");
    assert!(
        event_heavy_a_pending.is_empty(),
        "event-heavy a backlog should be drained by the end of the recovery window"
    );
    assert!(
        event_heavy_b_pending.is_empty(),
        "event-heavy b backlog should be drained by the end of the recovery window"
    );

    for failing_as_id in [&failing_a_as_id, &failing_b_as_id] {
        let failing_last_result = manager
            .get_state(failing_as_id, "scheduler_last_result")
            .await
            .expect("failing last result lookup should succeed")
            .expect("failing last result should be persisted");
        assert!(
            matches!(failing_last_result.state_value.as_str(), "success" | "dispatched"),
            "recovering retry_backoff service should end in a healthy dispatched/success state"
        );

        let failing_transaction_state = manager
            .get_state(failing_as_id, "scheduler_transaction_state")
            .await
            .expect("failing transaction state lookup should succeed")
            .expect("failing transaction state should be persisted");
        assert_eq!(failing_transaction_state.state_value, "idle");

        let failing_backoff_count = manager
            .get_state(failing_as_id, "scheduler_total_backoff_count")
            .await
            .expect("failing backoff count lookup should succeed")
            .expect("failing backoff count should be persisted");
        assert!(
            failing_backoff_count.state_value.parse::<i64>().unwrap_or(0) >= 1,
            "each recovering service should enter retry_backoff before becoming ready again"
        );

        let failing_statistics = manager
            .get_statistics()
            .await
            .expect("scheduler statistics should load")
            .into_iter()
            .find(|entry| entry["as_id"] == failing_as_id.as_str())
            .expect("recovering appservice should be present in statistics");
        assert_eq!(failing_statistics["pending_transaction_count"], 0);
        assert_eq!(failing_statistics["scheduler"]["transaction_state"], "idle");
    }

    let event_heavy_a_capacity_count = manager
        .get_state(&event_heavy_a_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("event-heavy a capacity count lookup should succeed")
        .expect("event-heavy a capacity count should be persisted");
    let event_heavy_b_capacity_count = manager
        .get_state(&event_heavy_b_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("event-heavy b capacity count lookup should succeed")
        .expect("event-heavy b capacity count should be persisted");
    assert!(
        event_heavy_a_capacity_count.state_value.parse::<i64>().unwrap_or(0) >= 1
            && event_heavy_b_capacity_count.state_value.parse::<i64>().unwrap_or(0) >= 1,
        "event bucket services should observe real capacity pressure before later rotating back into dispatch"
    );
}

#[tokio::test]
async fn test_appservice_scheduler_uses_custom_backlog_thresholds_for_limited_service() {
    let pool = crate::require_test_pool().await;

    let first_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&first_server).await;

    let second_server = MockServer::start().await;
    Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&second_server).await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::with_capacity_options(manager.clone(), 16, 500, 1, 3, 2);

    let first_as_id = format!("threshold-a-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: first_as_id.clone(),
            url: Some(first_server.uri()),
            as_token: format!("as_token_{first_as_id}"),
            hs_token: format!("hs_token_{first_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("threshold first".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!threshold-a.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("first appservice registration should succeed");

    let second_as_id = format!("threshold-b-{}", unique_id());
    manager
        .register(RegisterApplicationServiceRequest {
            as_id: second_as_id.clone(),
            url: Some(second_server.uri()),
            as_token: format!("as_token_{second_as_id}"),
            hs_token: format!("hs_token_{second_as_id}"),
            sender: "@bridge:localhost".to_string(),
            description: Some("threshold second".to_string()),
            is_rate_limited: Some(false),
            protocols: None,
            namespaces: Some(json!({
                "users": [],
                "aliases": [],
                "rooms": [{"exclusive": true, "regex": "^!threshold-b.*:localhost$"}]
            })),
            api_key: None,
            config: None,
        })
        .await
        .expect("second appservice registration should succeed");

    manager
        .push_event(
            &first_as_id,
            "!threshold-a-room:localhost",
            "m.room.message",
            "@bridge:localhost",
            json!({"msgtype": "m.text", "body": "first"}),
            None,
        )
        .await
        .expect("first event enqueue should succeed");

    for event_index in 0..2 {
        manager
            .push_event(
                &second_as_id,
                "!threshold-b-room:localhost",
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("second-{event_index}")}),
                None,
            )
            .await
            .expect("second event enqueue should succeed");
    }

    scheduler.run_once().await.expect("threshold-aware scheduler tick should complete");

    let first_requests = first_server.received_requests().await.expect("first requests should load");
    let second_requests = second_server.received_requests().await.expect("second requests should load");
    assert_eq!(
        first_requests.len() + second_requests.len(),
        1,
        "scheduler should still respect max_services_per_tick=1"
    );

    let limited_as_id = if first_requests.is_empty() { &first_as_id } else { &second_as_id };
    let limited_pending_events = manager
        .get_state(limited_as_id, "scheduler_pending_event_count")
        .await
        .expect("limited pending events lookup should succeed")
        .expect("limited pending events should be persisted");
    let limited_backlog_state = manager
        .get_state(limited_as_id, "scheduler_backlog_state")
        .await
        .expect("limited backlog state lookup should succeed")
        .expect("limited backlog state should be persisted");
    let limited_transaction_state = manager
        .get_state(limited_as_id, "scheduler_transaction_state")
        .await
        .expect("limited transaction state lookup should succeed")
        .expect("limited transaction state should be persisted");

    if limited_as_id == &first_as_id {
        assert_eq!(limited_pending_events.state_value, "1");
    } else {
        assert_eq!(limited_pending_events.state_value, "2");
    }
    assert_eq!(limited_backlog_state.state_value, "normal");
    assert_eq!(limited_transaction_state.state_value, "capacity_limited");
}

#[tokio::test]
async fn test_appservice_scheduler_default_capacity_limit_handles_ninth_service() {
    let pool = crate::require_test_pool().await;

    let manager = create_test_appservice_manager(&pool);
    let scheduler = ApplicationServiceScheduler::new(manager.clone());

    let mut servers = Vec::new();
    let mut as_ids = Vec::new();

    for service_index in 0..9 {
        let server = MockServer::start().await;
        Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&server).await;

        let as_id = format!("default-capacity-{service_index}-{}", unique_id());
        manager
            .register(RegisterApplicationServiceRequest {
                as_id: as_id.clone(),
                url: Some(server.uri()),
                as_token: format!("as_token_{as_id}"),
                hs_token: format!("hs_token_{as_id}"),
                sender: "@bridge:localhost".to_string(),
                description: Some(format!("default capacity service {service_index}")),
                is_rate_limited: Some(false),
                protocols: None,
                namespaces: Some(json!({
                    "users": [],
                    "aliases": [],
                    "rooms": [{"exclusive": true, "regex": format!("^!default-capacity-{service_index}.*:localhost$")}]
                })),
                api_key: None,
                config: None,
            })
            .await
            .expect("appservice registration should succeed");

        manager
            .push_event(
                &as_id,
                &format!("!default-capacity-{service_index}-room:localhost"),
                "m.room.message",
                "@bridge:localhost",
                json!({"msgtype": "m.text", "body": format!("service-{service_index}")}),
                None,
            )
            .await
            .expect("event enqueue should succeed");

        servers.push(server);
        as_ids.push(as_id);
    }

    scheduler.run_once().await.expect("default-capacity scheduler tick should complete");

    let mut request_counts = Vec::new();
    for server in &servers {
        request_counts.push(server.received_requests().await.expect("requests should load").len());
    }

    assert_eq!(
        request_counts.iter().sum::<usize>(),
        8,
        "default scheduler should dispatch at most eight services in one tick"
    );
    assert_eq!(
        request_counts.iter().filter(|count| **count == 0).count(),
        1,
        "exactly one service should be deferred when nine services compete for the default capacity of eight"
    );
    assert!(
        request_counts.iter().all(|count| *count <= 1),
        "each service should receive at most one transaction in the single-tick boundary test"
    );

    let limited_index = request_counts
        .iter()
        .position(|count| *count == 0)
        .expect("one service should remain limited by the default capacity");
    let limited_as_id = &as_ids[limited_index];

    let limited_result = manager
        .get_state(limited_as_id, "scheduler_last_result")
        .await
        .expect("limited result lookup should succeed")
        .expect("limited result should be persisted");
    assert_eq!(limited_result.state_value, "capacity_limited");

    let limited_txn_state = manager
        .get_state(limited_as_id, "scheduler_transaction_state")
        .await
        .expect("limited transaction state lookup should succeed")
        .expect("limited transaction state should be persisted");
    assert_eq!(limited_txn_state.state_value, "capacity_limited");

    let limited_pending_events = manager
        .get_state(limited_as_id, "scheduler_pending_event_count")
        .await
        .expect("limited pending events lookup should succeed")
        .expect("limited pending events should be persisted");
    assert_eq!(limited_pending_events.state_value, "1");

    let limited_backlog_state = manager
        .get_state(limited_as_id, "scheduler_backlog_state")
        .await
        .expect("limited backlog state lookup should succeed")
        .expect("limited backlog state should be persisted");
    assert_eq!(
        limited_backlog_state.state_value, "normal",
        "default pending thresholds should not classify a single deferred event as high backlog"
    );

    let limited_count = manager
        .get_state(limited_as_id, "scheduler_total_capacity_limited_count")
        .await
        .expect("limited count lookup should succeed")
        .expect("limited count should be persisted");
    assert_eq!(limited_count.state_value, "1");
}

#[tokio::test]
async fn test_appservice_scheduler_persists_different_backlog_state_for_default_vs_aggressive_event_thresholds() {
    async fn run_backlog_state_scenario(high_pending_event_threshold: i64) -> String {
        let pool = crate::require_test_pool().await;

        let first_server = MockServer::start().await;
        Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&first_server).await;

        let second_server = MockServer::start().await;
        Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&second_server).await;

        let manager = create_test_appservice_manager(&pool);
        let scheduler = ApplicationServiceScheduler::with_capacity_options(
            manager.clone(),
            16,
            500,
            1,
            high_pending_event_threshold,
            2,
        );

        let scenario_id = unique_id();
        let first_as_id = format!("compare-threshold-a-{}", unique_id());
        let first_room_id = format!("!compare-threshold-a-{scenario_id}-room:localhost");
        let first_room_namespace = format!("^!compare-threshold-a-{scenario_id}.*:localhost$");
        manager
            .register(RegisterApplicationServiceRequest {
                as_id: first_as_id.clone(),
                url: Some(first_server.uri()),
                as_token: format!("as_token_{first_as_id}"),
                hs_token: format!("hs_token_{first_as_id}"),
                sender: "@bridge:localhost".to_string(),
                description: Some("compare threshold first".to_string()),
                is_rate_limited: Some(false),
                protocols: None,
                namespaces: Some(json!({
                    "users": [],
                    "aliases": [],
                    "rooms": [{"exclusive": true, "regex": first_room_namespace}]
                })),
                api_key: None,
                config: None,
            })
            .await
            .expect("first appservice registration should succeed");

        let second_as_id = format!("compare-threshold-b-{}", unique_id());
        let second_room_id = format!("!compare-threshold-b-{scenario_id}-room:localhost");
        let second_room_namespace = format!("^!compare-threshold-b-{scenario_id}.*:localhost$");
        manager
            .register(RegisterApplicationServiceRequest {
                as_id: second_as_id.clone(),
                url: Some(second_server.uri()),
                as_token: format!("as_token_{second_as_id}"),
                hs_token: format!("hs_token_{second_as_id}"),
                sender: "@bridge:localhost".to_string(),
                description: Some("compare threshold second".to_string()),
                is_rate_limited: Some(false),
                protocols: None,
                namespaces: Some(json!({
                    "users": [],
                    "aliases": [],
                    "rooms": [{"exclusive": true, "regex": second_room_namespace}]
                })),
                api_key: None,
                config: None,
            })
            .await
            .expect("second appservice registration should succeed");

        for event_index in 0..25 {
            manager
                .push_event(
                    &first_as_id,
                    &first_room_id,
                    "m.room.message",
                    "@bridge:localhost",
                    json!({"msgtype": "m.text", "body": format!("first-{event_index}")}),
                    None,
                )
                .await
                .expect("first event enqueue should succeed");
            manager
                .push_event(
                    &second_as_id,
                    &second_room_id,
                    "m.room.message",
                    "@bridge:localhost",
                    json!({"msgtype": "m.text", "body": format!("second-{event_index}")}),
                    None,
                )
                .await
                .expect("second event enqueue should succeed");
        }

        scheduler.run_once().await.expect("threshold comparison scheduler tick should complete");

        let first_requests = first_server.received_requests().await.expect("first requests should load");
        let second_requests = second_server.received_requests().await.expect("second requests should load");
        assert_eq!(
            first_requests.len() + second_requests.len(),
            1,
            "comparison scenario should still dispatch only one service"
        );

        let limited_as_id = if first_requests.is_empty() { &first_as_id } else { &second_as_id };
        manager
            .get_state(limited_as_id, "scheduler_backlog_state")
            .await
            .expect("limited backlog state lookup should succeed")
            .expect("limited backlog state should be persisted")
            .state_value
    }

    let default_backlog_state = run_backlog_state_scenario(50).await;
    let aggressive_backlog_state = run_backlog_state_scenario(25).await;

    assert_eq!(default_backlog_state, "normal");
    assert_eq!(aggressive_backlog_state, "high");
}

#[tokio::test]
async fn test_appservice_scheduler_persists_different_backlog_state_for_default_vs_aggressive_transaction_thresholds() {
    async fn run_backlog_state_scenario(high_pending_transaction_threshold: i64) -> String {
        let pool = crate::require_test_pool().await;

        let first_server = MockServer::start().await;
        Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&first_server).await;

        let second_server = MockServer::start().await;
        Mock::given(method("PUT")).respond_with(ResponseTemplate::new(200)).mount(&second_server).await;

        let manager = create_test_appservice_manager(&pool);
        let scheduler = ApplicationServiceScheduler::with_capacity_options(
            manager.clone(),
            16,
            500,
            1,
            50,
            high_pending_transaction_threshold,
        );
        let storage = ApplicationServiceStorage::new(&pool);

        let scenario_id = unique_id();
        let first_as_id = format!("compare-transaction-threshold-a-{}", unique_id());
        let first_room_namespace = format!("^!compare-transaction-threshold-a-{scenario_id}.*:localhost$");
        manager
            .register(RegisterApplicationServiceRequest {
                as_id: first_as_id.clone(),
                url: Some(first_server.uri()),
                as_token: format!("as_token_{first_as_id}"),
                hs_token: format!("hs_token_{first_as_id}"),
                sender: "@bridge:localhost".to_string(),
                description: Some("compare transaction threshold first".to_string()),
                is_rate_limited: Some(false),
                protocols: None,
                namespaces: Some(json!({
                    "users": [],
                    "aliases": [],
                    "rooms": [{"exclusive": true, "regex": first_room_namespace}]
                })),
                api_key: None,
                config: None,
            })
            .await
            .expect("first appservice registration should succeed");

        let second_as_id = format!("compare-transaction-threshold-b-{}", unique_id());
        let second_room_namespace = format!("^!compare-transaction-threshold-b-{scenario_id}.*:localhost$");
        manager
            .register(RegisterApplicationServiceRequest {
                as_id: second_as_id.clone(),
                url: Some(second_server.uri()),
                as_token: format!("as_token_{second_as_id}"),
                hs_token: format!("hs_token_{second_as_id}"),
                sender: "@bridge:localhost".to_string(),
                description: Some("compare transaction threshold second".to_string()),
                is_rate_limited: Some(false),
                protocols: None,
                namespaces: Some(json!({
                    "users": [],
                    "aliases": [],
                    "rooms": [{"exclusive": true, "regex": second_room_namespace}]
                })),
                api_key: None,
                config: None,
            })
            .await
            .expect("second appservice registration should succeed");

        storage
            .create_transaction(
                &first_as_id,
                &format!("compare-transaction-a-{scenario_id}"),
                &[json!({"type": "m.room.message", "content": {"body": "first"}})],
            )
            .await
            .expect("first pending transaction should be created");
        storage
            .create_transaction(
                &second_as_id,
                &format!("compare-transaction-b-{scenario_id}"),
                &[json!({"type": "m.room.message", "content": {"body": "second"}})],
            )
            .await
            .expect("second pending transaction should be created");

        scheduler.run_once().await.expect("transaction threshold comparison scheduler tick should complete");

        let first_requests = first_server.received_requests().await.expect("first requests should load");
        let second_requests = second_server.received_requests().await.expect("second requests should load");
        assert_eq!(
            first_requests.len() + second_requests.len(),
            1,
            "comparison scenario should still dispatch only one service"
        );

        let limited_as_id = if first_requests.is_empty() { &first_as_id } else { &second_as_id };

        let limited_pending_transactions = manager
            .get_state(limited_as_id, "scheduler_pending_transaction_count")
            .await
            .expect("limited pending transaction count lookup should succeed")
            .expect("limited pending transaction count should be persisted");
        assert_eq!(limited_pending_transactions.state_value, "1");

        manager
            .get_state(limited_as_id, "scheduler_backlog_state")
            .await
            .expect("limited backlog state lookup should succeed")
            .expect("limited backlog state should be persisted")
            .state_value
    }

    let default_backlog_state = run_backlog_state_scenario(2).await;
    let aggressive_backlog_state = run_backlog_state_scenario(1).await;

    assert_eq!(default_backlog_state, "normal");
    assert_eq!(aggressive_backlog_state, "high");
}

#[tokio::test]
async fn test_upgrade_room_not_found() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache.clone());

    let result = room_service.upgrade_room("!nonexistent:localhost", "11", &alice_id, &[]).await;

    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// U-13-R10: the caller-transaction write path must finalize the event ID
// ---------------------------------------------------------------------------

/// Recompute the event ID the way a **receiving** server does, from the row the
/// write path persisted: project the stored fields into the single PDU
/// assembler (`synapse_common::pdu::build_pdu`, decision §4.2), attach the
/// `hashes` the origin signed over, and resolve the identity from that object
/// (`resolve_received_event_id`).
///
/// The `hashes` step is not optional: the v3+ reference hash is taken over the
/// **redacted event including `hashes`** (the content hash itself excludes it),
/// so a PDU without them is not the object a peer hashes. `finalize_local_pdu`
/// is the origin's version of the same chain and is asserted to agree here.
///
/// For v1/v2 the ID is the server-assigned one carried in the PDU; for v3+ it is
/// the reference hash. Either way this is the value a peer will use, so the
/// locally stored ID must equal it — that is decision §4.1.
async fn receiver_side_event_id(event_storage: &EventStorage, room_version: &str, event_id: &str) -> String {
    let row = event_storage.get_event(event_id).await.unwrap().expect("event row must be persisted");
    let graph = event_storage
        .get_event_graph_fields(event_id)
        .await
        .unwrap()
        .expect("the graph-aware write path must persist depth/prev_events/auth_events");
    let ids = |value: Option<serde_json::Value>| -> Vec<String> {
        value
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect()
    };
    let prev_events = ids(graph.prev_events);
    let auth_events = ids(graph.auth_events);
    // v1/v2 carry `event_id` as a PDU field; v3+ must not.
    let carried = matches!(room_version, "1" | "2").then_some(row.event_id.as_str());
    let parts = PduParts {
        room_version,
        event_id: carried,
        room_id: &row.room_id,
        sender: &row.user_id,
        event_type: &row.event_type,
        content: &row.content,
        state_key: row.state_key.as_deref(),
        origin_server_ts: row.origin_server_ts,
        origin: "localhost",
        depth: graph.depth.expect("depth must be persisted"),
        prev_events: &prev_events,
        auth_events: &auth_events,
        redacts: row.redacts.as_deref(),
    };

    let finalized = synapse_federation::event_finalize::finalize_local_pdu(&parts).expect("finalize the row");
    let mut emitted = build_pdu(&parts);
    emitted
        .as_object_mut()
        .expect("build_pdu returns an object")
        .insert("hashes".to_string(), finalized.hashes.clone());
    let derived =
        synapse_common::event_id::resolve_received_event_id(room_version, &emitted).expect("receiver-side id");
    assert_eq!(derived, finalized.event_id, "the origin's finalizer and the receiver's derivation must agree");
    derived
}

/// Defect A (U-13-R10): the client `/send` path writes the event and its
/// relation index inside a **caller transaction**. Pre-fix
/// `GraphMetadataWriter::create_event_with_pdu` early-returned whenever
/// `tx.is_some()`, so the caller's placeholder ID was persisted for every v3+
/// room while peers derive the reference hash — decision §4.1 ("the local write
/// entry point owns event identity; every caller must consume the ID it
/// returns").
///
/// The pool comes from `require_test_pool()` rather than `IsolatedTestPool`
/// (rule R9) on purpose: `IsolatedTestPool` caps the pool at
/// `max_connections(1)`, and `MessagingService::send_message` reads the room
/// version through the pool **while its caller transaction holds the
/// connection**, so one connection is not enough (observed: `PoolTimedOut` at
/// "Failed to read room version"). `require_test_pool()` clones the same
/// real-baseline template schema per call — no self-built schema, which is what
/// R9 forbids — and is the established harness of this suite.
#[tokio::test]
async fn test_send_message_finalizes_the_event_id_on_the_caller_transaction_path() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    let alice_name = format!("alice_{id}");
    create_test_user(&pool, &alice_id, &alice_name).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service_with_finalizing_writer(&pool, cache);

    let config = CreateRoomConfig { room_version: Some("12".to_string()), ..Default::default() };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap().to_string();

    // 1. A plain message: the response must name the row that was persisted, and
    //    that row must carry a v3+ reference-hash ID (`$` + 43 Base64 chars, no
    //    origin suffix) — not the pre-write placeholder.
    let plain = room_service
        .messaging
        .send_message(&room_id, &alice_id, "m.room.message", &json!({"msgtype": "m.text", "body": "root"}))
        .await
        .expect("send_message must succeed");
    let root_id = plain["event_id"].as_str().unwrap().to_string();

    let event_storage = EventStorage::new(&pool, "localhost".to_string());
    let persisted =
        event_storage.get_event(&root_id).await.unwrap().expect("the /send response id must be the persisted row");
    assert_eq!(persisted.event_id, root_id);
    assert_eq!(root_id.len(), 44, "v11 event IDs are `$` + 43 base64 chars: {root_id}");
    assert!(!root_id.contains(':'), "v3+ event IDs carry no origin suffix: {root_id}");

    // 2. The receiver's view: the stored ID must equal the identity a peer
    //    recomputes from the PDU this row projects to.
    assert_eq!(
        receiver_side_event_id(&event_storage, "12", &root_id).await,
        root_id,
        "the persisted ID must equal the reference hash a peer derives from the emitted PDU"
    );

    // 3. A relation: the relation index is written in the *same* transaction, so
    //    it must be keyed by the finalized ID the write entry returned — a row
    //    keyed by the placeholder would dangle.
    let reply = room_service
        .messaging
        .send_message(
            &room_id,
            &alice_id,
            "m.room.message",
            &json!({
                "msgtype": "m.text",
                "body": "reply",
                "m.relates_to": { "rel_type": "m.in_reply_to", "event_id": root_id }
            }),
        )
        .await
        .expect("relation send_message must succeed");
    let reply_id = reply["event_id"].as_str().unwrap().to_string();
    assert_eq!(receiver_side_event_id(&event_storage, "12", &reply_id).await, reply_id);

    let relation_event_id: String =
        sqlx::query_scalar("SELECT event_id FROM event_relations WHERE relates_to_event_id = $1")
            .bind(&root_id)
            .fetch_one(&*pool)
            .await
            .expect("the relation row must be persisted");
    assert_eq!(relation_event_id, reply_id, "event_relations must index the finalized event ID");
}

/// The other half of Defect A: `GraphMetadataWriter::create_event` cannot
/// resolve the graph fields inside a caller transaction (the reads only see
/// committed state), so it cannot finalize a v3+ identity either. Pre-fix it
/// silently passed the caller's placeholder straight to storage; it must refuse
/// instead of persisting an ID that disagrees with the reference hash a peer
/// derives (decision §4.1). v1/v2 keep passing through, because their
/// server-assigned ID is already final.
#[tokio::test]
async fn test_transactional_create_event_refuses_to_persist_an_unfinalized_id() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    create_test_user(&pool, &alice_id, &format!("alice_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service_with_finalizing_writer(&pool, cache);
    let config = CreateRoomConfig { room_version: Some("12".to_string()), ..Default::default() };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.unwrap();
    let room_id = room_val["room_id"].as_str().unwrap().to_string();

    let event_storage = Arc::new(EventStorage::new(&pool, "localhost".to_string()));
    let writer: Arc<dyn synapse_storage::event::EventWriter> =
        Arc::new(synapse_services::graph_metadata::GraphMetadataWriter::new(
            event_storage.clone(),
            Arc::new(synapse_services::graph_metadata::GraphMetadataResolver::new(Arc::new(
                synapse_services::graph_metadata::StorageGraphMetadataSource::new(
                    event_storage.clone(),
                    Arc::new(RoomStorage::new(&pool)),
                ),
            ))),
            "localhost".to_string(),
        ));

    let placeholder = "$placeholder-on-the-tx-path:localhost".to_string();
    let mut tx = pool.begin().await.expect("begin");
    let error = writer
        .create_event(
            CreateEventParams {
                event_id: placeholder.clone(),
                room_id,
                user_id: alice_id,
                event_type: "m.room.message".to_string(),
                content: json!({"msgtype": "m.text", "body": "tx"}),
                state_key: None,
                origin_server_ts: current_timestamp_millis(),
                redacts: None,
            },
            Some(&mut tx),
        )
        .await
        .expect_err("a v3+ transactional create_event must be refused, not served a placeholder");
    tx.rollback().await.expect("rollback");
    assert!(error.to_string().contains("reference-hash"), "the refusal must name the reason, got: {error}");

    // Fail-closed means nothing was written, not a silent placeholder row.
    assert!(
        event_storage.get_event(&placeholder).await.unwrap().is_none(),
        "the refused write must not persist the placeholder"
    );
}

/// A2 (MSC4291 create side): the local room-creation path must persist
/// `m.room.create` under its **finalized** v3+ id (room v12).
///
/// `GraphMetadataWriter::create_event_with_graph` is the byte-faithful inbound
/// pass-through and never finalizes, so `write_creation_event` used to hand it a
/// legacy `$<millis>$<rand>:<server>` id in *every* room version. For v11 the
/// persisted create row must instead carry `$` + 43 unpadded Base64URL chars and
/// no origin suffix, and the graph must have recorded that same id — the next
/// creation event's `prev_events` names the row that exists.
#[tokio::test]
async fn test_create_room_persists_the_create_event_under_its_finalized_id() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    create_test_user(&pool, &alice_id, &format!("alice_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service_with_finalizing_writer(&pool, cache);

    let config = CreateRoomConfig { room_version: Some("12".to_string()), ..Default::default() };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.expect("create_room must succeed");
    let room_id = room_val["room_id"].as_str().unwrap().to_string();

    let event_storage = EventStorage::new(&pool, "localhost".to_string());
    let create_event = event_storage
        .get_state_events_by_type(&room_id, "m.room.create")
        .await
        .unwrap()
        .into_iter()
        .find(|event| event.state_key.as_deref() == Some(""))
        .expect("room must have an m.room.create event");

    assert_eq!(
        create_event.event_id.len(),
        44,
        "m.room.create must be a v11 reference hash (`$` + 43 base64 chars), got {}",
        create_event.event_id
    );
    assert!(
        !create_event.event_id.contains(':'),
        "v3+ event ids carry no origin suffix, got {}",
        create_event.event_id
    );

    // Receiver's view: the stored id must equal the id a peer derives from the
    // create PDU this row projects to.
    assert_eq!(
        receiver_side_event_id(&event_storage, "12", &create_event.event_id).await,
        create_event.event_id,
        "the persisted create id must equal the reference hash a peer derives"
    );

    // The graph must have recorded the *final* id: the very next creation event
    // (the creator's join) must name it as its parent.
    let member_event = event_storage
        .get_state_events_by_type(&room_id, "m.room.member")
        .await
        .unwrap()
        .into_iter()
        .find(|event| event.state_key.as_deref() == Some(alice_id.as_str()))
        .expect("room must have the creator's m.room.member event");
    let member_graph = event_storage
        .get_event_graph_fields(&member_event.event_id)
        .await
        .unwrap()
        .expect("the member event must carry graph fields");
    let prev_events: Vec<String> = member_graph
        .prev_events
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect();

    assert_eq!(
        prev_events,
        vec![create_event.event_id.clone()],
        "the second creation event must chain onto the finalized create id"
    );
}

/// C-2 (MSC4291 create side): a v12 room's **room id is the create event's id**,
/// with the sigil swapped from `$` to `!`.
///
/// The pre-C-2 path minted a random `!<uuid>:<server>` id *before* the create
/// event existed, which is not merely wrong for v12 — it also cannot satisfy
/// `ck_rooms_room_id_format` in the v12 form (a uuid contains `-` and the id
/// carries a `:`), so v12 room creation was blocked at the storage layer.
#[tokio::test]
async fn test_create_room_v12_room_id_is_the_create_event_id() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    create_test_user(&pool, &alice_id, &format!("alice_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service_with_finalizing_writer(&pool, cache);

    let config = CreateRoomConfig { room_version: Some("12".to_string()), ..Default::default() };
    let room_val = room_service.lifecycle.create_room(&alice_id, config).await.expect("create_room must succeed");
    let room_id = room_val["room_id"].as_str().unwrap().to_string();

    let event_storage = EventStorage::new(&pool, "localhost".to_string());
    let create_event = event_storage
        .get_state_events_by_type(&room_id, "m.room.create")
        .await
        .unwrap()
        .into_iter()
        .find(|event| event.state_key.as_deref() == Some(""))
        .expect("room must have an m.room.create event");

    // The create event itself is a v3+ reference hash ...
    assert_eq!(create_event.event_id.len(), 44, "v12 create id: {}", create_event.event_id);
    assert!(!create_event.event_id.contains(':'), "v3+ event ids carry no origin suffix");

    // ... and the room id is that same string with the sigil swapped (MSC4291).
    let expected_room_id = format!("!{}", &create_event.event_id[1..]);
    assert_eq!(room_id, expected_room_id, "the v12 room id must be the create event's id with `$` swapped to `!`");

    // The stored room id must also satisfy the v12 grammar on its own.
    assert!(synapse_common::room_id::is_domainless_room_id(&room_id), "a v12 room id is domainless, got {room_id}");
}

/// C-4 (MSC4291): upgrading **to** room v12 reverses the two writes.
///
/// The replacement room's id is its create event's id, so the room must be
/// created before the tombstone that names it; and `predecessor.event_id` — the
/// tombstone's id, which cannot be known before the tombstone exists — is
/// deprecated by the same MSC and must be omitted. `predecessor.room_id` stays:
/// it points at the old room, which does exist.
#[tokio::test]
async fn test_upgrade_to_v12_derives_the_replacement_id_and_omits_predecessor_event_id() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    create_test_user(&pool, &alice_id, &format!("alice_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service_with_finalizing_writer(&pool, cache);

    let old_val = room_service
        .lifecycle
        .create_room(&alice_id, CreateRoomConfig { room_version: Some("12".to_string()), ..Default::default() })
        .await
        .expect("the old room must be created");
    let old_room_id = old_val["room_id"].as_str().unwrap().to_string();

    let new_room_id =
        room_service.upgrade_room(&old_room_id, "12", &alice_id, &[]).await.expect("upgrade must succeed");

    let event_storage = EventStorage::new(&pool, "localhost".to_string());

    let create_event = event_storage
        .get_state_events_by_type(&new_room_id, "m.room.create")
        .await
        .unwrap()
        .into_iter()
        .find(|event| event.state_key.as_deref() == Some(""))
        .expect("the replacement room must have a create event");

    // The replacement room's id is the create event's id with the sigil swapped.
    assert_eq!(
        new_room_id,
        format!("!{}", &create_event.event_id[1..]),
        "a v12 replacement room id must derive from its create event"
    );

    // `predecessor` names the old room and **not** the tombstone's id.
    let predecessor = &create_event.content["predecessor"];
    assert_eq!(predecessor["room_id"].as_str(), Some(old_room_id.as_str()));
    assert!(predecessor.get("event_id").is_none(), "MSC4291 deprecates predecessor.event_id, got {predecessor}");

    // The tombstone in the old room still names the replacement room, so the
    // chain is complete even though the create content could not name it.
    let tombstone = event_storage
        .get_state_events_by_type(&old_room_id, "m.room.tombstone")
        .await
        .unwrap()
        .into_iter()
        .find(|event| event.state_key.as_deref() == Some(""))
        .expect("the old room must have a tombstone");
    assert_eq!(tombstone.content["replacement_room"].as_str(), Some(new_room_id.as_str()));
}

/// C88：**连发的、body 完全相同的** createRoom 必须各自拿到不同的 `room_id`。
///
/// 为什么这是缺陷而不是理论问题：v12 的 `room_id` 由 create 事件的 reference hash 决定
/// （MSC4291），`origin_server_ts` 参与该哈希，而 `build_create_event_content` 对"同 body 的
/// 请求"产出**完全相同**的内容 ⇒ 同一毫秒内的两次创建会派生出同一个 id，撞 `rooms` 主键
/// （Phase 3 负载测试的形态：并发 createRoom ⇒ `rooms_pkey` 冲突 ⇒ 客户端看到 500/409）。
///
/// 修法：create 事件用 `current_timestamp_millis_monotonic()`（严格递增）取
/// `origin_server_ts`，派生因此天然唯一。**红证明**：把 `create.rs` 里那一行换回
/// `current_timestamp_millis()` 并在同一毫秒内连发两次（本用例用 `--test-threads 1` 时的高频
/// 连发即可复现）⇒ 第二次 `create_room` 返回 409 `M_ROOM_IN_USE`（跨不过去就是撞车）。
#[tokio::test]
async fn test_two_identical_create_room_calls_get_distinct_room_ids() {
    let pool = crate::require_test_pool().await;

    let id = unique_id();
    let alice_id = format!("@alice_{id}:localhost");
    create_test_user(&pool, &alice_id, &format!("alice_{id}")).await;

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let room_service = create_room_service(&pool, cache);

    // 两次调用的 config 完全相同（= 负载测试里同 body 的并发请求）
    let config = CreateRoomConfig { room_version: Some("12".to_string()), ..Default::default() };
    let first = room_service.lifecycle.create_room(&alice_id, config.clone()).await;
    let second = room_service.lifecycle.create_room(&alice_id, config).await;

    let first = first.expect("第一次 createRoom 必须成功");
    let second = second.expect("第二次（同 body）createRoom 也必须成功 —— 每次 createRoom 都必须建出自己的房间");
    let room_a = first["room_id"].as_str().expect("room_id 必须是字符串").to_string();
    let room_b = second["room_id"].as_str().expect("room_id 必须是字符串").to_string();

    assert_ne!(room_a, room_b, "同 body 的两次 createRoom 不得派生出同一个 room_id（否则撞 rooms 主键）");

    // 两个房间都要真的落库，且各自的 create 事件在**自己**的派生 id 下
    let event_storage = EventStorage::new(&pool, "localhost".to_string());
    for room_id in [&room_a, &room_b] {
        assert!(
            room_service.get_room(room_id).await.expect("get_room")["room_id"].is_string(),
            "房间行必须存在：{room_id}"
        );
        let create_event = event_storage
            .get_state_events_by_type(room_id, "m.room.create")
            .await
            .expect("state events")
            .into_iter()
            .find(|event| event.state_key.as_deref() == Some(""))
            .unwrap_or_else(|| panic!("{room_id} 必须有 m.room.create 事件"));
        assert_eq!(
            synapse_common::room_id::room_id_from_create_event_id(&create_event.event_id).expect("v12 id"),
            *room_id,
            "create 事件的 id 必须与房间 id 同源（MSC4291）"
        );
    }
}
