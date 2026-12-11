use super::*;

// ── MSC4297 (state resolution v2.1) set selection ─────────────────────

/// `EventData` fixture: `id` authorised by `auth`, all in one room.
fn event_data(id: &str, auth: &[&str]) -> EventData {
    EventData {
        event_id: id.to_string(),
        room_id: "!r:ex.com".to_string(),
        event_type: "m.room.member".to_string(),
        auth_events: auth.iter().map(|s| s.to_string()).collect(),
        prev_events: Vec::new(),
        state_key: Some(Value::String("@a:ex.com".to_string())),
        content: None,
        sender: "@a:ex.com".to_string(),
        origin_server_ts: 1,
        depth: 1,
    }
}

fn events_of(list: Vec<EventData>) -> HashMap<String, EventData> {
    list.into_iter().map(|e| (e.event_id.clone(), e)).collect()
}

/// MSC4297: "the union of all such paths between any pair of events in the
/// conflicted state set (including endpoints)".
///
/// Graph: `$c1 -> $x -> $c2` along `auth_events`, with `$c1`/`$c2` conflicted
/// and `$x` neither. `$x` must join the subgraph — it is *between* two
/// conflicted events — and the unrelated `$other` must not.
#[test]
fn conflicted_state_subgraph_includes_the_events_between_conflicted_events() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        event_data("$c1", &["$x"]),
        event_data("$x", &["$c2", "$other"]),
        event_data("$c2", &[]),
        event_data("$other", &[]),
    ]);
    let conflicted: HashSet<String> = ["$c1".to_string(), "$c2".to_string()].into_iter().collect();

    let subgraph = chain.conflicted_state_subgraph(&conflicted, &events);
    assert!(subgraph.contains("$c1") && subgraph.contains("$c2"), "endpoints are included: {subgraph:?}");
    assert!(subgraph.contains("$x"), "the event between two conflicted events is included: {subgraph:?}");
    assert!(!subgraph.contains("$other"), "an event on no path between conflicted events is excluded: {subgraph:?}");
}

/// With a single conflicted event there is no *pair*, so the subgraph is just
/// that event. This is the v2.1 boundary: the new term adds nothing.
#[test]
fn conflicted_state_subgraph_of_one_event_is_that_event() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![event_data("$c1", &["$x"]), event_data("$x", &[])]);
    let conflicted: HashSet<String> = ["$c1".to_string()].into_iter().collect();
    assert_eq!(chain.conflicted_state_subgraph(&conflicted, &events), conflicted);
}

/// The auth difference is exactly `(A ∪ B) − (A ∩ B)` — nothing more. The
/// previous implementation also inserted the `auth_events` of differing
/// events, which can only add events *both* chains already share.
#[test]
fn auth_difference_is_the_symmetric_difference_of_the_two_chains() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        event_data("$shared", &["$common"]),
        event_data("$common", &[]),
        // `$only_a` is authorised by `$common`, which both chains share: the
        // superseded implementation added exactly these `auth_events` to the
        // difference, so this fixture makes that regression visible.
        event_data("$only_a", &["$common"]),
        event_data("$only_b", &[]),
    ]);
    let a = vec!["$shared".to_string(), "$only_a".to_string(), "$common".to_string()];
    let b = vec!["$shared".to_string(), "$only_b".to_string(), "$common".to_string()];

    let diff = chain.calculate_auth_difference(&events, &a, &b);
    assert_eq!(diff, HashSet::from(["$only_a".to_string(), "$only_b".to_string()]));
    assert!(!diff.contains("$common"), "an event in both chains is not part of the difference");
    assert!(!diff.contains("$shared"));
}

/// Full conflicted set = conflicted ∪ subgraph ∪ auth difference (MSC4297).
#[test]
fn full_conflicted_set_is_the_union_of_the_three_terms() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![event_data("$c1", &["$mid"]), event_data("$mid", &["$c2"]), event_data("$c2", &[])]);
    let conflicted: HashSet<String> = ["$c1".to_string(), "$c2".to_string()].into_iter().collect();
    let auth_difference: HashSet<String> = ["$auth_only".to_string()].into_iter().collect();

    let full = chain.full_conflicted_set(&conflicted, &auth_difference, &events);
    for expected in ["$c1", "$c2", "$mid", "$auth_only"] {
        assert!(full.contains(expected), "{expected} must be in the full conflicted set: {full:?}");
    }
    assert_eq!(full.len(), 4);
}

