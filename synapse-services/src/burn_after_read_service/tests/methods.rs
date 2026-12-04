//! Per-method service coverage (settings, pending rows, stats, resolution).

use async_trait::async_trait;

use super::*;

#[tokio::test]
async fn set_burn_enabled_calls_storage_set_settings() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store.clone());
    svc.set_burn_enabled("@alice:ex.com", "!room:ex.com", true, 60_000).await.unwrap();
    let calls = store.state.lock().expect("mutex poisoned").set_settings_calls.clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "@alice:ex.com");
    assert_eq!(calls[0].1, "!room:ex.com");
    assert!(calls[0].2);
    assert_eq!(calls[0].3, 60_000);
}

#[tokio::test]
async fn get_burn_settings_returns_none_when_unconfigured() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store);
    let result = svc.get_burn_settings("!room:ex.com").await.unwrap();
    assert!(result.is_none());
}

#[tokio::test]
async fn get_burn_settings_returns_some_when_configured() {
    let store = Arc::new(FakeBurnStore::with_settings(BurnSettingsRow {
        user_id: "@alice:ex.com".into(),
        room_id: "!room:ex.com".into(),
        is_enabled: true,
        burn_after_ms: 30_000,
        created_ts: 0,
        updated_ts: None,
    }));
    let svc = make_service(store);
    let result = svc.get_burn_settings("!room:ex.com").await.unwrap();
    let settings = result.expect("settings should be Some");
    assert!(settings.is_enabled);
    assert_eq!(settings.burn_after_ms, 30_000);
}

#[tokio::test]
async fn get_pending_burns_returns_empty_when_none() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store);
    let result = svc.get_pending_burns("@alice:ex.com", "!room:ex.com").await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn get_pending_burns_maps_rows_to_burn_events() {
    let store = Arc::new(FakeBurnStore::with_pending_burns(vec![BurnPendingRow {
        id: 7,
        user_id: "@alice:ex.com".into(),
        room_id: "!room:ex.com".into(),
        event_id: "$event1:ex.com".into(),
        created_ts: 100,
        delete_ts: 200,
        is_processed: false,
        retry_count: 0,
        last_error: None,
        is_dead_letter: false,
    }]));
    let svc = make_service(store);
    let result = svc.get_pending_burns("@alice:ex.com", "!room:ex.com").await.unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].id, 7);
    assert_eq!(result[0].event_id, "$event1:ex.com");
    assert_eq!(result[0].delete_ts, 200);
}

/// B29：房间失格后 sweep 会把任务置 cancelled 并把行标成 processed。读路径若
/// 继续 403，客户端就永远看不到这些行，本地副本会留到 delete_ts 之后。
#[tokio::test]
async fn ineligible_room_can_still_read_pending_burns() {
    let store = Arc::new(FakeBurnStore::with_pending_burns(vec![BurnPendingRow {
        id: 8,
        user_id: "@alice:ex.com".into(),
        room_id: "!room:ex.com".into(),
        event_id: "$event8:ex.com".into(),
        created_ts: 100,
        delete_ts: 200,
        is_processed: true,
        retry_count: 0,
        last_error: None,
        is_dead_letter: false,
    }]));
    let svc = BurnAfterReadService::new(store).with_eligibility(Arc::new(DenyRoomEligibility));

    let rows = svc
        .get_pending_burns("@alice:ex.com", "!room:ex.com")
        .await
        .expect("the read path must stay available after eligibility loss");

    assert_eq!(rows.len(), 1);
    assert!(rows[0].is_processed, "a cancelled burn is observable as processed so the client can purge it");
}

#[tokio::test]
async fn cancel_burn_calls_storage_cancel_burn() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store.clone());
    svc.cancel_burn("@alice:ex.com", "!room:ex.com", "$event:ex.com").await.unwrap();
    let calls = store.state.lock().expect("mutex poisoned").cancel_burn_calls.clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].2, "$event:ex.com");
}

