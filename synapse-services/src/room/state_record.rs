//! The room's **resolved-state record** — the write half of F-1's MSC4297 wiring.
//!
//! `state_groups` / `state_group_state` have been in the schema all along
//! (`migrations/00000000_unified_schema_v12.sql`), but no production code ever
//! wrote them (see `docs/audit/ROOM_V12_PLAN_STATUS_2026-09-27.md` §4.6), and the
//! current-state read path was a pure `origin_server_ts` last-write-wins
//! derivation. §4.9 landed the **read** side: `EventStorage::get_state_events` /
//! `get_state_event` prefer a room's newest state group when one exists. This
//! module is what creates and maintains it.
//!
//! It runs **after a state event is committed**, from the two places that persist
//! state events:
//!
//! * [`MessagingService::create_event_with_graph`](crate::room::messaging) — the
//!   seam shared by local sends, the inbound federation transaction, backfill and
//!   invites;
//! * the federated-join state batch (`MembershipService`), which writes its state
//!   events through the storage writer in one transaction and therefore does not
//!   pass through the first seam.
//!
//! Three outcomes:
//!
//! * the room now has **more than one forward extremity** (a fork): the branches'
//!   state sets are derived from the persisted DAG and resolved with state
//!   resolution **v2.1** — [`EventAuthChain::resolve_state_for_version_with_rules`]
//!   (MSC4297, room v12+; v1–v11 keep v2) — and the result is written as the
//!   room's current record;
//! * otherwise, if the room already has a record: the new event is folded into it
//!   (**copy-forward**), so a later write cannot leave the record stale (the read
//!   path treats the newest group as the whole current state);
//! * otherwise (no fork, no record): the room's first state write **seeds** the
//!   record from the state the event-log derivation currently returns (A4). Before
//!   this existed, a room that never forked never got a record at all, so the read
//!   path stayed on `DISTINCT ON … origin_server_ts DESC` forever — and that
//!   derivation can disagree with the DAG order, because `origin_server_ts` is the
//!   sender's clock and federated events may arrive with an older timestamp.
//!   Seeding is one full state read **per room**, never per write.
//!
//! Only **state** events pay for this — messages return before the first query, so
//! the hot message path is untouched.
//!
//! ## Deliberate simplifications (and where they would be revisited)
//!
//! * State-at-event is derived by walking `prev_events` per resolution instead of
//!   persisting a state group per event. The walk is bounded
//!   ([`MAX_RESOLUTION_EVENTS`]) and only runs while a room is forked, but a
//!   per-event state group (the `event_to_state_groups` table, today unused) is the
//!   scalable form.
//! * Maintenance is **best-effort**: it runs after the event is committed, so a
//!   failure cannot roll the event back. It degrades to the previous behaviour
//!   (the timestamp derivation) and logs, exactly like the signature/hash
//!   enrichment next to it.

use crate::common::error::{ApiError, ApiResult};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use synapse_common::current_timestamp_millis;
use synapse_federation::event_auth::{EventAuthChain, EventData};
use synapse_storage::event::{EventReader, RoomEvent};
use synapse_storage::room::RoomStoreApi;
use synapse_storage::state_groups::{StateGroupStateEntry, StateGroupStorage};

/// How many forward extremities a resolution will consider.
///
/// A fork wider than this is not resolved; the bound exists so a pathological DAG
/// cannot make the walk unbounded.
const EXTREMITY_LIMIT: i64 = 64;

/// Upper bound on the events loaded for one resolution (state sets plus their
/// transitive `auth_events`).
const MAX_RESOLUTION_EVENTS: usize = 4096;

/// M-5: how many resolution results the cache keeps. Exceeding it clears the map
/// (bounded memory; correctness never depends on a hit).
const RESOLUTION_CACHE_CAPACITY: usize = 64;

/// M-5: the resolution-result cache, **shared across walks** and therefore across
/// requests.
///
/// Cloning shares the same map (it is an `Arc`), so a [`MessagingService`] and a
/// [`MembershipService`] handed the same value reuse each other's resolutions. A
/// room that stays forked sees a fresh walk per state event; each walk otherwise
/// reruns the whole conflicted-set replay, and the fan-in inside it repeats across
/// those walks, so the shared cache turns repeats into hits.
///
/// [`MessagingService`]: crate::room::messaging::service::MessagingService
/// [`MembershipService`]: crate::room::membership::service::MembershipService
// Public (not `pub(crate)`) only because the `*ServiceConfig` fields that carry
// it are public and external crates construct those configs. Its methods stay
// crate-private; external callers only ever `Default::default()` it.
#[derive(Clone, Default)]
pub struct ResolutionCache {
    inner: Arc<Mutex<ResolutionCacheInner>>,
}

