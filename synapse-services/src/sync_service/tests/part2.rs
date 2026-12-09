use super::*;

#[test]
fn test_apply_lazy_load_members_keeps_only_timeline_members_and_self() {
    let state_events = vec![
        json!({
            "type": "m.room.member",
            "state_key": "@alice:localhost",
            "event_id": "$ev_@alice:localhost",
            "content": { "membership": "join" }
        }),
        json!({
            "type": "m.room.member",
            "state_key": "@bob:localhost",
            "event_id": "$ev_@bob:localhost",
            "content": { "membership": "join" }
        }),
        json!({
            "type": "m.room.member",
            "state_key": "@carol:localhost",
            "event_id": "$ev_@carol:localhost",
            "content": { "membership": "join" }
        }),
        json!({
            "type": "m.room.name",
            "state_key": "",
            "content": { "name": "Test Room" }
        }),
    ];
    let timeline_events = vec![RoomEvent {
        event_id: "$event".to_string(),
        room_id: "!room:localhost".to_string(),
        user_id: "@bob:localhost".to_string(),
        event_type: "m.room.message".to_string(),
        content: json!({ "body": "hello" }),
        state_key: None,
        depth: 1,
        origin_server_ts: 1,
        processed_ts: 1,
        not_before: 0,
        status: None,
        origin: "self".to_string(),
        stream_ordering: Some(1),
        redacts: None,
        unsigned: None,
    }];

    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &timeline_events,
        "@alice:localhost",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::new(),
        false,
    );

    assert_eq!(filtered.len(), 3);
    assert!(filtered.iter().any(|event| event["state_key"] == "@alice:localhost"));
    assert!(filtered.iter().any(|event| event["state_key"] == "@bob:localhost"));
    assert!(filtered.iter().any(|event| event["type"] == "m.room.name"));
    assert!(!filtered.iter().any(|event| event["state_key"] == "@carol:localhost"));
    assert!(sent_now_has(&known_now, "@bob:localhost"));
    assert!(sent_now_has(&known_now, "@alice:localhost"));
}

#[test]
fn test_apply_lazy_load_members_skips_cached_members_by_default() {
    let state_events = vec![
        json!({
            "type": "m.room.member",
            "state_key": "@alice:localhost",
            "event_id": "$ev_@alice:localhost",
            "content": { "membership": "join" }
        }),
        json!({
            "type": "m.room.member",
            "state_key": "@bob:localhost",
            "event_id": "$ev_@bob:localhost",
            "content": { "membership": "join" }
        }),
        json!({
            "type": "m.room.name",
            "state_key": "",
            "content": { "name": "Test Room" }
        }),
    ];
    let timeline_events = vec![RoomEvent {
        event_id: "$event".to_string(),
        room_id: "!room:localhost".to_string(),
        user_id: "@bob:localhost".to_string(),
        event_type: "m.room.message".to_string(),
        content: json!({ "body": "hello" }),
        state_key: None,
        depth: 1,
        origin_server_ts: 1,
        processed_ts: 1,
        not_before: 0,
        status: None,
        origin: "self".to_string(),
        stream_ordering: Some(1),
        redacts: None,
        unsigned: None,
    }];

    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &timeline_events,
        "@alice:localhost",
        &known_members(&["@bob:localhost"]),
        false,
        &HashSet::new(),
        false,
    );

    assert_eq!(filtered.len(), 2);
    assert!(filtered.iter().any(|event| event["state_key"] == "@alice:localhost"));
    assert!(!filtered.iter().any(|event| event["state_key"] == "@bob:localhost"));
    assert!(filtered.iter().any(|event| event["type"] == "m.room.name"));
    // Only what was handed over is recorded. @bob was suppressed *because* its
    // entry already exists; re-recording it would let a later membership change
    // be suppressed by an event id the client never received.
    assert!(sent_now_has(&known_now, "@alice:localhost"));
    assert!(!sent_now_has(&known_now, "@bob:localhost"));
}

#[test]
fn test_apply_lazy_load_members_can_include_redundant_members() {
    let state_events = vec![
        json!({
            "type": "m.room.member",
            "state_key": "@alice:localhost",
            "event_id": "$ev_@alice:localhost",
            "content": { "membership": "join" }
        }),
        json!({
            "type": "m.room.member",
            "state_key": "@bob:localhost",
            "event_id": "$ev_@bob:localhost",
            "content": { "membership": "join" }
        }),
    ];
    let timeline_events = vec![RoomEvent {
        event_id: "$event".to_string(),
        room_id: "!room:localhost".to_string(),
        user_id: "@bob:localhost".to_string(),
        event_type: "m.room.message".to_string(),
        content: json!({ "body": "hello" }),
        state_key: None,
        depth: 1,
        origin_server_ts: 1,
        processed_ts: 1,
        not_before: 0,
        status: None,
        origin: "self".to_string(),
        stream_ordering: Some(1),
        redacts: None,
        unsigned: None,
    }];

    let (filtered, _) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &timeline_events,
        "@alice:localhost",
        &known_members(&["@bob:localhost"]),
        true,
        &HashSet::new(),
        false,
    );

    assert_eq!(filtered.len(), 2);
    assert!(filtered.iter().any(|event| event["state_key"] == "@alice:localhost"));
    assert!(filtered.iter().any(|event| event["state_key"] == "@bob:localhost"));
}