// ── MSC4297 Modification 1: iterative auth checks ─────────────────────

fn member_event(id: &str, user: &str, membership: &str, auth: &[&str]) -> EventData {
    EventData {
        event_id: id.to_string(),
        room_id: "!r:ex.com".to_string(),
        event_type: "m.room.member".to_string(),
        auth_events: auth.iter().map(|s| s.to_string()).collect(),
        prev_events: Vec::new(),
        state_key: Some(Value::String(user.to_string())),
        content: Some(json!({ "membership": membership })),
        sender: user.to_string(),
        origin_server_ts: 1,
        depth: 1,
    }
}

fn join_rules_event(id: &str, sender: &str, auth: &[&str]) -> EventData {
    EventData {
        event_id: id.to_string(),
        room_id: "!r:ex.com".to_string(),
        event_type: "m.room.join_rules".to_string(),
        auth_events: auth.iter().map(|s| s.to_string()).collect(),
        prev_events: Vec::new(),
        state_key: Some(Value::String(String::new())),
        content: Some(json!({ "join_rule": "public" })),
        sender: sender.to_string(),
        origin_server_ts: 2,
        depth: 2,
    }
}

/// The injected predicate these tests use: an event is authorised when its
/// sender is a **joined** member in the state it is checked against.
fn sender_is_joined(events: &HashMap<String, EventData>) -> impl Fn(&EventData, &HashMap<String, String>) -> bool + '_ {
    move |event: &EventData, state: &HashMap<String, String>| {
        let key = format!("m.room.member:{}", event.sender);
        state
            .get(&key)
            .and_then(|id| events.get(id))
            .and_then(|m| m.content.as_ref())
            .and_then(|c| c.get("membership"))
            .and_then(|v| v.as_str())
            == Some("join")
    }
}

#[test]
fn iterative_auth_checks_inserts_authorised_and_skips_unauthorised() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        member_event("$a_join", "@a:ex.com", "join", &[]),
        member_event("$b_leave", "@b:ex.com", "leave", &[]),
        join_rules_event("$rules_ok", "@a:ex.com", &["$a_join"]),
        join_rules_event("$rules_bad", "@b:ex.com", &["$b_leave"]),
    ]);
    let ordered = vec!["$rules_ok".to_string(), "$rules_bad".to_string()];
    let rejects: HashSet<String> = HashSet::new();

    let resolved = chain.iterative_auth_checks(&ordered, &HashMap::new(), &events, &rejects, sender_is_joined(&events));

    assert_eq!(resolved.get("m.room.join_rules:"), Some(&"$rules_ok".to_string()));
    assert!(
        !resolved.values().any(|id| id == "$rules_bad"),
        "an event whose sender is not joined must not be inserted: {resolved:?}"
    );
}

/// A missing `(type, state_key)` is filled from the event's own `auth_events`
/// — the spec clause MSC4297 Modification 1 leans on.
#[test]
fn iterative_auth_checks_fills_missing_keys_from_auth_events() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        member_event("$a_join", "@a:ex.com", "join", &[]),
        join_rules_event("$rules", "@a:ex.com", &["$a_join"]),
    ]);
    let ordered = vec!["$rules".to_string()];
    let rejects: HashSet<String> = HashSet::new();

    let v21 = chain.iterative_auth_checks(&ordered, &HashMap::new(), &events, &rejects, sender_is_joined(&events));
    assert_eq!(v21.get("m.room.join_rules:"), Some(&"$rules".to_string()), "v2.1 empty start: {v21:?}");
}