#[derive(Default)]
struct ResolutionCacheInner {
    entries: HashMap<ResolutionCacheKey, HashMap<String, Value>>,
    /// HIT/MISS counters — the tests assert on them, so "the cache exists but is
    /// never consulted" cannot pass as done.
    hits: u64,
    misses: u64,
}

impl ResolutionCache {
    /// See [`ResolutionCache`].
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The cached resolution for `key`, or `None` on a miss. Updates the counters.
    ///
    /// The lock is released before returning, so callers never hold it across the
    /// resolution work (which is not `await`-free only because of the loads
    /// preceding it, done before this point).
    fn get(&self, key: &ResolutionCacheKey) -> Option<HashMap<String, Value>> {
        // The cache is best-effort: a poisoned lock (a panic elsewhere while
        // holding it) must not take down resolution, so recover the guard.
        let mut inner = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // Clone out before touching the counters: the counters borrow `inner`
        // mutably, and the entry is immutably borrowed for the duration of the lookup.
        match inner.entries.get(key).cloned() {
            Some(resolved) => {
                inner.hits += 1;
                Some(resolved)
            }
            None => {
                inner.misses += 1;
                None
            }
        }
    }

    /// Store a resolution, clearing the map first when the bound is reached.
    fn put(&self, key: ResolutionCacheKey, resolved: HashMap<String, Value>) {
        let mut inner = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.entries.len() >= RESOLUTION_CACHE_CAPACITY {
            inner.entries.clear();
        }
        inner.entries.insert(key, resolved);
    }

    /// `(hits, misses)` — the tests read these to prove the cache is consulted.
    #[cfg(test)]
    fn counts(&self) -> (u64, u64) {
        let inner = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        (inner.hits, inner.misses)
    }
}

/// The collaborators the record maintenance needs.
///
/// Taken explicitly rather than stored on a service so both write seams can use
/// one implementation without either service having to own the others' handles.
pub(crate) struct StateRecord<'a> {
    pub(crate) event_reader: &'a dyn EventReader,
    pub(crate) room_storage: &'a dyn RoomStoreApi,
    pub(crate) state_groups: &'a StateGroupStorage,
    /// M-5: the process-shared resolution cache (see [`ResolutionCache`]).
    pub(crate) resolution_cache: &'a ResolutionCache,
}

/// BUS-06: per-room serialisation of record maintenance.
///
/// The acknowledged race is two concurrent "first state write" seeds: both miss
/// the record, both derive from the event log, and `create_state_group` keeps the
/// group with the largest id — so the later seed wins and may not contain the
/// other concurrent event. Serialising seeding (and copy-forward, which has the
/// same read-then-write shape) per room removes the interleaving inside one
/// process. Cross-process serialisation is provided separately by
/// [`StateGroupStorage::lock_room_maintenance`] (BUS-06), acquired by both write
/// seams after this in-process mutex.
///
/// Locks are shared process-wide (both write seams go through this helper) and
/// stored weakly, so the map does not retain a lock per room forever.
fn room_maintenance_lock(room_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    type RoomLocks = Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>;
    static LOCKS: LazyLock<RoomLocks> = LazyLock::new(|| Mutex::new(HashMap::new()));

    let mut locks = LOCKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = locks.get(room_id).and_then(Weak::upgrade) {
        return existing;
    }
    if locks.len() > 4096 {
        locks.retain(|_, weak| weak.strong_count() > 0);
    }
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    locks.insert(room_id.to_string(), Arc::downgrade(&lock));
    lock
}

