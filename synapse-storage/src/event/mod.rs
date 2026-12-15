/// The `basic` module.
pub(crate) mod basic;
/// The `batch` module.
pub mod batch;
/// The `cascade` module for MSC3912 cascade redaction.
pub(crate) mod cascade;
/// The `create` module.
pub(crate) mod create;
/// The `dag` module.
pub(crate) mod dag;
/// The `depth` module for v12+ depth calculation.
pub(crate) mod depth;
/// The `ephemeral` module.
pub(crate) mod ephemeral;
/// The `history_boundary` module.
pub(crate) mod history_boundary;
/// The `models` module.
pub(crate) mod models;
/// The `pagination` module.
pub(crate) mod pagination;
/// The `reader` module.
pub mod reader;
mod reader_forward;
/// The `redaction` module.
pub(crate) mod redaction;
/// The `search` module.
pub(crate) mod search;
/// MSC2228（IMP-01）自毁事件的调度表存储。
pub mod self_destruct;
/// The `signature` module.
pub(crate) mod signature;
/// The `state` module.
pub mod state;
mod state_since;
/// The `txn_dedup` module.
pub(crate) mod txn_dedup;
/// The `unread` module.
pub(crate) mod unread;
/// The `writer` module.
pub(crate) mod writer;

pub use history_boundary::MembershipBoundary;
pub use models::*;
pub use reader::EventReader;
pub use writer::EventWriter;

/// Canonical 15-column SELECT list for `RoomEvent` deserialization.
///
/// Used by `event/basic.rs` and `event/batch.rs` to avoid hand-rolling the same
/// column list across 15+ query methods. Mirrors the pattern already in use
/// for `StateEvent` via `STATE_EVENT_OUTER_COLS` / `STATE_EVENT_INNER_COLS`
/// in `event/state.rs`.
///
/// The `COALESCE(...)` expressions preserve backward-compatible null handling:
/// - `user_id` falls back to `sender` for legacy events
/// - `depth` / `origin_server_ts` / `not_before` default to 0
/// - `origin` normalizes empty/`undefined` strings to `'self'`
///
/// `reference_image` is deliberately absent: no INSERT ever populated it, so it
/// was dropped from the v12 baseline (`00000000_unified_schema_v12.sql`) and the
/// matching `RoomEvent` field removed. Keeping it in `RoomEvent` while omitting
/// it here would make every `query_as::<_, RoomEvent>` fail at runtime with
/// `ColumnNotFound`.
///
/// Ref: TDD落地执行清单 §8.2 ARC-1..5 (Problem #2 SQL Column Boilerplate)
///
/// `pub` (not `pub(crate)`) so the DB-backed pagination benchmark
/// (`benches/performance_pagination_benchmarks.rs`) can build its naive
/// `LIMIT/OFFSET` baseline from the *same* column list instead of duplicating
/// it — a second copy would drift and make the comparison meaningless.
pub const ROOM_EVENT_COLS: &str = "\
    event_id, room_id, COALESCE(user_id, sender) as user_id, event_type, content, state_key, \
    COALESCE(depth, 0) as depth, COALESCE(origin_server_ts, 0) as origin_server_ts, \
    COALESCE(processed_at, origin_server_ts, 0) as processed_at, COALESCE(not_before, 0) as not_before, \
    status, COALESCE(NULLIF(NULLIF(BTRIM(origin), ''), 'undefined'), 'self') as origin, \
    stream_ordering, redacts, unsigned";

/// Shared retention delete predicate used by both the retention service and
/// ARCH-04 archive deletion (single predicate source).
pub(crate) async fn delete_local_messages_before_with_pool(
    pool: &sqlx::PgPool,
    room_id: &str,
    cutoff_ts: i64,
) -> Result<i64, sqlx::Error> {
    let deleted = crate::pruning::prune_in_batches(crate::pruning::PRUNE_BATCH_SIZE, |batch| async move {
        // IMP-01（MSC2228）：拿到本批真正删掉的事件并把它们的自毁调度行标记为 vanished，
        // 否则调度行留在到期索引里、sweeper 每次都判"失败"一路退避（#20493）。
        let ids = sqlx::query_scalar!(
            r#"
            DELETE FROM events
            WHERE event_id IN (
                SELECT event_id FROM events
                WHERE room_id = $1
                AND origin_server_ts < $2
                AND event_type NOT IN ('m.room.create', 'm.room.power_levels', 'm.room.join_rules', 'm.room.history_visibility')
                AND state_key IS NULL
                LIMIT $3
            )
            RETURNING event_id
            "#,
            room_id,
            cutoff_ts,
            batch as i64,
        )
        .fetch_all(pool)
        .await?;

        crate::event::self_destruct::mark_vanished_for_events(pool, &ids, synapse_common::current_timestamp_millis()).await?;
        Ok(ids.len() as u64)
    })
    .await?;

    Ok(deleted as i64)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod db_tests;

// S1 撤回级联关系失效的 DB 往返测试。单独成文件以避开 db_tests.rs 的
// 文件尺寸棘轮上限（CQ-04）。
#[cfg(test)]
mod redaction_tests;

#[cfg(test)]
mod search_index_tests;

// `EventReader`/`EventWriter` 的 `&dyn` 转发层契约测试（审计 §7.5 ⑤）：
// 本 crate 的单测都走固有方法，转发层只有别的 crate 才用，所以单独钉一遍。
#[cfg(test)]
mod trait_object_dispatch_tests;
