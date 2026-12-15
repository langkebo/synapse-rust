//! Sliding Sync Performance Benchmarks
//!
//! Criterion-based benchmarks for the sliding sync hot path. These
//! benchmarks act as the performance rollback gate for sliding sync,
//! inspired by Synapse v1.153.0rc3 which reverted a sliding-sync
//! optimisation after performance regressions went unnoticed.
//!
//! ## What is measured
//!
//! * **Sync response latency** for different room counts (10, 100, 1000).
//!   Every tier requests a realistic `required_state` set, because the per-room
//!   cost this bench exists to measure (required_state + timeline + sticky, one
//!   query each) only shows up when `required_state` is not `None`.
//!   Criterion reports p50/p95/p99 automatically; a manual p95/p99
//!   collector is also included for ad-hoc reporting.
//! * **Subscription change latency** (adding/removing rooms from a sync
//!   connection via `room_subscriptions` / `unsubscribe_rooms`).
//! * **Query count tracking**: each benchmark prints the number of
//!   storage-layer calls made per sync operation as a proxy for DB
//!   query count (sqlx does not expose a per-connection query counter
//!   directly).
//!
//! ## Running
//!
//! The DB-backed benchmarks require a Postgres instance reachable via
//! `BENCHMARK_DATABASE_URL` (default
//! `postgresql://synapse:synapse@localhost:5432/synapse_bench`). When
//! the database is unavailable the DB-backed group is **skipped** with
//! a clear log line, and only the pure-logic benchmarks run.
//!
//! ```bash
//! cargo bench --bench performance_sliding_sync_benchmarks --no-run
//! cargo bench --bench performance_sliding_sync_benchmarks
//! ```

#![allow(clippy::expect_used)]

use criterion::{criterion_group, BenchmarkId, Criterion};
use serde_json::json;
use std::collections::HashMap;
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

use synapse_rust::cache::{CacheConfig, CacheManager};
use synapse_rust::config::PerformanceConfig;
use synapse_rust::metrics::MetricsCollector;
use synapse_rust::PresenceStorage;
use synapse_services::sliding_sync_service::SlidingSyncService;
use synapse_services::typing_service::TypingService;
use synapse_storage::device::DeviceStorage;
use synapse_storage::event::EventStorage;
use synapse_storage::membership::RoomMemberStorage;
use synapse_storage::sliding_sync::{SlidingSyncListData, SlidingSyncRequest, SlidingSyncStorage};

/// Room counts used to parameterise the sync response time benchmark.
const SYNC_ROOM_COUNTS: [usize; 3] = [10, 100, 1000];

/// `sliding_sync_p95_p99_latency` 用的固定房数。
///
/// 门禁脚本按 `[perf]` 行里的 `rooms=` 选阈值档位（`tier_threshold_ms`），
/// 所以这个数必须**出现在输出行里**；只写在调用点会让门禁取不到档位、静默回退
/// 到 5000ms（等于没有分档）。
const P95_ROOM_COUNT: usize = 100;

/// Number of iterations used by the manual p95/p99 latency collector.
///
/// 一个窗口必须收满这么多样本才上报（见 `benchmark_sync_p95_p99_latency`）：
/// criterion 会把 bench 闭包按样本重复调用，预热阶段 iters 从 1 开始翻倍，
/// 未收满的窗口只有个位数样本，其 p95 没有统计意义。
const LATENCY_SAMPLE_SIZE: usize = 50;

// ---------------------------------------------------------------------------
//  Test harness (database-backed)
// ---------------------------------------------------------------------------

/// Counter used to generate unique user IDs per benchmark run so that
/// concurrent bench executions do not collide on the same rows.
static BENCH_USER_COUNTER: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
//  Required-group guard (see `performance_api_benchmarks.rs` for the rationale)
// ---------------------------------------------------------------------------
//
// DB-backed groups here bail out when the benchmark database is unreachable,
// and `cargo bench` still exits 0.
//
// ⚠️ A "did *any* group run?" check would be useless: `benchmark_request_
// construction` is pure in-process and always runs, so an executed-counter
// would be ≥1 even with no database at all — the guard could never fire.
// (An earlier `SLIDING_SYNC_PERF_GATE_STRICT` implementation made exactly
// that mistake.)
//
// Instead, `SLIDING_SYNC_REQUIRE=<group>[,<group>...]` names the groups that
// must execute. `scripts/ci/sliding_sync_perf_gate.sh` requires the group name
// spelled exactly as it is passed to `require_bench_group` below, i.e.
// **`p95_p99`** — *not* the criterion benchmark id
// `sliding_sync_p95_p99_latency`, which is a different string and is only used
// as the CLI filter. Naming the id here (as this comment did before
// 2026-09-20) makes the harness fail every run:
//   "required benchmark group(s) did not execute: sliding_sync_p95_p99_latency"
// because the registry only ever contains `p95_p99`.
// So a skipped measurement cannot be mistaken for a passing one.

