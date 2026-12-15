//! RetentionService 真库集成测试（隔离 schema）。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use sqlx::postgres::PgPool;
use synapse_common::config::{ArchiveConfig, RetentionConfig};
use synapse_common::current_timestamp_millis;
use synapse_common::metrics::MetricsCollector;
use synapse_common::ApiErrorKind;
use synapse_storage::audit::AuditEventStorage;
use synapse_storage::media::ChunkedUploadStorage;
use synapse_storage::retention::{CreateRoomRetentionPolicyRequest, UpdateServerRetentionPolicyRequest};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn unique_test_suffix() -> String {
    let counter = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    format!("{counter}{nanos}")
}

/// Each test gets its own schema cloned from the full baseline template.
///
/// These tests used to run against the shared `public` schema, which made
/// them the canary for cross-test pollution: `test_run_cleanup_requires_room_policy`
/// sets the server policy to `max_lifetime = NULL` and expects `run_cleanup`
/// to reject the room, but a concurrently running test that had just set a
/// server-wide policy (visible through `public`) made the cleanup succeed
/// instead. `#[serial_test::serial]` does not help here — it is a
/// process-local lock and nextest runs every test in its own process.
///
/// The clone carries the baseline's seeded `server_retention_policy` row
/// (`id = 1, max_lifetime NULL`) since `clone_schema_from_template` copies
/// row data as well as structure, so no per-test seeding is needed here.
async fn test_pool() -> Arc<PgPool> {
    crate::test_utils::prepare_isolated_test_pool().await.expect("Failed to prepare isolated test pool")
}

async fn pool_schema_name(pool: &Arc<PgPool>) -> String {
    sqlx::query_scalar("SELECT current_schema()").fetch_one(&**pool).await.expect("current_schema")
}

fn build_retention_service(pool: &Arc<PgPool>) -> super::RetentionService {
    let metrics = Arc::new(MetricsCollector::new());
    super::RetentionService::new(
        Arc::new(synapse_storage::retention::RetentionStorage::new(pool)),
        Arc::new(ChunkedUploadStorage::new(pool)),
        &metrics,
        Arc::new(AuditEventStorage::new(pool)),
    )
}

/// Reset server_retention_policy row to its seeded default so tests
/// that mutate it don't leak global state to subsequent tests.
/// Uses raw SQL because `update_server_policy` COALESCEs NULL inputs and
/// therefore cannot clear `max_lifetime` back to NULL.
async fn reset_server_policy(pool: &Arc<PgPool>) {
    let _ = sqlx::query(
        "UPDATE server_retention_policy SET max_lifetime = NULL, min_lifetime = 0, is_expire_on_clients = false WHERE id = 1",
    )
    .execute(&**pool)
    .await;
}

