//! Value bounds, legacy-value sanitisation, offline visibility, and retention.

use super::*;

#[test]
fn validate_burn_after_ms_accepts_the_inclusive_bounds() {
    assert!(validate_burn_after_ms(MIN_BURN_AFTER_MS).is_ok());
    assert!(validate_burn_after_ms(MAX_BURN_AFTER_MS).is_ok());
    assert!(validate_burn_after_ms(DEFAULT_BURN_AFTER_MS).is_ok());
}

#[test]
fn validate_burn_after_ms_rejects_zero_negative_and_out_of_range() {
    for ms in [0, -1, MIN_BURN_AFTER_MS - 1, MAX_BURN_AFTER_MS + 1, i64::MAX] {
        assert_bad_request(&validate_burn_after_ms(ms).expect_err("out-of-range must be rejected"));
    }
}

#[tokio::test]
async fn resolve_burn_after_ms_rejects_an_explicit_out_of_range_value() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store);

    let err = svc
        .resolve_burn_after_ms("@alice:ex.com", Some(MAX_BURN_AFTER_MS + 1))
        .await
        .expect_err("an explicit absurd delay must be rejected");
    assert_bad_request(&err);
}

#[tokio::test]
async fn resolve_burn_after_ms_sanitizes_a_legacy_stored_default() {
    // A default written before validation existed must not poison every
    // later enable request.
    let store = Arc::new(FakeBurnStore::with_user_default(-5));
    let svc = make_service(store);

    let resolved = svc.resolve_burn_after_ms("@alice:ex.com", None).await.unwrap();
    assert_eq!(resolved, DEFAULT_BURN_AFTER_MS);
}

#[tokio::test]
async fn get_burn_settings_sanitizes_a_legacy_stored_value() {
    let store = Arc::new(FakeBurnStore::with_settings(BurnSettingsRow {
        user_id: "@alice:ex.com".into(),
        room_id: "!room:ex.com".into(),
        is_enabled: true,
        burn_after_ms: 0,
        created_ts: 0,
        updated_ts: None,
    }));
    let svc = make_service(store);

    let settings = svc.get_burn_settings("!room:ex.com").await.unwrap().expect("Some");
    assert_eq!(settings.burn_after_ms, DEFAULT_BURN_AFTER_MS);
}

#[tokio::test]
async fn set_burn_enabled_rejects_out_of_range_without_touching_storage() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store.clone());

    let err = svc.set_burn_enabled("@alice:ex.com", "!room:ex.com", true, 0).await.expect_err("must reject");
    assert_bad_request(&err);
    assert!(store.state.lock().expect("mutex poisoned").set_settings_calls.is_empty());
}

#[tokio::test]
async fn set_user_default_rejects_out_of_range_without_touching_storage() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store.clone());

    let err = svc.set_user_default("@alice:ex.com", MAX_BURN_AFTER_MS + 1).await.expect_err("must reject");
    assert_bad_request(&err);
    assert!(store.state.lock().expect("mutex poisoned").set_user_default_calls.is_empty());
}

// ── offline visibility + history retention ──

fn processed_row(id: i64, delete_ts: i64) -> BurnPendingRow {
    BurnPendingRow {
        id,
        user_id: "@alice:ex.com".into(),
        room_id: "!room:ex.com".into(),
        event_id: format!("$event{id}:ex.com"),
        created_ts: 0,
        delete_ts,
        is_processed: true,
        retry_count: 0,
        last_error: None,
        is_dead_letter: false,
    }
}

#[tokio::test]
async fn get_pending_burns_merges_processed_rows_and_sorts_by_delete_ts() {
    let now = current_timestamp_millis();
    let store = Arc::new(FakeBurnStore::with_processed_burns(vec![
        processed_row(2, now - 1_000),
        processed_row(3, now - 2_000),
    ]));
    store.state.lock().expect("mutex poisoned").pending_burns = vec![BurnPendingRow {
        id: 1,
        user_id: "@alice:ex.com".into(),
        room_id: "!room:ex.com".into(),
        event_id: "$event1:ex.com".into(),
        created_ts: 0,
        delete_ts: now + 5_000,
        is_processed: false,
        retry_count: 0,
        last_error: None,
        is_dead_letter: false,
    }];
    let svc = make_service(store);

    let events = svc.get_pending_burns("@alice:ex.com", "!room:ex.com").await.unwrap();

    let ids: Vec<i64> = events.iter().map(|e| e.id).collect();
    assert_eq!(ids, vec![3, 2, 1], "rows must be ordered by delete_ts");
    assert!(events[0].is_processed && events[1].is_processed);
    assert!(!events[2].is_processed);
}