/// Group names that actually reached their `bench_function` call.
static EXECUTED_GROUPS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Parses `SLIDING_SYNC_REQUIRE` (comma/space separated) into group names.
fn required_groups() -> Vec<String> {
    std::env::var("SLIDING_SYNC_REQUIRE")
        .unwrap_or_default()
        .split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Registers `group` as executed. Call once per group, after the last guarded
/// `return` and immediately before the first `bench_function`/`bench_with_input`.
fn require_bench_group(group: &'static str) {
    if let Ok(mut executed) = EXECUTED_GROUPS.lock() {
        executed.push(group);
    }
    if required_groups().iter().any(|r| r == group) {
        eprintln!("[bench-guard] required group `{group}` executed");
    }
}

/// After all groups have had a chance to register, verify that every group
/// named in `SLIDING_SYNC_REQUIRE` actually executed.
fn enforce_required_groups() {
    let required = required_groups();
    if required.is_empty() {
        return;
    }

    let executed = EXECUTED_GROUPS.lock().map(|g| g.clone()).unwrap_or_default();
    let missing: Vec<&String> = required.iter().filter(|r| !executed.iter().any(|e| e == r)).collect();

    if !missing.is_empty() {
        eprintln!(
            "SLIDING_SYNC_REQUIRE: required benchmark group(s) did not execute: {}.\n\
             Executed groups: {:?}.\n\
             A required benchmark silently skipped — this is a false green. \
             Set BENCHMARK_DATABASE_URL to a reachable benchmark database \
             (default postgresql://synapse:synapse@localhost:5432/synapse_bench).",
            missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
            executed
        );
        std::process::exit(1);
    }

    eprintln!("SLIDING_SYNC_REQUIRE: all required group(s) executed: {}", required.join(", "));
}

fn bench_database_url() -> String {
    std::env::var("BENCHMARK_DATABASE_URL")
        .unwrap_or_else(|_| "postgresql://synapse:synapse@localhost:5432/synapse_bench".to_string())
}

/// Attempts to connect to the benchmark database. Returns `None` when the
/// database is unreachable so that DB-backed benchmarks can be skipped
/// gracefully (mirrors the `server_required` pattern in
/// `performance_api_benchmarks.rs`).
fn connect_bench_pool(rt: &Runtime) -> Option<Arc<sqlx::PgPool>> {
    let url = bench_database_url();
    let pool = rt.block_on(async move {
        sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await.map(Arc::new)
    });
    match pool {
        Ok(p) => Some(p),
        Err(e) => {
            eprintln!("[perf] cannot reach benchmark database: {e}; skipping DB-backed sliding sync benches");
            None
        }
    }
}

/// Creates a `SlidingSyncService` wired against the given pool, using the
/// default performance config (5000 ms latency threshold).
fn create_service(pool: &Arc<sqlx::PgPool>) -> SlidingSyncService {
    create_service_with_cache(pool).0
}

/// Same as [`create_service`], but also returns the cache manager so the
/// required-state ablation can invalidate `room_state:*` entries between syncs.
fn create_service_with_cache(pool: &Arc<sqlx::PgPool>) -> (SlidingSyncService, Arc<CacheManager>) {
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let storage = Arc::new(SlidingSyncStorage::new(pool.clone()));
    let event_storage = Arc::new(EventStorage::new(pool, "localhost".to_string()));
    let typing_service = Arc::new(TypingService::default());
    let presence_storage = Arc::new(PresenceStorage::new(pool.clone(), cache.clone()));
    let member_storage = Arc::new(RoomMemberStorage::new(pool, "localhost"));
    let device_storage = Arc::new(DeviceStorage::new(pool));
    let to_device_storage = synapse_e2ee::to_device::ToDeviceStorage::new(pool);
    let metrics = Arc::new(MetricsCollector::new());
    let user_storage: Arc<dyn synapse_storage::user::UserStore> =
        Arc::new(synapse_storage::user::UserStorage::new(pool, cache.clone()));

    let service = SlidingSyncService::new(
        storage,
        cache.clone(),
        event_storage,
        Arc::new(synapse_e2ee::device_keys::DeviceKeyStorage::new(pool))
            as Arc<dyn synapse_e2ee::device_keys::DeviceKeyStoreApi>,
        typing_service,
        presence_storage,
        member_storage,
        device_storage,
        to_device_storage,
        user_storage,
        metrics,
        &PerformanceConfig::default(),
        Some(Arc::new(synapse_storage::sticky_event::StickyEventStorage::new(pool.clone()))),
    );
    (service, cache)
}

/// Builds a `SlidingSyncRequest` for an initial sync with a single list
/// covering the range `[0, room_count)`.
fn build_initial_sync_request(room_count: usize) -> SlidingSyncRequest {
    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, room_count as u32]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: Some(10),
            // A realistic client default. `SLIDING_SYNC_BENCH_REQUIRED_STATE=none`
            // drops it for the P2-2 cold-cache ablation only.
            required_state: if required_state_enabled() {
                Some(vec![
                    vec!["m.room.name".to_string(), String::new()],
                    vec!["m.room.topic".to_string(), String::new()],
                    vec!["m.room.avatar".to_string(), String::new()],
                    vec!["m.room.canonical_alias".to_string(), String::new()],
                    vec!["m.room.join_rules".to_string(), String::new()],
                    vec!["m.room.member".to_string(), "$ME".to_string()],
                ])
            } else {
                None
            },
            slow_by: None,
            bump_event_types: None,
        },
    );

    SlidingSyncRequest {
        conn_id: Some("bench-conn".to_string()),
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: Some(0),
        client_timeout: Some(0),
        txn_id: None,
    }
}