/// Helper: ensure a minimal room row exists in the DB.
async fn ensure_test_room(pool: &Arc<PgPool>, room_id: &str) {
    let now = synapse_common::current_timestamp_millis();
    sqlx::query("INSERT INTO rooms (room_id, creator, created_ts) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
        .bind(room_id)
        .bind("test_creator")
        .bind(now)
        .execute(&**pool)
        .await
        .expect("failed to create test room");
}

/// Helper: clear retention state for a room.
async fn cleanup_test_room(pool: &Arc<PgPool>, room_id: &str) {
    let _ = sqlx::query("DELETE FROM room_retention_policies WHERE room_id = $1").bind(room_id).execute(&**pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(room_id).execute(&**pool).await;
    let _ = sqlx::query("DELETE FROM rooms WHERE room_id = $1").bind(room_id).execute(&**pool).await;
}

// ------------------------------------------------------------------
// 1. set_room_policy -> create_room_policy -> get_room_policy 一致性
// ------------------------------------------------------------------
#[tokio::test]
async fn test_set_and_get_room_policy() {
    let pool = test_pool().await;
    let service = build_retention_service(&pool);
    let room_id = format!("!test_room_1:example.com{}", unique_test_suffix());
    ensure_test_room(&pool, &room_id).await;

    let request = CreateRoomRetentionPolicyRequest {
        room_id: room_id.clone(),
        max_lifetime: Some(86_400_000), // 1 day
        min_lifetime: Some(0),
        is_expire_on_clients: Some(true),
    };

    let policy = service.set_room_policy(request).await.expect("set_room_policy failed");
    assert_eq!(policy.room_id, room_id);
    assert_eq!(policy.max_lifetime, Some(86_400_000));
    assert!(!policy.is_server_default);

    let fetched = service.get_room_policy(&room_id).await.expect("get_room_policy failed");
    assert_eq!(fetched.as_ref().unwrap().max_lifetime, Some(86_400_000));

    cleanup_test_room(&pool, &room_id).await;
}

// ------------------------------------------------------------------
// 2. get_effective_policy: room policy > server policy (serial: mutates global server state)
// ------------------------------------------------------------------
#[serial_test::serial]
#[tokio::test]
async fn test_effective_policy_room_over_server() {
    let pool = test_pool().await;
    reset_server_policy(&pool).await;
    let service = build_retention_service(&pool);
    let room_id = format!("!test_room_2:example.com{}", unique_test_suffix());
    ensure_test_room(&pool, &room_id).await;

    // Set a server-wide default policy (7-day retention).
    let server_req = UpdateServerRetentionPolicyRequest {
        max_lifetime: Some(604_800_000), // 7 days
        min_lifetime: Some(86_400_000),
        is_expire_on_clients: Some(true),
    };
    let server_policy = service.update_server_policy(server_req).await.expect("update_server_policy failed");
    assert_eq!(server_policy.max_lifetime, Some(604_800_000));

    // Room policy with 1-day retention should override the server default.
    let room_req = CreateRoomRetentionPolicyRequest {
        room_id: room_id.clone(),
        max_lifetime: Some(86_400_000),
        min_lifetime: Some(0),
        is_expire_on_clients: Some(true),
    };
    service.set_room_policy(room_req).await.expect("set_room_policy failed");

    let effective = service.get_effective_policy(&room_id).await.expect("get_effective_policy failed");
    // Room 1-day retention wins over the server 7-day default.
    assert_eq!(effective.max_lifetime, Some(86_400_000));
    // min_lifetime / is_expire_on_clients come from the room policy when one exists.
    assert_eq!(effective.min_lifetime, 0);
    assert!(effective.is_expire_on_clients);

    cleanup_test_room(&pool, &room_id).await;
}

// ------------------------------------------------------------------
// 3. get_effective_policy: falls back to server policy when no room policy (serial)
// ------------------------------------------------------------------
#[serial_test::serial]
#[tokio::test]
async fn test_effective_policy_server_fallback() {
    let pool = test_pool().await;
    reset_server_policy(&pool).await;
    let service = build_retention_service(&pool);
    let room_id = format!("!test_room_3:example.com{}", unique_test_suffix());
    ensure_test_room(&pool, &room_id).await;

    // Server default policy (3-day retention).
    let server_req = UpdateServerRetentionPolicyRequest {
        max_lifetime: Some(259_200_000), // 3 days
        min_lifetime: Some(43_200_000),  // 12 hours
        is_expire_on_clients: Some(false),
    };
    service.update_server_policy(server_req).await.expect("update_server_policy failed");

    // No room policy → effective policy must inherit the server default.
    let effective = service.get_effective_policy(&room_id).await.expect("get_effective_policy failed");
    assert_eq!(effective.max_lifetime, Some(259_200_000));
    assert_eq!(effective.min_lifetime, 43_200_000);
    assert!(!effective.is_expire_on_clients); // matches server setting

    cleanup_test_room(&pool, &room_id).await;
}

// ------------------------------------------------------------------
// 4. run_cleanup: no room policy + NULL server max_lifetime → bad_request (serial: depends on server state)
// ------------------------------------------------------------------
#[serial_test::serial]
#[tokio::test]
async fn test_run_cleanup_requires_room_policy() {
    let pool = test_pool().await;
    reset_server_policy(&pool).await;
    let service = build_retention_service(&pool);
    let room_id = format!("!test_room_4:example.com{}", unique_test_suffix());
    ensure_test_room(&pool, &room_id).await;

    // Ensure no room policy exists for this room
    let _ = sqlx::query("DELETE FROM room_retention_policies WHERE room_id = $1").bind(&room_id).execute(&*pool).await;

    // Without room policy AND server max_lifetime = NULL,
    // run_cleanup should fail with bad_request
    let result = service.run_cleanup(&room_id).await;
    assert!(result.is_err(), "run_cleanup without policy should error");
    let err = result.unwrap_err();
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert!(err.message.contains("No retention policy configured"));

    cleanup_test_room(&pool, &room_id).await;
}

// ------------------------------------------------------------------
// 5. set_room_policy validates max_lifetime is non-negative
// ------------------------------------------------------------------
#[tokio::test]
async fn test_set_room_policy_rejects_negative_max_lifetime() {
    let pool = test_pool().await;
    let service = build_retention_service(&pool);
    let room_id = format!("!test_room_5:example.com{}", unique_test_suffix());
    ensure_test_room(&pool, &room_id).await;

    let request = CreateRoomRetentionPolicyRequest {
        room_id: room_id.clone(),
        max_lifetime: Some(-1_000), // invalid: negative
        min_lifetime: Some(0),
        is_expire_on_clients: Some(false),
    };

    let result = service.set_room_policy(request).await;
    assert!(result.is_err(), "negative max_lifetime should be rejected");
    let err = result.unwrap_err();
    assert_eq!(err.kind, ApiErrorKind::BadRequest);
    assert!(err.message.contains("cannot be negative"));

    cleanup_test_room(&pool, &room_id).await;
}

// ------------------------------------------------------------------
// 6. run_cleanup end-to-end: deletes expired events, preserves protected + fresh
// ------------------------------------------------------------------
#[tokio::test]
async fn test_run_cleanup_deletes_expired_events() {
    let pool = test_pool().await;
    let service = build_retention_service(&pool);
    let room_id = format!("!test_room_6:example.com{}", unique_test_suffix());
    ensure_test_room(&pool, &room_id).await;

    // Set 1-day retention policy
    let policy_req = CreateRoomRetentionPolicyRequest {
        room_id: room_id.clone(),
        max_lifetime: Some(86_400_000), // 1 day in ms
        min_lifetime: Some(0),
        is_expire_on_clients: Some(true),
    };
    service.set_room_policy(policy_req).await.expect("set_room_policy failed");

    // Insert events with known timestamps
    let now = synapse_common::current_timestamp_millis();
    let expired_ts = now - 172_800_000; // ~2 days ago (beyond 1-day retention)
    let fresh_ts = now - 43_200_000; // ~12 hours ago (within retention)
    let suffix = unique_test_suffix();

    // Event that SHOULD be deleted (expired)
    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, state_key) VALUES ($1, $2, $3, 'm.room.message', '{}'::jsonb, $4, NULL)"
    )
    .bind(format!("$exp{}:example.com{}", suffix, unique_test_suffix())).bind(&room_id).bind("@alice:example.com").bind(expired_ts)
    .execute(&*pool)
    .await
    .expect("insert expired event failed");

    // Event that should NOT be deleted (fresh)
    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, state_key) VALUES ($1, $2, $3, 'm.room.message', '{}'::jsonb, $4, NULL)"
    )
    .bind(format!("$fresh{}:example.com{}", suffix, unique_test_suffix())).bind(&room_id).bind("@alice:example.com").bind(fresh_ts)
    .execute(&*pool)
    .await
    .expect("insert fresh event failed");

    // Protected event types that survive regardless of age
    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, state_key) VALUES ($1, $2, $3, 'm.room.create', '{}'::jsonb, $4, NULL) ON CONFLICT DO NOTHING"
    )
    .bind(format!("$create{}:example.com{}", suffix, unique_test_suffix())).bind(&room_id).bind("@alice:example.com").bind(now)
    .execute(&*pool)
    .await
    .expect("insert m.room.create failed");

    // Run cleanup
    let result = service.run_cleanup(&room_id).await;
    assert!(result.is_ok(), "run_cleanup should succeed");
    let log = result.unwrap();
    // Exactly 1 event deleted (the expired message event)
    assert_eq!(log.events_deleted, 1, "should delete exactly 1 expired event");

    // Verify remaining state
    let rows: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM events WHERE room_id = $1")
        .bind(&room_id)
        .fetch_one(&*pool)
        .await
        .expect("query event count failed");
    // Expected survivors: 1 fresh + 1 create (protected) = 2
    assert_eq!(rows.0, 2, "expired event deleted, protected create survives");

    cleanup_test_room(&pool, &room_id).await;
}

