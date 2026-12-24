use super::*;

// ===========================================================================
// data_fetch.rs — device_list_since_stream_id
// ===========================================================================

#[test]
fn test_device_list_since_stream_id_none() {
    let since: Option<SyncToken> = None;
    assert_eq!(SyncService::device_list_since_stream_id(&since), 0);
}

#[test]
fn test_device_list_since_stream_id_without_device_list_id() {
    let since = Some(SyncToken {
        stream_id: 100,
        room_id: None,
        event_type: None,
        to_device_stream_id: None,
        device_list_stream_id: None,
        ephemeral_stream_id: None,
    });
    assert_eq!(SyncService::device_list_since_stream_id(&since), 0);
}

#[test]
fn test_device_list_since_stream_id_with_device_list_id() {
    let since = Some(SyncToken {
        stream_id: 100,
        room_id: None,
        event_type: None,
        to_device_stream_id: None,
        device_list_stream_id: Some(99),
        ephemeral_stream_id: None,
    });
    assert_eq!(SyncService::device_list_since_stream_id(&since), 99);
}

// ---------------------------------------------------------------------------
// apply_lazy_load_members_with_cache tests
// ---------------------------------------------------------------------------

#[test]
fn test_lazy_load_timeline_limited_non_members_pass_through() {
    let state_events = vec![make_non_member_event("m.room.topic"), make_non_member_event("m.room.name")];
    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[],
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::new(),
        true,
    );
    assert_eq!(filtered.len(), 2);
    assert!(known_now.is_empty());
}

#[test]
fn test_lazy_load_timeline_limited_filters_known_members() {
    let state_events = vec![make_member_event("@alice:b"), make_member_event("@bob:b")];
    let known = known_members(&["@alice:b"]);
    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[],
        "@alice:b",
        &known,
        false,
        &HashSet::new(),
        true,
    );
    // Only @bob:b passes (not in known_members)
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["state_key"], json!("@bob:b"));
    // Only the membership actually handed over is recorded: recording the one we
    // suppressed would let every later response keep suppressing it.
    assert_eq!(known_now.len(), 1);
    assert!(sent_now_has(&known_now, "@bob:b"));
}

#[test]
fn test_lazy_load_timeline_limited_include_redundant_keeps_all() {
    let state_events = vec![make_member_event("@alice:b"), make_member_event("@bob:b")];
    let known = known_members(&["@alice:b"]);
    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[],
        "@alice:b",
        &known,
        true, // include_redundant_members
        &HashSet::new(),
        true,
    );
    assert_eq!(filtered.len(), 2);
    assert_eq!(known_now.len(), 2);
}

#[test]
fn test_lazy_load_timeline_limited_member_without_state_key_filtered() {
    let mut ev = make_member_event("@alice:b");
    ev["state_key"] = Value::Null;
    let state_events = vec![ev, make_non_member_event("m.room.topic")];
    let (filtered, _known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[],
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::new(),
        true,
    );
    // Non-member passes, member without state_key is filtered out
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["type"], json!("m.room.topic"));
}

#[test]
fn test_lazy_load_required_members_from_user_id() {
    let state_events = vec![make_member_event("@alice:b")];
    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[],
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::new(),
        false,
    );
    // @alice:b is required (the user themselves)
    assert_eq!(filtered.len(), 1);
    assert!(sent_now_has(&known_now, "@alice:b"));
}

#[test]
fn test_lazy_load_required_members_from_timeline_senders() {
    let state_events = vec![make_member_event("@bob:b")];
    let tl = make_timeline_event("@bob:b", "m.room.message", None);
    let (filtered, _known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[tl],
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::new(),
        false,
    );
    // @bob:b is required because they sent a timeline event
    assert_eq!(filtered.len(), 1);
}