/// Builds a request that subscribes to a batch of rooms (subscription
/// change benchmark).
fn build_subscribe_request(room_ids: &[String]) -> SlidingSyncRequest {
    let mut subs = serde_json::Map::new();
    for room_id in room_ids {
        subs.insert(room_id.clone(), json!({ "timeline_limit": 10 }));
    }

    SlidingSyncRequest {
        conn_id: Some("bench-conn".to_string()),
        lists: HashMap::new(),
        room_subscriptions: Some(serde_json::Value::Object(subs)),
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: Some(0),
        client_timeout: Some(0),
        txn_id: None,
    }
}

/// Builds a request that unsubscribes from a batch of rooms (subscription
/// change benchmark).
fn build_unsubscribe_request(room_ids: &[String]) -> SlidingSyncRequest {
    SlidingSyncRequest {
        conn_id: Some("bench-conn".to_string()),
        lists: HashMap::new(),
        room_subscriptions: None,
        unsubscribe_rooms: Some(room_ids.to_vec()),
        extensions: None,
        pos: None,
        timeout: Some(0),
        client_timeout: Some(0),
        txn_id: None,
    }
}

/// Generates `count` synthetic room IDs for the benchmark.
fn generate_room_ids(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|i| format!("!{prefix}_{i}:localhost")).collect()
}

// ---------------------------------------------------------------------------
//  Optional real-data seeding (`SLIDING_SYNC_BENCH_SEED=1`)
// ---------------------------------------------------------------------------
//
// Without rows in the DB the list query returns zero rooms, so the per-room
// `build_room_json` path (1 timeline query + 1 state query per room) is never
// exercised and the reported p95 is flat. This seed inserts the minimum real
// rows needed for `generate_room_ids(...)` to resolve to actual rooms. It is
// off by default and only ever runs when the env var is exactly `1`, so the
// `[perf]` output and gate behaviour are unchanged.

/// Whether seed data should be written before measuring.
fn seed_enabled() -> bool {
    matches!(std::env::var("SLIDING_SYNC_BENCH_SEED").as_deref(), Ok("1"))
}

/// Whether the initial-sync request carries the 6-key `required_state` filter.
///
/// P2-2 / PERF-11 判据用：设 `SLIDING_SYNC_BENCH_REQUIRED_STATE=none`（或 `0`/`off`）
/// 时把它设为 `None`，与默认 `Some(6 键)` 在同库同数据下对照，量化 required_state
/// 在 `/sync` 总耗时中的占比。默认开启，不影响门禁。
fn required_state_enabled() -> bool {
    !matches!(std::env::var("SLIDING_SYNC_BENCH_REQUIRED_STATE").as_deref(), Ok("0" | "none" | "off"))
}

/// Whether `room_state:{room_id}` is invalidated before every timed sync.
///
/// 审计 §10.2 要求强制冷缓存：默认只有第一次同步会查状态，之后全部命中缓存，
/// 测到的是缓存路径。设 `SLIDING_SYNC_BENCH_COLD_CACHE=1` 后每轮在计时前清掉
/// 本次请求涉及房间的 `room_state:*`，让每次同步都执行逐房状态查询。默认关闭。
fn cold_cache_enabled() -> bool {
    matches!(std::env::var("SLIDING_SYNC_BENCH_COLD_CACHE").as_deref(), Ok("1"))
}

/// Row counts written by [`seed_bench_rooms`].
struct SeedStats {
    rooms: usize,
    events: usize,
    state_groups: usize,
    state_rows: usize,
}