/// Regression: the canonical migration baseline is what creates the
/// retention tables, so an isolated schema without the full baseline made
/// `server_retention_policy` resolve to the shared `public` schema.
#[tokio::test]
async fn isolated_schema_contains_retention_tables() {
    let pool = test_pool().await;
    let (local_tables, resolved): (i64, Option<String>) = sqlx::query_as(
        r#"
        SELECT
          (SELECT count(*) FROM pg_tables
            WHERE schemaname = current_schema()
              AND tablename IN ('server_retention_policy', 'room_retention_policies')),
          (SELECT n.nspname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE c.oid = 'server_retention_policy'::regclass)
        "#,
    )
    .fetch_one(&*pool)
    .await
    .expect("retention table probe");
    assert_eq!(local_tables, 2, "both retention tables must exist in the isolated schema");
    assert_eq!(
        resolved.as_deref(),
        Some(pool_schema_name(&pool).await.as_str()),
        "server_retention_policy must resolve inside the isolated schema, not public"
    );
}

// ----------------------------------------------------------------------
// F4: room_memberships 墓碑清理（lifecycle 阶段 + 指标/状态可观测）
// ----------------------------------------------------------------------

async fn ensure_test_user(pool: &Arc<PgPool>, user_id: &str) {
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $1, $2) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(current_timestamp_millis())
    .execute(&**pool)
    .await
    .expect("insert test user");
}

