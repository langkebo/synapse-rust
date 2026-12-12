//! Room message operations: send, paginate, ephemeral events, typing indicators.

use serde_json::json;
use synapse_common::current_timestamp_millis;
use synapse_common::error::{ApiError, ApiResult};
use synapse_common::generate_pagination_token;
use synapse_storage::CreateEventParams;

use super::history_visibility::HistoryVisibility;
use super::service::MessagingService;

impl MessagingService {
    /// See [`send_message`].
    ///
    /// Instrumentation wrapper: `message_delivery_latency_seconds` measures the
    /// full client-visible send (membership check → event write → relation /
    /// beacon side-writes). The body lives in [`send_message_inner`] so the
    /// early returns are covered by one measurement point. Every send path —
    /// including the transactional-dedup path in `send_message_with_txn` —
    /// funnels through here.
    #[::tracing::instrument(skip(self, content))]
    pub async fn send_message(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        content: &serde_json::Value,
    ) -> ApiResult<serde_json::Value> {
        self.send_message_timed(room_id, user_id, event_type, content, None).await
    }

    /// Timing wrapper shared by [`Self::send_message`] (no txn) and [`Self::send_message_with_txn`]
    /// (transactional dedup), so both paths are covered by the same `message_delivery_latency_seconds`.
    async fn send_message_timed(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        content: &serde_json::Value,
        txn_id: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        let started = std::time::Instant::now();
        let result = self.send_message_inner(room_id, user_id, event_type, content, txn_id).await;
        if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
            metrics.record_message_delivery(started.elapsed().as_secs_f64());
            metrics.record_message_send(started.elapsed().as_secs_f64(), result.is_ok());
        }
        result
    }

    /// Body of [`send_message`]; see that method's documentation.
    ///
    /// `txn_id` is `Some` only on the transactional-dedup path: when present,
    /// the `room_event_txn_dedup` marker is written *inside* the same
    /// transaction as the event (A4), so a crash can never leave a visible
    /// event without its dedup row.
    async fn send_message_inner(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        content: &serde_json::Value,
        txn_id: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        if !self
            .member_storage
            .is_member(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check membership", e))?
        {
            return Err(ApiError::forbidden("You are not a member of this room".to_string()));
        }

        let now = current_timestamp_millis();
        let now = next_event_ts(now, self.event_reader.get_max_origin_server_ts_for_room(room_id).await)?;

        // Placeholder event_id：v3+ 房间由 GraphMetadataWriter 用 reference hash 覆盖它，v1/v2 房间
        // 也会被换成生成出来的 legacy id ⇒ 它只在**写入期间**短暂存在。
        //
        // ⚠️ 但它的**形状**必须满足 `events.ck_events_event_id_format`（真 schema 上的 CHECK），
        // 该约束只接受两种形态：legacy `$<millis>$<opaque>:<server>` 或 reference hash
        // `$` + 43 字符。原先写的是 `format!("${}$placeholder", now)`，**两种都不匹配** ⇒ 真库上
        // 每次发消息都撞 23514，客户端只看到 `M_UNKNOWN: Failed to create event with graph metadata`
        // （2026-09-30 C90 实测：该形状对两条正则分别为 `f|f`；`generate_event_id()` 的产物为 `t`，
        // 且与建房创建事件的占位 id 同源 —— 见 `room/lifecycle/create_events.rs`）。
        let event_id = synapse_common::generate_event_id(&self.server_name);

        #[cfg(feature = "beacons")]
        let mut beacon_location_params =
            self.build_beacon_location_params(room_id, user_id, event_type, content, &event_id, now).await?;

        // DB-03-a: write the event and its relation (if any) in a single
        // transaction. Pre-fix, the two `create_*` calls were auto-committed
        // independently, so a relation write failure left an orphan event
        // (only `tracing::warn`, no rollback). Now both share a transaction.
        // Trade-off: a relation-write failure (e.g. FK violation against a
        // missing target event_id) now fails the whole send instead of
        // persisting an orphan and masking the structural problem as a warning.
        let mut tx = self
            .event_writer
            .pool()
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to begin send_message transaction", e))?;

        let event = match self
            .create_event(
                CreateEventParams {
                    event_id: event_id.clone(),
                    room_id: room_id.to_string(),
                    user_id: user_id.to_string(),
                    event_type: event_type.to_string(),
                    content: content.clone(),
                    state_key: None,
                    origin_server_ts: now,
                    redacts: None,
                },
                Some(&mut tx),
            )
            .await
        {
            Ok(event) => event,
            Err(e) => {
                // BE-08：同一 `txn_id` 的并发重发会在 `events` 主键上相撞。v3+ 房间的
                // event_id 是 reference hash（room_id / sender / type / content /
                // prev_events / depth / origin_server_ts 全同时得到同一个 ID），两个并发
                // 请求因此算出**同一个** event_id，后到者在这里拿到 `pk_events` 唯一键
                // 冲突 —— 这发生在下面写 dedup marker 之前，于是被包装成 500 M_UNKNOWN，
                // 尽管数据本身仍然幂等。
                //
                // `begin_txn` 在进入这里之前已确认 marker 不存在，所以此刻能查到 marker
                // 只可能是并发同 txn 的胜者：它的 marker 与事件在同一事务提交，而唯一键
                // 冲突只在它提交后才会报出 ⇒ 直接回放胜者的 event_id，返回 200。
                if let Some(txn_id) = txn_id {
                    // 必须先回滚再查：`tx` 仍占着一条池连接，而下面的查询要再借一条。
                    // 并发数达到池容量时（测试池默认 10），所有请求都持连接等第二条连接
                    // ⇒ 池耗尽死锁，30s 后集体 `PoolTimedOut`。回滚后连接立刻归还。
                    if let Err(rollback_error) = tx.rollback().await {
                        ::tracing::warn!(
                            room_id = %room_id,
                            user_id = %user_id,
                            txn_id = %txn_id,
                            error = %rollback_error,
                            "Failed to roll back aborted send_message transaction before txn dedup lookup"
                        );
                    }

                    match self.event_reader.get_event_id_by_txn(user_id, room_id, txn_id).await {
                        Ok(Some(winner)) => {
                            ::tracing::warn!(
                                room_id = %room_id,
                                user_id = %user_id,
                                txn_id = %txn_id,
                                winner_event_id = %winner,
                                error = %e,
                                "Concurrent duplicate txn detected during event write; returning the committed winner"
                            );
                            // `tx` 已在上面显式回滚（连接已归还池），这里不会提交任何行。
                            return Ok(json!({ "event_id": winner }));
                        }
                        Ok(None) => {}
                        Err(lookup_error) => {
                            // 查不到胜者不改变结论：保留原始错误上抛。
                            ::tracing::warn!(
                                room_id = %room_id,
                                user_id = %user_id,
                                txn_id = %txn_id,
                                error = %lookup_error,
                                "Failed to look up txn dedup winner after event write failure"
                            );
                        }
                    }
                }

                // `create_event` runs the third-party event admission gate, which
                // refuses with `403 M_FORBIDDEN`. Wrapping *every* failure into an
                // internal error hid that verdict behind `500 M_UNKNOWN`, so a
                // policy refusal was indistinguishable from a server fault
                // (2026-10-02, `third_party_rules_event_paths_tests`). Preserve
                // verdicts that already carry a client-facing status; only
                // unexpected failures get the "Failed to send message" context.
                return Err(if e.kind.default_http_status().is_client_error() {
                    e
                } else {
                    ApiError::internal_with_cause("Failed to send message", e)
                });
            }
        };

        // The write entry owns event identity (§4.1): it may have replaced the
        // pre-write placeholder with the v3+ reference hash, so everything that
        // keys off the event must use the ID it returned — the relation index
        // below, the beacon-location row and the value handed back to the client.
        #[cfg(feature = "beacons")]
        if let Some(params) = beacon_location_params.as_mut() {
            params.event_id = event.event_id.clone();
        }

        self.index_relation_in_tx(&mut tx, room_id, user_id, &event.event_id, content, now).await?;

        // A4: on the txn-dedup path, write the dedup marker inside the same
        // transaction as the event. Either both commit or neither does, so a
        // crash can never expose an event without its dedup row (which would
        // let a client retry create a second visible copy).
        if let Some(txn_id) = txn_id {
            if let Some(winner) =
                self.record_txn_dedup_in_tx(&mut tx, room_id, user_id, txn_id, &event.event_id).await?
            {
                // Losing txn: the event was never committed, so roll back and
                // return the winner's `event_id`. `rollback` consumes the
                // transaction, which is why it lives here rather than in the
                // helper.
                tx.rollback()
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to roll back losing txn transaction", e))?;
                return Ok(json!({ "event_id": winner }));
            }
        }

        // IMP-01（MSC2228）：声明了自毁就在同一条事务里登记调度行（策略已在处理层校验过）。
        crate::event::self_destruct::schedule_declared(&mut tx, &event.event_id, room_id, content, now).await?;

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit send_message transaction", e))?;

        // Post-commit fan-out. `create_event` skipped these when called with a
        // transaction (`should_update_summary = tx.is_none()`), but send_message
        // owns the event lifecycle here: room summary refresh, appservice event
        // dispatch and federation broadcast must run *after* the commit so a
        // rollback cannot leak a dispatched event. All three are best-effort.
        self.run_post_commit_fan_out(&event).await;

        #[cfg(feature = "beacons")]
        if let (Some(beacon_service), Some(params)) = (self.beacon_service.as_ref(), beacon_location_params) {
            beacon_service
                .report_location(params)
                .await
                .map_err(|e| ApiError::internal_with_boxed_cause("Failed to index beacon", e))?;
        }

        Ok(json!({
            "event_id": event.event_id
        }))
    }

    /// Build the beacon-location row for an `m.beacon` send, validating the
    /// referenced beacon, its liveness/expiry and the room/user rate limits.
    ///
    /// Returns `Ok(None)` for every non-beacon event. Split out of
    /// [`Self::send_message_inner`] (E9) so that function's own flow —
    /// membership → event write → relation/dedup → commit → fan-out — stays
    /// readable.
    #[cfg(feature = "beacons")]
    async fn build_beacon_location_params(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        content: &serde_json::Value,
        event_id: &str,
        now: i64,
    ) -> ApiResult<Option<synapse_storage::beacon::CreateBeaconLocationParams>> {
        if !matches!(event_type, "m.beacon" | "org.matrix.msc3672.beacon" | "org.matrix.msc3489.beacon") {
            return Ok(None);
        }
        let Some(beacon_service) = self.beacon_service.as_ref() else {
            return Err(ApiError::internal("Beacon service not configured".to_string()));
        };

        let beacon_info_id = content
            .get("m.relates_to")
            .and_then(|v| v.get("event_id"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::bad_request("Missing m.relates_to.event_id for m.beacon".to_string()))?
            .to_string();

        let location = content
            .get("m.location")
            .or_else(|| content.get("org.matrix.msc3488.location"))
            .and_then(|v| v.as_object())
            .ok_or_else(|| ApiError::bad_request("Missing m.location for m.beacon".to_string()))?;

        let uri = location
            .get("uri")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::bad_request("Missing m.location.uri".to_string()))?
            .to_string();

        let description = location.get("description").and_then(|v| v.as_str()).map(|v| v.to_string());

        let ts = content
            .get("m.ts")
            .or_else(|| content.get("org.matrix.msc3488.ts"))
            .and_then(|v| v.as_i64())
            .unwrap_or(now);

        let accuracy = crate::beacon_service::BeaconService::parse_geo_uri(&uri)
            .and_then(|(_, _, acc)| acc)
            .map(|v| v.round() as i64);

        let beacon_info = beacon_service
            .get_beacon_info(room_id, &beacon_info_id)
            .await
            .map_err(|e| ApiError::internal_with_boxed_cause("Failed to validate beacon", e))?;
        let Some(beacon_info) = beacon_info else {
            return Err(ApiError::bad_request("Referenced beacon_info does not exist".to_string()));
        };

        if !beacon_info.is_live {
            return Err(ApiError::bad_request("Referenced beacon_info is not live".to_string()));
        }
        if let Some(expires_at) = beacon_info.expires_at {
            if expires_at <= now {
                return Err(ApiError::bad_request("Referenced beacon_info has expired".to_string()));
            }
        }

        if let Some(retry_after_ms) = beacon_service
            .check_room_backpressure(room_id, now)
            .await
            .map_err(|e| ApiError::internal_with_boxed_cause("Failed to check room backpressure", e))?
        {
            return Err(ApiError::rate_limited_with_retry(retry_after_ms));
        }

        if let Some(retry_after_ms) = beacon_service
            .check_location_quota(room_id, user_id, now)
            .await
            .map_err(|e| ApiError::internal_with_boxed_cause("Failed to check beacon quota", e))?
        {
            return Err(ApiError::rate_limited_with_retry(retry_after_ms));
        }

        let latest = beacon_service
            .get_latest_location(&beacon_info_id)
            .await
            .map_err(|e| ApiError::internal_with_boxed_cause("Failed to check beacon rate limit", e))?;
        if let Some(latest) = latest {
            if ts <= latest.timestamp {
                return Err(ApiError::bad_request("Beacon location timestamp must be increasing".to_string()));
            }
            let delta = ts - latest.timestamp;
            if delta < 1000 {
                return Err(ApiError::rate_limited_with_retry((1000 - delta) as u64));
            }
        }

        Ok(Some(synapse_storage::beacon::CreateBeaconLocationParams {
            room_id: room_id.to_string(),
            event_id: event_id.to_string(),
            beacon_info_id,
            sender: user_id.to_string(),
            uri,
            description,
            timestamp: ts,
            accuracy,
            created_ts: now,
        }))
    }

    /// Index an `m.relates_to` relation inside the event's own transaction.
    ///
    /// Both writes share `tx`, so a relation failure rolls the event back
    /// instead of leaving an orphan (DB-03-a). A non-relation send is a no-op.
    /// Split out of [`Self::send_message_inner`] (E9).
    async fn index_relation_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        room_id: &str,
        user_id: &str,
        event_id: &str,
        content: &serde_json::Value,
        now: i64,
    ) -> ApiResult<()> {
        let Some(relates_to) = content.get("m.relates_to").or_else(|| content.get("relates_to")) else {
            return Ok(());
        };
        let (Some(rel_type), Some(target_event_id)) =
            (relates_to.get("rel_type").and_then(|v| v.as_str()), relates_to.get("event_id").and_then(|v| v.as_str()))
        else {
            return Ok(());
        };

        if let Err(e) = self
            .relations_storage
            .create_relation_in_tx(
                synapse_storage::relations::CreateRelationParams {
                    room_id: room_id.to_string(),
                    event_id: event_id.to_string(),
                    relates_to_event_id: target_event_id.to_string(),
                    relation_type: rel_type.to_string(),
                    sender: user_id.to_string(),
                    origin_server_ts: now,
                    content: content.clone(),
                },
                tx,
            )
            .await
        {
            // Log before tx drops (which auto-rolls-back the event).
            ::tracing::error!(
                target: "relations",
                event_id = %event_id,
                target_event_id = %target_event_id,
                error = %e,
                "Relation write failed; event will be rolled back"
            );
            return Err(ApiError::internal_with_context("Failed to send message: relation index write failed", &e));
        }
        Ok(())
    }

    /// Write the txn-dedup marker inside the event's own transaction (A4).
    ///
    /// Returns `Some(winner_event_id)` when a concurrent duplicate already
    /// committed: the caller must roll this transaction back and return the
    /// winner's `event_id`. Returns `None` when the marker was written and the
    /// caller may commit. Split out of [`Self::send_message_inner`] (E9).
    async fn record_txn_dedup_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        room_id: &str,
        user_id: &str,
        txn_id: &str,
        event_id: &str,
    ) -> ApiResult<Option<String>> {
        match self.event_writer.record_event_txn_in_tx(tx, user_id, room_id, txn_id, event_id).await {
            Ok(true) => Ok(None),
            Ok(false) => {
                // Concurrent duplicate txn: the other transaction holds the
                // marker. `ON CONFLICT DO NOTHING` only reports `false` after
                // that transaction committed, so the caller rolls ours back
                // (the event was never committed — no soft-fail needed) and
                // returns the winner's event_id.
                let winner = self
                    .event_reader
                    .get_event_id_by_txn(user_id, room_id, txn_id)
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to resolve txn race winner", e))?;
                let winner = winner
                    .ok_or_else(|| ApiError::internal("Txn dedup conflict resolved without a committed winner"))?;
                ::tracing::warn!(
                    room_id = %room_id,
                    user_id = %user_id,
                    txn_id = %txn_id,
                    winner_event_id = %winner,
                    "Concurrent duplicate txn detected; rolled back losing event"
                );
                Ok(Some(winner))
            }
            // Marker write failed: the event hasn't committed yet, so returning
            // here lets `tx` drop and auto-roll-back.
            Err(e) => Err(ApiError::internal_with_cause("Failed to record txn dedup marker", e)),
        }
    }

    /// Post-commit, best-effort fan-out for a locally-sent message: sync
    /// wake-up / worker bus / notification inbox, room-summary refresh,
    /// appservice dispatch and federation broadcast. Runs only after the commit
    /// so a rollback cannot leak a dispatched event. Failures are logged, never
    /// surfaced to the client. Split out of [`Self::send_message_inner`] (E9).
    async fn run_post_commit_fan_out(&self, event: &synapse_storage::RoomEvent) {
        // `create_event(..., Some(tx))` skipped every post-commit hook, so the
        // decorator has to be told the transaction is now committed.
        self.event_writer.on_event_committed(event).await;

        if let Err(error) =
            self.room_summary_service.queue_update(&event.room_id, &event.event_id, &event.event_type, None).await
        {
            ::tracing::warn!(error = %error, room_id = %event.room_id, "Failed to queue room summary update");
        } else if let Err(error) = self.room_summary_service.process_pending_updates(32).await {
            ::tracing::warn!(error = %error, room_id = %event.room_id, batch_size = 32_u64, "Failed to process room summary updates");
        }

        self.dispatch_appservice_event(
            &event.event_id,
            &event.room_id,
            &event.event_type,
            &event.user_id,
            &event.content,
            None,
        )
        .await;

        if let Err(e) = self.sign_and_broadcast_event(event).await {
            ::tracing::warn!(
                event_id = %event.event_id,
                room_id = %event.room_id,
                event_type = %event.event_type,
                error = %e,
                "Failed to sign and broadcast event"
            );
        }
    }

    /// ISSUE-03: 带持久化 txn 去重的发送入口。
    ///
    /// 去重语义：`room_event_txn_dedup` 表的 PRIMARY KEY (user_id, room_id,
    /// txn_id) 是唯一事实源，路由层的 1h TTL 缓存只是快路径。缓存丢失、
    /// 过期或并发双 PUT 时，重试仍返回同一 `event_id`，房间内不产生重复事件。
    ///
    /// 协议本体在 [`Self::begin_txn`] / [`Self::finish_txn`]：关系写入端点
    /// （`PUT /_matrix/vendor/v1/rooms/{room_id}/relations/…/{txn_id}`）复用同一对
    /// 方法，而不是再实现一份去重（AGENTS.md 铁律 2）。
    ///
    /// A4：消息发送路径不再走 `finish_txn`，而是在 [`Self::send_message_inner`]
    /// 里把去重 marker 与事件写在**同一个事务**内，消除「事件已可见、marker 未写」
    /// 的窗口。`finish_txn` 保留给关系端点使用。
    pub async fn send_message_with_txn(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        content: &serde_json::Value,
        txn_id: &str,
    ) -> ApiResult<serde_json::Value> {
        if let Some(existing) = self.begin_txn(user_id, room_id, txn_id).await? {
            return Ok(json!({ "event_id": existing }));
        }

        // Empty txn_id behaves like a plain send (`begin_txn` above already
        // treats it as "no txn").
        let txn = if txn_id.is_empty() { None } else { Some(txn_id) };
        self.send_message_timed(room_id, user_id, event_type, content, txn).await
    }

    /// ISSUE-03 txn 去重协议的**第一半**：查 `room_event_txn_dedup`。
    ///
    /// `Some(event_id)` ＝ `(user, room, txn)` 已经写过，调用方**必须**直接返回该事件
    /// （幂等重放），不得再创建第二个事件；`None` ＝ 首次写入，调用方创建事件后
    /// **必须**调用 [`Self::finish_txn`] 登记 marker。空 `txn_id`（调用方没有 txn）
    /// 恒返回 `None`。
    pub async fn begin_txn(&self, user_id: &str, room_id: &str, txn_id: &str) -> ApiResult<Option<String>> {
        if txn_id.is_empty() {
            return Ok(None);
        }
        self.event_reader
            .get_event_id_by_txn(user_id, room_id, txn_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to look up txn dedup record", e))
    }

    /// ISSUE-03 txn 去重协议的**第二半**：登记 marker 并处理并发。
    ///
    /// 返回调用方最终应当返回的 `event_id`（并发落败时是获胜方那条）。marker 写失败时
    /// 把本次事件 soft-fail 并报错，让重试从干净状态开始（B9）；并发落败的本地事件同样
    /// soft-fail（B-8：保留行与 FK 图，只对读路径不可见），不物理删除。
    pub async fn finish_txn(&self, user_id: &str, room_id: &str, txn_id: &str, event_id: &str) -> ApiResult<String> {
        let inserted = match self.event_writer.record_event_txn(user_id, room_id, txn_id, event_id).await {
            Ok(inserted) => inserted,
            Err(error) => {
                // The event is already committed, but without a dedup marker a
                // client retry would create a second *visible* copy (B9).  Hide
                // this event and surface the failure so the retry starts from a
                // clean slate.
                if let Err(mark_error) = self.event_writer.mark_event_soft_failed(event_id).await {
                    ::tracing::warn!(
                        room_id = %room_id,
                        user_id = %user_id,
                        txn_id = %txn_id,
                        event_id = %event_id,
                        error = %mark_error,
                        "Failed to soft-fail event after dedup marker write failure"
                    );
                }
                return Err(ApiError::internal_with_cause("Failed to record txn dedup marker", error));
            }
        };

        if !inserted {
            // 并发相同 txn：本地事件落败，返回获胜方的 event_id
            if let Some(winner) = self
                .event_reader
                .get_event_id_by_txn(user_id, room_id, txn_id)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to resolve txn race winner", e))?
            {
                if winner != event_id {
                    ::tracing::warn!(
                        room_id = %room_id,
                        user_id = %user_id,
                        txn_id = %txn_id,
                        loser_event_id = %event_id,
                        winner_event_id = %winner,
                        "Concurrent duplicate txn detected; marking losing event as soft-failed"
                    );
                    // B-8: mark the losing event as soft-failed instead of
                    // hard-deleting it.  The event row and its FK children
                    // are preserved for audit/compliance but the event is
                    // invisible to consumer read paths.
                    self.event_writer
                        .mark_event_soft_failed(event_id)
                        .await
                        .map_err(|e| ApiError::internal_with_cause("Failed to mark event soft-failed", e))?;
                    return Ok(winner);
                }
            }
        }

        Ok(event_id.to_string())
    }

    /// See [`get_room_messages`].
    pub async fn get_room_messages(
        &self,
        room_id: &str,
        user_id: &str,
        from: Option<(i64, Option<i64>)>,
        limit: i64,
        direction: &str,
    ) -> ApiResult<serde_json::Value> {
        self.get_room_messages_bounded(room_id, user_id, from, None, limit, direction).await
    }

    /// Same as [`Self::get_room_messages`] with an optional exclusive `to` bound.
    ///
    /// `to` closes the pagination interval: `dir=b` keeps only positions strictly
    /// **after** `to`, `dir=f` only positions strictly **before** it. The bound is
    /// applied in memory to the returned page (the storage cursor keeps advancing
    /// on the unfiltered page), and a truncated page reports `to` as its `end`
    /// token, so a client that keeps `to` fixed gets an empty final chunk instead
    /// of events outside the interval.
    pub async fn get_room_messages_bounded(
        &self,
        room_id: &str,
        user_id: &str,
        from: Option<(i64, Option<i64>)>,
        to: Option<(i64, Option<i64>)>,
        limit: i64,
        direction: &str,
    ) -> ApiResult<serde_json::Value> {
        let is_member = self
            .member_storage
            .is_member(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check membership", e))?;
        if !is_member {
            // BUS-23：非成员能否读房间消息，取决于房间**当前**的
            // `m.room.history_visibility`，而不是 `rooms.is_public` 投影 —— 后者只在
            // 建房 / summary 更新时写入，客户端事后改可见性会留下过期值。公开的
            // join rule 本身并不授予历史读取权，只有 `world_readable` 才允许非成员读取。
            let visibility = self.current_history_visibility(room_id).await?;
            if visibility != HistoryVisibility::WorldReadable {
                return Err(ApiError::forbidden("You are not a member of this room".to_string()));
            }
        }

        // A10：只接受 `f`/`b`，其余取值显式报错，避免非法方向被静默归一化成
        // `b` 后返回相反顺序的分页结果（HTTP 边界已校验，这里防止未来调用方绕过）。
        let normalized_direction = match direction {
            "f" => "f",
            "b" => "b",
            other => {
                return Err(ApiError::invalid_param(format!(
                    "Invalid pagination direction: expected 'f' or 'b', got '{other}'"
                )));
            }
        };

        // ISSUE-06：start token 直接回显客户端传来的游标（复合形式优先）；
        // 无游标时用房间最新事件时间戳作为起点。
        let start_token = match from {
            Some((ts, stream)) => generate_pagination_token(ts, stream),
            None => {
                let max_ts = self
                    .event_reader
                    .get_max_origin_server_ts_for_room(room_id)
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to get room stream", e))?;
                generate_pagination_token(max_ts, None)
            }
        };

        let events = self
            .event_reader
            .get_room_events_paginated_cursor(room_id, from, limit, normalized_direction)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get messages", e))?;

        // `to` closes the interval. Applied to the returned page only, for the same
        // reason as the history cut below: the cursor must keep advancing so a
        // client pinned to the same `to` reaches an empty chunk instead of looping.
        // A missing `stream_ordering` normalises to `i64::MIN`, so a legacy
        // timestamp-only token sorts before every event in that millisecond.
        let fetched_len = events.len();
        let (events, truncated) = match to {
            Some((to_ts, to_stream)) => {
                let to_pos = (to_ts, to_stream.unwrap_or(i64::MIN));
                let kept: Vec<_> = events
                    .into_iter()
                    .filter(|e| {
                        let pos = (e.origin_server_ts, e.stream_ordering.unwrap_or(i64::MIN));
                        if normalized_direction == "f" {
                            pos < to_pos
                        } else {
                            pos > to_pos
                        }
                    })
                    .collect();
                let truncated = kept.len() != fetched_len;
                (kept, truncated)
            }
            None => (events, false),
        };

        // `m.room.history_visibility`: hide whatever happened before the caller was
        // involved in the room. The cut is applied to the **returned page only** —
        // the pagination cursor below is derived from the unfiltered page, so a
        // client paging back through pre-join history still advances instead of
        // looping forever on an empty chunk.
        let cut = self.history_cut(room_id, user_id).await?;

        let event_list: Vec<serde_json::Value> = events
            .iter()
            .filter(|e| cut.allows(e.stream_ordering))
            .map(|e| {
                json!({
                    "type": e.event_type,
                    "content": e.content,
                    "sender": e.user_id,
                    "origin_server_ts": e.origin_server_ts,
                    "event_id": e.event_id
                })
            })
            .collect();

        // 页尾事件带出 stream_ordering，生成复合游标，同毫秒事件不再丢失（ISSUE-06）。
        // 被 `to` 截断时改报 bound 本身：下一次仍带同一个 `to` 的请求会得到空页，
        // 客户端据此判定区间已走完，而不是继续拿到区间外的事件。
        let end_token = match (truncated, to) {
            (true, Some((to_ts, to_stream))) => generate_pagination_token(to_ts, to_stream),
            _ => events.last().map_or_else(
                || start_token.clone(),
                |event| generate_pagination_token(event.origin_server_ts, event.stream_ordering),
            ),
        };

        Ok(json!({
            "chunk": event_list,
            "start": start_token,
            "end": end_token
        }))
    }

    /// See [`get_ephemeral_events_for_client`].
    pub async fn get_ephemeral_events_for_client(
        &self,
        room_id: &str,
        limit: i64,
    ) -> ApiResult<Vec<serde_json::Value>> {
        let now = current_timestamp_millis();
        let rows = self
            .event_reader
            .get_ephemeral_events(room_id, now, limit)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get ephemeral events", e))?;

        Ok(rows
            .into_iter()
            .map(|row| {
                let event_id = format!("$ephemeral_{}", row.stream_id);
                json!({
                    "type": row.event_type,
                    "sender": row.user_id,
                    "content": row.content,
                    "origin_server_ts": row.created_ts,
                    "stream_id": row.stream_id,
                    "event_id": event_id,
                })
            })
            .collect())
    }

    /// See [`set_typing_ephemeral_event`].
    pub async fn set_typing_ephemeral_event(
        &self,
        room_id: &str,
        user_id: &str,
        typing_user_ids: &[String],
        timeout_ms: i64,
    ) -> ApiResult<()> {
        let content = json!({
            "user_ids": typing_user_ids
        });
        let now = current_timestamp_millis();
        self.event_writer
            .upsert_ephemeral_event(room_id, user_id, "m.typing", &content, now, now, Some(now + timeout_ms))
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to store typing ephemeral event", e))
    }

    /// See [`clear_typing_ephemeral_event`].
    pub async fn clear_typing_ephemeral_event(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        self.event_writer
            .delete_ephemeral_event(room_id, "m.typing", user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to clear typing ephemeral event", e))
    }
}

/// Computes the next `origin_server_ts` for a locally created event.
///
/// `now` is the current wall-clock time; it is used as-is (BUS-29). The only
/// deviation is a monotonic floor: the result is kept strictly greater than the
/// room's current maximum so ordering survives clock skew or a clock that jumps
/// backwards. A database failure must fail the send instead of silently
/// degrading to a timestamp of `0` (CLAUDE.md §踩过的坑: never
/// `unwrap_or_default()` on DB queries).
fn next_event_ts(now: i64, max_ts: Result<i64, sqlx::Error>) -> ApiResult<i64> {
    let max_ts = max_ts.map_err(|e| ApiError::internal_with_cause("Failed to read room max origin_server_ts", e))?;
    Ok(now.max(max_ts + 1))
}

#[cfg(test)]
mod tests;
