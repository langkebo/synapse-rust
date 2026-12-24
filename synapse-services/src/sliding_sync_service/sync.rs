use std::time::Instant;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;

use super::filters::InitialRoomFlags;
use std::collections::HashSet;

use super::*;

impl SlidingSyncService {
    /// See [`sync`].
    pub async fn sync(
        &self,
        user_id: &str,
        device_id: &str,
        request: SlidingSyncRequest,
    ) -> Result<SlidingSyncResponse, ApiError> {
        let started = Instant::now();
        let conn_id_for_metrics = request.conn_id.clone();
        let is_initial = request.pos.is_none();
        let txn_id = request.txn_id.clone();

        // MSC4186 §6.1: txn_id idempotency. When a request carries a `txn_id`,
        // return the cached response for retries with the same `txn_id`. This
        // must happen BEFORE sync_inner to avoid redundant work and to ensure
        // retry-safety when the original response was lost in transit.
        if let Some(txn_id) = &txn_id {
            let cache_key = Self::txn_id_cache_key(user_id, device_id, txn_id);
            if let Some(cached) = self.txn_id_cache.get(&cache_key).await {
                tracing::debug!(
                    user_id = %user_id,
                    device_id = %device_id,
                    txn_id = %txn_id,
                    "MSC4186 txn_id cache hit — returning cached sliding sync response"
                );
                // Record latency for the cache-hit path too, so metrics reflect
                // the real response time clients observe (sub-millisecond).
                let total_ms = started.elapsed().as_secs_f64() * 1000.0;
                self.record_sync_latency_metrics(
                    user_id,
                    device_id,
                    conn_id_for_metrics.as_deref(),
                    total_ms,
                    is_initial,
                );
                return Ok(cached);
            }
        }

        let (result, idle_wait_ms) = match self.sync_inner(user_id, device_id, request).await {
            Ok((response, idle_wait_ms)) => (Ok(response), idle_wait_ms),
            Err(e) => (Err(e), 0),
        };

        // MSC4186: on success, cache the response under txn_id so retries
        // receive the same body. Errors are NOT cached — a failed request
        // must be retried and may succeed on the next attempt.
        if let Some(txn_id) = &txn_id {
            if let Ok(ref response) = result {
                let cache_key = Self::txn_id_cache_key(user_id, device_id, txn_id);
                self.txn_id_cache.insert(cache_key, response.clone()).await;
            }
        }

        // Exclude the idle long-poll from the latency metric: parking is the
        // intended behaviour, not slowness, and counting it would permanently
        // trip the sliding-sync performance rollback gate.
        let total_ms = (started.elapsed().as_secs_f64() * 1000.0 - idle_wait_ms as f64).max(0.0);
        self.record_sync_latency_metrics(user_id, device_id, conn_id_for_metrics.as_deref(), total_ms, is_initial);

        result
    }

    /// MSC4186: Builds the txn_id cache key from `(user_id, device_id, txn_id)`.
    /// The key is namespaced to avoid collisions with other caches and to
    /// isolate responses per user+device, preventing cross-user leakage.
    pub(super) fn txn_id_cache_key(user_id: &str, device_id: &str, txn_id: &str) -> String {
        format!("msc4186:txn_id:{user_id}:{device_id}:{txn_id}")
    }