/// B35：0 行更新（消息不存在 / 已取消 / 已处理）必须返回 404，而不是假成功。
#[tokio::test]
async fn cancel_burn_without_a_matching_row_returns_not_found() {
    let store = Arc::new(FakeBurnStore::new());
    store.state.lock().expect("mutex poisoned").cancel_burn_result = false;
    let svc = make_service(store);

    let err = svc
        .cancel_burn("@alice:ex.com", "!room:ex.com", "$event:ex.com")
        .await
        .expect_err("a no-op cancel must not report success");

    assert_eq!(err.kind, synapse_common::ApiErrorKind::NotFound);
}

#[tokio::test]
async fn schedule_burn_passes_now_plus_burn_after_as_delete_ts() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store.clone());
    let result = svc.schedule_burn("@alice:ex.com", "!room:ex.com", "$event:ex.com", 5_000).await.unwrap();
    let calls = store.state.lock().expect("mutex poisoned").schedule_burn_calls.clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].2, "$event:ex.com");
    // The service must return the *stored* delete_ts so the client can show
    // the real deadline (which may be earlier than now + burn_after_ms when
    // an existing row is kept).
    assert_eq!(result, calls[0].3);
    // delete_ts should be roughly now + 5_000 (allow 2s skew for test latency)
    let now = current_timestamp_millis();
    let delete_ts = calls[0].3;
    assert!(delete_ts >= now + 4_900 && delete_ts <= now + 5_100, "delete_ts={delete_ts}, now+5000={}", now + 5_000);
}

#[tokio::test]
async fn set_user_default_calls_storage_set_user_default() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store.clone());
    svc.set_user_default("@alice:ex.com", 120_000).await.unwrap();
    let calls = store.state.lock().expect("mutex poisoned").set_user_default_calls.clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "@alice:ex.com");
    assert_eq!(calls[0].1, 120_000);
}

#[tokio::test]
async fn get_user_stats_maps_row_to_burn_stats() {
    let store =
        Arc::new(FakeBurnStore::with_stats(BurnStatsRow { total_burned: 5, total_pending: 2, rooms_enabled: 3 }));
    let svc = make_service(store);
    let stats = svc.get_user_stats("@alice:ex.com").await.unwrap();
    assert_eq!(stats.total_burned, 5);
    assert_eq!(stats.total_pending, 2);
    assert_eq!(stats.rooms_enabled, 3);
}

#[tokio::test]
async fn process_expired_burns_with_no_expired_returns_empty() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store);
    let result = svc.process_expired_burns().await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn process_expired_burns_with_expired_rows_marks_and_logs_each() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![
        BurnPendingRow {
            id: 1,
            user_id: "@alice:ex.com".into(),
            room_id: "!room:ex.com".into(),
            event_id: "$event1:ex.com".into(),
            created_ts: 100,
            delete_ts: 200,
            is_processed: false,
            retry_count: 0,
            last_error: None,
            is_dead_letter: false,
        },
        BurnPendingRow {
            id: 2,
            user_id: "@bob:ex.com".into(),
            room_id: "!room2:ex.com".into(),
            event_id: "$event2:ex.com".into(),
            created_ts: 150,
            delete_ts: 250,
            is_processed: false,
            retry_count: 0,
            last_error: None,
            is_dead_letter: false,
        },
    ]));
    let svc = make_service(store.clone());
    {
        // sweep 需在入队前解析原作者；未登记会被判死信而不是标 processed。
        let mut s = store.state.lock().expect("mutex poisoned");
        s.burn_event_senders.insert("$event1:ex.com".into(), "@bob:ex.com".into());
        s.burn_event_senders.insert("$event2:ex.com".into(), "@bob:ex.com".into());
    }
    let expired = svc.process_expired_burns().await.unwrap();
    assert_eq!(expired.len(), 2);
    assert_eq!(expired[0].event_id, "$event1:ex.com");
    assert_eq!(expired[1].event_id, "$event2:ex.com");

    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(s.mark_processed_calls.len(), 2, "each expired row must be marked processed");
    assert!(s.mark_processed_calls.contains(&1));
    assert!(s.mark_processed_calls.contains(&2));
    assert_eq!(s.log_burned_calls.len(), 2, "each expired row must be logged");
    assert_eq!(s.log_burned_calls[0].0, "@alice:ex.com");
    assert_eq!(s.log_burned_calls[1].0, "@bob:ex.com");
}

