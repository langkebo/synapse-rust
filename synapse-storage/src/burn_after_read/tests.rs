use super::*;

#[test]
fn test_burn_settings_row_fields() {
    let row = BurnSettingsRow {
        user_id: "@alice:example.com".to_string(),
        room_id: "!room:example.com".to_string(),
        is_enabled: true,
        burn_after_ms: 60_000,
        created_ts: 1234567890,
        updated_ts: None,
    };
    assert_eq!(row.user_id, "@alice:example.com");
    assert!(row.is_enabled);
    assert_eq!(row.burn_after_ms, 60_000);
}

#[test]
fn test_burn_pending_row_fields() {
    let row = BurnPendingRow {
        id: 1,
        user_id: "@alice:example.com".to_string(),
        room_id: "!room:example.com".to_string(),
        event_id: "$event1".to_string(),
        created_ts: 1234567890,
        delete_ts: 1234567950,
        is_processed: false,
        retry_count: 0,
        last_error: None,
        is_dead_letter: false,
    };
    assert_eq!(row.id, 1);
    assert_eq!(row.event_id, "$event1");
    assert!(!row.is_processed);
    assert_eq!(row.retry_count, 0);
    assert!(row.last_error.is_none());
    assert!(!row.is_dead_letter);
}

#[test]
fn test_burn_log_row_fields() {
    let row = BurnLogRow {
        id: 1,
        user_id: "@alice:example.com".to_string(),
        room_id: "!room:example.com".to_string(),
        event_id: "$event1".to_string(),
        burned_ts: 1234567890,
    };
    assert_eq!(row.id, 1);
    assert_eq!(row.event_id, "$event1");
}

#[test]
fn test_burn_user_defaults_row_fields() {
    let row = BurnUserDefaultsRow {
        user_id: "@alice:example.com".to_string(),
        default_burn_ms: 30000,
        created_ts: 1234567890,
        updated_ts: None,
    };
    assert_eq!(row.user_id, "@alice:example.com");
    assert_eq!(row.default_burn_ms, 30000);
}

#[test]
fn test_burn_stats_row_fields() {
    let row = BurnStatsRow { total_burned: 5, total_pending: 2, rooms_enabled: 3 };
    assert_eq!(row.total_burned, 5);
    assert_eq!(row.total_pending, 2);
    assert_eq!(row.rooms_enabled, 3);
}

/// B-07: BurnPendingRow must expose the new retry-cap fields so the
/// service can decide whether to dead-letter without re-querying.
#[test]
fn test_burn_pending_row_exposes_retry_fields() {
    let row = BurnPendingRow {
        id: 7,
        user_id: "@retry:ex.com".into(),
        room_id: "!room:ex.com".into(),
        event_id: "$ev:ex.com".into(),
        created_ts: 0,
        delete_ts: 0,
        is_processed: false,
        retry_count: 4,
        last_error: Some("mark_burn_processed_batch: connection refused".into()),
        is_dead_letter: false,
    };
    assert_eq!(row.retry_count, 4);
    assert_eq!(row.last_error.as_deref(), Some("mark_burn_processed_batch: connection refused"));
    assert!(!row.is_dead_letter);

    let dead = BurnPendingRow {
        is_dead_letter: true,
        retry_count: 5,
        last_error: Some("cap reached [moved to dead-letter]".into()),
        ..row.clone()
    };
    assert!(dead.is_dead_letter);
    assert_eq!(dead.retry_count, 5);
}
