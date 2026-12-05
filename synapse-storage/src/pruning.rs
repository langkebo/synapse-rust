//! Background pruning helpers for long-running database stability.
//!
//! Several tables in the homeserver schema are append-only or accumulate
//! stale rows over time. Without periodic pruning they grow indefinitely,
//! causing disk bloat on long-running instances. The functions in this
//! module perform batched `DELETE` operations against those tables and are
//! intended to be invoked by a scheduled background task (see
//! `src/server.rs`).
//!
//! Every job deletes in [`PRUNE_BATCH_SIZE`]-sized batches (PERF-06) so a large
//! backlog is drained as a series of short transactions instead of one
//! long-running statement that holds locks and floods WAL/replication.

use sqlx::PgPool;
use synapse_common::current_timestamp_millis;

/// Default retention period for device list change history (30 days).
///
/// Older entries in `device_lists_changes` are pruned to prevent the
/// append-only device list change tracking table from growing without
/// bound.
pub const DEVICE_LIST_CHANGES_RETENTION_DAYS: i64 = 30;

/// Retention period for the device list sync stream (30 days).
///
/// `device_lists_stream` is the append-only stream that clients read
/// during `/sync` to get incremental device list updates. Entries older
/// than this are pruned; clients that have not synced within this window
/// will receive a full device list resync instead of a delta.
pub const DEVICE_LIST_STREAM_RETENTION_DAYS: i64 = 30;

/// Retention period for one-time keys (7 days). Keys that have been used
/// or are older than this are pruned.
pub const ONE_TIME_KEYS_RETENTION_DAYS: i64 = 7;

/// Retention period for the worker event bus (7 days).
///
/// `worker_events` is the append-only replication stream a worker polls to
/// catch up on room events (`GET .../worker/events`, fed by
/// `WorkerStoreApi::get_events_since`). It is only written when the deployment
/// runs in worker mode (`worker.enabled`), and every room event becomes one row,
/// so without pruning it grows without bound. 7 days matches
/// [`FEDERATION_QUEUE_RETENTION_DAYS`]: long enough for a worker that has been
/// offline for a while, short enough to stay bounded.
pub const WORKER_EVENTS_RETENTION_DAYS: i64 = 7;

/// Presence records whose `last_active_ts` is older than this threshold
/// are considered stale and pruned.
///
/// There is no explicit `presence_timeout` configuration option in the
/// homeserver config, so a conservative default is used. Records for users
/// who have not been seen for this long are removed; their presence will
/// be recomputed if they return.
pub const PRESENCE_PRUNE_TIMEOUT_MS: i64 = 7 * 24 * 60 * 60 * 1000; // 7 days

/// Retention period for to-device transaction dedup records (24 hours).
///
/// Matches `TRANSACTION_MAX_AGE_MS` in the to-device service. Entries
/// older than this are no longer useful for dedup and are pruned.
pub const TO_DEVICE_TRANSACTIONS_RETENTION_MS: i64 = 24 * 60 * 60 * 1000; // 24 hours

/// Retention period for federation queue entries (7 days).
///
/// Sent or permanently failed transactions older than this are pruned.
/// Active/retry entries are never pruned.
pub const FEDERATION_QUEUE_RETENTION_DAYS: i64 = 7;

/// Retention period for the quarantined-media change stream (30 days).
///
/// `quarantined_media_changes` is append-only: every quarantine/unquarantine
/// writes a row and nothing ever deleted one, so on a long-running instance the
/// table grew without bound (S-4). Rows older than this are pruned.
///
/// 30 days matches [`DEVICE_LIST_CHANGES_RETENTION_DAYS`] — both are
/// `stream_id`-ordered change logs read by position.
///
/// Consequence worth stating plainly: the admin history endpoint
/// `GET /_synapse/admin/v1/media/quarantine_changes?from=N`
/// cannot replay a position that has fallen behind this window. That is
/// detectable rather than silent — the lowest returned `stream_id` simply
/// starts above the requested `from` — and is the same trade-off already
/// accepted for the device-list stream. Retention is deliberately generous
/// because the write rate is bound by *admin actions*, not by traffic.
pub const QUARANTINED_MEDIA_CHANGES_RETENTION_DAYS: i64 = 30;

/// Retention period for the user-facing notification store (`notifications`, 30 days).
///
/// D-68: the table had **no retention at all** — nothing ever deleted a row, so once
/// a writer was wired in it would have grown without bound (the shape D-33 exposed
/// for `push_notification_log`). 30 days matches
/// [`DEVICE_LIST_CHANGES_RETENTION_DAYS`] / [`QUARANTINED_MEDIA_CHANGES_RETENTION_DAYS`].
///
/// Consequence worth stating plainly: `/notifications` and
/// `/rooms/{room_id}/notifications` cannot return entries older than this window.
/// That is the intended bound for a best-effort inbox — the authoritative unread
/// counts in `/sync` are computed from `events` + `read_markers`, not from here.
pub const NOTIFICATIONS_RETENTION_DAYS: i64 = 30;