/// Inserts minimal-but-real rooms/events/state for `room_ids` into the bench
/// database so the sliding sync list path actually returns them.
///
/// Tables touched: `users`, `rooms`, `room_memberships`, `events`,
/// `state_groups`, `state_group_state`. Existing rows for the same room ids are
/// deleted first, so re-runs are idempotent.
async fn seed_bench_rooms(pool: &sqlx::PgPool, user_id: &str, room_ids: &[String]) -> Result<SeedStats, sqlx::Error> {
    const MESSAGES_PER_ROOM: usize = 12;
    const STATE_PER_ROOM: usize = 3;
    if room_ids.is_empty() {
        return Ok(SeedStats { rooms: 0, events: 0, state_groups: 0, state_rows: 0 });
    }

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);

    let mut tx = pool.begin().await?;

    // Idempotent re-runs: drop any previous seed rows for these room ids.
    for stmt in [
        "DELETE FROM state_group_state WHERE state_group_id IN \
         (SELECT id FROM state_groups WHERE room_id = ANY($1))",
        "DELETE FROM state_groups WHERE room_id = ANY($1)",
        "DELETE FROM events WHERE room_id = ANY($1)",
        "DELETE FROM sliding_sync_rooms WHERE room_id = ANY($1)",
        "DELETE FROM room_memberships WHERE room_id = ANY($1)",
        "DELETE FROM rooms WHERE room_id = ANY($1)",
    ] {
        sqlx::query(stmt).bind(room_ids).execute(&mut *tx).await?;
    }

    // `users`: the initial sync touches presence, which references users.
    let username = user_id.trim_start_matches('@').replace(':', "_");
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3) \
         ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(&username)
    .bind(now)
    .execute(&mut *tx)
    .await?;

    // `rooms`
    let creators = vec![user_id.to_string(); room_ids.len()];
    let room_names: Vec<Option<String>> = room_ids.iter().map(|room_id| Some(format!("Bench {room_id}"))).collect();
    let created = vec![now; room_ids.len()];
    sqlx::query(
        "INSERT INTO rooms (room_id, creator, created_ts, name, last_activity_ts) \
         SELECT * FROM UNNEST($1::text[], $2::text[], $3::bigint[], $4::text[], $5::bigint[])",
    )
    .bind(room_ids)
    .bind(&creators)
    .bind(&created)
    .bind(&room_names)
    .bind(&created)
    .execute(&mut *tx)
    .await?;

    // `room_memberships` (join)
    let memberships = vec!["join".to_string(); room_ids.len()];
    sqlx::query(
        "INSERT INTO room_memberships (room_id, user_id, membership, joined_ts, sender) \
         SELECT * FROM UNNEST($1::text[], $2::text[], $3::text[], $4::bigint[], $5::text[])",
    )
    .bind(room_ids)
    .bind(&creators)
    .bind(&memberships)
    .bind(&created)
    .bind(&creators)
    .execute(&mut *tx)
    .await?;

    // `events`: 3 state events + 12 messages per room.
    let total = room_ids.len() * (STATE_PER_ROOM + MESSAGES_PER_ROOM);
    let mut event_ids: Vec<String> = Vec::with_capacity(total);
    let mut ev_rooms: Vec<String> = Vec::with_capacity(total);
    let mut ev_senders: Vec<String> = Vec::with_capacity(total);
    let mut ev_types: Vec<String> = Vec::with_capacity(total);
    let mut ev_contents: Vec<String> = Vec::with_capacity(total);
    let mut ev_ts: Vec<i64> = Vec::with_capacity(total);
    let mut ev_state_keys: Vec<Option<String>> = Vec::with_capacity(total);
    let mut ev_depths: Vec<i64> = Vec::with_capacity(total);
    // (event_type, state_key, event_id) for `state_group_state`, in room order.
    let mut state_rows: Vec<(String, String, String)> = Vec::with_capacity(room_ids.len() * STATE_PER_ROOM);

    for (i, room_id) in room_ids.iter().enumerate() {
        // Give each room a distinct, increasing timestamp so `by_recency` is stable.
        let base = now - ((room_ids.len() - i) as i64) * 1000;
        // `ck_events_event_id_format` requires `$localpart:server`, so derive a
        // colon-free localpart from the room id.
        let slug = room_id.trim_start_matches('!').replace(':', "_");
        let states: [(&str, Option<String>, serde_json::Value); STATE_PER_ROOM] = [
            ("m.room.create", Some(String::new()), json!({ "creator": user_id, "room_version": "6" })),
            ("m.room.member", Some(user_id.to_string()), json!({ "membership": "join" })),
            ("m.room.name", Some(String::new()), json!({ "name": format!("Bench {room_id}") })),
        ];
        for (offset, (event_type, state_key, content)) in states.into_iter().enumerate() {
            let event_id = format!("$bench_{slug}_state{offset}:localhost");
            event_ids.push(event_id.clone());
            ev_rooms.push(room_id.clone());
            ev_senders.push(user_id.to_string());
            ev_types.push(event_type.to_string());
            ev_contents.push(content.to_string());
            ev_ts.push(base + offset as i64);
            ev_depths.push((offset + 1) as i64);
            state_rows.push((event_type.to_string(), state_key.clone().unwrap_or_default(), event_id));
            ev_state_keys.push(state_key);
        }
        for m in 0..MESSAGES_PER_ROOM {
            event_ids.push(format!("$bench_{slug}_msg{m}:localhost"));
            ev_rooms.push(room_id.clone());
            ev_senders.push(user_id.to_string());
            ev_types.push("m.room.message".to_string());
            ev_contents.push(json!({ "msgtype": "m.text", "body": format!("message {m}") }).to_string());
            ev_ts.push(base + 10 + m as i64);
            ev_state_keys.push(None);
            ev_depths.push((STATE_PER_ROOM + m + 1) as i64);
        }
    }

    let soft_failed = vec![false; total];
    sqlx::query(
        "INSERT INTO events \
         (event_id, room_id, sender, user_id, event_type, content, origin_server_ts, \
          state_key, depth, origin, soft_failed) \
         SELECT event_id, room_id, sender, user_id, event_type, content::jsonb, \
                origin_server_ts, state_key, depth, 'localhost', soft_failed \
         FROM UNNEST($1::text[], $2::text[], $3::text[], $4::text[], $5::text[], $6::text[], \
                     $7::bigint[], $8::text[], $9::bigint[], $10::boolean[]) \
         AS t(event_id, room_id, sender, user_id, event_type, content, origin_server_ts, \
              state_key, depth, soft_failed)",
    )
    .bind(&event_ids)
    .bind(&ev_rooms)
    .bind(&ev_senders)
    .bind(&ev_senders)
    .bind(&ev_types)
    .bind(&ev_contents)
    .bind(&ev_ts)
    .bind(&ev_state_keys)
    .bind(&ev_depths)
    .bind(&soft_failed)
    .execute(&mut *tx)
    .await?;

    // `state_groups`: one resolved-state record per room. Current-state reads
    // are fail-closed without a `state_groups` row, so this is mandatory.
    let state_group_ids: Vec<i64> =
        sqlx::query_scalar("SELECT nextval('state_groups_id_seq') FROM generate_series(1, $1)")
            .bind(room_ids.len() as i64)
            .fetch_all(&mut *tx)
            .await?;
    let sg_events: Vec<String> = room_ids
        .iter()
        .map(|room_id| {
            let slug = room_id.trim_start_matches('!').replace(':', "_");
            format!("$bench_{slug}_state0:localhost")
        })
        .collect();
    let sg_hashes: Vec<String> = room_ids
        .iter()
        .map(|room_id| {
            let slug = room_id.trim_start_matches('!').replace(':', "_");
            format!("bench_{slug}")
        })
        .collect();
    sqlx::query(
        "INSERT INTO state_groups (id, room_id, event_id, state_hash, created_ts) \
         SELECT * FROM UNNEST($1::bigint[], $2::text[], $3::text[], $4::text[], $5::bigint[])",
    )
    .bind(&state_group_ids)
    .bind(room_ids)
    .bind(&sg_events)
    .bind(&sg_hashes)
    .bind(&created)
    .execute(&mut *tx)
    .await?;

    // `state_group_state`: 3 rows per room, aligned with `state_group_ids` order.
    let sgs_group_ids: Vec<i64> =
        state_group_ids.iter().flat_map(|id| std::iter::repeat_n(*id, STATE_PER_ROOM)).collect();
    let sgs_types: Vec<String> = state_rows.iter().map(|(t, _, _)| t.clone()).collect();
    let sgs_keys: Vec<String> = state_rows.iter().map(|(_, k, _)| k.clone()).collect();
    let sgs_events: Vec<String> = state_rows.iter().map(|(_, _, e)| e.clone()).collect();
    sqlx::query(
        "INSERT INTO state_group_state (state_group_id, event_type, state_key, event_id) \
         SELECT * FROM UNNEST($1::bigint[], $2::text[], $3::text[], $4::text[])",
    )
    .bind(&sgs_group_ids)
    .bind(&sgs_types)
    .bind(&sgs_keys)
    .bind(&sgs_events)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(SeedStats { rooms: room_ids.len(), events: total, state_groups: room_ids.len(), state_rows: state_rows.len() })
}