#[test]
fn test_apply_lazy_load_members_includes_state_delta_members_on_incremental_sync() {
    let state_events = vec![
        json!({
            "type": "m.room.member",
            "state_key": "@alice:localhost",
            "event_id": "$ev_@alice:localhost",
            "content": { "membership": "join" }
        }),
        json!({
            "type": "m.room.member",
            "state_key": "@dave:localhost",
            "event_id": "$ev_@dave:localhost",
            "content": { "membership": "join" }
        }),
    ];

    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[],
        "@alice:localhost",
        &LazyLoadedMemberState::default(),
        false,
        &HashSet::from([String::from("@dave:localhost")]),
        false,
    );

    assert_eq!(filtered.len(), 2);
    assert!(filtered.iter().any(|event| event["state_key"] == "@alice:localhost"));
    assert!(filtered.iter().any(|event| event["state_key"] == "@dave:localhost"));
    assert!(sent_now_has(&known_now, "@dave:localhost"));
}

#[test]
fn test_apply_lazy_load_members_replays_cached_state_delta_members() {
    let state_events = vec![json!({
        "type": "m.room.member",
        "state_key": "@dave:localhost",
        "event_id": "$ev_@dave:localhost",
        "content": { "membership": "join" }
    })];

    let (filtered, known_now) = SyncService::apply_lazy_load_members_with_cache(
        state_events,
        &[],
        "@alice:localhost",
        &known_members(&["@dave:localhost"]),
        false,
        &HashSet::from([String::from("@dave:localhost")]),
        false,
    );

    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["state_key"], "@dave:localhost");
    assert!(sent_now_has(&known_now, "@dave:localhost"));
}

#[test]
fn test_rooms_to_include_keeps_rooms_with_state_delta_membership() {
    let room_ids =
        vec!["!timeline:localhost".to_string(), "!state:localhost".to_string(), "!skip:localhost".to_string()];
    let room_events = HashMap::from([
        (
            "!timeline:localhost".to_string(),
            vec![RoomEvent {
                event_id: "$event".to_string(),
                room_id: "!timeline:localhost".to_string(),
                user_id: "@alice:localhost".to_string(),
                event_type: "m.room.message".to_string(),
                content: json!({ "body": "hello" }),
                state_key: None,
                depth: 1,
                origin_server_ts: 1,
                processed_ts: 1,
                not_before: 0,
                status: None,
                origin: "self".to_string(),
                stream_ordering: Some(1),
                redacts: None,
                unsigned: None,
            }],
        ),
        ("!state:localhost".to_string(), Vec::new()),
        ("!skip:localhost".to_string(), Vec::new()),
    ]);
    let changed_members_by_room = HashMap::from([
        ("!state:localhost".to_string(), HashSet::from([String::from("@dave:localhost")])),
        ("!skip:localhost".to_string(), HashSet::new()),
    ]);

    let non_member_state_change_ts_by_room =
        HashMap::from([("!state:localhost".to_string(), 2_i64), ("!skip:localhost".to_string(), 0_i64)]);

    let rooms = SyncService::rooms_to_include(
        &room_ids,
        &room_events,
        &changed_members_by_room,
        &non_member_state_change_ts_by_room,
        true,
        0,
    );

    assert_eq!(rooms, vec!["!timeline:localhost".to_string(), "!state:localhost".to_string()]);
}

/// BUS-01: initial sync must stop at the configured room ceiling, while an
/// incremental sync is unaffected.
#[test]
fn test_rooms_to_include_caps_initial_sync_only() {
    let room_ids = (0..10).map(|i| format!("!r{i}:localhost")).collect::<Vec<_>>();
    let empty_events = HashMap::new();
    let empty_members: HashMap<String, HashSet<String>> = HashMap::new();
    let empty_state_ts: HashMap<String, i64> = HashMap::new();

    let capped = SyncService::rooms_to_include(&room_ids, &empty_events, &empty_members, &empty_state_ts, false, 3);
    assert_eq!(capped, room_ids[..3].to_vec(), "initial sync must be capped in list order");

    let unlimited = SyncService::rooms_to_include(&room_ids, &empty_events, &empty_members, &empty_state_ts, false, 0);
    assert_eq!(unlimited.len(), room_ids.len(), "0 disables the ceiling");

    let incremental = SyncService::rooms_to_include(&room_ids, &empty_events, &empty_members, &empty_state_ts, true, 3);
    assert!(incremental.is_empty(), "the ceiling never applies to incremental syncs");
}