impl StateRecord<'_> {
    /// BUS-06：进程内 Mutex 只串行化本 Pod；这里再取 Postgres 事务级 advisory lock，
    /// 让同一房间的状态记录维护在多个 Pod 之间也串行。事务不承载读写，只用于持锁，
    /// drop/rollback 时自动释放。
    async fn room_lock(&self, room_id: &str) -> ApiResult<sqlx::Transaction<'static, sqlx::Postgres>> {
        self.state_groups
            .lock_room_maintenance(room_id)
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to serialise room state-record maintenance", error))
    }

    /// Maintain the room's resolved-state record after `event_id` (a state event
    /// with `(event_type, state_key)`) has been committed.
    ///
    /// Callers must only pass **committed** state events: the walk reads the DAG
    /// through the pool and cannot see a row that is still inside an uncommitted
    /// transaction.
    pub(crate) async fn after_state_event(
        &self,
        room_id: &str,
        event_id: &str,
        event_type: &str,
        state_key: &str,
    ) -> ApiResult<()> {
        // BUS-06: serialise record maintenance per room (see `room_maintenance_lock`).
        let lock = room_maintenance_lock(room_id);
        let _guard = lock.lock().await;
        let _db_lock = self.room_lock(room_id).await?;

        let extremities =
            self.event_reader.get_forward_extremities_in_room(room_id, EXTREMITY_LIMIT).await.map_err(|error| {
                ApiError::internal_with_cause("Failed to read the room's forward extremities", error)
            })?;

        if extremities.len() > 1 {
            return self.resolve_forked_state(room_id, event_id, &extremities).await;
        }

        self.copy_forward(room_id, event_id, event_type, state_key).await
    }

    /// Resolve the branches' state sets with v2.1 and write the result as the
    /// room's current record.
    async fn resolve_forked_state(&self, room_id: &str, event_id: &str, extremities: &[String]) -> ApiResult<()> {
        let room_version = self
            .room_storage
            .get_room_version_only(room_id)
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to read the room version", error))?
            .ok_or_else(|| {
                ApiError::internal_with_cause(
                    "Room has no recorded room version",
                    std::io::Error::other(format!("room {room_id}; refusing to resolve its state")),
                )
            })?;

        let mut walker = StateWalker::new(self.event_reader, &room_version, self.resolution_cache);
        let mut state_sets: Vec<HashMap<String, Value>> = Vec::with_capacity(extremities.len());
        for extremity in extremities {
            state_sets.push(walker.state_at(extremity).await?);
        }
        let resolved = walker.resolve(&state_sets).await?;

        let entries = entries_from_resolved(&resolved);
        if entries.is_empty() {
            // Nothing survived the replay. Leaving the derivation in place is
            // strictly more useful than recording an empty state.
            return Ok(());
        }

        let mut prev_groups: Vec<i64> = Vec::new();
        for extremity in extremities {
            if let Some(group) = self
                .state_groups
                .get_state_group_for_event(extremity)
                .await
                .map_err(|error| ApiError::internal_with_cause("Failed to look up a state group", error))?
            {
                prev_groups.push(group);
            }
        }

        self.persist(room_id, event_id, &entries, &prev_groups).await
    }

    /// Fold one state event into an existing record (the room is not forked, so
    /// the new event extends the single branch).
    async fn copy_forward(&self, room_id: &str, event_id: &str, event_type: &str, state_key: &str) -> ApiResult<()> {
        let Some(current) = self
            .state_groups
            .get_room_state_groups(room_id, 1)
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to read the room's state record", error))?
            .into_iter()
            .next()
        else {
            // A4（2026-10-17）：**首写播种**。
            //
            // 此前这里直接 `Ok(())`，理由是"没有记录就让事件日志当权威，建记录等于每次写都
            // 物化全量状态"。前半句对、后半句只在"每次写都播种"时才成立 —— 播种成功后房间
            // 就有记录了，之后一律走 copy-forward，代价是**每个房间一次**全量状态读。
            //
            // 不播种的后果（A4 的实质，不只是性能）：从未分叉的房间永远没有记录，读路径
            // 永远走 `DISTINCT ON … origin_server_ts DESC`。而 `origin_server_ts` 是发送方
            // 时钟，联邦事件可以带着偏旧的时间戳后到 —— 那条推导会给出**与 DAG 顺序相反**
            // 的当前状态。没有记录 ⇒ 这条路径永远关不掉。
            return self.seed_from_current_state(room_id, event_id).await;
        };

        // A3 IMPLEMENTATION: Check idempotency first
        // If this event is already bound to a state group, skip
        if let Some(existing_group) = self
            .state_groups
            .get_state_group_for_event(event_id)
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to check event binding", error))?
        {
            tracing::debug!(
                event_id = event_id,
                group_id = existing_group,
                "Event already bound to state group, skipping copy-forward"
            );
            return Ok(());
        }

        // The read path serves a group's own rows (it does not walk the edges), so
        // a copy-forward must materialise the **whole** current state, not a delta.
        let mut entries: Vec<StateGroupStateEntry> = self
            .state_groups
            .get_state_at_group(current.id)
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to read the room's current state", error))?
            .into_iter()
            .map(|row| StateGroupStateEntry {
                event_type: row.event_type,
                state_key: row.state_key,
                event_id: row.event_id,
            })
            .collect();
        entries.retain(|entry| !(entry.event_type == event_type && entry.state_key == state_key));
        entries.push(StateGroupStateEntry {
            event_type: event_type.to_string(),
            state_key: state_key.to_string(),
            event_id: event_id.to_string(),
        });

        self.persist(room_id, event_id, &entries, &[current.id]).await
    }

    /// Seed a freshly created room's record.
    ///
    /// Room creation writes its whole initial state through
    /// `EventWriter::create_event_with_pdu` inside one transaction (see
    /// `lifecycle::create_events::write_creation_event`), so it never reaches
    /// [`Self::after_state_event`] — the seam that seeds every other room. Without
    /// this call the room has state events but no record, and (A1) every
    /// current-state read fails closed until the room's first post-creation
    /// **state** write: `GET /rooms/{id}/state`, `/messages`, `/event` and
    /// `/context` (via the history-visibility lookup) would all error on a brand
    /// new room.
    ///
    /// Idempotent: a room that already has a record (a retried creation, or the
    /// room whose first state write won the race) is left alone.
    pub(crate) async fn seed_new_room(&self, room_id: &str) -> ApiResult<()> {
        // BUS-06: the "already seeded?" check and the seed must be atomic with
        // respect to another seed/copy-forward for the same room.
        let lock = room_maintenance_lock(room_id);
        let _guard = lock.lock().await;
        let _db_lock = self.room_lock(room_id).await?;

        let already_seeded = !self
            .state_groups
            .get_room_state_groups(room_id, 1)
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to read the room's state record", error))?
            .is_empty();
        if already_seeded {
            return Ok(());
        }

        // The creation sequence is linear, so the single forward extremity is the
        // room's newest event — the anchor the record is bound to.
        let Some(tip) = self
            .event_reader
            .get_forward_extremities_in_room(room_id, 1)
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to read the room's forward extremities", error))?
            .into_iter()
            .next()
        else {
            // No events at all: nothing to record, same as an empty derivation.
            return Ok(());
        };

        self.seed_from_current_state(room_id, &tip).await
    }

    /// Seed the room's record from the state the event-log derivation currently
    /// returns (A4).
    ///
    /// One-shot per room: after this succeeds the room has a record, so every later
    /// state write takes the [`Self::copy_forward`] branch and the seed never runs
    /// again.
    ///
    /// **为什么用 `derive_state_from_event_log` 而不是 `get_state_events`**：后者是
    /// **fail-closed** 的读路径（A1）—— 房间没有记录时直接 `Err`，而这里恰恰就是"没有记录"
    /// 的那一次写入。若改调 `get_state_events`，新房间的首个状态写会永远失败（死锁式回归）。
    /// 推导入口保留的唯一理由就是播种本身："把推导的结果固化成记录"，之后所有变更由
    /// copy-forward 维护，推导不再被读。
    ///
    /// **为什么不用 `StateWalker::state_at`**：后者要沿
    /// `prev_events` 递归整条历史（大房间是 O(历史长度) 次查询），而这里只需要"当前状态"
    /// 这一张快照 —— 推导是一条按房间状态集大小的查询，与历史长度无关。
    ///
    /// **已知竞态（与 copy-forward 同类，不新增类别）**：两个并发的首个状态写都看不到记录
    /// 时，会各自播种一份；`create_state_group` 按 `state_hash` upsert、读路径取 `id` 最大的
    /// 组，因此后者胜出，先播种的那一份可能少一个并发事件。进程内 Mutex 与
    /// [`StateGroupStorage::lock_room_maintenance`] 的 advisory lock 已在
    /// [`Self::after_state_event`] / [`Self::seed_new_room`] 中覆盖同 Pod 与跨 Pod 的
    /// 并发，剩余成本只是维护期间多占用一个数据库连接。
    async fn seed_from_current_state(&self, room_id: &str, event_id: &str) -> ApiResult<()> {
        let derived = self
            .event_reader
            .derive_state_from_event_log(room_id)
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to read the room's current state", error))?;

        let entries: Vec<StateGroupStateEntry> = derived
            .into_iter()
            .filter_map(|event| {
                // 状态集只由 `(event_type, state_key)` 构成；任一缺失都不是状态事件。
                let state_key = event.state_key?;
                let event_type = event.event_type?;
                Some(StateGroupStateEntry { event_type, state_key, event_id: event.event_id })
            })
            .collect();

        if entries.is_empty() {
            // 连 create 都没有（异常房间）：留空记录比留错记录安全，继续走推导。
            return Ok(());
        }

        self.persist(room_id, event_id, &entries, &[]).await
    }

    /// Write `entries` as a new state group for the room, bound to `event_id`.
    async fn persist(
        &self,
        room_id: &str,
        event_id: &str,
        entries: &[StateGroupStateEntry],
        prev_groups: &[i64],
    ) -> ApiResult<()> {
        let state_hash = state_hash(room_id, entries);
        let group_id = self
            .state_groups
            .create_state_group(room_id, event_id, &state_hash, current_timestamp_millis())
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to create the resolved-state group", error))?;
        self.state_groups
            .set_state_entries(group_id, entries)
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to write the resolved state", error))?;
        if !prev_groups.is_empty() {
            self.state_groups
                .add_state_group_edges(group_id, prev_groups)
                .await
                .map_err(|error| ApiError::internal_with_cause("Failed to link the resolved-state group", error))?;
        }
        self.state_groups
            .bind_event_to_state_group(event_id, group_id)
            .await
            .map_err(|error| ApiError::internal_with_cause("Failed to bind the event to its state group", error))?;
        Ok(())
    }
}