/// B30：读路径必须把登记表终态带给客户端。`cancelled` 让客户端知道服务端已放弃
/// 撤回，应立即清理本地副本，而不是按 `delete_ts` 到期删除。
#[tokio::test]
async fn pending_burns_expose_cancelled_registry_state() {
    let now = current_timestamp_millis();
    let store = Arc::new(FakeBurnStore::with_processed_burns(vec![processed_row(9, now + 60_000)]));
    store.state.lock().expect("mutex poisoned").burn_event_records.insert(
        "$event9:ex.com".into(),
        BurnEventRegistryRow {
            event_id: "$event9:ex.com".into(),
            room_id: "!room:ex.com".into(),
            sender: "@bob:ex.com".into(),
            ttl_ms: 60_000,
            state: "cancelled".into(),
            created_at: 0,
        },
    );

    let events = make_service(store).get_pending_burns("@alice:ex.com", "!room:ex.com").await.unwrap();

    assert_eq!(events.len(), 1);
    assert!(events[0].is_processed);
    assert_eq!(events[0].state.as_deref(), Some("cancelled"));
}

#[tokio::test]
async fn purge_history_uses_the_retention_windows_as_cutoffs() {
    let store = Arc::new(FakeBurnStore::new());
    {
        let mut s = store.state.lock().expect("mutex poisoned");
        s.purge_processed_result = 4;
        s.purge_log_result = 9;
        s.purge_events_result = 2;
        s.purge_jobs_result = 3;
    }
    let svc = make_service(store.clone());

    let before = current_timestamp_millis();
    let (pending, log, events, jobs) = svc.purge_history().await.unwrap();
    let after = current_timestamp_millis();

    assert_eq!((pending, log, events, jobs), (4, 9, 2, 3), "the storage counts must be returned");

    let s = store.state.lock().expect("mutex poisoned");
    // B27：pending/log 必须循环到存储层返回 0，一轮内清完积压。
    assert_eq!(s.purge_processed_calls.len(), 2, "drain pending in batches until it returns 0");
    assert_eq!(s.purge_log_calls.len(), 2, "drain the audit log in batches until it returns 0");
    assert_eq!(s.purge_events_calls.len(), 1, "B14: terminal burn_events rows must be purged");
    assert_eq!(s.purge_jobs_calls.len(), 1, "B14: finished redaction jobs must be purged");
    // B26：批大小来自配置 `purge_batch`（默认 5000），存储层不再硬编码。
    assert_eq!(s.purge_processed_limits, vec![5_000, 5_000]);
    assert_eq!(s.purge_log_limits, vec![5_000, 5_000]);
    let pending_cutoff = s.purge_processed_calls[0];
    let log_cutoff = s.purge_log_calls[0];
    let event_cutoff = s.purge_events_calls[0];
    let job_cutoff = s.purge_jobs_calls[0];
    assert!(
        pending_cutoff >= before - BURN_PENDING_RETENTION_MS && pending_cutoff <= after - BURN_PENDING_RETENTION_MS,
        "pending cutoff {pending_cutoff} must be now - {BURN_PENDING_RETENTION_MS}"
    );
    assert!(
        log_cutoff >= before - BURN_LOG_RETENTION_MS && log_cutoff <= after - BURN_LOG_RETENTION_MS,
        "log cutoff {log_cutoff} must be now - {BURN_LOG_RETENTION_MS}"
    );
    assert!(
        event_cutoff >= before - BURN_EVENT_RETENTION_MS && event_cutoff <= after - BURN_EVENT_RETENTION_MS,
        "event cutoff {event_cutoff} must be now - {BURN_EVENT_RETENTION_MS}"
    );
    assert!(
        job_cutoff >= before - BURN_REDACTION_JOB_RETENTION_MS && job_cutoff <= after - BURN_REDACTION_JOB_RETENTION_MS,
        "job cutoff {job_cutoff} must be now - {BURN_REDACTION_JOB_RETENTION_MS}"
    );
    assert!(log_cutoff < pending_cutoff, "the audit log must outlive the pending rows it explains");
}