/// BUS-01：`get_sync_rooms` 已按 `updated_ts DESC, room_id ASC` 排好序；
/// 构造 `room_ids` 时必须保留该顺序，否则初始同步截断的是随机子集。
#[test]
fn test_ordered_room_ids_preserves_membership_order() {
    let memberships = vec![
        UserRoomMembership { room_id: "!newest:localhost".to_string(), membership: "join".to_string() },
        UserRoomMembership { room_id: "!middle:localhost".to_string(), membership: "join".to_string() },
        UserRoomMembership { room_id: "!oldest:localhost".to_string(), membership: "join".to_string() },
    ];

    assert_eq!(
        SyncService::ordered_room_ids(&memberships),
        vec!["!newest:localhost", "!middle:localhost", "!oldest:localhost"]
    );
}

#[test]
fn test_initial_rooms_omitted_counts_only_initial_truncation() {
    assert_eq!(SyncService::initial_rooms_omitted(10, 3, false), 7);
    assert_eq!(SyncService::initial_rooms_omitted(3, 3, false), 0);
    assert_eq!(SyncService::initial_rooms_omitted(10, 3, true), 0, "增量同步不受上限影响");
}

#[test]
fn test_filter_sync_rooms_respects_room_lists() {
    let memberships = vec![
        UserRoomMembership { room_id: "!keep:localhost".to_string(), membership: "join".to_string() },
        UserRoomMembership { room_id: "!drop:localhost".to_string(), membership: "leave".to_string() },
    ];
    let room_filter = RoomFilter {
        rooms: Some(vec!["!keep:localhost".to_string()]),
        not_rooms: Some(vec!["!drop:localhost".to_string()]),
        include_leave: Some(true),
        state: None,
        timeline: None,
        ephemeral: None,
        account_data: None,
        not_membership: None,
    };

    let filtered = SyncService::filter_sync_rooms(memberships, Some(&room_filter));

    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].room_id, "!keep:localhost");
    assert_eq!(filtered[0].membership, "join");
}

#[test]
fn test_filter_sync_rooms_respects_not_membership() {
    // MSC4502: Test that not_membership filter excludes rooms by membership state
    let memberships = vec![
        UserRoomMembership { room_id: "!joined:localhost".to_string(), membership: "join".to_string() },
        UserRoomMembership { room_id: "!invited:localhost".to_string(), membership: "invite".to_string() },
        UserRoomMembership { room_id: "!left:localhost".to_string(), membership: "leave".to_string() },
        UserRoomMembership { room_id: "!banned:localhost".to_string(), membership: "ban".to_string() },
    ];

    // Test excluding 'invite' membership
    let room_filter = RoomFilter {
        rooms: None,
        not_rooms: None,
        include_leave: None,
        state: None,
        timeline: None,
        ephemeral: None,
        account_data: None,
        not_membership: Some(vec!["invite".to_string()]),
    };

    let filtered = SyncService::filter_sync_rooms(memberships, Some(&room_filter));

    assert_eq!(filtered.len(), 3);
    assert_eq!(filtered[0].membership, "join");
    assert_eq!(filtered[1].membership, "leave");
    assert_eq!(filtered[2].membership, "ban");
}

#[test]
fn test_filter_sync_rooms_not_membership_multiple_values() {
    // MSC4502: Test that not_membership filter can exclude multiple membership states
    let memberships = vec![
        UserRoomMembership { room_id: "!joined:localhost".to_string(), membership: "join".to_string() },
        UserRoomMembership { room_id: "!invited:localhost".to_string(), membership: "invite".to_string() },
        UserRoomMembership { room_id: "!knocked:localhost".to_string(), membership: "knock".to_string() },
    ];

    // Test excluding both 'invite' and 'knock' membership
    let room_filter = RoomFilter {
        rooms: None,
        not_rooms: None,
        include_leave: None,
        state: None,
        timeline: None,
        ephemeral: None,
        account_data: None,
        not_membership: Some(vec!["invite".to_string(), "knock".to_string()]),
    };

    let filtered = SyncService::filter_sync_rooms(memberships, Some(&room_filter));

    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].membership, "join");
}