async fn insert_membership(pool: &Arc<PgPool>, room_id: &str, user_id: &str, membership: &str, updated_ts: i64) {
    ensure_test_user(pool, user_id).await;
    sqlx::query("INSERT INTO room_memberships (room_id, user_id, membership, updated_ts) VALUES ($1, $2, $3, $4)")
        .bind(room_id)
        .bind(user_id)
        .bind(membership)
        .bind(updated_ts)
        .execute(&**pool)
        .await
        .expect("insert membership row");
}

async fn insert_test_event(pool: &Arc<PgPool>, event_id: &str, room_id: &str, origin_server_ts: i64) {
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts)
           VALUES ($1, $2, '@sender:test', 'm.room.message', '{}'::jsonb, $3)"#,
    )
    .bind(event_id)
    .bind(room_id)
    .bind(origin_server_ts)
    .execute(&**pool)
    .await
    .expect("insert test event");
}

async fn membership_exists(pool: &Arc<PgPool>, room_id: &str, user_id: &str) -> bool {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM room_memberships WHERE room_id = $1 AND user_id = $2")
        .bind(room_id)
        .bind(user_id)
        .fetch_one(&**pool)
        .await
        .expect("count membership rows");
    count == 1
}

async fn event_count(pool: &Arc<PgPool>, room_id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE room_id = $1")
        .bind(room_id)
        .fetch_one(&**pool)
        .await
        .expect("count events")
}