/// The future [`StateWalker::state_at`] returns: the walk is recursive over
/// `prev_events`, so it needs one layer of indirection.
type StateAtFuture<'s> = Pin<Box<dyn Future<Output = ApiResult<HashMap<String, Value>>> + Send + 's>>;

/// Derives the state at an event by walking the persisted room DAG.
struct StateWalker<'a> {
    reader: &'a dyn EventReader,
    chain: EventAuthChain,
    room_version: String,
    /// `event_id -> state at that event` (only branch points need memoising, but
    /// memoising every visited node keeps the walk linear in the DAG).
    memo: HashMap<String, HashMap<String, Value>>,
    /// The `auth_events` closure of everything seen, for the resolver's conflicted
    /// state subgraph and auth difference.
    events: HashMap<String, EventData>,
    /// M-5: the process-shared **resolution-result** cache, keyed by every input the
    /// resolver reads. A fork's fan-in repeats across branches (and across the walks
    /// of a room that stays forked), and each repeat otherwise reruns the whole
    /// conflicted-set replay.
    ///
    /// ⚠️ The key must cover **all** inputs: a key that misses one returns a *wrong*
    /// resolved state, which is strictly worse than not caching. Because
    /// `load_event_and_auth_chain` only ever inserts (it refuses to overwrite an id),
    /// the id set identifies the `events` map's contents inside one walker.
    cache: &'a ResolutionCache,
}

