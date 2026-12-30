use crate::friend_room_service::models::{FriendListCursor, FriendListEntry, FriendListRequest};
use crate::friend_room_service::sharding::{shard_for_user_id, shard_to_state_key};
use crate::friend_room_service::FriendRoomService;
use crate::friend_room_service::{decode_friend_list_cursor, resolve_cursor_start_index};
use crate::ServiceContainer;
use serde_json::{json, Map, Value};
use serial_test::serial;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use synapse_cache::{CacheConfig, CacheManager};
use synapse_common::current_timestamp_millis;

mod db_benches;
mod entry_building;
mod pure_matching;
mod shard_invariants;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generate a globally unique suffix across test binary runs by combining:
/// - process PID (isolates concurrent test runs)
/// - nanosecond timestamp (isolates sequential test runs)
/// - monotonic counter (isolates calls within a single test run)
pub(super) fn unique_suffix() -> u64 {
    let counter = TEST_COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
    let pid = std::process::id() as u64;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    // Mix all three components to ensure uniqueness across runs
    nanos.wrapping_mul(31).wrapping_add(pid << 16).wrapping_add(counter)
}

pub(super) async fn setup_test_pool() -> Option<Arc<sqlx::PgPool>> {
    // Use isolated schema (each test gets its own fully-migrated schema)
    // to avoid cross-test pollution from the shared template, which may
    // accumulate leftover users/devices across test runs.
    match crate::test_utils::prepare_isolated_test_pool().await {
        Ok(pool) => Some(pool),
        Err(error) => {
            eprintln!(
                "Isolated schema setup failed for friend room service tests ({error}); retrying with shared schema"
            );
            match crate::test_utils::prepare_shared_test_pool().await {
                Ok(pool) => Some(pool),
                Err(error) => {
                    crate::test_utils::skip_or_fail_without_db("friend room service tests", &error);
                    None
                }
            }
        }
    }
}

pub(super) async fn setup_test_container() -> Option<ServiceContainer> {
    let pool = setup_test_pool().await?;
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    Some(ServiceContainer::new_test_with_pool_and_cache(pool, cache).await)
}

/// 同 [`setup_test_container`]，但同时返回 pool —— 需要直接读 `events` 表的用例用。
pub(super) async fn setup_test_container_with_pool() -> Option<(ServiceContainer, Arc<sqlx::PgPool>)> {
    let pool = setup_test_pool().await?;
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let container = ServiceContainer::new_test_with_pool_and_cache(pool.clone(), cache).await;
    Some((container, pool))
}

pub(super) async fn register_test_user(container: &ServiceContainer, username: &str, display_name: &str) -> String {
    let (user, _, _, _) = container
        .core
        .credential_auth
        .register(username, "Test@123", false, Some(display_name))
        .await
        .expect("register test user");
    user.user_id
}

pub(super) async fn establish_friendship(container: &ServiceContainer, alice_user_id: &str, bob_user_id: &str) {
    container
        .extensions
        .friend_room_service
        .send_friend_request("test-request-id", alice_user_id, bob_user_id, Some("hello"))
        .await
        .expect("send friend request");
    container
        .extensions
        .friend_room_service
        .accept_friend_request("test-request-id", bob_user_id, alice_user_id)
        .await
        .expect("accept friend request");
}

pub(super) fn make_entry(display_name: Option<&str>, username: Option<&str>, user_id: &str) -> FriendListEntry {
    FriendListEntry {
        user_id: user_id.to_string(),
        username: username.map(Into::into),
        display_name: display_name.map(Into::into),
        displayname_updated_ts: None,
        avatar_url: None,
        note: None,
        status: "normal".to_string(),
        online: false,
        presence: "offline".to_string(),
        last_active_ts: None,
        last_seen_ts: None,
        added_ts: None,
        sort_letter: "A".to_string(),
        dm_room_id: None,
        dm_room_active: false,
        dm_room_state: None,
        dm_room_updated_ts: None,
        dm_room_affected_user_id: None,
        dm_room_changed_by: None,
        dm_room_reason: None,
    }
}