/// Seeds `room_ids` (when enabled) and logs the row counts and wall time.
fn maybe_seed(rt: &Runtime, pool: &Arc<sqlx::PgPool>, user_id: &str, room_ids: &[String]) {
    if !seed_enabled() {
        return;
    }
    let started = Instant::now();
    match rt.block_on(seed_bench_rooms(pool.as_ref(), user_id, room_ids)) {
        Ok(stats) => eprintln!(
            "[bench-seed] user={user_id} seeded rooms={} events={} state_groups={} state_rows={} in {:.1}ms",
            stats.rooms,
            stats.events,
            stats.state_groups,
            stats.state_rows,
            started.elapsed().as_secs_f64() * 1000.0
        ),
        Err(error) => eprintln!("[bench-seed] seeding failed: {error}"),
    }
}

/// Clears the `sliding_sync_tokens` row for this (user, device, conn).
///
/// Every request in this bench uses `pos: None`, so after the first sync a token
/// row exists; a second sync would make `create_or_update_token` violate
/// `idx_sliding_sync_tokens_unique` (23505) and fail before it can be counted.
/// Only used when seeding is enabled, so gate behaviour is untouched.
fn clear_sync_token(rt: &Runtime, pool: &Arc<sqlx::PgPool>, user_id: &str, device_id: &str) {
    let _ = rt.block_on(
        sqlx::query(
            "DELETE FROM sliding_sync_tokens \
             WHERE user_id = $1 AND device_id = $2 AND conn_id = $3",
        )
        .bind(user_id)
        .bind(device_id)
        .bind("bench-conn")
        .execute(pool.as_ref()),
    );
}