/// M-5 cache key: `(room version, state sets' sorted `(key, event_id)` projection,
/// sorted loaded event ids)`. The room version is a slot because the cache is shared
/// across rooms, whose versions can differ.
type ResolutionCacheKey = (String, Vec<Vec<(String, String)>>, Vec<String>);

impl<'a> StateWalker<'a> {
    fn new(reader: &'a dyn EventReader, room_version: &str, cache: &'a ResolutionCache) -> Self {
        Self {
            reader,
            chain: EventAuthChain::new(),
            room_version: room_version.to_string(),
            memo: HashMap::new(),
            events: HashMap::new(),
            cache,
        }
    }

    /// M-5: the key described on [`Self::cache`]. State sets are sorted so that the
    /// order in which branches were walked cannot split the cache.
    fn resolution_cache_key(&self, state_sets: &[HashMap<String, Value>]) -> ResolutionCacheKey {
        let mut projection: Vec<Vec<(String, String)>> = state_sets
            .iter()
            .map(|set| {
                let mut pairs: Vec<(String, String)> = set
                    .iter()
                    .map(|(key, value)| {
                        let event_id = value.get("event_id").and_then(Value::as_str).unwrap_or_default().to_string();
                        (key.clone(), event_id)
                    })
                    .collect();
                pairs.sort();
                pairs
            })
            .collect();
        projection.sort();

        let mut loaded: Vec<String> = self.events.keys().cloned().collect();
        loaded.sort();
        (self.room_version.clone(), projection, loaded)
    }

