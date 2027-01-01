//! `SynapseServer::run` 启动期 spawn 的后台任务。
//!
//! 每个方法体与原 `run()` 中对应的 `if run_global_maintenance { .. }` 分支逐行一致，
//! `tokio::spawn` 的时机与先后顺序不变；拆出只为让 `run()` 只剩启动主链。

use super::*;

/// Helper macro for pruning background tasks.
/// Each pruning operation follows the same pattern: call an async function,
/// log success with a count, or log a warning on failure.
macro_rules! prune_step {
    ($label:expr, $prune_fn:expr) => {{
        match $prune_fn.await {
            Ok(count) => {
                if count > 0 {
                    tracing::info!(
                        count = count,
                        "{}: pruned {count} expired entries",
                        $label
                    );
                }
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "{}: prune operation failed",
                    $label
                );
            }
        }
    }};
}

impl SynapseServer {
    pub(super) async fn start_scheduled_maintenance_tasks(&self) {
        self.app_state
            .services
            .federation
            .key_rotation_manager
            .start_auto_rotation(self.app_state.services.shutdown_token.clone())
            .await;
        ::tracing::info!("Starting scheduled database monitoring and maintenance tasks...");
        // 句柄有意**不** join：进程退出时 tokio runtime 会 abort 未完成任务，而
        // `drop(JoinHandle)` 是 detach（任务继续跑），所以行为与原先"丢弃返回值"完全一致。
        // 保留返回值是为了让"关闭后任务真的退出"可被测试观测 —— 见
        // `src/tasks/mod.rs::shutdown_cancels_every_task_before_first_tick` 与
        // `docs/audit/TEST_COMPROMISE_AUDIT_2026-10-25.md` §3.1.2。
        let _task_handles = self.scheduled_tasks.start_all(self.app_state.services.shutdown_token.clone());
        // P0-2: Spawn pool metrics periodic task (30s interval) to wire
        // update_pool_metrics → ServerMetrics. This restores visibility
        // into db_connections_active/idle, pool_utilization, and
        // pool_health_status for Prometheus/Grafana alerting.
        let shutdown = self.app_state.services.shutdown_token.clone();
        let server_metrics = self.app_state.services.core.server_metrics.clone();
        let database = self.scheduled_tasks.database.clone();
        let client_access_enabled = self.app_state.services.core.config.client_access.middleware_enabled();
        tokio::spawn(async move {
            use std::time::Duration;
            let mut timer = tokio::time::interval(Duration::from_secs(30));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {
                        tracing::info!("pool metrics task exiting on shutdown");
                        break;
                    }
                    _ = timer.tick() => {
                        let pool_ref = database.pool();
                        let pool_size = pool_ref.size();
                        let idle = pool_ref.num_idle() as u32;
                        let active = pool_size.saturating_sub(idle);
                        let max_size = pool_ref.options().get_max_connections();
                        let utilization = if max_size > 0 {
                            (pool_size as f64) / (max_size as f64)
                        } else {
                            0.0
                        };
                        // Health status: assume healthy if we can read pool stats.
                        // Real health is checked by the health_check task.
                        let is_healthy = true;
                        server_metrics.update_pool_metrics(
                            active as f64,
                            idle as f64,
                            utilization,
                            is_healthy,
                        );

                        // L-1：每个 stream 的当前位置（`synapse_storage_stream_current_position{stream="…"}`）。
                        // 与池指标同一循环，因此刷新时机不再取决于 admin `/statistics`
                        // 是否被访问；读到未登记的 stream 标签时记 warn —— 那是
                        // "SQL 加了 stream、指标登记表没跟上"的漂移形态。
                        match synapse_storage::stream_positions::get_stream_positions(pool_ref).await {
                            Ok(rows) => {
                                for row in rows {
                                    match synapse_common::server_metrics::StreamPosition::from_label(&row.stream) {
                                        Some(stream) => server_metrics.set_stream_position(stream, row.position),
                                        None => tracing::warn!(
                                            stream = %row.stream,
                                            "stream position metric: unregistered stream label; \
                                             add it to StreamPosition::ALL or drop it from the query"
                                        ),
                                    }
                                }
                            }
                            Err(error) => {
                                tracing::warn!(%error, "stream position metric refresh failed");
                            }
                        }
                        // 启用客户端访问控制时，周期刷新活跃安装数指标；默认 matrix_open 不查询新表。
                        if client_access_enabled {
                            let storage = synapse_storage::ClientAccessStorage::new(pool_ref.clone());
                            match storage.count_active_installations().await {
                                Ok(count) => server_metrics.update_client_access_active_installations(count),
                                Err(error) => {
                                    tracing::warn!(%error, "client access active installation metric refresh failed");
                                }
                            }
                        }
                        tracing::debug!(
                            "pool metrics updated: size={}, idle={}, active={}, max={}, util={:.3}",
                            pool_size, idle, active, max_size, utilization
                        );
                    }
                }
            }
        });
    }

    pub(super) fn spawn_retention_and_megolm_cleanup_task(&self) -> Result<(), Box<dyn std::error::Error>> {
        #[cfg(feature = "beacons")]
        let beacon_service = self.app_state.services.rooms.beacon_service.clone();
        let background_tasks_interval =
            self.app_state.services.core.config.server.background_tasks_interval.max(MIN_BACKGROUND_INTERVAL_SECS);
        let retention_service = self.app_state.services.admin.modules.retention_service.clone();
        let retention_config = self.app_state.services.core.config.retention.clone();
        let lifecycle_interval_secs = if retention_config.lifecycle_cleanup_enabled {
            retention_config.lifecycle_cleanup_interval_secs.max(background_tasks_interval)
        } else {
            background_tasks_interval
        };
        let megolm_service = self.app_state.services.e2ee.megolm_service.clone();
        let event_archive_service = self.app_state.services.admin.modules.event_archive_service.clone();
        let mut shutdown_rx0 = self
            .app_state
            .shutdown_signal
            .as_ref()
            .ok_or("shutdown signal must be wired into AppState at construction time")?
            .subscribe();

        tokio::spawn(async move {
            let mut interval_timer = tokio::time::interval(Duration::from_secs(lifecycle_interval_secs));
            interval_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = interval_timer.tick() => {
                        if retention_config.archive.enabled {
                            match event_archive_service.run_archive_cycle(&retention_config).await {
                                Ok(summary) => {
                                    if summary.processed_rooms > 0 || summary.failed_rooms > 0 {
                                        ::tracing::info!(
                                            dry_run = summary.dry_run,
                                            processed_rooms = summary.processed_rooms,
                                            exported_rows = summary.exported_rows,
                                            exported_bytes = summary.exported_bytes,
                                            deleted_rows = summary.deleted_rows,
                                            failed_rooms = summary.failed_rooms,
                                            "Event archive cycle finished"
                                        );
                                    }
                                }
                                Err(synapse_services::event_archive_service::ArchiveError::Busy) => {
                                    ::tracing::debug!("Event archive cycle skipped: previous cycle still running");
                                }
                                Err(error) => ::tracing::warn!(%error, "Event archive cycle failed"),
                            }
                        }
                        if retention_config.lifecycle_cleanup_enabled {
                            #[cfg(feature = "beacons")]
                            {
                                retention_service.run_data_lifecycle_cycle(&beacon_service, &retention_config).await;
                            }
                            #[cfg(not(feature = "beacons"))]
                            {
                                retention_service.run_data_lifecycle_cycle_no_beacons(&retention_config).await;
                            }
                        } else {
                            #[cfg(feature = "beacons")]
                            match beacon_service.cleanup_expired_beacons().await {
                                Ok(count) => {
                                    if count > 0 {
                                        ::tracing::info!("Cleaned up {} expired beacons", count);
                                    }
                                }
                                Err(error) => {
                                    ::tracing::warn!("Failed to cleanup expired beacons: {}", error);
                                }
                            }
                        }

                        // Clean up expired Megolm sessions to prevent unbounded table growth
                        match megolm_service.cleanup_expired_sessions().await {
                            Ok(count) => {
                                if count > 0 {
                                    ::tracing::info!("Cleaned up {} expired Megolm sessions", count);
                                }
                            }
                            Err(error) => {
                                ::tracing::warn!("Failed to cleanup expired Megolm sessions: {}", error);
                            }
                        }
                    }
                    _ = shutdown_rx0.recv() => {
                        ::tracing::info!("Retention/Megolm cleanup task shutting down");
                        break;
                    }
                }
            }
        });
        Ok(())
    }

    pub(super) fn spawn_background_scheduler_task(&self, shutdown_tx: &tokio::sync::broadcast::Sender<()>) {
        let mut shutdown_rx4 = shutdown_tx.subscribe();
        let bg_service = self.app_state.services.admin.modules.background_update_service.clone();
        let retention_service = self.app_state.services.admin.modules.retention_service.clone();
        let media_service = self.app_state.services.core.media_service.clone();
        let room_service = self.app_state.services.rooms.room_service.clone();
        let event_broadcaster = self.app_state.services.core.event_broadcaster.clone();
        let remote_media_lifetime = self.app_state.services.core.config.server.remote_media_lifetime;
        let archive_enabled = self.app_state.services.core.config.retention.archive.enabled;
        let local_media_lifetime = self.app_state.services.core.config.server.local_media_lifetime;
        let configured_bg_interval = self.app_state.services.core.config.server.background_tasks_interval;
        let bg_tick_secs =
            if configured_bg_interval > 0 { configured_bg_interval } else { BACKGROUND_TASK_INTERVAL_SECS };
        let configured_fed_retry = self.app_state.services.core.config.server.federation_retry_max_count;
        let fed_retry_threshold =
            if configured_fed_retry > 0 { configured_fed_retry } else { FEDERATION_RETRY_MAX_COUNT };
        let mut media_cleanup_counter: u64 = 0;
        let mut federation_retry_counter: u64 = 0;
        tokio::spawn(async move {
            if let Err(e) = media_service.cleanup_stale_uploads().await {
                ::tracing::warn!("Upload temp cleanup at startup failed: {e}");
            }
            // C1（§19.5 批次 C）：启动时先重放 `federation_queue` 里遗留的 pending 事务。
            // 内存重试队列启动时恒为空 ⇒ 不重放则重启前的失败事务"留痕即丢"。
            match event_broadcaster.replay_pending_transactions().await {
                Ok(n) if n > 0 => {
                    ::tracing::info!("Federation replay: {} pending transactions re-queued at startup", n);
                }
                Err(e) => ::tracing::warn!("Federation replay at startup failed: {}", e),
                _ => {}
            }
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(bg_tick_secs));
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        if let Err(e) = bg_service.retry_failed().await {
                            ::tracing::warn!("Background update retry failed: {}", e);
                        }
                        if let Err(e) = bg_service.cleanup_expired_locks().await {
                            ::tracing::warn!("Background lock cleanup failed: {}", e);
                        }
                        if !archive_enabled {
                            if let Err(e) = retention_service.run_scheduled_cleanups().await {
                                ::tracing::warn!("Retention cleanup failed: {}", e);
                            }
                        }
                        room_service.run_sticky_catch_up_tick().await;
                        media_cleanup_counter += 1;
                        if media_cleanup_counter >= 60 {
                            media_cleanup_counter = 0;
                            if remote_media_lifetime > 0 {
                                let cutoff_ts = current_timestamp_millis() - (remote_media_lifetime as i64 * 1000);
                                if let Err(e) = media_service.purge_media_cache(cutoff_ts).await {
                                    ::tracing::warn!("Remote media cleanup failed: {}", e);
                                }
                            }
                            if local_media_lifetime > 0 {
                                let cutoff_ts = current_timestamp_millis() - (local_media_lifetime as i64 * 1000);
                                if let Err(e) = media_service.purge_media_cache(cutoff_ts).await {
                                    ::tracing::warn!("Local media cleanup failed: {}", e);
                                }
                            }
                            // M-3: `cleanup_old_thumbnails` 此前全仓无调用者，缩略图
                            // 目录只增不减。与媒体清理同一节奏（约每 60 个 tick）执行。
                            if let Err(e) = media_service.cleanup_old_thumbnails(THUMBNAIL_RETENTION_DAYS).await {
                                ::tracing::warn!("Thumbnail cleanup failed: {}", e);
                            }
                            if let Err(e) =
                                media_service.cleanup_stale_upload_temp_files(std::time::Duration::from_secs(3600)).await
                            {
                                ::tracing::warn!("Upload temp cleanup failed: {}", e);
                            }
                        }
                        federation_retry_counter += 1;
                        if federation_retry_counter >= fed_retry_threshold {
                            federation_retry_counter = 0;
                            // C1：先重放遗留 pending 行（远端重连后补发缺失事务），再重试内存队列。
                            if let Err(e) = event_broadcaster.replay_pending_transactions().await {
                                ::tracing::warn!("Federation replay failed: {}", e);
                            }
                            if let Ok(retried) = event_broadcaster.retry_pending_transactions().await {
                                if retried > 0 {
                                    ::tracing::info!("Federation retry: {} transactions retried", retried);
                                }
                            }
                        }
                    }
                    _ = shutdown_rx4.recv() => {
                        ::tracing::info!("Background task scheduler shutting down");
                        break;
                    }
                }
            }
        });
    }

    /// IMP-01（MSC2228）：到期自毁事件的抹除循环。
    ///
    /// 独立成 task 而不是并进 `spawn_background_scheduler_task`：自毁的间隔是秒级
    /// （`self_destruct.sweep_interval_secs`，默认 5s），挤进分钟级的批量 tick 会让
    /// "到期"退化成"最迟一分钟后"，客户端看到的销毁时刻就与它声明的 `expiry_ts` 不符。
    pub(super) fn spawn_self_destruct_task(&self, shutdown_tx: &tokio::sync::broadcast::Sender<()>) {
        let config = self.app_state.services.core.config.self_destruct.clone();
        let messaging = self.app_state.services.rooms.room_service.messaging().clone();
        tokio::spawn(synapse_services::event::self_destruct::run_sweeper(messaging, config, shutdown_tx.subscribe()));
    }

    pub(super) fn spawn_pending_parting_task(&self, shutdown_tx: &tokio::sync::broadcast::Sender<()>) {
        let deactivation_service = self.app_state.services.account.account_deactivation_service.clone();
        let parting_notify = deactivation_service.pending_parting_notify();
        let configured_bg_interval = self.app_state.services.core.config.server.background_tasks_interval;
        let parting_tick_secs =
            if configured_bg_interval > 0 { configured_bg_interval } else { BACKGROUND_TASK_INTERVAL_SECS };
        let mut shutdown_rx_parting = shutdown_tx.subscribe();
        tokio::spawn(async move {
            // Restart recovery: upstream registers `_start_user_parting` with
            // `call_when_running`, so an unfinished parting survives a restart.
            if let Err(error) = deactivation_service.process_pending_parts().await {
                ::tracing::warn!("Pending account parting at startup failed; will retry: {}", error);
            }

            // The startup pass above already drained once; don't repeat it on
            // the immediate first tick.
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(parting_tick_secs));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await;

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        if let Err(error) = deactivation_service.process_pending_parts().await {
                            ::tracing::warn!("Pending account parting failed; will retry: {}", error);
                        }
                    }
                    _ = parting_notify.notified() => {
                        if let Err(error) = deactivation_service.process_pending_parts().await {
                            ::tracing::warn!("Pending account parting (woken) failed; will retry: {}", error);
                        }
                    }
                    _ = shutdown_rx_parting.recv() => {
                        ::tracing::info!("Pending account parting task shutting down");
                        break;
                    }
                }
            }
        });
    }

    pub(super) fn spawn_dehydrated_device_cleanup_task(&self, shutdown_tx: &tokio::sync::broadcast::Sender<()>) {
        let mut shutdown_rx5 = shutdown_tx.subscribe();
        let dehydrated_service = self.app_state.services.e2ee.dehydrated_device_service.clone();
        let dehydrated_cleanup_interval_secs =
            self.app_state.services.core.config.server.dehydrated_device_cleanup_interval_secs;
        let cleanup_interval = dehydrated_device_cleanup_interval(dehydrated_cleanup_interval_secs);
        let server_metrics = self.app_state.services.core.server_metrics.clone();
        tokio::spawn(async move {
            let mut interval_timer = tokio::time::interval(cleanup_interval);
            interval_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval_timer.tick().await; // skip immediate tick after startup

            loop {
                tokio::select! {
                    _ = interval_timer.tick() => {
                        server_metrics.dehydrated_device_cleanup_total.inc();
                        let start_time = Instant::now();
                        match dehydrated_service.sweep_expired().await {
                            Ok(0) => ::tracing::debug!(
                                message = "Dehydrated device cleanup task: no expired devices found for sweep"
                            ),
                            Ok(n) => {
                                ::tracing::info!(
                                    message = "Swept expired dehydrated device(s)",
                                    devices_swept = n
                                );
                                server_metrics.dehydrated_device_cleaned_total.inc_by(n);
                            }
                            Err(e) => {
                                ::tracing::warn!(
                                    message = "Dehydrated device expiry sweep failed",
                                    error = %e
                                );
                                server_metrics.dehydrated_device_cleanup_errors_total.inc();
                            }
                        }
                        server_metrics.dehydrated_device_cleanup_duration.observe(start_time.elapsed().as_millis() as f64);
                    }
                    _ = shutdown_rx5.recv() => {
                        ::tracing::info!("Dehydrated device cleanup task shutting down");
                        break;
                    }
                }
            }
        });
    }

    pub(super) fn spawn_megolm_cleanup_task(&self, shutdown_tx: &tokio::sync::broadcast::Sender<()>) {
        let mut shutdown_rx6 = shutdown_tx.subscribe();
        // Megolm session expiry cleanup: periodically delete expired megolm
        // sessions to prevent unbounded growth of the megolm_sessions table.
        // Expired sessions should be cleaned up
        // automatically. Runs every 6 hours by default.
        let key_rotation_storage = self.app_state.services.core.key_rotation_storage.clone();
        let configured_megolm_secs = self.app_state.services.core.config.server.megolm_cleanup_interval_secs;
        let megolm_interval_secs =
            if configured_megolm_secs > 0 { configured_megolm_secs } else { MEGOLM_CLEANUP_INTERVAL_SECS };
        tokio::spawn(async move {
            let mut interval_timer = tokio::time::interval(tokio::time::Duration::from_secs(megolm_interval_secs));
            interval_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval_timer.tick().await; // skip immediate tick after startup

            loop {
                tokio::select! {
                    _ = interval_timer.tick() => {
                        match key_rotation_storage.delete_expired_sessions().await {
                            Ok(0) => {
                                ::tracing::debug!("Megolm session cleanup: no expired sessions found");
                            }
                            Ok(n) => {
                                ::tracing::info!(
                                    deleted_sessions = n,
                                    "Megolm session cleanup: deleted expired sessions"
                                );
                            }
                            Err(e) => {
                                ::tracing::warn!(
                                    error = %e,
                                    "Megolm session cleanup failed"
                                );
                            }
                        }
                    }
                    _ = shutdown_rx6.recv() => {
                        ::tracing::info!("Megolm session cleanup task shutting down");
                        break;
                    }
                }
            }
        });
    }

    pub(super) async fn spawn_server_megolm_rotation_task(&self) {
        // 服务端 megolm 轮换执行器（审计 §11.16 / M-05 的"接写者"）。
        //
        // Matrix 把 megolm 轮换定为**客户端**义务，服务端侧 megolm 只在 bridge /
        // server-side-Megolm 场景成立 —— 所以本任务**默认不启动**：
        // `server.megolm_device_id` 未配置即视为"本部署不持有服务端 megolm 会话"。
        // 这正是 fail-closed：不猜、不落合成设备号（§11.15.3）。
        //
        // 未配置时**不再单独打日志**：启动时的 security_audit 行（`server_holds_no_room_keys`，INFO）
        // 已说明同一件事。原先这里额外打一条 WARN，把"默认配置的预期状态"写成告警，每次部署都印一遍。
        //
        // 只由维护节点跑（`run_global_maintenance`）⇒ 多进程部署下只有一个写入者，
        // 不会两个进程对同一房间重复轮换。
        let megolm_device_id = self.app_state.services.core.config.server.megolm_device_id.clone();
        if let Some(device_id) = megolm_device_id {
            let rotation_service = std::sync::Arc::new(
                synapse_e2ee::key_rotation::KeyRotationService::new_with_db_config(
                    std::sync::Arc::new(self.app_state.services.e2ee.megolm_service.clone()),
                    std::sync::Arc::new(self.app_state.services.core.key_rotation_storage.clone()),
                    synapse_e2ee::key_rotation::KeyRotationConfig::default(),
                )
                .await,
            );
            synapse_e2ee::key_rotation::forward::install(rotation_service.clone());
            let shutdown = self.app_state.services.shutdown_token.clone();
            tokio::spawn(async move {
                let mut interval_timer = tokio::time::interval(Duration::from_secs(MEGOLM_ROTATION_INTERVAL_SECS));
                interval_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                interval_timer.tick().await; // skip immediate tick after startup

                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => {
                            ::tracing::info!("Server-side megolm rotation task shutting down");
                            break;
                        }
                        _ = interval_timer.tick() => {
                            // 每轮重读 `key_rotation_config`：`PUT/POST
                            // /_matrix/vendor/v1/keys/rotation/config` 写的就是那张表，
                            // 不重读则阈值改动要重启才生效。
                            if let Err(error) = rotation_service.reload_config().await {
                                ::tracing::warn!(
                                    %error,
                                    "Failed to reload key rotation config; using the in-memory snapshot"
                                );
                            }
                            match rotation_service.sweep_rotations(&device_id).await {
                                Ok(sweep) if sweep.rotated > 0 || sweep.failed > 0 => {
                                    ::tracing::info!(
                                        candidates = sweep.candidates,
                                        rotated = sweep.rotated,
                                        failed = sweep.failed,
                                        %device_id,
                                        "Server-side megolm rotation sweep completed"
                                    );
                                }
                                Ok(_) => {
                                    ::tracing::debug!(
                                        "Server-side megolm rotation sweep: no session needed rotation"
                                    );
                                }
                                Err(error) => {
                                    ::tracing::warn!(%error, "Server-side megolm rotation sweep failed");
                                }
                            }
                        }
                    }
                }
            });
        }
    }

    pub(super) fn spawn_table_pruning_task(&self, shutdown_tx: &tokio::sync::broadcast::Sender<()>) {
        let mut shutdown_rx7 = shutdown_tx.subscribe();
        // Background pruning of append-only / stale tables to prevent
        // disk bloat on long-running instances. Prunes:
        //   - device_lists_changes older than 30 days
        //   - presence records inactive beyond the presence prune timeout
        //   - one-time keys that are used or older than 7 days
        //   - to-device messages queued for a device that never collected
        //     them (`retention.to_device_retention_days`, PERF-01)
        // Runs daily.
        let pruning_pool = self.app_state.services.account.user_storage.pool().clone();
        let configured_pruning_secs = self.app_state.services.core.config.server.pruning_interval_secs;
        let to_device_retention_days = self.app_state.services.core.config.retention.to_device_retention_days as i64;
        let pruning_interval_secs =
            if configured_pruning_secs > 0 { configured_pruning_secs } else { PRUNING_INTERVAL_SECS };
        let key_request_service = self.app_state.services.e2ee.key_request_service.clone();
        let key_rotation_storage = self.app_state.services.core.key_rotation_storage.clone();
        tokio::spawn(async move {
            let mut interval_timer = tokio::time::interval(Duration::from_secs(pruning_interval_secs));
            interval_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval_timer.tick().await; // skip immediate tick after startup

            loop {
                tokio::select! {
                    _ = interval_timer.tick() => {
                        prune_step!("device list changes", synapse_storage::pruning::prune_old_device_list_changes(&pruning_pool, synapse_storage::pruning::DEVICE_LIST_CHANGES_RETENTION_DAYS));

                        prune_step!("device list stream", synapse_storage::pruning::prune_old_device_lists_stream(&pruning_pool));

                        prune_step!("presence", synapse_storage::pruning::prune_expired_presence(&pruning_pool));

                        prune_step!("one-time keys", synapse_storage::pruning::prune_expired_one_time_keys(&pruning_pool));

                        // Extended pruning for append-only tables.
                        prune_step!("to-device transactions", synapse_storage::pruning::prune_old_to_device_transactions(&pruning_pool));

                        // PERF-01: `0` disables it.
                        prune_step!("to-device messages", synapse_storage::pruning::prune_old_to_device_messages(&pruning_pool, to_device_retention_days));

                        // The worker bus is one row per room event in worker deployments.
                        prune_step!("worker events", synapse_storage::pruning::prune_old_worker_events(&pruning_pool));

                        prune_step!("token blacklist", synapse_storage::pruning::prune_expired_token_blacklist(&pruning_pool));

                        prune_step!("federation queue", synapse_storage::pruning::prune_old_federation_queue(&pruning_pool));

                        prune_step!("quarantined media changes", synapse_storage::pruning::prune_old_quarantined_media_changes(&pruning_pool));
                        prune_step!("notifications", synapse_storage::pruning::prune_old_notifications(&pruning_pool));

                        // STO-08: append-only tables with no prior delete path.
                        prune_step!("event receipts stream", synapse_storage::pruning::prune_old_event_receipts_stream(&pruning_pool));
                        prune_step!("module execution logs", synapse_storage::pruning::prune_old_module_execution_logs(&pruning_pool));
                        prune_step!("spam check results", synapse_storage::pruning::prune_old_spam_check_results(&pruning_pool));
                        prune_step!("e2ee key requests (7d)", key_request_service.cleanup_old_requests(7 * 24)); // P2-3：此前无任何清理路径
                        prune_step!("key rotation pending", key_rotation_storage.prune_expired_pending()); // P2-2：只置位从不清除
                    }
                    _ = shutdown_rx7.recv() => {
                        ::tracing::info!("Database pruning task shutting down");
                        break;
                    }
                }
            }
        });
    }
}
