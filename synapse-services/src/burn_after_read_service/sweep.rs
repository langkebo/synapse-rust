//! Background expiry sweep, history purge, and failure bookkeeping.

use super::*;

impl BurnAfterReadService {
    /// See [`process_expired_burns`].
    pub async fn process_expired_burns(&self) -> ApiResult<Vec<BurnEvent>> {
        let now = current_timestamp_millis();

        let expired_rows = self
            .storage
            .get_expired_burns(now, self.rollout_config.sweep_batch.max(1))
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to get expired burns", e))?;

        if expired_rows.is_empty() {
            return Ok(Vec::new());
        }

        // 这里的行还没进入终态，`state` 只有读 pending 列表时才需要填充。
        let expired: Vec<BurnEvent> = expired_rows
            .iter()
            .map(|r| BurnEvent {
                id: r.id,
                event_id: r.event_id.clone(),
                room_id: r.room_id.clone(),
                user_id: r.user_id.clone(),
                created_ts: r.created_ts,
                delete_ts: r.delete_ts,
                is_processed: r.is_processed,
                is_dead_letter: r.is_dead_letter,
                state: None,
            })
            .collect();

        // Resolve every event's original author *before* touching the queue.
        // Rows whose author cannot be resolved are not silently skipped after
        // being marked processed (P0-2): they are parked as dead letters so the
        // loss is observable and can be compensated.
        //
        // 作者解析先做一次批量查询（`= ANY($1)`），只有登记表里缺失的老数据才
        // 回退逐条读事件，避免积压时每行 2 次串行往返（P1-2）。
        let event_ids: Vec<String> = expired.iter().map(|r| r.event_id.clone()).collect();
        let mut registry_senders: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        match self.storage.get_burn_events_batch(&event_ids).await {
            Ok(rows) => {
                for row in rows {
                    registry_senders.insert(row.event_id, row.sender);
                }
            }
            Err(e) => {
                ::tracing::warn!(
                    error = %e,
                    count = event_ids.len(),
                    "批量读取焚毁登记表失败，回退逐事件解析作者"
                );
            }
        }

        let mut processed_ids: Vec<i64> = Vec::with_capacity(expired.len());
        let mut jobs: Vec<BurnRedactionJobSpec> = Vec::with_capacity(expired.len());
        let mut dead_letter_ids: Vec<i64> = Vec::new();
        // B21：审计日志必须与「真实撤回」同源。redaction 开启时日志改在撤回成功后
        // 由 `redact` 按事件读者补写，这里不再提前落库；只有 redaction 关闭
        // （客户端本地删除）时，sweep 本身才是终态，才在这里写日志。
        let mut log_entries: Vec<(String, String, String, i64)> = Vec::with_capacity(expired.len());
        for row in &expired {
            // 先解析原作者：它既是撤回身份，也是 B25 准入复核的判断依据。
            // 解析不出作者的行不是「已焚毁」，转 dead-letter 而不是静默跳过（P0-2）。
            let sender = match registry_senders.get(&row.event_id) {
                Some(sender) => Some(sender.clone()),
                None => match self.resolve_author_from_event(row).await {
                    Ok(sender) => sender,
                    Err(e) => {
                        // B31：读事件失败是瞬时错误（DB 抖动 / 装配缺失），不能当成
                        // 「作者缺失」转 dead-letter——那会让该行永久不再扫描、也
                        // 没有重放入口。保留未处理状态并累加重试退避，下一轮再试。
                        ::tracing::warn!(
                            error = %e,
                            event_id = %row.event_id,
                            room_id = %row.room_id,
                            "读取事件失败（瞬时），保留该行下轮重试，不转 dead-letter"
                        );
                        if let Err(increment_err) =
                            self.storage.increment_retry_count(&[row.id], now, &e.to_string()).await
                        {
                            ::tracing::error!(
                                error = %increment_err,
                                event_id = %row.event_id,
                                "Failed to record transient burn read failure; row stays unprocessed"
                            );
                        }
                        continue;
                    }
                },
            };
            let Some(sender) = sender else {
                ::tracing::warn!(
                    event_id = %row.event_id,
                    room_id = %row.room_id,
                    "找不到原作者，焚毁行转 dead-letter，避免永久漏删"
                );
                dead_letter_ids.push(row.id);
                continue;
            };

            // B25：以**收件人**（`row.user_id`）为主体复核准入，而不是作者。
            // 旧实现拿作者当主体：作者一退房，房间只剩 1 个 joined 成员，
            // 复核必然失格并把任务永久 `cancelled`。现在允许作者退房，只要求
            // 收件人仍在房内且房间仍是「1:1 私密 + 互为好友 + 加密」。
            // 房间已失格（解除好友 / 第三人加入 / 取消私密 / 关闭加密）就不再
            // 执行撤回：登记状态置为 `cancelled` 并标记 pending 行已处理，避免
            // 同一行每轮重复扫描。瞬时错误（DB 抖动 / 装配缺失）不取消，保留给
            // 下一轮重试。
            match self.burn_redaction_still_allowed(&row.room_id, &row.user_id, &sender).await {
                Ok(true) => {}
                Ok(false) => {
                    ::tracing::warn!(
                        event_id = %row.event_id,
                        room_id = %row.room_id,
                        "房间已不满足焚毁准入，取消该条焚毁任务"
                    );
                    // B30：取消状态必须落库后行才能标记 processed，否则客户端
                    // 既看不到 `cancelled`（读路径靠登记状态区分终态），也不会
                    // 再收到任何行，本地副本只能等 delete_ts。写失败保留该行，
                    // 与准入复核的瞬时错误一样留给下一轮重试。
                    //
                    // 老数据（或 mark-read 兜底调度的行）可能没有 `burn_events`
                    // 登记行：此时 `set_burn_event_state` 的 UPDATE 影响 0 行却
                    // 返回 Ok，取消终态会静默丢失。先按幂等语义补登记（不覆盖已有
                    // TTL/state），再写 `cancelled`。
                    if !registry_senders.contains_key(&row.event_id) {
                        let ttl_ms =
                            row.delete_ts.saturating_sub(row.created_ts).clamp(MIN_BURN_AFTER_MS, MAX_BURN_AFTER_MS);
                        if let Err(e) =
                            self.storage.register_burn_event(&row.event_id, &row.room_id, &sender, ttl_ms).await
                        {
                            ::tracing::error!(
                                error = %e,
                                event_id = %row.event_id,
                                "Failed to backfill burn event registry before cancelling; keeping the row for the next sweep"
                            );
                            self.backoff_failed_row(
                                row.id,
                                &row.event_id,
                                now,
                                "register_burn_event failed before cancel",
                            )
                            .await;
                            continue;
                        }
                    }
                    if let Err(e) = self.storage.set_burn_event_state(&row.event_id, "cancelled").await {
                        ::tracing::error!(
                            error = %e,
                            event_id = %row.event_id,
                            "Failed to mark cancelled burn event state; keeping the row for the next sweep"
                        );
                        self.backoff_failed_row(row.id, &row.event_id, now, "set_burn_event_state(cancelled) failed")
                            .await;
                        continue;
                    }
                    processed_ids.push(row.id);
                    continue;
                }
                Err(e) => {
                    ::tracing::warn!(
                        error = %e,
                        event_id = %row.event_id,
                        room_id = %row.room_id,
                        "焚毁准入复核失败，保留该行下轮重试"
                    );
                    // B37：瞬时失败同样要退避，否则状态库持续异常时这一行每轮
                    // 都被重新扫到并刷日志。
                    self.backoff_failed_row(row.id, &row.event_id, now, "eligibility re-check failed").await;
                    continue;
                }
            }

            processed_ids.push(row.id);
            if !self.rollout_config.enabled {
                log_entries.push((row.user_id.clone(), row.room_id.clone(), row.event_id.clone(), now));
            }
            jobs.push(BurnRedactionJobSpec {
                event_id: row.event_id.clone(),
                room_id: row.room_id.clone(),
                sender,
                due_ts: now,
            });
        }

        // Finalize the batch as one unit: audit log + redaction-job enqueue +
        // mark processed + dead-letter. The Postgres store commits all four in
        // a single data-modifying CTE statement, so a crash or error cannot
        // leave a row marked processed without its redaction intent (P0-1);
        // test doubles fall back to the same idempotent sequence.
        match self.storage.finalize_expired_batch(&log_entries, &processed_ids, &jobs, &dead_letter_ids).await {
            Ok(true) => {}
            Ok(false) => {
                // 另一个实例持有全局 sweep 锁：本轮空转，不计指标也不重试。
                ::tracing::info!(count = expired.len(), "另一个实例持有焚毁 sweep 锁，本轮跳过");
                return Ok(Vec::new());
            }
            Err(e) => {
                ::tracing::error!(
                    error = %e,
                    count = expired.len(),
                    "Failed to finalize expired burn batch; rows stay unprocessed and the next sweep retries"
                );
                // 瞬时数据库错误不消耗重试预算、也不转 dead-letter（P1-3）：
                // 只有「作者确实不存在」才走 dead-letter，见上面的解析分支。
                self.record_sweep_failure(now, &processed_ids, &dead_letter_ids, &e).await;
                return Ok(expired);
            }
        }

        if !dead_letter_ids.is_empty() {
            ::tracing::warn!(count = dead_letter_ids.len(), "焚毁行因找不到原作者被转入 dead-letter，需人工补偿");
        }

        // 只统计真正落库成功的条数：失败/空转不计，避免指标虚高。
        if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
            metrics.burn.record_sweep_expired(processed_ids.len());
        }

