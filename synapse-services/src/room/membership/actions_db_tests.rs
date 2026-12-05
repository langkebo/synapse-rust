//! `actions` 子模块的 Postgres 后备测试：验证成员投影与 `m.room.member`
//! 状态事件的**事务原子性**（BUS-03）。
//!
//! 这些用例必须走真实数据库才能观察回滚，因此从 `actions_tests.rs` 中拆出，
//! 避免单文件继续增长（`file_size_ratchet` 要求 >600 行的文件只减不增）。

use std::sync::Arc;

use synapse_cache::{CacheConfig, CacheManager};
use synapse_storage::event::{EventReader, EventWriter};
use synapse_storage::test_mocks::room_summary::InMemoryRoomSummaryStore;
use synapse_storage::{MemberStoreApi, RoomStoreApi, UserStore};

use crate::room::state_record::ResolutionCache;
use crate::room::summary::RoomSummaryService;
use crate::test_mocks::FakeRoomAuth;

use super::super::service::{MembershipService, MembershipServiceConfig};

const USER_ID: &str = "@bob:localhost";

// ── BUS-03: membership projection and `m.room.member` commit atomically ──

/// Build a [`MembershipService`] whose membership/room/user/event stores are
/// backed by a real, isolated Postgres schema, so transaction semantics (and
/// rollbacks) are observable. Callers skip themselves when no test database is
/// available, mirroring the federation join tests.
async fn build_pg_service(pool: &Arc<sqlx::PgPool>, server_name: &str) -> MembershipService {
    use synapse_storage::event::EventStorage;
    use synapse_storage::membership::RoomMemberStorage;
    use synapse_storage::room::RoomStorage;
    use synapse_storage::UserStorage;

    let event_storage = Arc::new(EventStorage::new(pool, server_name.to_string()));
    let event_reader: Arc<dyn EventReader> = event_storage.clone();
    let event_writer: Arc<dyn EventWriter> = event_storage;
    let member_storage: Arc<dyn MemberStoreApi> = Arc::new(RoomMemberStorage::new(pool, server_name));
    let room_storage: Arc<dyn RoomStoreApi> = Arc::new(RoomStorage::new(pool));
    let user_storage: Arc<dyn UserStore> =
        Arc::new(UserStorage::new(pool, Arc::new(CacheManager::new(&CacheConfig::default()))));
    let room_summary_service = Arc::new(RoomSummaryService::new(
        Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader.clone(),
        Some(member_storage.clone()),
    ));

    MembershipService::new(MembershipServiceConfig {
        member_storage,
        room_storage,
        event_reader,
        event_writer,
        user_storage,
        room_auth: Arc::new(FakeRoomAuth::new()),
        server_name: server_name.to_string(),
        federation_client: None,
        key_rotation_manager: None,
        event_broadcaster: None,
        room_summary_service,
        cache: Arc::new(CacheManager::new(&CacheConfig::default())),
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        key_rotation_storage: None,
        app_service_manager: None,
        db_pool: Some(pool.as_ref().clone()),
        device_list_storage: None,
        policy_service: None,
        invite_policy_gate: Arc::new(crate::test_mocks::FakeInvitePolicyGate::new()),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    })
}

/// Make every new `events` row fail. `NOT VALID` keeps existing rows (the
/// seeded join rules) intact: PostgreSQL only checks the constraint on insert.
async fn fail_future_event_writes(pool: &sqlx::PgPool) {
    sqlx::query("ALTER TABLE events ADD CONSTRAINT injected_fail_member_event CHECK (false) NOT VALID")
        .execute(pool)
        .await
        .expect("inject event write failure");
}