/// Runs one probe sync and logs how many rooms the response actually contains,
/// so a broken seed (0 rooms) is unmistakable.
fn maybe_probe(
    rt: &Runtime,
    pool: &Arc<sqlx::PgPool>,
    service: &SlidingSyncService,
    user_id: &str,
    device_id: &str,
    room_count: usize,
) {
    if !seed_enabled() {
        return;
    }
    // The seed subscribe already wrote a token for this (user, device, conn).
    clear_sync_token(rt, pool, user_id, device_id);
    let request = build_initial_sync_request(room_count);
    match rt.block_on(service.sync(user_id, device_id, request)) {
        Ok(response) => {
            let returned = response.rooms.as_object().map_or(0, |rooms| rooms.len());
            eprintln!("[bench-seed] requested_rooms={room_count} returned_rooms={returned}");
        }
        Err(error) => eprintln!("[bench-seed] probe sync failed: {error:?}"),
    }
}

/// Computes the p95 and p99 from a sorted slice of latency samples (ms).
fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((p / 100.0) * (sorted.len() - 1) as f64).floor() as usize;
    sorted[index.min(sorted.len() - 1)]
}

// ---------------------------------------------------------------------------
//  Pure-logic benchmarks (always run, no DB required)
// ---------------------------------------------------------------------------

/// Benchmarks request construction and JSON serialisation — the cheap
/// part of sliding sync that should never become a bottleneck. This
/// always runs even without a database, providing a stable baseline.
fn benchmark_request_construction(c: &mut Criterion) {
    require_bench_group("request_construction");

    c.bench_function("sliding_sync_request_build", |b| {
        b.iter(|| {
            let request = build_initial_sync_request(black_box(100));
            let _ = serde_json::to_string(&request).expect("request must serialise");
        });
    });

    for &count in &SYNC_ROOM_COUNTS {
        c.bench_with_input(BenchmarkId::new("sliding_sync_room_id_generation", count), &count, |b, &count| {
            b.iter(|| {
                black_box(generate_room_ids("bench", count));
            });
        });
    }
}

// ---------------------------------------------------------------------------
//  Database-backed benchmarks (skipped when no DB available)
// ---------------------------------------------------------------------------