        Ok(expired)
    }

    /// 从事件本身兜底解析原作者（老数据没有 `burn_events` 登记行时）。
    ///
    /// - `Ok(Some(sender))`：解析成功；
    /// - `Ok(None)`：事件已不存在，或事件存在但没有 `sender`，即「作者确实缺失」，
    ///   调用方必须把行转入 dead-letter，而不是猜一个作者（否则读者可撤回他人消息）；
    /// - `Err`：读取本身失败（瞬时），调用方应保留该行重试，**不得**转 dead-letter。
    async fn resolve_author_from_event(&self, row: &BurnEvent) -> ApiResult<Option<String>> {
        let Some(reader) = self.event_reader.as_ref() else {
            return Err(synapse_common::ApiError::internal("burn event reader is not wired"));
        };
        match reader.get_event(&row.room_id, &row.event_id).await {
            Ok(Some(event)) => Ok(event.get("sender").and_then(|v| v.as_str()).map(str::to_owned)),
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// 记录一次 finalize 失败：累加 `retry_count`/`last_error`，并按
    /// `retry_count` 写入指数退避的 `next_retry_ts`（P1-3）。
    ///
    /// **不再**据此把行转 dead-letter：只有「作者缺失」才走 dead-letter。行保持
    /// 未处理，但到期扫描会跳过退避窗口内的行，避免每 5s 对同一批行做无效重试。
    async fn record_sweep_failure(
        &self,
        now_ms: i64,
        processed_ids: &[i64],
        dead_letter_ids: &[i64],
        error: &sqlx::Error,
    ) {
        let mut all_ids = processed_ids.to_vec();
        all_ids.extend_from_slice(dead_letter_ids);
        if all_ids.is_empty() {
            return;
        }
        if let Err(e) = self.storage.increment_retry_count(&all_ids, now_ms, &error.to_string()).await {
            ::tracing::error!(
                error = %e,
                count = all_ids.len(),
                "Failed to increment burn retry counters; rows stay unprocessed"
            );
        }
    }

    /// B37：瞬时失败的行也必须计入重试退避。`increment_retry_count` 只推后
    /// `next_retry_ts`（指数退避，有上限），不会转 dead-letter——只有作者确实
    /// 缺失才死信。否则状态库持续异常时，同一批行每轮 sweep 都会被重新扫到。
    async fn backoff_failed_row(&self, burn_id: i64, event_id: &str, now_ms: i64, error: &str) {
        if let Err(e) = self.storage.increment_retry_count(&[burn_id], now_ms, error).await {
            ::tracing::error!(
                error = %e,
                burn_id,
                event_id = %event_id,
                "记录焚毁重试退避失败，该行会在下一轮被重新扫描"
            );
        }
    }

    /// 启动时补跑一次到期扫描，走与常驻处理器相同的任务管道。
    pub async fn recover_pending_burns(self: Arc<Self>) {
        ::tracing::info!("Recovering pending burn-after-read events from database");

        let pipeline = crate::burn_after_read_service::BurnRedactionPipeline::new(self);
        match pipeline.sweep_expired().await {
            Ok(0) => ::tracing::info!(expired_count = 0, "No expired burn events to recover"),
            Ok(expired_count) => ::tracing::info!(expired_count, "Recovered expired burn events"),
            Err(e) => ::tracing::error!(error = %e, "Failed to recover expired burn events"),
        }
    }

    /// 管理端手动重放死信行（B31）：清零重试预算并立即到期，让下一轮 sweep
    /// 重新解析原作者。只处理未进入终态的死信行，返回本次重放条数。
    pub async fn replay_dead_letter_burns(&self, limit: i64) -> ApiResult<u64> {
        let replayed = self
            .storage
            .requeue_dead_letter_burns(current_timestamp_millis(), limit.max(1))
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to replay dead-letter burns", e))?;
        if replayed > 0 {
            ::tracing::info!(count = replayed, "管理员重放了阅后即焚死信任务");
        }
        Ok(replayed)
    }

    /// 管理端可见的死信列表（B36）。只列未进入终态的行。
    ///
    /// B40 过滤：`room_id` / `user_id` 精确匹配，`error_contains` 是
    /// `last_error` 的字面量子串，`after_id` 是 `id` 升序游标。
    pub async fn list_dead_letter_burns(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        error_contains: Option<&str>,
        after_id: Option<i64>,
    ) -> ApiResult<Vec<synapse_storage::burn_after_read::BurnPendingRow>> {
        self.storage
            .list_dead_letter_burns(limit.max(1), room_id, user_id, error_contains, after_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to list dead-letter burns", e))
    }

    /// 管理端可见的媒体清理死信（B36 / B40）。
    ///
    /// 先按登记时间取死信 `event_id`，再批量补 `room_id` / `user_id` /
    /// `created_at`：运维需要知道死信属于哪个会话、哪个发送者、何时登记，才能
    /// 判断能否安全重放。批量补详情时若登记行已被并发清理，则跳过该行
    /// （不影响其余死信）；返回被跳过的条数，调用方据此区分「真的没有更多」
    /// 与「这一页被并发清理打薄」。
    pub async fn list_dead_letter_media(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        after_created_at: Option<i64>,
        after_event_id: Option<&str>,
    ) -> ApiResult<(Vec<BurnMediaDeadLetter>, usize)> {
        let event_ids = self
            .storage
            .list_dead_letter_media_events(limit.max(1), room_id, user_id, after_created_at, after_event_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to list dead-letter media", e))?;
        if event_ids.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let listed = event_ids.len();

        let rows = self.storage.get_burn_events_batch(&event_ids).await.map_err(|e| {
            synapse_common::ApiError::internal_with_cause("Failed to load dead-letter media details", e)
        })?;
        let details: std::collections::HashMap<&str, &synapse_storage::burn_after_read::BurnEventRegistryRow> =
            rows.iter().map(|row| (row.event_id.as_str(), row)).collect();

        let dead_letters: Vec<BurnMediaDeadLetter> = event_ids
            .into_iter()
            .filter_map(|event_id| {
                details.get(event_id.as_str()).map(|row| BurnMediaDeadLetter {
                    event_id,
                    room_id: row.room_id.clone(),
                    user_id: row.sender.clone(),
                    created_at: row.created_at,
                })
            })
            .collect();
        let skipped = listed.saturating_sub(dead_letters.len());
        Ok((dead_letters, skipped))
    }

    /// 管理端手动重放媒体清理死信（B36）：把它们从 `media_purge_failed` 改回
    /// `redacted`，下一轮媒体清理会重新扫到。
    pub async fn replay_dead_letter_media(&self, limit: i64) -> ApiResult<u64> {
        let replayed = self
            .storage
            .requeue_dead_letter_media_events(limit.max(1))
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to replay dead-letter media", e))?;
        if replayed > 0 {
            ::tracing::info!(count = replayed, "管理员重放了阅后即焚媒体清理死信任务");
        }
        Ok(replayed)
    }

    /// Delete processed pending rows, burn audit-log rows, terminal
    /// `burn_events` registry rows and finished redaction jobs that have fallen
    /// out of their retention windows.
    ///
    /// Returns `(purged_pending, purged_log, purged_events, purged_jobs)`.
    pub async fn purge_history(&self) -> ApiResult<(u64, u64, u64, u64)> {
        let now = current_timestamp_millis();
        // 保留期全部来自 `BurnRolloutConfig`（B26），默认值与旧常量一致。
        let pending_cutoff = now - self.rollout_config.pending_retention_ms;
        let log_cutoff = now - self.rollout_config.log_retention_ms;
        let event_cutoff = now - self.rollout_config.event_retention_ms;
        let job_cutoff = now - self.rollout_config.redaction_job_retention_ms;

        // 四步都是分批 DELETE，避免小时级清理在积压时对大表长时间持锁。
        // 批大小统一由配置 `burn_purge_batch` 传入（B26），存储层不再硬编码；
        // 每一步都必须循环取批，否则一轮只能清一批、吞吐被钉死在批大小上
        // （B27）。批大小只约束单条 DELETE 的持锁行数，不约束每小时吞吐：
        // 积压时一轮内会连续取批直到清空。
        let purge_batch = self.rollout_config.purge_batch.max(1);

        // pending/log 的契约为「循环调用直到返回 0」。
        let mut purged_pending = 0u64;
        loop {
            let batch = self
                .storage
                .purge_processed_burns(pending_cutoff, purge_batch)
                .await
                .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to purge processed burns", e))?;
            purged_pending += batch;
            if batch == 0 {
                break;
            }
        }

        let mut purged_log = 0u64;
        loop {
            let batch = self
                .storage
                .purge_burn_log(log_cutoff, purge_batch)
                .await
                .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to purge burn log", e))?;
            purged_log += batch;
            if batch == 0 {
                break;
            }
        }

        // B14：先清终态登记行，再清 job。`purge_burn_events` 对 `redacted` 保留
        // 媒体引用守卫（其余终态直接清行+媒体登记，B24），`purge_redaction_jobs`
        // 保留仍为 `redacted` 的事件对应 job，因此顺序不会让媒体清理失去定位依据。
        let mut purged_events = 0u64;
        loop {
            let batch = self
                .storage
                .purge_burn_events(event_cutoff, purge_batch)
                .await
                .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to purge burn events", e))?;
            purged_events += batch;
            if batch < purge_batch as u64 {
                break;
            }
        }

        let mut purged_jobs = 0u64;
        loop {
            let batch = self
                .storage
                .purge_redaction_jobs(job_cutoff, purge_batch)
                .await
                .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to purge redaction jobs", e))?;
            purged_jobs += batch;
            if batch < purge_batch as u64 {
                break;
            }
        }

        Ok((purged_pending, purged_log, purged_events, purged_jobs))
    }

    /// See [`start_burn_processor`].
    pub async fn start_burn_processor(
        self: Arc<Self>,
        shutdown: tokio_util::sync::CancellationToken,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let mut state = self.processor_state.write().await;
        if state.is_running {
            return None;
        }
        state.is_running = true;
        drop(state);

        let service = self.clone();
        let pipeline = crate::burn_after_read_service::BurnRedactionPipeline::new(self.clone());
        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(
                service.rollout_config.sweep_interval_secs.max(1),
            ));
            let mut purge_interval = tokio::time::interval(tokio::time::Duration::from_secs(
                service.rollout_config.purge_interval_secs.max(1),
            ));

            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => {
                        ::tracing::info!("Burn-after-read processor shutting down");
                        break;
                    }
                    _ = interval.tick() => {
                        // 把一轮三阶段包进 catch_unwind：任一阶段 panic 只丢这一轮，
                        // 外层监督循环继续存活，下个 tick 自动重试（P2-9）。
                        let pass = std::panic::AssertUnwindSafe(async {
                            if shutdown.is_cancelled() {
                                return;
                            }
                            if let Err(e) = pipeline.sweep_expired().await {
                                ::tracing::error!(error = %e, "Burn processor error");
                            }
                            if shutdown.is_cancelled() {
                                return;
                            }
                            // 到期 sweep 入队后立刻在同一 tick 执行 redaction，
                            // 让「到期 → 撤回」延迟不超过一个 5s 周期。
                            match pipeline.run_jobs().await {
                                Ok(redacted) if redacted > 0 => {
                                    ::tracing::info!(count = redacted, "Burn redaction pass redacted events");
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    ::tracing::error!(error = %e, "Burn redaction error");
                                }
                            }
                            if shutdown.is_cancelled() {
                                return;
                            }
                            // 宽限期已过的撤回事件在这里清理无引用媒体。
                            match pipeline.purge_media().await {
                                Ok(purged) if purged > 0 => {
                                    ::tracing::info!(count = purged, "Burn media purge pass processed events");
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    ::tracing::error!(error = %e, "Burn media purge error");
                                }
                            }
                        });
                        if futures::FutureExt::catch_unwind(pass).await.is_err() {
                            ::tracing::error!(
                                "Burn processor pass panicked；已捕获，监督循环将在下个 tick 重试"
                            );
                        }
                    }
                    _ = purge_interval.tick() => {
                        let pass = std::panic::AssertUnwindSafe(async {
                            match service.purge_history().await {
                                Ok((purged_pending, purged_log, purged_events, purged_jobs))
                                    if purged_pending > 0
                                        || purged_log > 0
                                        || purged_events > 0
                                        || purged_jobs > 0 =>
                                {
                                    ::tracing::info!(
                                        purged_pending,
                                        purged_log,
                                        purged_events,
                                        purged_jobs,
                                        "Purged expired burn-after-read history"
                                    );
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    ::tracing::error!(error = %e, "Burn history purge error");
                                }
                            }
                        });
                        if futures::FutureExt::catch_unwind(pass).await.is_err() {
                            ::tracing::error!("Burn history purge pass panicked；已捕获，下轮重试");
                        }
                    }
                }
            }
            // 正常退出（或 select 分支结束）都复位，允许之后重新启动（P2-9）。
            service.processor_state.write().await.is_running = false;
            ::tracing::info!("Burn-after-read processor loop exited; is_running reset");
        });

        ::tracing::info!(
            interval_secs = self.rollout_config.sweep_interval_secs,
            purge_interval_secs = self.rollout_config.purge_interval_secs,
            sweep_max_rounds = self.rollout_config.sweep_max_rounds,
            processor_enabled = self.rollout_config.processor_enabled,
            redaction_enabled = self.rollout_config.enabled,
            redaction_dry_run = self.rollout_config.dry_run,
            media_grace_ms = self.rollout_config.media_grace_ms,
            "Burn-after-read processor started"
        );
        Some(handle)
    }
}
