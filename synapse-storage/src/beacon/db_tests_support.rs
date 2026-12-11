//! `BeaconStorage` DB 测试的共享夹具。

use super::*;

/// A **per-test isolated schema**, not the shared pool.
///
/// `cleanup_expired_beacons()` is a global `DELETE FROM beacon_info WHERE
/// expires_at < now`, and several tests here seed beacons with `created_ts`
/// in 2023 (so already expired). On the shared schema that made
/// `test_create_and_get_beacon_info` fail whenever
/// `test_cleanup_expired_beacons` ran between its INSERT and its SELECT —
/// measured 2026-09-19 as the single failure of the CI-equivalent
/// `cargo nextest run --workspace --lib --all-features`, which is also why
/// `test_pool` used to expose the whole-module risk. Isolation removes the
/// shared state instead of serialising the suite (AGENTS.md rule 7).
///
/// Returned together with the pool so the caller keeps the schema alive for
/// the whole test: dropping the guard early spawns a background
/// `DROP SCHEMA` that can race with in-flight queries.
pub(super) async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<Pool<Postgres>>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

pub(super) fn unique_room_id() -> String {
    format!("!db_test_{}:example.com", uuid::Uuid::new_v4())
}

pub(super) fn unique_event_id() -> String {
    format!("$db_beacon_{}", uuid::Uuid::new_v4())
}

/// Create a beacon_info record with default fields, returning the created record.
pub(super) async fn seed_beacon_info(
    storage: &BeaconStorage,
    room_id: &str,
    event_id: &str,
    state_key: &str,
) -> BeaconInfo {
    storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.to_string(),
            event_id: event_id.to_string(),
            state_key: state_key.to_string(),
            sender: "@alice:example.com".to_string(),
            description: Some("Seed beacon".to_string()),
            timeout: 3_600_000,
            is_live: true,
            asset_type: "m.self".to_string(),
            created_ts: 1700000000000,
        })
        .await
        .expect("seed_beacon_info should succeed")
}