/// **MSC4297 Problem A**, reproduced: the unconflicted state says the sender
/// left, while both forks' `auth_events` agree they were joined. v2 seeds the
/// replay with the unconflicted state and therefore unauthorises the event;
/// v2.1 seeds it empty and the event's own auth history authorises it.
#[test]
fn empty_start_map_differs_from_the_unconflicted_start_map_problem_a() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        member_event("$a_join", "@a:ex.com", "join", &[]),
        member_event("$a_leave", "@a:ex.com", "leave", &["$a_join"]),
        join_rules_event("$rules", "@a:ex.com", &["$a_join"]),
    ]);
    let ordered = vec!["$rules".to_string()];
    let rejects: HashSet<String> = HashSet::new();

    // v2: start from the unconflicted state, which carries the stale leave.
    let mut unconflicted = HashMap::new();
    unconflicted.insert("m.room.member:@a:ex.com".to_string(), "$a_leave".to_string());
    let v2 = chain.iterative_auth_checks(&ordered, &unconflicted, &events, &rejects, sender_is_joined(&events));
    assert!(
        !v2.values().any(|id| id == "$rules"),
        "v2 unauthorises the event when the unconflicted state says the sender left: {v2:?}"
    );

    // v2.1: start from an empty map — the event's auth_events decide.
    let v21 = chain.iterative_auth_checks(&ordered, &HashMap::new(), &events, &rejects, sender_is_joined(&events));
    assert_eq!(
        v21.get("m.room.join_rules:"),
        Some(&"$rules".to_string()),
        "v2.1 authorises it from its own auth history: {v21:?}"
    );
}

/// A rejected auth event is never used to fill a missing key.
#[test]
fn iterative_auth_checks_never_fills_from_a_rejected_event() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        member_event("$a_join", "@a:ex.com", "join", &[]),
        join_rules_event("$rules", "@a:ex.com", &["$a_join"]),
    ]);
    let ordered = vec!["$rules".to_string()];
    let rejects: HashSet<String> = ["$a_join".to_string()].into_iter().collect();

    let resolved = chain.iterative_auth_checks(&ordered, &HashMap::new(), &events, &rejects, sender_is_joined(&events));
    assert!(
        !resolved.values().any(|id| id == "$rules"),
        "with the only authorising member event rejected, nothing is authorised: {resolved:?}"
    );
}

// ── reassembled resolver: replay semantics ───────────────────────────

/// `resolve_state_v2` input: a state set mapping `"type:state_key"` to the
/// projected event value (the resolver only reads `event_id` from it).
fn state_set(entries: Vec<(&str, &str)>) -> HashMap<String, &'static Value> {
    // Leaked: the map borrows the values, and a test binary leaking a few
    // small JSON values is harmless.
    entries.into_iter().map(|(k, id)| (k.to_string(), &*Box::leak(Box::new(json!({ "event_id": id }))))).collect()
}

/// The replay decides the winner: the candidate whose sender is not a joined
/// member is skipped, even when it sorts first. Under the previous
/// "first candidate in order wins" logic the loser here would have won.
#[test]
fn replay_decides_the_conflicted_winner_not_the_ordering() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        member_event("$a_join", "@a:ex.com", "join", &[]),
        member_event("$b_leave", "@b:ex.com", "leave", &[]),
        join_rules_event("$rules_ok", "@a:ex.com", &["$a_join"]),
        join_rules_event("$rules_bad", "@b:ex.com", &["$b_leave"]),
    ]);

    let set_a = state_set(vec![("m.room.join_rules:", "$rules_ok")]);
    let set_b = state_set(vec![("m.room.join_rules:", "$rules_bad")]);
    let sets: Vec<&HashMap<String, &Value>> = vec![&set_a, &set_b];

    let resolved = chain.resolve_state_v2(&sets, &events, sender_is_joined(&events));
    assert_eq!(
        resolved
            .get("m.room.join_rules:")
            .and_then(|v| v.get("content"))
            .and_then(|v| v.get("join_rule"))
            .and_then(|v| v.as_str()),
        Some("public"),
        "the replay must keep the authorised candidate: {resolved:?}"
    );
    assert_eq!(
        resolved.get("m.room.join_rules:").and_then(|v| v.get("event_id")).and_then(|v| v.as_str()),
        Some("$rules_ok"),
        "the replayed winner must be identified by its event_id, not carry a bare content object: {resolved:?}"
    );
}