#[tokio::test]
async fn delete_burned_message_only_writes_audit_and_never_redacts_the_event() {
    // Plan B: a burn is a per-reader deadline, not a room-wide deletion.
    // The service must record the burn in the audit log and leave the
    // shared room event untouched.
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store.clone());
    svc.delete_burned_message("@alice:ex.com", "!room:ex.com", "$event:ex.com").await.unwrap();
    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(s.log_burned_calls.len(), 1, "log_burned_event must be called");
    assert_eq!(s.log_burned_calls[0].0, "@alice:ex.com");
    assert_eq!(s.log_burned_calls[0].2, "$event:ex.com");
    assert!(s.mark_processed_calls.is_empty(), "delete_burned_message must not touch the pending burn row");
}

#[tokio::test]
async fn recover_pending_burns_with_no_expired_logs_nothing_and_does_not_panic() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store);
    // recover_pending_burns returns () — just verify it doesn't panic.
    svc.recover_pending_burns().await;
}

#[tokio::test]
async fn recover_pending_burns_with_expired_processes_them() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![BurnPendingRow {
        id: 42,
        user_id: "@alice:ex.com".into(),
        room_id: "!room:ex.com".into(),
        event_id: "$event:ex.com".into(),
        created_ts: 0,
        delete_ts: 0,
        is_processed: false,
        retry_count: 0,
        last_error: None,
        is_dead_letter: false,
    }]));
    let svc = make_service(store.clone());
    store
        .state
        .lock()
        .expect("mutex poisoned")
        .burn_event_senders
        .insert("$event:ex.com".into(), "@alice:ex.com".into());
    svc.recover_pending_burns().await;
    let s = store.state.lock().expect("mutex poisoned");
    assert!(s.mark_processed_calls.contains(&42), "expired burn must be processed during recovery");
}

#[tokio::test]
async fn resolve_burn_after_ms_prefers_the_explicit_value() {
    let store = Arc::new(FakeBurnStore::with_user_default(300_000));
    let svc = make_service(store);

    let resolved = svc.resolve_burn_after_ms("@alice:ex.com", Some(1_000)).await.unwrap();
    assert_eq!(resolved, 1_000, "an explicit request value must not be overridden by the stored default");
}

#[tokio::test]
async fn resolve_burn_after_ms_uses_the_stored_user_default() {
    let store = Arc::new(FakeBurnStore::with_user_default(300_000));
    let svc = make_service(store);

    let resolved = svc.resolve_burn_after_ms("@alice:ex.com", None).await.unwrap();
    assert_eq!(resolved, 300_000, "the value written by PUT /user/burn/config must be read back");
}

#[tokio::test]
async fn resolve_burn_after_ms_falls_back_to_the_constant() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store);

    let resolved = svc.resolve_burn_after_ms("@alice:ex.com", None).await.unwrap();
    assert_eq!(resolved, DEFAULT_BURN_AFTER_MS);
}

fn queued_redaction_job(event_id: &str) -> synapse_storage::BurnRedactionJobRow {
    synapse_storage::BurnRedactionJobRow {
        id: 1,
        event_id: event_id.into(),
        room_id: "!room:ex.com".into(),
        sender: "@alice:ex.com".into(),
        due_ts: 0,
        retry_count: 0,
        last_error: None,
        state: "queued".into(),
        created_at: 0,
    }
}