    /// The state at `event_id`: the state at its parents, plus itself when it is a
    /// state event. Multiple parents are resolved with v2.1 — the same entry point
    /// [`StateRecord::resolve_forked_state`] uses.
    ///
    /// Boxed because the walk is recursive over `prev_events`.
    fn state_at<'s>(&'s mut self, event_id: &'s str) -> StateAtFuture<'s> {
        Box::pin(async move {
            if let Some(cached) = self.memo.get(event_id) {
                return Ok(cached.clone());
            }

            let fields = self
                .reader
                .get_event_graph_fields(event_id)
                .await
                .map_err(|error| ApiError::internal_with_cause("Failed to read event graph fields", error))?
                .ok_or_else(|| {
                    ApiError::internal_with_cause(
                        "Event has no persisted graph metadata",
                        std::io::Error::other(format!("event {event_id}; cannot derive the state it carries")),
                    )
                })?;
            let prev_events = id_array(fields.prev_events.as_ref());

            let mut state = match prev_events.len() {
                0 => HashMap::new(),
                1 => self.state_at(&prev_events[0]).await?,
                _ => {
                    let mut children: Vec<HashMap<String, Value>> = Vec::with_capacity(prev_events.len());
                    for prev in &prev_events {
                        children.push(self.state_at(prev).await?);
                    }
                    self.resolve(&children).await?
                }
            };

            if let Some(event) = self
                .reader
                .get_event(event_id)
                .await
                .map_err(|error| ApiError::internal_with_cause("Failed to read an event", error))?
            {
                if let Some(state_key) = event.state_key.as_deref() {
                    let value = event_data(&event, Vec::new(), Vec::new(), event.depth).to_state_event_value();
                    state.insert(state_key_of(&event.event_type, state_key), value);
                }
            }

            self.memo.insert(event_id.to_string(), state.clone());
            Ok(state)
        })
    }

    /// Resolve several state sets with the room version's rules (v2.1 for v12+).
    async fn resolve(&mut self, state_sets: &[HashMap<String, Value>]) -> ApiResult<HashMap<String, Value>> {
        for state_set in state_sets {
            for value in state_set.values() {
                if let Some(id) = value.get("event_id").and_then(Value::as_str) {
                    self.load_event_and_auth_chain(id).await?;
                }
            }
        }

        // M-5: the loads above are idempotent (`load_event_and_auth_chain` skips ids
        // it already has), so an identical fan-in reaches this point having done no
        // extra I/O — only the resolution itself is left to save. The cache is
        // process-shared, so a repeat that arrived on an earlier request is also a hit.
        let key = self.resolution_cache_key(state_sets);
        if let Some(cached) = self.cache.get(&key) {
            return Ok(cached);
        }

        let borrowed: Vec<HashMap<String, &Value>> =
            state_sets.iter().map(|set| set.iter().map(|(key, value)| (key.clone(), value)).collect()).collect();
        let refs: Vec<&HashMap<String, &Value>> = borrowed.iter().collect();
        let resolved = self.chain.resolve_state_for_version_with_rules(&self.room_version, &refs, &self.events);
        self.cache.put(key, resolved.clone());
        Ok(resolved)
    }

