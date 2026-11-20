use std::sync::Arc;
use synapse_common::current_timestamp_millis;

use sqlx::{Pool, Postgres};

use super::*;

mod filters_and_bump;
mod rooms;
mod token_sync_and_account_data;
mod tokens_and_lists;

/// Shared `public` is deliberately replaced by a per-test schema here:
/// `cleanup_expired_tokens()` deletes every expired `sliding_sync_tokens` row in the
/// schema, including a sibling fixture's manually-expired token.
///
/// Eliminating the shared state removes the race instead of serialising around it
/// (AGENTS.md rule 7). The guard is returned with the pool so the schema outlives
/// the whole test — dropping it early spawns a background `DROP SCHEMA`.
pub(super) async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<Pool<Postgres>>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

pub(super) fn unique_id(prefix: &str) -> String {
    format!("{prefix}_{}:localhost", uuid::Uuid::new_v4().simple())
}