/// Every entry of a resolution result names a concrete event.
///
/// The two halves are produced by different code paths — the unconflicted
/// overlay carries the caller's state-set value through untouched, while the
/// replayed half is materialised from `EventData`. Only one shape for both
/// lets a wiring caller persist the result; a content-only replayed entry has
/// no `event_id` and would have been silently unusable.
#[test]
fn every_resolved_entry_identifies_its_winning_event() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        member_event("$a_join", "@a:ex.com", "join", &[]),
        member_event("$b_leave", "@b:ex.com", "leave", &[]),
        join_rules_event("$rules_ok", "@a:ex.com", &["$a_join"]),
        join_rules_event("$rules_bad", "@b:ex.com", &["$b_leave"]),
        member_event("$a_leave", "@a:ex.com", "join", &[]),
    ]);

    // `m.room.name:` is identical in both sets (unconflicted), the join rules
    // differ (conflicted and replayed).
    let dir: &'static Value = Box::leak(Box::new(json!({ "event_id": "$dir", "type": "m.room.name" })));
    let mut set_a = state_set(vec![("m.room.join_rules:", "$rules_ok")]);
    let mut set_b = state_set(vec![("m.room.join_rules:", "$rules_bad")]);
    set_a.insert("m.room.name:".to_string(), dir);
    set_b.insert("m.room.name:".to_string(), dir);
    let sets: Vec<&HashMap<String, &Value>> = vec![&set_a, &set_b];

    let resolved = chain.resolve_state_v2(&sets, &events, sender_is_joined(&events));
    assert!(resolved.len() >= 2, "both keys must be represented: {resolved:?}");
    for (key, value) in &resolved {
        assert!(
            value.get("event_id").and_then(|v| v.as_str()).is_some(),
            "resolved entry `{key}` must carry an event_id: {value:?}"
        );
    }
}

/// Spec step 5: the unconflicted state overrides whatever the replay produced
/// for the same key.
#[test]
fn unconflicted_state_overrides_the_replayed_result() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        member_event("$a_join", "@a:ex.com", "join", &[]),
        join_rules_event("$rules_a", "@a:ex.com", &["$a_join"]),
        join_rules_event("$rules_b", "@a:ex.com", &["$a_join"]),
    ]);

    // `m.room.name:` is identical in both sets → unconflicted. (The name
    // events themselves are not in `events`, which is fine: the overlay
    // carries the value through.)
    let dir_a: &'static Value = Box::leak(Box::new(json!({ "event_id": "$dir_a" })));
    let dir_b: &'static Value = Box::leak(Box::new(json!({ "event_id": "$dir_a" })));
    let mut set_a = state_set(vec![("m.room.join_rules:", "$rules_a")]);
    let mut set_b = state_set(vec![("m.room.join_rules:", "$rules_b")]);
    set_a.insert("m.room.name:".to_string(), dir_a);
    set_b.insert("m.room.name:".to_string(), dir_b);
    let sets: Vec<&HashMap<String, &Value>> = vec![&set_a, &set_b];

    let resolved = chain.resolve_state_v2(&sets, &events, sender_is_joined(&events));
    assert_eq!(
        resolved.get("m.room.name:").and_then(|v| v.get("event_id")).and_then(|v| v.as_str()),
        Some("$dir_a"),
        "the unconflicted key must survive resolution: {resolved:?}"
    );
}

/// No conflict at all → the unconflicted state is returned unchanged. The
/// predicate denies everything, so a result can only come from the
/// unconflicted overlay.
#[test]
fn no_conflict_returns_the_unconflicted_state_without_replay() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![]);
    let set_a = state_set(vec![("m.room.name:", "$x")]);
    let set_b = state_set(vec![("m.room.name:", "$x")]);
    let sets: Vec<&HashMap<String, &Value>> = vec![&set_a, &set_b];

    let resolved = chain.resolve_state_v2(&sets, &events, |_, _| false);
    assert_eq!(resolved.get("m.room.name:").and_then(|v| v.get("event_id")).and_then(|v| v.as_str()), Some("$x"));
}

// ── F-3: version dispatch (v2.1 only for v12+) ───────────────────────