#[test]
fn test_lazy_load_required_members_from_timeline_member_state_keys() {
    let tl = make_timeline_event("@bob:b", "m.room.member", Some("@charlie:b"));
    let state_events = vec![make_member_event("@charlie:b"), make_member_event("@dave:b")];
    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[tl],
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::new(),
        false,
    );
    // @charlie:b is required (timeline member state_key), @dave:b is not
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["state_key"], json!("@charlie:b"));
    assert_eq!(known_now.len(), 1); // @charlie:b from timeline's member event
}

#[test]
fn test_lazy_load_required_members_from_changed_member_ids() {
    let state_events = vec![make_member_event("@dave:b"), make_member_event("@eve:b")];
    let mut changed = HashSet::new();
    changed.insert("@dave:b".to_string());
    let (filtered, _known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[],
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &changed,
        false,
    );
    // @dave:b is required (changed member), @eve:b is not
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["state_key"], json!("@dave:b"));
}

#[test]
fn test_lazy_load_non_member_events_always_pass() {
    let state_events = vec![
        make_non_member_event("m.room.topic"),
        make_non_member_event("m.room.name"),
        make_non_member_event("m.room.canonical_alias"),
    ];
    let (filtered, _known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[],
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::new(),
        false,
    );
    assert_eq!(filtered.len(), 3);
}

#[test]
fn test_lazy_load_known_members_filtered_when_not_redundant() {
    let state_events = vec![make_member_event("@bob:b")];
    let known = known_members(&["@bob:b"]);
    // Make @bob:b required via timeline
    let tl = make_timeline_event("@bob:b", "m.room.message", None);
    let (filtered, _known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[tl],
        "@alice:b",
        &known,
        false, // not include_redundant
        &HashSet::new(),
        false,
    );
    // @bob:b is required but known and not changed → filtered out
    assert_eq!(filtered.len(), 0);
}

#[test]
fn test_lazy_load_changed_member_included_even_if_known() {
    let state_events = vec![make_member_event("@bob:b")];
    let known = known_members(&["@bob:b"]);
    let mut changed = HashSet::new();
    changed.insert("@bob:b".to_string());
    // Make @bob:b required via timeline
    let tl = make_timeline_event("@bob:b", "m.room.message", None);
    let (filtered, _known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[tl],
        "@alice:b",
        &known,
        false,
        &changed,
        false,
    );
    // @bob:b is known but changed → still included
    assert_eq!(filtered.len(), 1);
}

#[test]
fn test_lazy_load_empty_state_events() {
    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        vec![],
        &[],
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::new(),
        false,
    );
    assert!(filtered.is_empty());
    assert!(known_now.is_empty());
}

#[test]
fn test_lazy_load_no_member_events_in_state() {
    let state_events = vec![make_non_member_event("m.room.topic"), make_non_member_event("m.room.name")];
    let tl = make_timeline_event("@bob:b", "m.room.message", None);
    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[tl],
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::new(),
        false,
    );
    assert_eq!(filtered.len(), 2);
    assert!(known_now.is_empty());
}

/// MSC4222 × lazy-load: whether a membership change from outside a limited
/// timeline is replayed depends on **which form** the client reads the block as.
///
/// `apply_lazy_load_members` resolves "limited" × "`state` or `state_after`" into
/// one bit before filtering, so both directions are asserted here — the
/// `state_after` one is the fix, the classic one is the deliberately locked
/// behaviour it must not disturb.
#[tokio::test]
async fn timeline_limited_replays_membership_changes_only_for_state_after() {
    let event_store = std::sync::Arc::new(synapse_storage::test_mocks::InMemoryEventStore::new());
    let service = sync_service_for_notifier_test(event_store, None, 100);

    let user_id = "@alice:b";
    let room_id = "!state-after:b";
    // The client already holds @bob's membership (recorded at position 1), and
    // @bob's membership changed since the caller's token — i.e. the delta falls
    // after `since` but outside the returned (limited) window.
    {
        let mut cache = service.lazy_loaded_members_cache.write().await;
        cache.put(LazyLoadedMembersCacheKey::new(user_id, None, room_id), known_members(&["@bob:b"]));
    }
    let changed = HashSet::from([String::from("@bob:b")]);

    let apply = |state_after: bool| {
        let service = &service;
        let changed = &changed;
        async move {
            service
                .apply_lazy_load_members(
                    LazyLoadMembersRequest {
                        state_events: vec![make_member_event("@bob:b")],
                        timeline_events: &[],
                        user_id,
                        device_id: None,
                        room_id,
                        room_filter: None,
                        changed_member_ids: Some(changed),
                        timeline_limited: true,
                        state_after,
                        enabled: true,
                        response_position: 2,
                        since_position: Some(1),
                    },
                    &[],
                )
                .await
        }
    };

    // Classic `state`: the client layers the timeline onto this block, so a delta
    // from after the window is deliberately withheld.
    let classic = apply(false).await;
    assert!(classic.is_empty(), "a limited classic `state` block must not replay out-of-window membership changes");

    // `state_after`: nothing is layered onto the block, so withholding it would
    // lose the membership for good (upstream #20289's second defect).
    let after = apply(true).await;
    assert_eq!(after.len(), 1, "a `state_after` block must carry the changed membership");
    assert_eq!(after[0]["state_key"], json!("@bob:b"));
}