    /// Load one event and its transitive `auth_events`, which the resolver needs
    /// for the conflicted state subgraph and the auth difference.
    async fn load_event_and_auth_chain(&mut self, event_id: &str) -> ApiResult<()> {
        let mut queue: VecDeque<String> = VecDeque::new();
        queue.push_back(event_id.to_string());

        while let Some(id) = queue.pop_front() {
            if self.events.contains_key(&id) {
                continue;
            }
            if self.events.len() >= MAX_RESOLUTION_EVENTS {
                return Err(ApiError::internal_with_cause(
                    "State resolution exceeds the event limit",
                    std::io::Error::other(format!(
                        "more than {MAX_RESOLUTION_EVENTS} events; refusing to walk the whole DAG"
                    )),
                ));
            }

            let Some(event) = self
                .reader
                .get_event(&id)
                .await
                .map_err(|error| ApiError::internal_with_cause("Failed to read an event", error))?
            else {
                continue;
            };
            let fields = self
                .reader
                .get_event_graph_fields(&id)
                .await
                .map_err(|error| ApiError::internal_with_cause("Failed to read event graph fields", error))?;
            let (auth_events, prev_events, depth) = match fields {
                Some(fields) => (
                    id_array(fields.auth_events.as_ref()),
                    id_array(fields.prev_events.as_ref()),
                    fields.depth.unwrap_or(0),
                ),
                None => (Vec::new(), Vec::new(), 0),
            };

            for auth in &auth_events {
                if !self.events.contains_key(auth) {
                    queue.push_back(auth.clone());
                }
            }
            self.events.insert(id.clone(), event_data(&event, auth_events, prev_events, depth));
        }

        Ok(())
    }
}

/// `(event_type, state_key)` as the resolver's state-map key.
fn state_key_of(event_type: &str, state_key: &str) -> String {
    format!("{event_type}:{state_key}")
}

/// The event IDs of a persisted `prev_events` / `auth_events` column.
fn id_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|entries| entries.iter().filter_map(|entry| entry.as_str().map(ToString::to_string)).collect())
        .unwrap_or_default()
}

/// One persisted event in the shape state resolution consumes.
fn event_data(event: &RoomEvent, auth_events: Vec<String>, prev_events: Vec<String>, depth: i64) -> EventData {
    EventData {
        event_id: event.event_id.clone(),
        room_id: event.room_id.clone(),
        event_type: event.event_type.clone(),
        auth_events,
        prev_events,
        state_key: event.state_key.clone().map(Value::String),
        content: Some(event.content.clone()),
        sender: event.user_id.clone(),
        origin_server_ts: event.origin_server_ts,
        depth,
    }
}

/// The resolvable `(event_type, state_key) -> event_id` entries of a resolution
/// result, sorted so the state hash is deterministic.
///
/// Entries whose value carries no `event_id` are dropped: the read path serves
/// these rows as state, so an entry that cannot name its event is unusable.
fn entries_from_resolved(resolved: &HashMap<String, Value>) -> Vec<StateGroupStateEntry> {
    let mut entries: Vec<StateGroupStateEntry> = resolved
        .iter()
        .filter_map(|(key, value)| {
            let (event_type, state_key) = key.split_once(':')?;
            let event_id = value.get("event_id").and_then(Value::as_str)?;
            Some(StateGroupStateEntry {
                event_type: event_type.to_string(),
                state_key: state_key.to_string(),
                event_id: event_id.to_string(),
            })
        })
        .collect();
    entries.sort_by(|a, b| (&a.event_type, &a.state_key).cmp(&(&b.event_type, &b.state_key)));
    entries
}

/// The record's content hash.
///
/// `state_groups.state_hash` is **globally** unique (`uq_state_groups_hash`), and
/// `create_state_group` upserts on it without touching `room_id`, so the room has
/// to be part of the hash — two rooms with identical state must not share a group.
fn state_hash(room_id: &str, entries: &[StateGroupStateEntry]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(room_id.as_bytes());
    let mut sorted: Vec<&StateGroupStateEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| (&a.event_type, &a.state_key).cmp(&(&b.event_type, &b.state_key)));
    for entry in sorted {
        hasher.update(b"\n");
        hasher.update(entry.event_type.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(entry.state_key.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(entry.event_id.as_bytes());
    }
    hex_lower(&hasher.finalize())
}

/// 小写十六进制（无前缀、无分隔符）—— `member_state_hash` 的输出是**持久化**的，
/// 格式必须逐字符稳定：`digest 0.11` 起 `finalize()` 返回 `hybrid_array::Array`，
/// 不再实现 `LowerHex`，所以原来那句 `format!("{:x}", ...)` 从"能编译"变成"编不过"。
/// 顺手改成显式逐字节格式化，避免有人用 `.as_slice()` 之类的变形蒙过编译而改了输出。
fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod db_tests;
#[cfg(test)]
mod write_seam_tests;