/// Measures full sliding sync response time for different room counts.
/// Reports p95/p99 via criterion's built-in statistics. A manual p95/p99
/// summary is also printed so it can be compared against the configured
/// `sliding_sync_latency_threshold_ms` rollback gate.
fn benchmark_sync_response_time(c: &mut Criterion) {
    let rt = Runtime::new().expect("sliding sync bench runtime must be constructible");
    let Some(pool) = connect_bench_pool(&rt) else {
        return;
    };
    require_bench_group("sync_response");
    eprintln!(
        "[bench-ablation] required_state={} cold_cache={}",
        if required_state_enabled() { "some" } else { "none" },
        cold_cache_enabled()
    );

    for &room_count in &SYNC_ROOM_COUNTS {
        c.bench_with_input(BenchmarkId::new("sliding_sync_response", room_count), &room_count, |b, &room_count| {
            let (service, cache) = create_service_with_cache(&pool);
            let user_suffix = BENCH_USER_COUNTER.fetch_add(1, Ordering::SeqCst);
            let user_id = format!("@bench_sync_{user_suffix}:localhost");
            let device_id = "BENCHDEVICE".to_string();
            let room_ids = generate_room_ids("sync", room_count);

            // Optional real-data seeding (`SLIDING_SYNC_BENCH_SEED=1`). Must
            // run before the subscribe below so reconcile sees the membership
            // rows and actually materialises these rooms.
            maybe_seed(&rt, &pool, &user_id, &room_ids);

            // Seed the connection with an initial sync so subsequent
            // iterations measure steady-state sync cost.
            rt.block_on(async {
                let seed_request = build_subscribe_request(&room_ids);
                let _ = service.sync(&user_id, &device_id, seed_request).await;
            });

            // With seeding enabled, confirm the list path really returns the
            // requested room count (a 0 here means the seed is wrong).
            maybe_probe(&rt, &pool, &service, &user_id, &device_id, room_count);

            // Manual latency collector: gather LATENCY_SAMPLE_SIZE samples
            // to compute p95/p99 alongside criterion's statistics.
            let mut manual_samples: Vec<f64> = Vec::with_capacity(LATENCY_SAMPLE_SIZE);

            b.iter(|| {
                if seed_enabled() {
                    clear_sync_token(&rt, &pool, &user_id, &device_id);
                }
                if cold_cache_enabled() {
                    rt.block_on(async {
                        for room_id in &room_ids {
                            synapse_services::room_state_cache::invalidate_room_state(&cache, room_id).await;
                        }
                    });
                }
                let request = build_initial_sync_request(room_count);
                let started = Instant::now();
                let _ = rt.block_on(async { service.sync(&user_id, &device_id, request).await });
                let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
                if cold_cache_enabled() {
                    // 冷缓存消融需要原始样本：1000 房时 criterion 每样本只跑
                    // 几次迭代，按窗口算 p95 只剩几颗样本，必须跨轮合并才能看分布。
                    eprintln!("[bench-ablation-sample] rooms={room_count} ms={elapsed_ms:.2}");
                }

                if manual_samples.len() < LATENCY_SAMPLE_SIZE {
                    manual_samples.push(elapsed_ms);
                }
                black_box(elapsed_ms);
            });

            // Print manual p95/p99 and query-count proxy. sqlx does not
            // expose a per-connection query counter, so we report the
            // storage call count as a proxy: each sync issues roughly
            // (1 presence + 1 gc-list + N list-saves + 1 token-update)
            // storage calls.
            manual_samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let p95 = percentile(&manual_samples, 95.0);
            let p99 = percentile(&manual_samples, 99.0);
            let threshold = service.latency_threshold_ms();
            let slow_count = service.slow_sync_request_count();
            eprintln!(
                "[perf] sliding_sync_response rooms={room_count} \
                     manual_p95_ms={p95:.2} manual_p99_ms={p99:.2} \
                     threshold_ms={threshold} slow_requests={slow_count} \
                     (query-count proxy: ~{} storage calls/sync)",
                2 + room_count + 1
            );
        });
    }
}

/// Measures subscription change latency — the cost of adding and removing
/// rooms from an active sliding sync connection. This is the operation
/// Synapse v1.153.0rc3 found to be sensitive to optimisation regressions.
fn benchmark_subscription_changes(c: &mut Criterion) {
    let rt = Runtime::new().expect("sliding sync bench runtime must be constructible");
    let Some(pool) = connect_bench_pool(&rt) else {
        return;
    };
    require_bench_group("subscription_changes");

    let service = create_service(&pool);
    let user_suffix = BENCH_USER_COUNTER.fetch_add(1, Ordering::SeqCst);
    let user_id = format!("@bench_sub_{user_suffix}:localhost");
    let device_id = "BENCHDEVICE".to_string();

    // Seed an initial connection.
    let seed_rooms = generate_room_ids("seed", 20);
    rt.block_on(async {
        let seed_request = build_subscribe_request(&seed_rooms);
        let _ = service.sync(&user_id, &device_id, seed_request).await;
    });

    c.bench_function("sliding_sync_subscribe_10_rooms", |b| {
        let rooms = generate_room_ids("sub10", 10);
        b.iter(|| {
            let request = build_subscribe_request(&rooms);
            let _ = rt.block_on(async { service.sync(&user_id, &device_id, request).await });
        });
    });

    c.bench_function("sliding_sync_unsubscribe_10_rooms", |b| {
        let rooms = generate_room_ids("unsub10", 10);
        // Subscribe first so there is something to remove.
        rt.block_on(async {
            let request = build_subscribe_request(&rooms);
            let _ = service.sync(&user_id, &device_id, request).await;
        });
        b.iter(|| {
            let request = build_unsubscribe_request(&rooms);
            let _ = rt.block_on(async { service.sync(&user_id, &device_id, request).await });
        });
    });
}

