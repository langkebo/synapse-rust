//! In-memory test doubles hand service code a placeholder `PgPool` through the
//! storage traits' `pool()` accessors, because that method cannot return a
//! `Result`. The placeholder must settle **quickly** when something acquires
//! from it: sqlx's default `acquire_timeout` is 30s, so a placeholder without an
//! explicit timeout turns every best-effort pool reach into a 30s stall. That is
//! how the pure-in-memory moderation tests came to take 30/60/90s each.

use std::time::{Duration, Instant};

use synapse_storage::event::EventReader;
use synapse_storage::user_store_fake::FakeUserStore;
use synapse_storage::UserStore;

/// Comfortably longer than a refused connection needs to settle, and far below
/// sqlx's 30s default, so a regression fails the test instead of stalling it.
const SETTLE_BOUND: Duration = Duration::from_secs(2);

async fn assert_placeholder_pool_settles_quickly(pool: &sqlx::PgPool) {
    let started = Instant::now();
    // The outcome itself is not asserted: the placeholder points at a refused
    // address, so the only property that matters is how long the caller waits.
    let settled = tokio::time::timeout(SETTLE_BOUND, pool.begin())
        .await
        .expect("placeholder pool must settle quickly instead of waiting out the default acquire timeout");
    // The `Err` arm is the expected one: the address is refused.
    assert!(settled.is_err(), "placeholder pool must not connect to anything");
    assert!(started.elapsed() < SETTLE_BOUND);
}

#[tokio::test]
async fn in_memory_event_store_placeholder_pool_settles_quickly() {
    let store = synapse_storage::test_mocks::InMemoryEventStore::new();
    assert_placeholder_pool_settles_quickly(store.pool()).await;
}

#[tokio::test]
async fn fake_user_store_placeholder_pool_settles_quickly() {
    let store = FakeUserStore::new();
    assert_placeholder_pool_settles_quickly(store.pool()).await;
}
