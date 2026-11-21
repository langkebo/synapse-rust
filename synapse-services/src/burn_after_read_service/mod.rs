//! Burn-after-read time registry.
//!
//! Split by responsibility:
//! - [`settings`]: room switch and per-user default (the *configuration* half)
//! - [`consume`]: per-reader pending/processed rows and scheduling
//! - [`sweep`]: background expiry sweep, purge, and failure bookkeeping

use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiResult;
use synapse_storage::burn_after_read::BurnAfterReadStoreApi;
use tokio::sync::RwLock;

mod consume;
mod settings;
mod sweep;

/// Consecutive sweep failures after which a pending burn row is parked as
/// a dead letter instead of being retried forever.
const BURN_MAX_RETRY: i32 = 5;

/// Burn delay used when neither the request nor the reader's stored default
/// specifies one.
pub const DEFAULT_BURN_AFTER_MS: i64 = 60_000;

/// Smallest accepted burn delay (1 second). Zero/negative delays would make a
/// message disappear before the client can even render it.
pub const MIN_BURN_AFTER_MS: i64 = 1_000;

/// Largest accepted burn delay (7 days). Bounds an absurd client value from
/// pinning a pending row effectively forever.
/// 30 分钟。产品口径：可选 1 / 5 / 30 分钟，不接受更长的存续期。
pub const MAX_BURN_AFTER_MS: i64 = 30 * 60 * 1_000;

/// How long a processed pending row stays visible to `/burn/pending` so an
/// offline client can still learn that the message burned.
pub const BURN_PENDING_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

/// How long burn audit-log rows are kept.
pub const BURN_LOG_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

/// How often the processor purges expired history (one hour).
const BURN_PURGE_INTERVAL_SECS: u64 = 3_600;

/// Whether `burn_after_ms` is within the accepted range.
fn is_valid_burn_after_ms(ms: i64) -> bool {
    (MIN_BURN_AFTER_MS..=MAX_BURN_AFTER_MS).contains(&ms)
}

/// Reject an out-of-range burn delay with `M_BAD_JSON`/400 instead of silently
/// storing it.
pub fn validate_burn_after_ms(ms: i64) -> ApiResult<()> {
    if is_valid_burn_after_ms(ms) {
        return Ok(());
    }

    Err(synapse_common::ApiError::bad_request(format!(
        "burn_after_ms must be between {MIN_BURN_AFTER_MS} and {MAX_BURN_AFTER_MS}"
    )))
}

/// Fall back to [`DEFAULT_BURN_AFTER_MS`] when a *stored* value is out of range
/// (legacy rows written before validation existed). Request-supplied values are
/// rejected via [`validate_burn_after_ms`] instead.
fn sanitize_stored_burn_after_ms(ms: i64) -> i64 {
    if is_valid_burn_after_ms(ms) {
        ms
    } else {
        DEFAULT_BURN_AFTER_MS
    }
}

/// The `BurnSettings` struct.
#[derive(Debug, Clone)]
pub struct BurnSettings {
    /// The `is_enabled` field.
    pub is_enabled: bool,
    /// The `burn_after_ms` field.
    pub burn_after_ms: i64,
}

/// The `BurnEvent` struct.
#[derive(Debug, Clone)]
pub struct BurnEvent {
    /// The `id` field.
    pub id: i64,
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `delete_ts` field.
    pub delete_ts: i64,
    /// Whether the sweep has already marked this row processed. Processed rows
    /// are still returned for [`BURN_PENDING_RETENTION_MS`] so offline clients
    /// can learn about burns that completed while they were away.
    pub is_processed: bool,
    /// Whether repeated sweep failures parked this row as a dead letter.
    pub is_dead_letter: bool,
}

/// The `BurnStats` struct.
#[derive(Debug, Clone, Default)]
pub struct BurnStats {
    /// The `total_burned` field.
    pub total_burned: i64,
    /// The `total_pending` field.
    pub total_pending: i64,
    /// The `rooms_enabled` field.
    pub rooms_enabled: i64,
}

struct BurnProcessorState {
    is_running: bool,
}

/// The `BurnAfterReadService` struct.
///
/// ## Semantics
///
/// * The **switch** (`is_enabled` / `burn_after_ms`) is **room-level** (D17):
///   the newest settings row of any member applies to the whole room, so every
///   member observes the same state.
/// * The **timers** (`burn_after_read_pending`) stay per reader: each reader's
///   copy disappears independently, and only that reader can mark/cancel it.
///
/// This service is a **per-reader time registry**, not a deleter. `burn_after_ms`
/// is a client-side preference: the server records when a given reader's copy
/// should disappear, and the reader's own client does the local deletion. The
/// server never redacts the event, because a room event has exactly one copy
/// shared by every member — redacting it would delete the message for *all*
/// members the moment *one* member reads it.
///
/// Server-side physical deletion remains the job of the retention service
/// (`m.room.retention`), which is a room-wide policy and therefore not an
/// escalation.
pub struct BurnAfterReadService {
    storage: Arc<dyn BurnAfterReadStoreApi>,
    processor_state: Arc<RwLock<BurnProcessorState>>,
}

impl BurnAfterReadService {
    /// See [`new`].
    pub fn new(storage: Arc<dyn BurnAfterReadStoreApi>) -> Self {
        Self { storage, processor_state: Arc::new(RwLock::new(BurnProcessorState { is_running: false })) }
    }
}

#[cfg(test)]
mod tests;