    /// Records sliding sync latency into the metrics histogram and emits a
    /// warning when the response time exceeds the configured threshold.
    /// This is the performance rollback gate: a sustained increase in
    /// `sliding_sync_slow_requests_total` or the p95 of
    /// `sliding_sync_request_duration_ms` signals that a recent change
    /// regressed sliding sync performance and should be rolled back.
    pub(super) fn record_sync_latency_metrics(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        total_ms: f64,
        is_initial: bool,
    ) {
        // Observe latency in the histogram (enables p95/p99 reporting).
        if let Some(histogram) = self.metrics.get_histogram(SLIDING_SYNC_LATENCY_HISTOGRAM) {
            histogram.observe(total_ms);
        } else {
            self.metrics.register_histogram(SLIDING_SYNC_LATENCY_HISTOGRAM.to_string()).observe(total_ms);
        }

        if total_ms >= self.latency_threshold_ms as f64 {
            if let Some(counter) = self.metrics.get_counter(SLIDING_SYNC_SLOW_REQUESTS_COUNTER) {
                counter.inc();
            } else {
                self.metrics.register_counter(SLIDING_SYNC_SLOW_REQUESTS_COUNTER.to_string()).inc();
            }

            let p95 = self
                .metrics
                .get_histogram(SLIDING_SYNC_LATENCY_HISTOGRAM)
                .and_then(|h| h.get_percentile(95.0).ok())
                .unwrap_or(0.0);

            tracing::warn!(
                target: "sliding_sync_performance",
                user_id = %user_id,
                device_id = %device_id,
                conn_id = ?conn_id,
                total_ms = total_ms,
                threshold_ms = self.latency_threshold_ms,
                is_initial = is_initial,
                p95_ms = p95,
                "Slow sliding sync request detected; consider rolling back recent sliding sync changes"
            );
        }
    }

