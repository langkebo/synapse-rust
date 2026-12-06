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
mod db_tests;