#[tokio::test]
async fn dry_run_defers_job_without_redacting() {
    let store = Arc::new(FakeBurnStore::new());
    store.state.lock().expect("mutex poisoned").redaction_jobs.push(queued_redaction_job("$e1"));
    let redactor = Arc::new(RecordingRedactor::default());
    let svc = BurnAfterReadService::new(store.clone()).with_redactor(redactor.clone()).with_rollout_config(
        BurnRolloutConfig { enabled: true, dry_run: true, media_grace_ms: 86_400_000, ..Default::default() },
    );

    let redacted = svc.process_burn_redactions().await.unwrap();

    assert!(redacted.is_empty(), "dry-run must report nothing as actually redacted");
    assert!(redactor.calls.lock().expect("mutex poisoned").is_empty(), "dry-run must not call the redactor");
    assert_eq!(
        store.state.lock().expect("mutex poisoned").redaction_jobs[0].state,
        "dry_run",
        "B12: dry-run must defer the job instead of finishing it, so disabling dry-run can still burn it"
    );
}

#[tokio::test]
async fn disabling_dry_run_requeues_and_redacts_deferred_jobs() {
    let store = Arc::new(FakeBurnStore::new());
    {
        let mut s = store.state.lock().expect("mutex poisoned");
        let mut job = queued_redaction_job("$e1");
        // 模拟上一轮 dry-run 消费过的 job。
        job.state = "dry_run".into();
        s.redaction_jobs.push(job);
    }
    let redactor = Arc::new(RecordingRedactor::default());
    let svc = BurnAfterReadService::new(store.clone())
        .with_eligibility(Arc::new(AllowAllEligibility))
        .with_redactor(redactor.clone())
        .with_rollout_config(BurnRolloutConfig {
            enabled: true,
            dry_run: false,
            media_grace_ms: 0,
            ..Default::default()
        });

    let redacted = svc.process_burn_redactions().await.unwrap();

    assert_eq!(redacted, vec!["$e1".to_string()], "B12: deferred dry-run jobs must burn once dry-run is off");
    assert_eq!(redactor.calls.lock().expect("mutex poisoned").len(), 1);
    assert_eq!(store.state.lock().expect("mutex poisoned").redaction_jobs[0].state, "done");
}

#[tokio::test]
async fn disabled_switch_leaves_queued_jobs_untouched() {
    let store = Arc::new(FakeBurnStore::new());
    store.state.lock().expect("mutex poisoned").redaction_jobs.push(queued_redaction_job("$e1"));
    let redactor = Arc::new(RecordingRedactor::default());
    let svc = BurnAfterReadService::new(store.clone()).with_redactor(redactor.clone()).with_rollout_config(
        BurnRolloutConfig { enabled: false, dry_run: false, media_grace_ms: 0, ..Default::default() },
    );

    let redacted = svc.process_burn_redactions().await.unwrap();

    assert!(redacted.is_empty());
    assert!(redactor.calls.lock().expect("mutex poisoned").is_empty());
    assert_eq!(
        store.state.lock().expect("mutex poisoned").redaction_jobs[0].state,
        "queued",
        "the rollback switch must not claim or finish jobs"
    );
}

/// B15：入队后房间失格时，撤回执行器必须取消任务而不是继续焚毁。
struct DenyRoomEligibility;

#[async_trait]
impl BurnEligibilitySource for DenyRoomEligibility {
    async fn gather(&self, _room_id: &str, _user_id: &str) -> synapse_common::ApiResult<BurnRoomFacts> {
        Err(synapse_common::ApiError::forbidden("burn_after_read_requires_two_members".to_string()))
    }
}

#[tokio::test]
async fn ineligible_room_cancels_redaction_job_without_redacting() {
    let store = Arc::new(FakeBurnStore::new());
    store.state.lock().expect("mutex poisoned").redaction_jobs.push(queued_redaction_job("$e1"));
    let redactor = Arc::new(RecordingRedactor::default());
    let svc = BurnAfterReadService::new(store.clone())
        .with_eligibility(Arc::new(DenyRoomEligibility))
        .with_redactor(redactor.clone())
        .with_rollout_config(BurnRolloutConfig {
            enabled: true,
            dry_run: false,
            media_grace_ms: 0,
            ..Default::default()
        });

    let redacted = svc.process_burn_redactions().await.unwrap();

    assert!(redacted.is_empty(), "a cancelled job must report nothing as redacted");
    assert!(redactor.calls.lock().expect("mutex poisoned").is_empty(), "ineligible rooms must not be redacted");
    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(
        s.burn_event_states,
        vec![("$e1".to_string(), "cancelled".to_string())],
        "the registry state must record the cancellation"
    );
    assert_eq!(s.redaction_jobs[0].state, "done", "a cancelled job must be finished, not retried");
}