    /// Builds one sliding sync response.
    ///
    /// Returns the response together with the number of milliseconds the
    /// request spent parked in the idle long-poll, so the caller can subtract
    /// it from the measured latency.
    pub(super) async fn sync_inner(
        &self,
        user_id: &str,
        device_id: &str,
        request: SlidingSyncRequest,
    ) -> Result<(SlidingSyncResponse, u64), ApiError> {
        // Mark the user online, but only on the *initial* sync.
        //
        // Previously this ran on EVERY sliding sync request. That had two bad
        // effects:
        //   1. It thrashed the presence table with a write per request
        //      (hundreds of redundant writes per minute per active client).
        //   2. Because the presence extension re-echoes the user's own presence
        //      on every response, the client observed a "fresh" presence event
        //      on every sync and busy-looped its sliding sync (the 1:1
        //      sync↔presence self-excitation seen in production).
        //
        // The client already owns online assertion (it sets presence=online on
        // login and refreshes it via a 4-minute heartbeat), so the server must
        // NOT rewrite presence on each incremental request.
        // BE-11: use `touch_presence` (not `set_presence`) so the initial tick
        // does not wipe a `status_msg` the user set explicitly.
        if request.pos.is_none() {
            if let Err(e) = self.presence_storage.touch_presence(user_id, "online").await {
                tracing::warn!(%e, user_id, device_id, "Failed to set presence online");
            }
        }

        let conn_id = request.conn_id.as_deref();

        // Touch the connection in the LRU tracker (records last access time).
        //
        // K-82/V-06: register the current connection BEFORE GC runs. The GC
        // treats "not in tracker" as expired; running it first (or on a freshly
        // restarted process with an empty tracker) deleted the very connection
        // that was serving this request, leaving an empty materialised snapshot.
        let now = current_timestamp_millis();
        let tracker_key = Self::connection_tracker_key(user_id, device_id, conn_id);
        self.connection_tracker.insert(tracker_key, now);

        // Lazy GC: clean up expired connections for this user/device.
        //
        // BUS-05: this used to run on *every* request (including the 250 ms
        // empty long-poll), listing all of the device's connections each time.
        // It is bookkeeping, not request data, so a 30 s marker bounds it to at
        // most two runs per minute per device.
        let gc_marker = format!("sliding_sync:gc:{user_id}:{device_id}");
        if self.maintenance_due(&gc_marker, 30).await {
            self.gc_expired_connections(user_id, device_id).await;
            self.mark_maintenance_done(&gc_marker, 30).await;
        }

        let is_initial = request.pos.is_none();

        // ── B9: 已消费 pos 的续传窗口 ─────────────────────────────────────
        // 上游 Synapse 的 `SlidingSyncConnection` 用有界 token 列表保留最近若干
        // 个位点，客户端重放上一轮（或乱序重试更早一轮）请求时仍能续传；本实现
        // 由存储层保留同样的窗口，并返回该位点**自己那一行**的 timeline 水位线。
        // 窗口外的位点才回 M_UNKNOWN_POS（MSC4186：客户端据此 resetup）。
        let resumed_event_stream_pos: Option<i64> = match &request.pos {
            None => None,
            Some(pos_str) => Some(
                self.storage
                    .resolve_pos(user_id, device_id, conn_id, pos_str)
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to validate pos", e))?
                    .ok_or_else(|| ApiError::unknown_pos("Invalid or expired position token"))?
                    .event_stream_pos,
            ),
        };

        // ── S14/SS-10: 增量 timeline 水位线 ────────────────────────────────
        // prev_event_stream_pos：这一轮续接的位点签发时的流水快照，
        // 本轮增量同步的 timeline 只下发 stream_ordering 大于它的事件。
        // 续传旧 pos 时必须用**该 pos** 的水位线（而不是最新 token 的），
        // 否则 [旧 pos, 最新水位线] 之间的事件会被静默跳过。
        // stream_snapshot：本轮读阶段开始时的最大流水号，在同步结束时写回
        // token 行，作为下一轮的水位线。在读阶段开始前取快照可保证：
        // 快照之后到达的事件要么被本轮读到（stream_ordering > 上一轮水位线
        // 仍成立），要么留待下一轮 —— 不会漏发。
        let prev_event_stream_pos = resumed_event_stream_pos;
        // A failed watermark read must not be treated as stream position 0:
        // that would replay the whole timeline on every subsequent sync.
        let stream_snapshot: i64 = self
            .event_reader
            .get_max_stream_ordering()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read the stream ordering watermark", e))?;

        for (list_key, list_data) in &request.lists {
            let ranges: Vec<(u32, u32)> =
                list_data.ranges.iter().filter_map(|r| if r.len() >= 2 { Some((r[0], r[1])) } else { None }).collect();

            self.storage
                .save_list(
                    user_id,
                    device_id,
                    conn_id,
                    list_key,
                    &list_data.sort,
                    list_data.filters.as_ref(),
                    None,
                    &ranges,
                )
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to save list", e))?;
        }

        // B6: reconcile on every sync, not only the initial one. Skipping it on
        // incremental syncs meant a client resuming from a persisted `pos` never
        // saw rooms joined since its last sync — the only recovery was to drop
        // `pos` and restart the app. Invite rooms were never materialised at all
        // because the membership predicate only accepted `join`.
        //
        // Runs before `unsubscribe_rooms` so an explicit unsubscribe in this
        // request is not immediately undone by the reconcile's re-materialise.
        //
        // The returned set is the rooms this connection sees for the first
        // time; `build_rooms_response` turns it into `initial: true` (P3-2).
        //
        // BUS-05: the reconcile itself (membership room ids + materialised ids +
        // O(N) diff + delete_departed_rooms) is throttled to once per 5 s per
        // connection. An empty long-poll every 250 ms no longer re-reads the
        // whole room set; newly joined rooms still appear within the window
        // (well under the long-poll timeout the client already tolerates).
        //
        // K-82/V-06: throttle is NOT enough for concurrent initial syncs. The
        // first request used to record the marker before materialising, so a
        // second concurrent request skipped reconcile, read an empty snapshot
        // and returned `200 rooms=0` with a valid pos. Serialize reconcile per
        // connection and record the marker only after a successful pass; a
        // waiter re-checks the marker after acquiring the lock and then reads
        // the fully materialised snapshot.
        let mut newly_materialized = HashSet::new();
        let reconcile_key = format!("sliding_sync:reconcile:{user_id}:{device_id}:{}", conn_id.unwrap_or("-"));
        let reconcile_lock = self
            .reconcile_locks
            .entry(reconcile_key.clone())
            .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        {
            let _guard = reconcile_lock.lock().await;
            if self.maintenance_due(&reconcile_key, 5).await {
                let outcome = self.reconcile_materialized_rooms(user_id, device_id, conn_id).await;
                newly_materialized = outcome.newly_materialized;
                if outcome.succeeded {
                    self.mark_maintenance_done(&reconcile_key, 5).await;
                }
            }
        }
        drop(reconcile_lock);
        self.reconcile_locks.remove_if(&reconcile_key, |_, lock| std::sync::Arc::strong_count(lock) == 1);

        if let Some(unsubs) = &request.unsubscribe_rooms {
            // B-1.5: Previously each room in `unsubscribe_rooms` triggered an
            // independent delete_room round-trip.  Replace the loop with a single
            // batch call.  Empty slice short-circuits without a DB round-trip.
            self.storage
                .delete_rooms_batch(user_id, device_id, unsubs, conn_id)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to unsubscribe rooms", e))?;
        }

        // ── Long-poll waiter registration ────────────────────────────────────
        // Register the wake-up waiters BEFORE reading any state below.
        //
        // Producers write to the database and *then* notify. By registering
        // first we guarantee that every event is either (a) already visible to
        // the reads below — so this sync is not idle and returns data — or
        // (b) delivered to an already-registered waiter. Registering after the
        // reads would leave a window in which a notification is dropped
        // (`notify_waiters` stores no permit) and the client stalls for the
        // full timeout.
        //
        // `Notified::enable()` is what makes registration eager; simply
        // creating the future is not enough, it only registers when first
        // polled.
        let notify_slots = match self.event_notifier.as_ref() {
            Some(notifier) if !is_initial => {
                // B-10 fix (Phase 7 — surface DB errors instead of silently
                // subscribing to an empty slot set): previously
                // `get_joined_rooms(...).await.unwrap_or_default()` swallowed
                // transient DB failures and made notifier.slots_for receive an
                // empty Vec, causing sliding-sync to stall until the long-poll
                // timeout. Propagate the error so the route layer returns 500
                // M_UNKNOWN and the client retries via its backoff loop.
                //
                // B6: subscribe `join` **and** `invite`. Reconcile materialises
                // invite rooms too, so a long poll that only listened to joined
                // rooms would sleep through a newly received invite until the
                // timeout expired.
                let room_ids = self
                    .member_storage
                    .get_all_sync_rooms(user_id, false)
                    .await
                    .map_err(|e| {
                        tracing::error!(
                            user_id = %user_id,
                            device_id = %device_id,
                            error = %e,
                            "B-10: failed to load membership rooms for long-poll subscription; aborting sync"
                        );
                        ApiError::internal_with_cause("Failed to load membership rooms", e)
                    })?
                    .into_iter()
                    .filter(|m| matches!(m.membership.as_str(), "join" | "invite"))
                    .map(|m| m.room_id)
                    .collect::<Vec<_>>();
                notifier.slots_for(user_id, &room_ids)
            }
            // An initial sync always returns data, so it never parks.
            _ => Vec::new(),
        };
        let mut long_poll_waiters: Vec<_> = notify_slots
            .iter()
            .map(|slot| {
                let mut waiter = Box::pin(slot.notified());
                waiter.as_mut().enable();
                waiter
            })
            .collect();

        let subscriptions_changed = self.room_subscriptions_changed(user_id, device_id, conn_id, &request).await;
        let mut lists_response = self
            .build_lists_response(user_id, device_id, conn_id, &request.lists, request.pos.as_deref())
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to build lists response", e))?;

        let mut rooms_response = self
            .build_rooms_response(
                user_id,
                device_id,
                conn_id,
                &request,
                prev_event_stream_pos,
                InitialRoomFlags { force_initial: subscriptions_changed, newly_materialized: &newly_materialized },
            )
            .await?;

        let mut extensions_response = self
            .build_extensions_response(
                user_id,
                device_id,
                conn_id,
                request.pos.as_deref(),
                &rooms_response,
                request.extensions.as_ref(),
            )
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to build extensions response", e))?;

        self.apply_sticky_events_extension(
            user_id,
            device_id,
            conn_id,
            &request,
            &rooms_response,
            &mut extensions_response,
        )
        .await;

        // ── Long-poll / backpressure (self-excitation loop-breaker) ───────────
        // A Matrix sliding-sync client keeps one connection open and expects
        // the SERVER to block until there is new data (or `timeout` elapses);
        // matrix-js-sdk only backs off on 5xx/429, never on an empty success.
        // synapse-rust used to answer immediately every time, so an idle client
        // re-issued its sync as fast as the network allowed (~10 req/s) — the
        // driver, alongside the presence echo, of the sync↔presence
        // self-excitation observed in production.
        //
        // Now an incremental sync with nothing to deliver parks on the event
        // notifier until either an event lands for this user / one of their
        // rooms, or `timeout` (capped at 30s) elapses. Idle traffic drops from
        // ~10 req/s to ~1 request per timeout, while delivery latency stays at
        // one round trip because the waiter is woken the instant an event is
        // written.
        // A sliding sync is idle (eligible for long-poll backpressure) when this
        // is an incremental request, carries no new extensions/account-data, and
        // the list membership did not change. We deliberately do NOT require
        // `rooms_response` to be empty: a client that subscribes to a list always
        // receives room summaries on every sync. Those are static or
        // already-seen and must not defeat the long-poll — genuinely new data is
        // instead signalled by the event notifier, which wakes this request the
        // instant an event lands for this user or one of their rooms (see the
        // `tokio::select!` below). Requiring an empty `rooms_response` here was
        // the bug that let every real (list-using) client busy-loop, because the
        // room summaries meant `rooms_response` was never empty.
        //
        // S14 例外：增量 timeline 现在只含水位线之后的新事件。非空 timeline
        // 意味着有「客户端两次请求之间落库」的新事件 —— 它们先于本请求写入，
        // 通知早已发出（当时无 waiter），park 不会被唤醒。若仍按空闲处理，
        // 超时分支会丢弃 rooms_response 并把水位线回写过这些事件，造成
        // 客户端永久丢消息。因此带新事件的增量响应必须立即返回。
        let is_idle = !is_initial
            && !subscriptions_changed
            && !Self::has_new_extension_data(extensions_response.as_ref())
            && !Self::has_list_operations(&lists_response)
            && !Self::has_new_timeline_events(&rooms_response);

        // Time spent parked. Reported back to `sync()` so the latency metric
        // measures real work only — otherwise every idle long-poll would count
        // as a "slow request" and the performance rollback gate would fire
        // continuously on a healthy server.
        let mut idle_wait_ms = 0u64;

        if is_idle {
            let wait = std::time::Duration::from_millis(
                request
                    .timeout
                    .map_or(DEFAULT_SLIDING_SYNC_IDLE_WAIT_MS, |t| (t as u64).min(MAX_SLIDING_SYNC_IDLE_WAIT_MS)),
            );
            let parked_at = std::time::Instant::now();
            let mut woken_by_event = false;

            if long_poll_waiters.is_empty() {
                // No notifier wired (tests, benchmarks): degrade to a plain
                // timed wait. Still breaks the busy-loop, but new events are
                // only picked up on the next poll.
                tokio::time::sleep(wait).await;
            } else {
                tokio::select! {
                    _ = futures::future::select_all(long_poll_waiters.iter_mut()) => {
                        woken_by_event = true;
                        tracing::trace!(
                            user_id = %user_id,
                            device_id = %device_id,
                            "Sliding sync long-poll woken by event notification"
                        );
                    }
                    _ = tokio::time::sleep(wait) => {}
                }
            }

            idle_wait_ms = parked_at.elapsed().as_millis() as u64;

            // A notification means something was persisted for this user, but
            // the response above was built *before* we parked and is empty.
            // Rebuild it so the event ships in THIS response; returning the
            // stale empty one would force the client into a second round trip
            // for data the server already has. On a timeout there is by
            // definition nothing new, so the empty response stands.
            if woken_by_event {
                lists_response = self
                    .build_lists_response(user_id, device_id, conn_id, &request.lists, request.pos.as_deref())
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to rebuild lists response", e))?;

                rooms_response = self
                    .build_rooms_response(
                        user_id,
                        device_id,
                        conn_id,
                        &request,
                        prev_event_stream_pos,
                        InitialRoomFlags {
                            force_initial: subscriptions_changed,
                            newly_materialized: &newly_materialized,
                        },
                    )
                    .await?;

                extensions_response = self
                    .build_extensions_response(
                        user_id,
                        device_id,
                        conn_id,
                        request.pos.as_deref(),
                        &rooms_response,
                        request.extensions.as_ref(),
                    )
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to rebuild extensions response", e))?;

                self.apply_sticky_events_extension(
                    user_id,
                    device_id,
                    conn_id,
                    &request,
                    &rooms_response,
                    &mut extensions_response,
                )
                .await;
            } else {
                // Timed out without a wake-up: by definition there is no new data.
                // The response built before parking carries room summaries plus the
                // most-recent N timeline events, which the client already received
                // on its previous sync. Drop the rooms payload so the idle
                // incremental response is genuinely "no new data" (correct Matrix
                // incremental-sync semantics), preventing the client from
                // re-processing already-seen events and keeping the long-poll
                // meaningful. The notifier already handled the common case where a
                // real event lands during the wait (it wakes us above).
                rooms_response = serde_json::Value::Object(serde_json::Map::new());
            }
            tracing::debug!(
                user_id = %user_id,
                device_id = %device_id,
                idle_wait_ms = idle_wait_ms,
                "Sliding sync idle long-poll finished"
            );
        }

        let new_token = self
            .storage
            .create_or_update_token(user_id, device_id, conn_id, stream_snapshot)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update token", e))?;

        Ok((
            SlidingSyncResponse {
                pos: new_token.pos.to_string(),
                conn_id: request.conn_id,
                lists: lists_response,
                // MSC3575 / MSC4186：`rooms` 是**扁平**的 `room_id → 房间对象`（每个对象自带
                // `required_state` / `timeline` / `initial` / `limited`）。`{join, invite, leave}`
                // 是 `/sync` v2 的信封，滑窗**没有**这一层。
                //
                // NEW-17 曾在此处调用 `group_rooms_by_membership()`「按规范分组」，那是把小节
                // 弄错了：matrix-js-sdk 的 `SlidingSync` 用 `for (roomId in resp.rooms)` 遍历，
                // 于是 `join/invite/leave` 被当成 3 个房间 id 传进 `SlidingSyncSdk.onRoomData`；
                // 这些伪房间既没有 `initial` 也没有 `required_state`，`onRoomData` 直接 return，
                // 结果是**任何滑窗客户端都看不到房间**（会话列表恒空、createRoom 后取不到实例）。
                // `build_rooms_response()` 产出的本来就是合规的扁平结构，这里不再二次加工。
                rooms: rooms_response,
                extensions: extensions_response,
            },
            idle_wait_ms,
        ))
    }

    /// BUS-05: check whether a per-request maintenance step should run.
    ///
    /// Returns `true` when no marker exists for `key`; `false` when the step
    /// already completed within `ttl_secs`. The caller records the marker with
    /// [`Self::mark_maintenance_done`] only after the step finishes successfully.
    /// A cache failure does not suppress maintenance — the step then simply
    /// runs again, which is the pre-existing behaviour.
    async fn maintenance_due(&self, key: &str, _ttl_secs: u64) -> bool {
        !matches!(self.cache.get::<u8>(key).await, Ok(Some(_)))
    }

    async fn mark_maintenance_done(&self, key: &str, ttl_secs: u64) {
        if let Err(e) = self.cache.set(key, &1u8, ttl_secs).await {
            tracing::debug!("Failed to record sliding sync maintenance marker: {e}");
        }
    }
}