#[test]
fn test_lazy_load_timeline_limited_empty_state_and_timeline() {
    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        vec![],
        &[],
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::new(),
        true,
    );
    assert!(filtered.is_empty());
    assert!(known_now.is_empty());
}

#[test]
fn test_lazy_load_known_now_excludes_non_members() {
    let timeline = vec![
        make_timeline_event("@bob:b", "m.room.message", None),
        make_timeline_event("@charlie:b", "m.room.member", Some("@charlie:b")),
    ];
    let state_events = vec![make_member_event("@charlie:b"), make_member_event("@dave:b")];
    // @dave:b is required via changed
    let mut changed = HashSet::new();
    changed.insert("@dave:b".to_string());

    let (_filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &timeline,
        "@alice:b",
        &LazyLoadedMemberState::default(),
        false,
        &changed,
        false,
    );
    // sent_now = members from timeline, so @charlie:b
    assert!(sent_now_has(&known_now, "@charlie:b"));
    // @bob:b is in timeline but NOT a member event → not handed over
    assert!(!sent_now_has(&known_now, "@bob:b"));
}

#[test]
fn test_lazy_load_include_redundant_keeps_known_members() {
    let state_events = vec![make_member_event("@bob:b")];
    let known = known_members(&["@bob:b"]);
    // Make @bob:b required
    let tl = make_timeline_event("@bob:b", "m.room.message", None);
    let (filtered, _known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[tl],
        "@alice:b",
        &known,
        true, // include_redundant_members
        &HashSet::new(),
        false,
    );
    // @bob:b is known but include_redundant → still passes
    assert_eq!(filtered.len(), 1);
}

// ---------------------------------------------------------------------------
// count_events_by_room tests
// ---------------------------------------------------------------------------

#[test]
fn test_count_events_by_room_empty() {
    let map: HashMap<String, Vec<synapse_storage::RoomEvent>> = HashMap::new();
    assert_eq!(SyncService::count_events_by_room(&map), 0);
}

// ---------------------------------------------------------------------------
// is_slow_request_for tests
// ---------------------------------------------------------------------------

#[test]
fn test_is_slow_request_for_below_threshold() {
    assert!(!SyncService::is_slow_request_for(99.0, 100));
}

#[test]
fn test_is_slow_request_for_at_threshold() {
    assert!(SyncService::is_slow_request_for(100.0, 100));
}

#[test]
fn test_is_slow_request_for_above_threshold() {
    assert!(SyncService::is_slow_request_for(500.0, 100));
}

#[test]
fn test_is_slow_request_for_zero_threshold() {
    // Zero threshold: any non-negative value is "slow"
    assert!(SyncService::is_slow_request_for(0.0, 0));
    assert!(SyncService::is_slow_request_for(1.0, 0));
}

// ---------------------------------------------------------------------------
// event_since_ts tests
// ---------------------------------------------------------------------------