/// B21 残余：撤回成功后重排的 job（日志/状态写失败）若在下一轮遇到房间失格，
/// 登记状态必须保持 `redacted`。否则媒体清理（要求 `state='redacted'`）永远
/// 命中不到它，媒体文件与登记行会永久残留。
#[tokio::test]
async fn ineligible_retry_must_not_downgrade_an_already_redacted_event() {
    let store = Arc::new(FakeBurnStore::new());
    {
        let mut s = store.state.lock().expect("mutex poisoned");
        s.redaction_jobs.push(queued_redaction_job("$e1"));
        s.burn_event_records.insert(
            "$e1".into(),
            BurnEventRegistryRow {
                event_id: "$e1".into(),
                room_id: "!room:ex.com".into(),
                sender: "@alice:ex.com".into(),
                ttl_ms: 30_000,
                state: "redacted".into(),
                created_at: 0,
            },
        );
        // 读者行仍在保留期内：已撤回事件的审计日志可以补写。
        s.pending_burns.push(BurnPendingRow {
            id: 1,
            user_id: "@bob:ex.com".into(),
            room_id: "!room:ex.com".into(),
            event_id: "$e1".into(),
            created_ts: 0,
            delete_ts: 0,
            is_processed: true,
            retry_count: 0,
            last_error: None,
            is_dead_letter: false,
        });
    }
    let svc = BurnAfterReadService::new(store.clone())
        .with_eligibility(Arc::new(DenyRoomEligibility))
        .with_redactor(Arc::new(RecordingRedactor::default()))
        .with_rollout_config(BurnRolloutConfig {
            enabled: true,
            dry_run: false,
            media_grace_ms: 0,
            ..Default::default()
        });

    let redacted = svc.process_burn_redactions().await.unwrap();

    assert!(redacted.is_empty(), "a job cancelled after its event was redacted reports nothing");
    let s = store.state.lock().expect("mutex poisoned");
    assert!(s.burn_event_states.is_empty(), "an already-redacted event must never be downgraded to cancelled");
    assert_eq!(s.log_burned_calls.len(), 1, "the missing audit log must be backfilled");
    assert_eq!(s.redaction_jobs[0].state, "done", "the job must be finished so media purge can run");
}

#[test]
fn rollout_config_falls_back_to_defaults() {
    let config = BurnRolloutConfig::from_config(&synapse_common::config::Config::default());
    assert!(!config.processor_enabled, "processor follows `Config::default()` (disabled)");
    assert!(!config.enabled, "redaction is off by default");
    assert!(config.dry_run, "observation mode is on by default");
    assert_eq!(config.media_grace_ms, 86_400_000);
    // B26：批量与重试参数默认值必须与 `experimental.burn_*` 的文档一致。
    assert_eq!(config.redaction_batch, 20);
    assert_eq!(config.redacting_stale_ms, 600_000);
    assert_eq!(config.media_purge_batch, 50);
    assert_eq!(config.sweep_batch, 500);
    assert_eq!(config.schedule_max_attempts, 3);
    assert_eq!(config.purge_batch, 5_000);
    // B26：保留期、调度间隔与媒体退避默认值同样必须与文档一致。
    assert_eq!(config.pending_retention_ms, 7 * 24 * 60 * 60 * 1_000);
    assert_eq!(config.log_retention_ms, 30 * 24 * 60 * 60 * 1_000);
    assert_eq!(config.event_retention_ms, 30 * 24 * 60 * 60 * 1_000);
    assert_eq!(config.redaction_job_retention_ms, 30 * 24 * 60 * 60 * 1_000);
    assert_eq!(config.sweep_interval_secs, 5);
    assert_eq!(config.purge_interval_secs, 3_600);
    assert_eq!(config.sweep_max_rounds, 20);
    assert_eq!(config.media_retry_base_ms, 5_000);
    assert_eq!(config.media_retry_max_ms, 600_000);
    assert_eq!(config.media_retry_max_exponent, 10);
}