#[tokio::test]
async fn test_finish_lifecycle_cycle_cleans_membership_tombstones_with_archive_enabled() {
    let pool = test_pool().await;
    let metrics = Arc::new(MetricsCollector::new());
    let service = super::RetentionService::new(
        Arc::new(synapse_storage::retention::RetentionStorage::new(&pool)),
        Arc::new(ChunkedUploadStorage::new(&pool)),
        &metrics,
        Arc::new(AuditEventStorage::new(&pool)),
    );
    let now = current_timestamp_millis();
    let suffix = unique_test_suffix();
    let event_suffix = suffix.replace('-', "");
    let old_ts = now - 40 * 24 * 60 * 60 * 1000;
    let recent_ts = now - 1_000;

    // 可清理房间：旧 leave、无 join、无近期事件；旧事件本身也必须保留。
    let clean_room = format!("!f4_clean_{suffix}:example.com");
    ensure_test_room(&pool, &clean_room).await;
    let clean_leave = format!("@f4_leave_{suffix}:example.com");
    insert_membership(&pool, &clean_room, &clean_leave, "leave", old_ts).await;
    insert_test_event(&pool, &format!("$f4_old_{event_suffix}:example.com"), &clean_room, old_ts).await;

    // 有近期事件的房间：旧 leave 必须保留。
    let recent_room = format!("!f4_recent_{suffix}:example.com");
    ensure_test_room(&pool, &recent_room).await;
    let recent_leave = format!("@f4_leave_recent_{suffix}:example.com");
    insert_membership(&pool, &recent_room, &recent_leave, "leave", old_ts).await;
    insert_test_event(&pool, &format!("$f4_recent_{event_suffix}:example.com"), &recent_room, recent_ts).await;

    // 活跃房间（存在 join 成员）：旧 leave 必须保留。
    let active_room = format!("!f4_active_{suffix}:example.com");
    ensure_test_room(&pool, &active_room).await;
    let active_leave = format!("@f4_leave_active_{suffix}:example.com");
    insert_membership(&pool, &active_room, &active_leave, "leave", old_ts).await;
    insert_membership(&pool, &active_room, &format!("@f4_join_{suffix}:example.com"), "join", old_ts).await;

    // ban / invite 墓碑即使在非活跃房间也永不清。
    let keep_room = format!("!f4_keep_{suffix}:example.com");
    ensure_test_room(&pool, &keep_room).await;
    let ban_user = format!("@f4_ban_{suffix}:example.com");
    let invite_user = format!("@f4_invite_{suffix}:example.com");
    insert_membership(&pool, &keep_room, &ban_user, "ban", old_ts).await;
    insert_membership(&pool, &keep_room, &invite_user, "invite", old_ts).await;

    let config = RetentionConfig {
        membership_tombstone_ttl: 30,
        archive: ArchiveConfig { enabled: true, ..ArchiveConfig::default() },
        ..RetentionConfig::default()
    };
    let mut summary = super::DataLifecycleCleanupSummary { started_ts: now, ..Default::default() };
    let result = service.finish_lifecycle_cycle(&mut summary, &config, now, Instant::now()).await;

    assert_eq!(result.expired_membership_tombstones_deleted, 1, "only the eligible leave tombstone is deleted");
    assert_eq!(result.expired_events_deleted, 0, "F4 must not delete events");
    assert_eq!(result.failed_tasks, 0);

    assert!(!membership_exists(&pool, &clean_room, &clean_leave).await, "eligible leave tombstone removed");
    assert_eq!(event_count(&pool, &clean_room).await, 1, "old events must remain untouched");
    assert!(membership_exists(&pool, &recent_room, &recent_leave).await, "room with recent event protected");
    assert_eq!(event_count(&pool, &recent_room).await, 1);
    assert!(membership_exists(&pool, &active_room, &active_leave).await, "room with join member protected");
    assert!(membership_exists(&pool, &keep_room, &ban_user).await, "ban rows are never deleted");
    assert!(membership_exists(&pool, &keep_room, &invite_user).await, "invite rows are never deleted");

    // 指标可观测：累计计数 + 最近一次清理计数。
    let counter = metrics
        .get_counter("retention_lifecycle_membership_tombstones_deleted_total")
        .expect("membership cleanup counter registered");
    assert_eq!(counter.get(), 1);
    let gauge = metrics
        .get_gauge("retention_lifecycle_last_membership_tombstones_deleted")
        .expect("membership cleanup gauge registered");
    assert_eq!(gauge.get(), 1.0);

    // status summary 暴露本次清理行数。
    let status = service.get_status_summary().await.expect("get_status_summary");
    let last_run = status.last_run.expect("last lifecycle summary");
    assert_eq!(last_run.expired_membership_tombstones_deleted, 1);
}

#[tokio::test]
async fn test_finish_lifecycle_cycle_default_ttl_zero_keeps_membership_tombstones() {
    let pool = test_pool().await;
    let service = build_retention_service(&pool);
    let now = current_timestamp_millis();
    let suffix = unique_test_suffix();
    let old_ts = now - 40 * 24 * 60 * 60 * 1000;

    let room_id = format!("!f4_default_off_{suffix}:example.com");
    ensure_test_room(&pool, &room_id).await;
    let leave_user = format!("@f4_default_leave_{suffix}:example.com");
    insert_membership(&pool, &room_id, &leave_user, "leave", old_ts).await;

    let config = RetentionConfig::default();
    assert_eq!(config.membership_tombstone_ttl, 0, "F4 default must be disabled");
    let mut summary = super::DataLifecycleCleanupSummary { started_ts: now, ..Default::default() };
    let result = service.finish_lifecycle_cycle(&mut summary, &config, now, Instant::now()).await;

    assert_eq!(result.expired_membership_tombstones_deleted, 0);
    assert_eq!(result.failed_tasks, 0);
    assert!(membership_exists(&pool, &room_id, &leave_user).await, "disabled cleanup must not delete tombstones");
}