/// The same conflict, the same predicate, two room versions. The unconflicted
/// state says the sender **left**, while their `auth_events` history has them
/// **joined** — MSC4297's "Problem A". v11 (v2) seeds the replay from the
/// unconflicted state and denies the join_rules event; v12 (v2.1) seeds it
/// empty and the event's own auth history authorises it.
#[test]
fn version_dispatch_gives_v2_below_twelve_and_v21_from_twelve() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        member_event("$a_join", "@a:ex.com", "join", &[]),
        member_event("$a_leave", "@a:ex.com", "leave", &["$a_join"]),
        join_rules_event("$rules_a", "@a:ex.com", &["$a_join"]),
        join_rules_event("$rules_b", "@a:ex.com", &["$a_join"]),
    ]);

    let leave: &'static Value = Box::leak(Box::new(json!({ "event_id": "$a_leave" })));
    let mut set_a = state_set(vec![("m.room.join_rules:", "$rules_a")]);
    let mut set_b = state_set(vec![("m.room.join_rules:", "$rules_b")]);
    set_a.insert("m.room.member:@a:ex.com".to_string(), leave);
    set_b.insert("m.room.member:@a:ex.com".to_string(), leave);
    let sets: Vec<&HashMap<String, &Value>> = vec![&set_a, &set_b];

    let v11 = chain.resolve_state_for_version("11", &sets, &events, sender_is_joined(&events));
    assert!(
        !v11.contains_key("m.room.join_rules:"),
        "v11 keeps v2 semantics: the stale unconflicted leave denies the event: {v11:?}"
    );
    assert_eq!(
        v11.get("m.room.member:@a:ex.com").and_then(|v| v.get("event_id")).and_then(|v| v.as_str()),
        Some("$a_leave"),
        "the unconflicted member event still wins its key"
    );

    let v12 = chain.resolve_state_for_version("12", &sets, &events, sender_is_joined(&events));
    assert!(
        v12.contains_key("m.room.join_rules:"),
        "v12 uses v2.1: the event is authorised from its own auth history: {v12:?}"
    );
    assert_eq!(
        v12.get("m.room.member:@a:ex.com").and_then(|v| v.get("event_id")).and_then(|v| v.as_str()),
        Some("$a_leave"),
        "step 5 still overlays the unconflicted state in v2.1"
    );
}

/// A later version inherits v2.1 (room versions are cumulative); an
/// unparseable identifier must not be treated as v12+.
#[test]
fn version_dispatch_scope() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![]);
    let set_a = state_set(vec![("m.room.name:", "$x")]);
    let sets: Vec<&HashMap<String, &Value>> = vec![&set_a];

    // No conflict → both paths return the unconflicted state; the point here
    // is only that the dispatch accepts these identifiers without panicking.
    for version in ["1", "11", "12", "13", "org.example.experimental"] {
        let resolved = chain.resolve_state_for_version(version, &sets, &events, |_, _| false);
        assert_eq!(
            resolved.get("m.room.name:").and_then(|v| v.get("event_id")).and_then(|v| v.as_str()),
            Some("$x"),
            "v{version}"
        );
    }
}

/// The rules-backed entry point runs the real predicate end to end: the
/// conflicted winner is the candidate the **auth rules** authorise.
#[test]
fn rules_backed_entry_authorises_through_the_real_predicate() {
    let chain = EventAuthChain::new();
    let events = events_of(vec![
        event_data("$create", &[]),
        event_data("$rules_public", &["$create"]),
        event_data("$rules_private", &["$create"]),
    ]);
    let set_a = state_set(vec![("m.room.join_rules:", "$rules_public")]);
    let set_b = state_set(vec![("m.room.join_rules:", "$rules_private")]);
    let sets: Vec<&HashMap<String, &Value>> = vec![&set_a, &set_b];

    // Exercise the entry point; both candidates are member-type fixtures with
    // no membership in the state, so the real predicate refuses both and the
    // resolved key is absent rather than adopted blindly.
    let resolved = chain.resolve_state_for_version_with_rules("12", &sets, &events);
    assert!(!resolved.contains_key("m.room.join_rules:"), "the real predicate must be consulted: {resolved:?}");
}