#[test]
fn rollout_config_reads_explicit_values_from_both_sections() {
    let mut config = synapse_common::config::Config::default();
    config.server.enable_burn_after_read_processor = true;
    config.experimental = synapse_common::config::ExperimentalConfig {
        burn_redaction_enabled: Some(true),
        burn_redaction_dry_run: Some(false),
        burn_media_grace_ms: Some(1_000),
        burn_redaction_batch: Some(5),
        burn_redacting_stale_ms: Some(60_000),
        burn_media_purge_batch: Some(10),
        burn_sweep_batch: Some(250),
        burn_schedule_max_attempts: Some(2),
        burn_purge_batch: Some(100),
        burn_pending_retention_ms: Some(86_400_000),
        burn_log_retention_ms: Some(172_800_000),
        burn_event_retention_ms: Some(172_800_000),
        burn_redaction_job_retention_ms: Some(172_800_000),
        burn_sweep_interval_secs: Some(30),
        burn_purge_interval_secs: Some(1_800),
        burn_sweep_max_rounds: Some(5),
        burn_media_retry_base_ms: Some(1_000),
        burn_media_retry_max_ms: Some(60_000),
        burn_media_retry_max_exponent: Some(4),
        ..Default::default()
    };

    let rollout = BurnRolloutConfig::from_config(&config);
    assert!(rollout.processor_enabled, "server switch is part of the merged config");
    assert!(rollout.enabled);
    assert!(!rollout.dry_run);
    assert_eq!(rollout.media_grace_ms, 1_000);
    assert_eq!(rollout.redaction_batch, 5);
    assert_eq!(rollout.redacting_stale_ms, 60_000);
    assert_eq!(rollout.media_purge_batch, 10);
    assert_eq!(rollout.sweep_batch, 250);
    assert_eq!(rollout.schedule_max_attempts, 2);
    assert_eq!(rollout.purge_batch, 100);
    // B26：运维参数逐字段生效。
    assert_eq!(rollout.pending_retention_ms, 86_400_000);
    assert_eq!(rollout.log_retention_ms, 172_800_000);
    assert_eq!(rollout.event_retention_ms, 172_800_000);
    assert_eq!(rollout.redaction_job_retention_ms, 172_800_000);
    assert_eq!(rollout.sweep_interval_secs, 30);
    assert_eq!(rollout.purge_interval_secs, 1_800);
    assert_eq!(rollout.sweep_max_rounds, 5);
    assert_eq!(rollout.media_retry_base_ms, 1_000);
    assert_eq!(rollout.media_retry_max_ms, 60_000);
    assert_eq!(rollout.media_retry_max_exponent, 4);
}

#[test]
fn rollout_config_sanitises_out_of_range_operational_values() {
    let mut config = synapse_common::config::Config::default();
    config.experimental = synapse_common::config::ExperimentalConfig {
        // 0 间隔会忙循环；1ms 保留期等于不留窗口；退避区间倒置。
        burn_sweep_interval_secs: Some(0),
        burn_purge_interval_secs: Some(0),
        burn_sweep_max_rounds: Some(0),
        burn_pending_retention_ms: Some(1),
        burn_media_retry_base_ms: Some(10_000),
        burn_media_retry_max_ms: Some(1_000),
        burn_media_retry_max_exponent: Some(99),
        ..Default::default()
    };

    let rollout = BurnRolloutConfig::from_config(&config);
    assert_eq!(rollout.sweep_interval_secs, 5, "zero interval must fall back");
    assert_eq!(rollout.purge_interval_secs, 3_600);
    assert_eq!(rollout.sweep_max_rounds, 20);
    assert_eq!(rollout.pending_retention_ms, 7 * 24 * 60 * 60 * 1_000);
    assert_eq!(rollout.media_retry_base_ms, 5_000, "inverted bounds must fall back as a pair");
    assert_eq!(rollout.media_retry_max_ms, 600_000);
    assert_eq!(rollout.media_retry_max_exponent, 10);
}