/// Retention period for queued to-device messages (`to_device_messages`, 30 days).
///
/// PERF-01: `to_device_messages` is a per-device **delivery queue** — a row is
/// removed the moment the recipient device collects it (`claim_messages` issues
/// `DELETE … RETURNING`, and `delete_messages_up_to` drops the acknowledged
/// prefix). So a row that survives this window is one the device never came back
/// for. Before PERF-01 the table had no time-based retention for ordinary
/// devices at all: the only `DELETE` statements were the collect path and the
/// dehydrated-device purge, so an abandoned device leaked its queue forever.
///
/// Consequence worth stating plainly: a device that stays away longer than this
/// window loses the to-device messages queued for it. That is the same bargain
/// already accepted for [`DEVICE_LIST_STREAM_RETENTION_DAYS`] (a client that
/// returns later resyncs instead of receiving a delta), and 30 days matches
/// [`DEVICE_LIST_CHANGES_RETENTION_DAYS`].
///
/// Not indexed on `created_ts`, deliberately: `idx_to_device_ordered` serves the
/// collect path (`recipient_user_id, recipient_device_id, stream_id`), and a
/// queue that is being drained normally holds only a handful of rows per device,
/// so the prune's sequential predicate runs against a small table on a daily
/// schedule. Revisit only with evidence of an actual backlog.
pub const TO_DEVICE_MESSAGES_RETENTION_DAYS: i64 = 30;

/// Rows removed per statement by every `prune_*` job (PERF-06).
///
/// The prune jobs used to issue a single unbounded `DELETE`, so a backlog that
/// had built up for months was removed in one transaction: one long-lived lock
/// on the table, one oversized WAL flush, and a matching replication spike. The
/// same work is now done as a sequence of short transactions of at most this
/// many rows, which keeps each lock and WAL record bounded while still draining
/// the backlog in a single run.
pub const PRUNE_BATCH_SIZE: u64 = 1000;

/// Delete rows in batches until fewer than `batch_size` rows come back.
///
/// `delete_batch` receives the batch size, deletes at most that many rows and
/// returns how many it actually removed. A short batch means the predicate no
/// longer matches anything, so there is no point issuing another statement.
///
/// The return value is the **total** across batches: callers log it as the
/// number of pruned rows, so it must not collapse to "rows in the last batch".
pub(crate) async fn prune_in_batches<F, Fut>(batch_size: u64, mut delete_batch: F) -> Result<u64, sqlx::Error>
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = Result<u64, sqlx::Error>>,
{
    let mut total: u64 = 0;

    loop {
        let deleted = delete_batch(batch_size).await?;
        total += deleted;

        if deleted < batch_size {
            return Ok(total);
        }
    }
}