/// Measures the p95/p99 latency of sync responses using a manual sample
/// collector. This complements criterion's per-bench statistics with an
/// explicit p95/p99 report that can be compared against the rollback
/// threshold (`sliding_sync_latency_threshold_ms`).
fn benchmark_sync_p95_p99_latency(c: &mut Criterion) {
    let rt = Runtime::new().expect("sliding sync bench runtime must be constructible");
    let Some(pool) = connect_bench_pool(&rt) else {
        return;
    };
    require_bench_group("p95_p99");

    c.bench_function("sliding_sync_p95_p99_latency", |b| {
        let service = create_service(&pool);
        let user_suffix = BENCH_USER_COUNTER.fetch_add(1, Ordering::SeqCst);
        let user_id = format!("@bench_p95_{user_suffix}:localhost");
        let device_id = "BENCHDEVICE".to_string();
        let room_ids = generate_room_ids("p95", P95_ROOM_COUNT);

        // Optional real-data seeding (`SLIDING_SYNC_BENCH_SEED=1`).
        maybe_seed(&rt, &pool, &user_id, &room_ids);

        // Seed the connection.
        rt.block_on(async {
            let seed_request = build_subscribe_request(&room_ids);
            let _ = service.sync(&user_id, &device_id, seed_request).await;
        });

        // Confirm the seed resolved to real rooms before measuring.
        maybe_probe(&rt, &pool, &service, &user_id, &device_id, P95_ROOM_COUNT);

        // 冷启动预热：连接池、查询计划与页缓存的首轮访问比稳态贵数倍（CI 实测
        // 首轮 p95 17.3ms vs 稳态 ~3ms）。门禁逐条 `[perf]` 样本判、阈值仅 15ms，
        // 不预热就会把冷启动当成性能回归。预热轮次不计入采样。
        for _ in 0..10 {
            if seed_enabled() {
                // `clear_sync_token` 内部自己 `rt.block_on`，不能在 async 块里调用。
                clear_sync_token(&rt, &pool, &user_id, &device_id);
            }
            let request = build_initial_sync_request(P95_ROOM_COUNT);
            rt.block_on(async {
                let _ = service.sync(&user_id, &device_id, request).await;
            });
        }

        let mut samples: Vec<f64> = Vec::with_capacity(LATENCY_SAMPLE_SIZE);

        b.iter(|| {
            if seed_enabled() {
                clear_sync_token(&rt, &pool, &user_id, &device_id);
            }
            let request = build_initial_sync_request(P95_ROOM_COUNT);
            let started = Instant::now();
            let _ = rt.block_on(async { service.sync(&user_id, &device_id, request).await });
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            if samples.len() < LATENCY_SAMPLE_SIZE {
                samples.push(elapsed_ms);
            }
            black_box(elapsed_ms);
        });

        // criterion 会把这个闭包**按样本各调用一次**（预热阶段 iters 从 1 开始
        // 逐轮翻倍，测量阶段再调 20 次），所以每次调用都是一个独立采样窗口。
        // 窗口未满时算 p95 没有统计意义：iters=1 的预热调用只有 1 个样本，
        // 一次 232ms 的抖动就直接成了"p95"——CI run 47969923754 的两条 BREACH
        // （31.16ms / 232.03ms）正是这种一步窗口，不是真实回归。
        // 因此只上报装满 LATENCY_SAMPLE_SIZE 个样本的窗口；此时 p95 取排序后第
        // 47/50 个值，单个（甚至两个）抖动样本都进不了 p95。
        if samples.len() == LATENCY_SAMPLE_SIZE {
            samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let p95 = percentile(&samples, 95.0);
            let p99 = percentile(&samples, 99.0);
            let threshold = service.latency_threshold_ms();
            let service_p95 = service.sync_latency_p95_ms().unwrap_or(0.0);
            eprintln!(
                "[perf] sliding_sync rooms={P95_ROOM_COUNT} manual_p95_ms={p95:.2} manual_p99_ms={p99:.2} \
                 service_p95_ms={service_p95:.2} threshold_ms={threshold}"
            );
        }
    });
}

criterion_group!(
    name = sliding_sync_benches;
    config = Criterion::default()
        .sample_size(20)
        .measurement_time(Duration::from_secs(20))
        .warm_up_time(Duration::from_secs(3));
    targets =
        benchmark_request_construction,
        benchmark_sync_response_time,
        benchmark_subscription_changes,
        benchmark_sync_p95_p99_latency
);

/// Explicit `main` (instead of `criterion_main!`) so the strict-mode
/// check runs after all groups have had a chance to register.
fn main() {
    sliding_sync_benches();
    enforce_required_groups();
}