/// BUS-03: a join whose `m.room.member` event cannot be persisted must not
/// leave a committed membership row behind. Before the fix the projection was
/// committed first, so the user stayed "joined" with no state event.
#[tokio::test]
async fn join_rolls_back_membership_when_state_event_write_fails() {
    let pool = match crate::test_utils::prepare_isolated_test_pool().await {
        Ok(pool) => pool,
        Err(error) => {
            eprintln!("Skipping join atomicity test, test database unavailable: {error}");
            return;
        }
    };

    use synapse_storage::event::EventStorage;

    const SERVER: &str = "localhost";
    let room_id = "!atomicjoin:localhost";
    let user_id = USER_ID;

    sqlx::query(
        "INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts) \
         VALUES ($1, '10', true, '@alice:localhost', 1)",
    )
    .bind(room_id)
    .execute(&*pool)
    .await
    .expect("create test room");
    sqlx::query("INSERT INTO users (user_id, username, created_ts) VALUES ($1, 'bob', 1)")
        .bind(user_id)
        .execute(&*pool)
        .await
        .expect("create test user");

    let event_storage = Arc::new(EventStorage::new(&pool, SERVER.to_string()));
    event_storage
        .create_event(
            synapse_storage::CreateEventParams {
                event_id: "$create:localhost".to_string(),
                room_id: room_id.to_string(),
                user_id: "@alice:localhost".to_string(),
                event_type: "m.room.create".to_string(),
                content: serde_json::json!({ "creator": "@alice:localhost", "room_version": "10" }),
                state_key: Some(String::new()),
                origin_server_ts: 1,
                redacts: None,
            },
            None,
        )
        .await
        .expect("seed create event");
    event_storage
        .create_event(
            synapse_storage::CreateEventParams {
                event_id: "$join_rules:localhost".to_string(),
                room_id: room_id.to_string(),
                user_id: "@alice:localhost".to_string(),
                event_type: "m.room.join_rules".to_string(),
                content: serde_json::json!({ "join_rule": "public" }),
                state_key: Some(String::new()),
                origin_server_ts: 2,
                redacts: None,
            },
            None,
        )
        .await
        .expect("seed join rules");

    let svc = build_pg_service(&pool, SERVER).await;
    fail_future_event_writes(&pool).await;

    let result = svc.join_room(room_id, user_id).await;

    assert!(result.is_err(), "a failed membership-event write must fail the join");
    let row: Option<String> =
        sqlx::query_scalar("SELECT membership FROM room_memberships WHERE room_id = $1 AND user_id = $2")
            .bind(room_id)
            .bind(user_id)
            .fetch_optional(&*pool)
            .await
            .expect("membership lookup");
    assert_eq!(row, None, "the membership projection must roll back with the failed event write");
}

/// BUS-03 (leave path): same atomicity guarantee when leaving. A failure to
/// persist the leave event must keep the user joined.
#[tokio::test]
async fn leave_rolls_back_membership_when_state_event_write_fails() {
    let pool = match crate::test_utils::prepare_isolated_test_pool().await {
        Ok(pool) => pool,
        Err(error) => {
            eprintln!("Skipping leave atomicity test, test database unavailable: {error}");
            return;
        }
    };

    const SERVER: &str = "localhost";
    let room_id = "!atomicleave:localhost";
    let user_id = USER_ID;

    sqlx::query(
        "INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts) \
         VALUES ($1, '10', false, '@bob:localhost', 1)",
    )
    .bind(room_id)
    .execute(&*pool)
    .await
    .expect("create test room");
    sqlx::query("INSERT INTO users (user_id, username, created_ts) VALUES ($1, 'bob', 1)")
        .bind(user_id)
        .execute(&*pool)
        .await
        .expect("create test user");
    sqlx::query(
        "INSERT INTO room_memberships (room_id, user_id, membership, joined_ts, updated_ts) \
         VALUES ($1, $2, 'join', 1, 1)",
    )
    .bind(room_id)
    .bind(user_id)
    .execute(&*pool)
    .await
    .expect("seed joined membership");

    let svc = build_pg_service(&pool, SERVER).await;
    fail_future_event_writes(&pool).await;

    let result = svc.leave_room(room_id, user_id).await;

    assert!(result.is_err(), "a failed leave-event write must fail the leave");
    let row: Option<String> =
        sqlx::query_scalar("SELECT membership FROM room_memberships WHERE room_id = $1 AND user_id = $2")
            .bind(room_id)
            .bind(user_id)
            .fetch_optional(&*pool)
            .await
            .expect("membership lookup");
    assert_eq!(
        row.as_deref(),
        Some("join"),
        "the membership projection must roll back to 'join' when the leave event fails"
    );
}