/// Prune old device list change entries.
///
/// Deletes rows from `device_lists_changes` whose `created_ts` is older
/// than `retention_days` days. Returns the number of rows deleted.
pub async fn prune_old_device_list_changes(pool: &PgPool, retention_days: i64) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - (retention_days * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM device_lists_changes WHERE ctid IN (SELECT ctid FROM device_lists_changes WHERE created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune old rows from the `notifications` store (D-68).
///
/// Deletes rows whose `ts` is older than [`NOTIFICATIONS_RETENTION_DAYS`], regardless
/// of `is_read`: retention has to bound the table, and a 30-day-old unread entry is
/// beyond the window the client is expected to catch up on. `ts` is the same column
/// `record_notification` writes, so — unlike D-33's `sent_at` — the predicate cannot
/// degenerate into a silent no-op.
///
/// Returns the number of rows deleted.
pub async fn prune_old_notifications(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - (NOTIFICATIONS_RETENTION_DAYS * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM notifications WHERE ctid IN (SELECT ctid FROM notifications WHERE ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune old entries from the device list sync stream.
///
/// Deletes rows from `device_lists_stream` whose `created_ts` is older
/// than [`DEVICE_LIST_STREAM_RETENTION_DAYS`]. This is the append-only
/// stream that clients read during `/sync`; entries older than the
/// retention window are no longer needed for incremental sync.
///
/// Returns the number of rows deleted.
pub async fn prune_old_device_lists_stream(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - (DEVICE_LIST_STREAM_RETENTION_DAYS * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM device_lists_stream WHERE ctid IN (SELECT ctid FROM device_lists_stream WHERE created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune old worker bus events.
///
/// Deletes rows from `worker_events` whose `created_ts` is older than
/// [`WORKER_EVENTS_RETENTION_DAYS`]. The bus exists so workers can catch up on
/// events they have not processed yet; once an entry is older than the retention
/// window it is no longer a plausible catch-up target, and keeping it would make
/// the table unbounded (one row per room event in worker deployments).
///
/// Returns the number of rows deleted.
pub async fn prune_old_worker_events(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - (WORKER_EVENTS_RETENTION_DAYS * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM worker_events WHERE ctid IN (SELECT ctid FROM worker_events WHERE created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune expired presence records.
///
/// Deletes rows from `presence` where `last_active_ts` is older than
/// [`PRESENCE_PRUNE_TIMEOUT_MS`]. Returns the number of rows deleted.
pub async fn prune_expired_presence(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - PRESENCE_PRUNE_TIMEOUT_MS;

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM presence WHERE ctid IN (SELECT ctid FROM presence WHERE last_active_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune expired or used one-time keys.
///
/// Deletes rows from `one_time_keys` that have been used (`is_used = true`)
/// or are older than [`ONE_TIME_KEYS_RETENTION_DAYS`] days. Returns the
/// number of rows deleted.
pub async fn prune_expired_one_time_keys(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - (ONE_TIME_KEYS_RETENTION_DAYS * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM one_time_keys WHERE ctid IN (SELECT ctid FROM one_time_keys WHERE is_used = true OR created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune old to-device transaction dedup records.
///
/// Deletes rows from `to_device_transactions` older than
/// [`TO_DEVICE_TRANSACTIONS_RETENTION_MS`]. These records are only used
/// for short-term dedup (24h) and accumulate without bound if not pruned.
///
/// Returns the number of rows deleted.
pub async fn prune_old_to_device_transactions(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - TO_DEVICE_TRANSACTIONS_RETENTION_MS;

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM to_device_transactions WHERE ctid IN (SELECT ctid FROM to_device_transactions WHERE created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune queued to-device messages that were never collected.
///
/// Deletes rows from `to_device_messages` whose `created_ts` is older than
/// `retention_days` days. This is the only time-based retention on the table:
/// the other deletes are the collect path itself (`claim_messages` /
/// `delete_messages_up_to`), so what is left here is exactly the queue of a
/// device that never came back. See
/// [`TO_DEVICE_MESSAGES_RETENTION_DAYS`] for the accepted consequence.
///
/// `retention_days == 0` means "disabled" and must be handled **before**
/// computing the cutoff: a zero-day window would otherwise make every queued
/// message older than "now" — i.e. the whole table — eligible.
///
/// 编译期校验形式（R2：字面量实参一律走 `query!` 宏，`.sqlx` 离线缓存随源码提交）。
///
/// Returns the number of rows deleted.
pub async fn prune_old_to_device_messages(pool: &PgPool, retention_days: i64) -> Result<u64, sqlx::Error> {
    if retention_days == 0 {
        return Ok(0);
    }

    let cutoff = current_timestamp_millis() - (retention_days * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM to_device_messages WHERE ctid IN (SELECT ctid FROM to_device_messages WHERE created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune expired token blacklist entries.
///
/// Deletes rows from `token_blacklist` where `expires_at` is non-null and
/// has passed. Entries without an expiry are retained (they represent
/// permanent revocations).
///
/// Returns the number of rows deleted.
pub async fn prune_expired_token_blacklist(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let now = current_timestamp_millis();

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM token_blacklist WHERE ctid IN (SELECT ctid FROM token_blacklist WHERE expires_at IS NOT NULL AND expires_at > 0 AND expires_at < $1 LIMIT $2)",
            now,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune old federation queue entries.
///
/// Deletes rows from `federation_queue` that are in terminal states
/// (`sent` or `failed`) and older than [`FEDERATION_QUEUE_RETENTION_DAYS`].
/// Active/retry entries are never pruned to avoid losing pending deliveries.
///
/// Returns the number of rows deleted.
pub async fn prune_old_federation_queue(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - (FEDERATION_QUEUE_RETENTION_DAYS * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM federation_queue WHERE ctid IN (SELECT ctid FROM federation_queue WHERE status IN ('sent', 'failed') AND created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune old entries from the quarantined-media change stream.
///
/// Deletes rows from `quarantined_media_changes` whose `created_ts` is older
/// than [`QUARANTINED_MEDIA_CHANGES_RETENTION_DAYS`]. Without this the table is
/// pure append-only and grows for the life of the deployment.
///
/// Not indexed on `created_ts`, deliberately: the existing
/// `idx_quarantined_media_changes_stream` serves the by-position read path, and
/// this table's growth rate is bound by admin quarantine actions rather than by
/// request traffic, so a sequential predicate over a small table is cheaper
/// than maintaining another index on the write path. Revisit only with
/// evidence.
///
/// Returns the number of rows deleted.
pub async fn prune_old_quarantined_media_changes(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - (QUARANTINED_MEDIA_CHANGES_RETENTION_DAYS * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM quarantined_media_changes WHERE ctid IN (SELECT ctid FROM quarantined_media_changes WHERE created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Retention period for the receipt stream (`event_receipts_stream`, 30 days).
///
/// STO-08: every read receipt writes one row and the only delete path was
/// "remove one user's rows in one room", so the table grew without bound. The
/// stream is read by incremental `/sync` from a position; a client that has been
/// away longer than this window loses receipt deltas and re-reads current state
/// instead — the same accepted bargain as [`DEVICE_LIST_STREAM_RETENTION_DAYS`].
pub const EVENT_RECEIPTS_STREAM_RETENTION_DAYS: i64 = 30;

/// Retention period for module execution logs (`module_execution_logs`, 30 days).
///
/// STO-08: one row per module invocation and no delete path at all. 30 days is
/// long enough for incident follow-up while keeping the table bounded.
pub const MODULE_EXECUTION_LOGS_RETENTION_DAYS: i64 = 30;

/// Retention period for spam-check results (`spam_check_results`, 30 days).
///
/// STO-08: one row per checked event and no delete path at all. 30 days matches
/// [`MODULE_EXECUTION_LOGS_RETENTION_DAYS`]; results older than this have no
/// operational use.
pub const SPAM_CHECK_RESULTS_RETENTION_DAYS: i64 = 30;

/// Prune old rows from the receipt stream (STO-08).
///
/// Returns the number of rows deleted.
pub async fn prune_old_event_receipts_stream(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - (EVENT_RECEIPTS_STREAM_RETENTION_DAYS * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM event_receipts_stream WHERE ctid IN (SELECT ctid FROM event_receipts_stream WHERE created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune old rows from `module_execution_logs` (STO-08).
///
/// Returns the number of rows deleted.
pub async fn prune_old_module_execution_logs(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - (MODULE_EXECUTION_LOGS_RETENTION_DAYS * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM module_execution_logs WHERE ctid IN (SELECT ctid FROM module_execution_logs WHERE created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

/// Prune old rows from `spam_check_results` (STO-08).
///
/// Returns the number of rows deleted.
pub async fn prune_old_spam_check_results(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let cutoff = current_timestamp_millis() - (SPAM_CHECK_RESULTS_RETENTION_DAYS * 86400 * 1000);

    prune_in_batches(PRUNE_BATCH_SIZE, |batch| async move {
        let result = sqlx::query!(
            "DELETE FROM spam_check_results WHERE ctid IN (SELECT ctid FROM spam_check_results WHERE created_ts < $1 LIMIT $2)",
            cutoff,
            batch as i64
        )
        .execute(pool)
        .await?;

        Ok(result.rows_affected())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_retention_constants_are_sensible() {
        // Device list changes: 30 days
        assert_eq!(DEVICE_LIST_CHANGES_RETENTION_DAYS, 30);
        // Device list stream: 30 days (matches changes retention)
        assert_eq!(DEVICE_LIST_STREAM_RETENTION_DAYS, 30);
        // One-time keys: 7 days
        assert_eq!(ONE_TIME_KEYS_RETENTION_DAYS, 7);
        // Presence: 7 days in milliseconds
        assert_eq!(PRESENCE_PRUNE_TIMEOUT_MS, 7 * 24 * 60 * 60 * 1000);
        // To-device transactions: 24 hours in milliseconds
        assert_eq!(TO_DEVICE_TRANSACTIONS_RETENTION_MS, 24 * 60 * 60 * 1000);
        // Federation queue: 7 days
        assert_eq!(FEDERATION_QUEUE_RETENTION_DAYS, 7);
        // Quarantined media changes: 30 days (admin-action-bound write rate)
        assert_eq!(QUARANTINED_MEDIA_CHANGES_RETENTION_DAYS, 30);
        // To-device messages: 30 days (PERF-01; matches the device list windows)
        assert_eq!(TO_DEVICE_MESSAGES_RETENTION_DAYS, 30);
    }

    #[test]
    fn test_quarantine_retention_matches_device_list_window() {
        // Both tables are `stream_id`-ordered change logs read by position, and
        // both back an incremental "changes since N" endpoint. Keeping the
        // windows equal means an operator reason about them uniformly; if one
        // is shortened the other should be revisited at the same time.
        assert_eq!(QUARANTINED_MEDIA_CHANGES_RETENTION_DAYS, DEVICE_LIST_CHANGES_RETENTION_DAYS);
    }

    #[test]
    fn test_device_list_stream_retention_matches_changes() {
        // The stream and changes tables serve the same sync window, so their
        // retention periods must match. If they drift, clients syncing after
        // a long absence could see dangling stream_ids that reference pruned
        // change records.
        assert_eq!(DEVICE_LIST_STREAM_RETENTION_DAYS, DEVICE_LIST_CHANGES_RETENTION_DAYS);
    }

    #[tokio::test]
    async fn prune_batches_never_ask_for_more_than_the_batch_size() {
        // PERF-06: the prune jobs used to issue one unbounded `DELETE`, so a
        // backlog built up over months was removed in a single transaction —
        // one long lock, one huge WAL flush, and a replication spike. Deleting
        // in bounded batches turns that into a series of short transactions.
        //
        // The contract this test pins: every request asks for at most
        // `batch_size` rows, the loop keeps going until a short batch comes
        // back, and the return value is the *total* deleted (callers log it).
        let remaining = std::rc::Rc::new(std::cell::Cell::new(1200u64));
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));

        let (remaining_for_closure, asked_for_closure) = (remaining.clone(), asked.clone());
        let total = prune_in_batches(500, move |limit| {
            asked_for_closure.borrow_mut().push(limit);
            let deleted = remaining_for_closure.get().min(limit);
            remaining_for_closure.set(remaining_for_closure.get() - deleted);
            async move { Ok::<u64, sqlx::Error>(deleted) }
        })
        .await
        .expect("the fake deletes never fail");

        assert_eq!(total, 1200, "the return value must stay the total, not the last batch");
        assert_eq!(*asked.borrow(), vec![500, 500, 500], "no batch may exceed the batch size");
    }

    #[tokio::test]
    async fn prune_batches_stop_on_an_empty_backlog() {
        let calls = std::rc::Rc::new(std::cell::Cell::new(0u64));
        let calls_for_closure = calls.clone();

        let total = prune_in_batches(500, move |_limit| {
            calls_for_closure.set(calls_for_closure.get() + 1);
            async { Ok::<u64, sqlx::Error>(0) }
        })
        .await
        .expect("the fake delete never fails");

        assert_eq!(total, 0);
        assert_eq!(calls.get(), 1, "an empty table must cost exactly one statement");
    }

    #[test]
    fn test_to_device_retention_matches_service_constant() {
        // The pruning retention must match the dedup window used by the
        // to-device service (TRANSACTION_MAX_AGE_MS = 24h). If these drift,
        // dedup records could be pruned before they expire, causing
        // duplicate message delivery.
        let service_max_age_ms: i64 = 24 * 60 * 60 * 1000;
        assert_eq!(TO_DEVICE_TRANSACTIONS_RETENTION_MS, service_max_age_ms);
    }
}

// ============================================================================
// Database-behaviour tests for the `prune_*` DELETE functions.
//
// These are the coverage gap flagged in docs/audit/AUDIT_SUMMARY_2026-09-12.md:
// the module previously only asserted retention *constants* were consistent,
// but never exercised the actual `DELETE ... WHERE ts < cutoff` behaviour that
// runs on a background schedule. A silent regression (wrong column, inverted
// comparison, over-broad WHERE) would have shipped undetected.
//
// Each test uses an isolated, empty schema (matching oidc_session_storage.rs
// convention) and creates a minimal projection of the target table holding only
// the columns the corresponding DELETE references — so we are not coupled to the
// full v11 migration graph and there are no FK→users dependencies to seed.
//
// Run: cargo test -p synapse-storage --features test-utils pruning::db_tests
// ============================================================================
#[cfg(test)]
mod db_tests {
    use super::*;
    use sqlx::Row;
    use std::sync::Arc;

    /// Return an isolated empty-schema pool, or `None` (test self-skips with a
    /// warning) when the test database is unreachable — mirrors the existing
    /// DB-test convention so CI without a DB does not hard-fail.
    async fn test_pool() -> Option<Arc<PgPool>> {
        match crate::test_utils::prepare_empty_isolated_test_pool().await {
            Ok(guard) => Some(guard.pool()),
            Err(error) => {
                tracing::warn!("Skipping pruning DB test (no test DB): {error}");
                None
            }
        }
    }

    async fn count(pool: &Arc<PgPool>, table: &str) -> i64 {
        sqlx::query(&format!("SELECT COUNT(*) AS c FROM {table}"))
            .fetch_one(&**pool)
            .await
            .map(|r| r.get::<i64, _>("c"))
            .unwrap_or(-1)
    }

    /// D-68 的新覆盖锚定**真 baseline schema**（R9）：`notifications` 是真表，
    /// 自建简化表会与迁移漂移（D-31/D-47 的教训）。
    async fn baseline_pool() -> Option<(crate::test_isolation::IsolatedTestPool, Arc<PgPool>)> {
        match crate::test_isolation::isolated_test_pool().await {
            Ok(guard) => {
                let pool = guard.pool();
                Some((guard, pool))
            }
            Err(error) => {
                tracing::warn!("Skipping notifications pruning DB test (no test DB): {error}");
                None
            }
        }
    }

    /// device_lists_changes: only created_ts drives pruning.
    async fn seed_changes(pool: &Arc<PgPool>, ts: i64, n: i64) {
        sqlx::query("CREATE TABLE device_lists_changes (id SERIAL PRIMARY KEY, user_id TEXT NOT NULL, created_ts BIGINT NOT NULL)")
            .execute(&**pool).await.expect("create device_lists_changes");
        for i in 0..n {
            sqlx::query("INSERT INTO device_lists_changes (user_id, created_ts) VALUES ($1, $2)")
                .bind(format!("@u{i}:localhost"))
                .bind(ts)
                .execute(&**pool)
                .await
                .expect("seed changes");
        }
    }

    #[tokio::test]
    async fn prune_device_list_changes_respects_retention_window() {
        let Some(pool) = test_pool().await else { return };
        let now = current_timestamp_millis();
        let day_ms = 86_400_000;
        // 3 rows older than the 30-day window, 2 rows inside it.
        seed_changes(&pool, now - 40 * day_ms, 3).await;
        let cutoff_inside = now - 10 * day_ms;
        for i in 0..2 {
            sqlx::query("INSERT INTO device_lists_changes (user_id, created_ts) VALUES ($1, $2)")
                .bind(format!("@recent{i}:localhost"))
                .bind(cutoff_inside)
                .execute(&*pool)
                .await
                .unwrap();
        }

        let deleted = prune_old_device_list_changes(&pool, DEVICE_LIST_CHANGES_RETENTION_DAYS).await.unwrap();
        assert_eq!(deleted, 3, "only pre-cutoff rows deleted");
        assert_eq!(count(&pool, "device_lists_changes").await, 2);
    }

    /// PERF-06: a backlog larger than one batch is drained across batches, and
    /// the returned count is the total across them rather than the last batch.
    #[tokio::test]
    async fn prune_drains_a_backlog_larger_than_one_batch() {
        let Some(pool) = test_pool().await else { return };
        let day_ms = 86_400_000;
        let old_ts = current_timestamp_millis() - 40 * day_ms;
        let backlog = PRUNE_BATCH_SIZE + 1;
        // Reuses the existing seeding helper (and its allowlisted projection of
        // `device_lists_changes`) rather than building a second schema.
        seed_changes(&pool, old_ts, backlog as i64).await;

        let deleted = prune_old_device_list_changes(&pool, DEVICE_LIST_CHANGES_RETENTION_DAYS).await.unwrap();

        assert_eq!(deleted, backlog, "the loop must finish the backlog, not stop after one batch");
        assert_eq!(count(&pool, "device_lists_changes").await, 0);
    }

    /// device_lists_stream: same 30-day window, created_ts only.
    #[tokio::test]
    async fn prune_device_lists_stream_deletes_only_old() {
        let Some(pool) = test_pool().await else { return };
        sqlx::query("CREATE TABLE device_lists_stream (stream_id BIGSERIAL PRIMARY KEY, user_id TEXT NOT NULL, created_ts BIGINT NOT NULL)")
            .execute(&*pool).await.unwrap();
        let day_ms = 86_400_000;
        let now = current_timestamp_millis();
        sqlx::query("INSERT INTO device_lists_stream (user_id, created_ts) SELECT $1, $2 FROM generate_series(1,5)")
            .bind("@old:localhost")
            .bind(now - 31 * day_ms)
            .execute(&*pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO device_lists_stream (user_id, created_ts) SELECT $1, $2 FROM generate_series(1,4)")
            .bind("@new:localhost")
            .bind(now - 5 * day_ms)
            .execute(&*pool)
            .await
            .unwrap();

        let deleted = prune_old_device_lists_stream(&pool).await.unwrap();
        assert_eq!(deleted, 5);
        assert_eq!(count(&pool, "device_lists_stream").await, 4);
    }

    /// presence: stale last_active_ts pruned; recent kept.
    #[tokio::test]
    async fn prune_presence_removes_stale() {
        let Some(pool) = test_pool().await else { return };
        sqlx::query("CREATE TABLE presence (user_id TEXT PRIMARY KEY, last_active_ts BIGINT)")
            .execute(&*pool)
            .await
            .unwrap();
        let day_ms = 86_400_000;
        let now = current_timestamp_millis();
        sqlx::query(
            "INSERT INTO presence (user_id, last_active_ts) VALUES ('stale1', $1), ('stale2', $1), ('fresh', $2)",
        )
        .bind(now - 8 * day_ms)
        .bind(now - day_ms)
        .execute(&*pool)
        .await
        .unwrap();

        let deleted = prune_expired_presence(&pool).await.unwrap();
        assert_eq!(deleted, 2);
        assert_eq!(count(&pool, "presence").await, 1);
    }

    /// one_time_keys: pruned when is_used OR older than window (either arm).
    #[tokio::test]
    async fn prune_one_time_keys_used_or_old() {
        let Some(pool) = test_pool().await else { return };
        sqlx::query("CREATE TABLE one_time_keys (id SERIAL PRIMARY KEY, user_id TEXT, device_id TEXT, algorithm TEXT, key_id TEXT, key_data TEXT, is_used BOOLEAN, created_ts BIGINT)")
            .execute(&*pool).await.unwrap();
        let day_ms = 86_400_000;
        let now = current_timestamp_millis();
        let old = now - 8 * day_ms;
        let fresh = now - day_ms;
        // used+fresh (prune), unused+old (prune), unused+fresh (keep).
        sqlx::query("INSERT INTO one_time_keys (user_id, device_id, algorithm, key_id, key_data, is_used, created_ts) VALUES ('u','d','a','k1','x',TRUE,$1), ('u','d','a','k2','x',FALSE,$2), ('u','d','a','k3','x',FALSE,$3)")
            .bind(fresh).bind(old).bind(fresh).execute(&*pool).await.unwrap();

        let deleted = prune_expired_one_time_keys(&pool).await.unwrap();
        assert_eq!(deleted, 2, "used OR old both trigger deletion");
        assert_eq!(count(&pool, "one_time_keys").await, 1);
    }

    /// to_device_transactions: 24h window, created_ts only.
    #[tokio::test]
    async fn prune_to_device_transactions_old_only() {
        let Some(pool) = test_pool().await else { return };
        sqlx::query("CREATE TABLE to_device_transactions (id BIGSERIAL PRIMARY KEY, transaction_id TEXT, message_id TEXT, sender_user_id TEXT, sender_device_id TEXT, created_ts BIGINT)")
            .execute(&*pool).await.unwrap();
        let hr = 3_600_000;
        let now = current_timestamp_millis();
        sqlx::query("INSERT INTO to_device_transactions (sender_user_id, sender_device_id, created_ts) VALUES ('u','d',$1),('u','d',$1),('u','d',$2)")
            .bind(now - 25 * hr).bind(now - hr).execute(&*pool).await.unwrap();

        let deleted = prune_old_to_device_transactions(&pool).await.unwrap();
        assert_eq!(deleted, 2, ">24h rows pruned");
        assert_eq!(count(&pool, "to_device_transactions").await, 1);
    }

    /// token_blacklist: permanent revocations (expires_at IS NULL) are kept.
    #[tokio::test]
    async fn prune_token_blacklist_keeps_permanent() {
        let Some(pool) = test_pool().await else { return };
        sqlx::query("CREATE TABLE token_blacklist (token TEXT, expires_at BIGINT)").execute(&*pool).await.unwrap();
        let now = current_timestamp_millis();
        // expired (prune), permanent NULL (keep), zero-sentinel (keep), future (keep).
        sqlx::query("INSERT INTO token_blacklist (token, expires_at) VALUES ('expired', $1), ('perm', NULL), ('zero', 0), ('future', $2)")
            .bind(now - 1000).bind(now + 100_000).execute(&*pool).await.unwrap();

        let deleted = prune_expired_token_blacklist(&pool).await.unwrap();
        assert_eq!(deleted, 1, "only past-expiry token pruned");
        assert_eq!(count(&pool, "token_blacklist").await, 3);
    }

    /// federation_queue: terminal states (sent/failed) pruned; pending kept.
    #[tokio::test]
    async fn prune_federation_queue_terminal_only() {
        let Some(pool) = test_pool().await else { return };
        sqlx::query("CREATE TABLE federation_queue (id BIGSERIAL PRIMARY KEY, destination TEXT, status TEXT, created_ts BIGINT)")
            .execute(&*pool).await.unwrap();
        let day_ms = 86_400_000;
        let now = current_timestamp_millis();
        let old = now - 10 * day_ms;
        // sent+old & failed+old (prune), pending+old (keep, active delivery), sent+recent (keep).
        sqlx::query("INSERT INTO federation_queue (destination, status, created_ts) VALUES ('hs','sent',$1),('hs','failed',$1),('hs','pending',$1),('hs','sent',$2)")
            .bind(old).bind(now).execute(&*pool).await.unwrap();

        let deleted = prune_old_federation_queue(&pool).await.unwrap();
        assert_eq!(deleted, 2, "only terminal+old pruned; pending deliveries preserved");
        assert_eq!(count(&pool, "federation_queue").await, 2);
    }

    /// quarantined_media_changes: 30-day window on created_ts.
    ///
    /// `stream_id` is seeded explicitly (rather than as BIGSERIAL) so the test
    /// also pins the property the retention window depends on: retention is
    /// decided by `created_ts` alone, and no row is dropped merely for having a
    /// low `stream_id`. If the DELETE ever narrows to `stream_id < …` to reuse
    /// the existing index, this test keeps the semantics honest.
    #[tokio::test]
    async fn prune_quarantined_media_changes_respects_retention_window() {
        let Some(pool) = test_pool().await else { return };
        sqlx::query(
            "CREATE TABLE quarantined_media_changes (
                 stream_id BIGSERIAL PRIMARY KEY,
                 media_id TEXT NOT NULL,
                 server_name TEXT NOT NULL,
                 change_type TEXT NOT NULL,
                 changed_by TEXT NOT NULL,
                 created_ts BIGINT NOT NULL
             )",
        )
        .execute(&*pool)
        .await
        .expect("create quarantined_media_changes");

        let day_ms = 86_400_000;
        let now = current_timestamp_millis();
        // 3 rows outside the 30-day window, 2 inside it.
        sqlx::query("INSERT INTO quarantined_media_changes (media_id, server_name, change_type, changed_by, created_ts) SELECT 'old' || g, 'hs', 'quarantine', '@admin:hs', $1 FROM generate_series(1,3) g")
            .bind(now - 40 * day_ms)
            .execute(&*pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO quarantined_media_changes (media_id, server_name, change_type, changed_by, created_ts) SELECT 'new' || g, 'hs', 'unquarantine', '@admin:hs', $1 FROM generate_series(1,2) g")
            .bind(now - 10 * day_ms)
            .execute(&*pool)
            .await
            .unwrap();

        let deleted = prune_old_quarantined_media_changes(&pool).await.unwrap();
        assert_eq!(deleted, 3, "only pre-cutoff rows deleted");
        assert_eq!(count(&pool, "quarantined_media_changes").await, 2);

        // The surviving rows must be exactly the in-window ones, not merely the
        // same count — a DELETE that removed 3 recent rows and kept 2 old ones
        // would satisfy the count assertion above.
        let surviving_max_ts: i64 = sqlx::query_scalar("SELECT MAX(created_ts) FROM quarantined_media_changes")
            .fetch_one(&*pool)
            .await
            .unwrap();
        let surviving_min_ts: i64 = sqlx::query_scalar("SELECT MIN(created_ts) FROM quarantined_media_changes")
            .fetch_one(&*pool)
            .await
            .unwrap();
        assert_eq!(surviving_max_ts, now - 10 * day_ms);
        assert_eq!(surviving_min_ts, now - 10 * day_ms);
    }

    /// PERF-01: queued to-device messages of a device that never came back are
    /// dropped after the window; the queue of an active device is untouched, and
    /// `retention_days == 0` means "off" rather than "delete everything".
    #[tokio::test]
    async fn prune_to_device_messages_respects_window_and_the_zero_day_off_switch() {
        // 真 baseline schema（R9）：`to_device_messages` 在迁移里已存在，
        // 自建简化表会与迁移漂移（D-31/D-47）。
        let Some((_isolated, pool)) = baseline_pool().await else { return };

        let day_ms = 86_400_000;
        let now = current_timestamp_millis();
        // Two messages an idle device never collected (40 days old) plus one still
        // inside the window (1 day old).
        sqlx::query(
            "INSERT INTO to_device_messages (sender_user_id, sender_device_id, recipient_user_id, recipient_device_id, event_type, stream_id, created_ts) \
             SELECT '@sender:hs', 'S', '@idle:hs', 'D', 'm.room_key', g, $1 FROM generate_series(1,2) g \
             UNION ALL SELECT '@sender:hs', 'S', '@idle:hs', 'D', 'm.room_key', 3, $2",
        )
        .bind(now - 40 * day_ms)
        .bind(now - day_ms)
        .execute(&*pool)
        .await
        .unwrap();

        assert_eq!(prune_old_to_device_messages(&pool, 0).await.unwrap(), 0, "0 days disables retention");
        assert_eq!(
            count(&pool, "to_device_messages").await,
            3,
            "0 days must not be read as 'delete everything older than now'"
        );

        let deleted = prune_old_to_device_messages(&pool, TO_DEVICE_MESSAGES_RETENTION_DAYS).await.unwrap();
        assert_eq!(deleted, 2, "only messages the device never collected are dropped");
        assert_eq!(count(&pool, "to_device_messages").await, 1);

        // The survivor must be the recent row, not merely the same count: an
        // inverted comparison would delete 2 rows as well.
        let surviving_ts: i64 =
            sqlx::query_scalar("SELECT created_ts FROM to_device_messages").fetch_one(&*pool).await.unwrap();
        assert_eq!(surviving_ts, now - day_ms, "the in-window message must survive");
    }

    /// D-68：保留期只删过窗的行，窗口内的行必须原样保留 —— 并且存活断言走
    /// **生产读路径**（`PushStorage::get_notifications`），而不是另写一条 COUNT 查询：
    /// 这样"行还在但读不出来"（列名/可空性漂移）同样会被抓住。
    #[tokio::test]
    async fn prune_old_notifications_deletes_expired_and_keeps_recent() {
        let Some((_isolated, pool)) = baseline_pool().await else { return };
        let now = current_timestamp_millis();
        let day_ms = 86_400_000;

        let expired_user = format!("@notif_expired_{}:test.com", uuid::Uuid::new_v4());
        let recent_user = format!("@notif_recent_{}:test.com", uuid::Uuid::new_v4());
        // (user, event_id, ts)：1 条过窗 + 2 条窗口内。单条 INSERT 站点在循环里复用，
        // 测试夹具动态 SQL 的增量保持为 1（D-13/R9 允许测试夹具动态，但不应顺手放大）。
        let rows = [
            (&expired_user, "$notif_expired", now - (NOTIFICATIONS_RETENTION_DAYS + 10) * day_ms),
            (&recent_user, "$notif_recent0", now),
            (&recent_user, "$notif_recent1", now - day_ms),
        ];
        for (user_id, event_id, ts) in rows {
            sqlx::query(
                "INSERT INTO notifications (user_id, event_id, ts, notification_type, is_read, created_ts) \
                 VALUES ($1, $2, $3, 'message', FALSE, $3)",
            )
            .bind(user_id)
            .bind(event_id)
            .bind(ts)
            .execute(&*pool)
            .await
            .expect("seed notification");
        }

        let storage = crate::push::PushStorage::new(Arc::clone(&pool));
        assert_eq!(
            storage
                .get_notifications(&expired_user, &crate::push::NotificationPageQuery::first(10))
                .await
                .expect("read expired user")
                .len(),
            1,
            "the out-of-window row must exist before pruning"
        );

        let deleted = prune_old_notifications(&pool).await.expect("prune_old_notifications");
        assert_eq!(deleted, 1, "only the out-of-window row is deleted");
        assert!(
            storage
                .get_notifications(&expired_user, &crate::push::NotificationPageQuery::first(10))
                .await
                .expect("read expired user")
                .is_empty(),
            "the expired row must be gone"
        );
        assert_eq!(
            storage
                .get_notifications(&recent_user, &crate::push::NotificationPageQuery::first(10))
                .await
                .expect("read recent user")
                .len(),
            2,
            "in-window rows survive pruning and stay readable through the production reader"
        );
    }

    /// STO-08: the three append-only tables that previously had no delete path
    /// must drop only their out-of-window rows.
    #[tokio::test]
    async fn test_prune_sto08_append_only_tables() {
        let Some((_guard, pool)) = baseline_pool().await else {
            return;
        };
        let now = current_timestamp_millis();
        let expired = now - (EVENT_RECEIPTS_STREAM_RETENTION_DAYS + 1) * 86400 * 1000;
        let recent = now - 1_000;
        let suffix = uuid::Uuid::new_v4().simple().to_string();

        // event_receipts_stream
        for (event_id, ts) in [("$sto08_old:localhost", expired), ("$sto08_new:localhost", recent)] {
            sqlx::query(
                "INSERT INTO event_receipts_stream \
                 (room_id, event_id, user_id, receipt_type, ts, data, created_ts) \
                 VALUES ($1, $2, '@sto08:localhost', 'm.read', $3, '{}'::jsonb, $3)",
            )
            .bind(format!("!sto08_{suffix}:localhost"))
            .bind(event_id)
            .bind(ts)
            .execute(&*pool)
            .await
            .expect("seed receipt stream");
        }
        assert_eq!(prune_old_event_receipts_stream(&pool).await.expect("prune receipts"), 1);
        assert_eq!(count(&pool, "event_receipts_stream").await, 1, "fresh receipt must survive");

        // module_execution_logs
        for (event_id, ts) in [("$sto08_mod_old:localhost", expired), ("$sto08_mod_new:localhost", recent)] {
            sqlx::query(
                "INSERT INTO module_execution_logs (event_id, room_id, execution_time_ms, executed_ts, created_ts) \
                 VALUES ($1, $2, 1, $3, $3)",
            )
            .bind(event_id)
            .bind(format!("!sto08_mod_{suffix}:localhost"))
            .bind(ts)
            .execute(&*pool)
            .await
            .expect("seed module log");
        }
        assert_eq!(prune_old_module_execution_logs(&pool).await.expect("prune module logs"), 1);
        assert_eq!(count(&pool, "module_execution_logs").await, 1, "fresh module log must survive");

        // spam_check_results
        for (event_id, ts) in [("$sto08_spam_old:localhost", expired), ("$sto08_spam_new:localhost", recent)] {
            sqlx::query(
                "INSERT INTO spam_check_results \
                 (event_id, room_id, sender, event_type, result, checker_module, checked_ts, created_ts) \
                 VALUES ($1, $2, '@sto08:localhost', 'm.room.message', 'clean', 'test', $3, $3)",
            )
            .bind(event_id)
            .bind(format!("!sto08_spam_{suffix}:localhost"))
            .bind(ts)
            .execute(&*pool)
            .await
            .expect("seed spam result");
        }
        assert_eq!(prune_old_spam_check_results(&pool).await.expect("prune spam results"), 1);
        assert_eq!(count(&pool, "spam_check_results").await, 1, "fresh spam result must survive");
    }
}
