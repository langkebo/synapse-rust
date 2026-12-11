//! 状态解析主流程（v2 / v2.1）：迭代认证检查、按房间版本分派与重放。

use super::super::models::*;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};

impl EventAuthChain {
    /// See [`resolve_state_with_auth_chain`
    pub fn resolve_state_with_auth_chain<'a>(
        &'a self,
        events: &'a HashMap<String, EventData>,
        event_ids: &[&'a str],
    ) -> HashMap<String, &'a Value> {
        let mut state: HashMap<String, &Value> = HashMap::new();
        // 每个状态槽位当前胜者的 (origin_server_ts, event_id)，用于确定性裁决：
        // 与 detect_conflicts 同一约定 —— 时间戳大者胜，平票时 event_id 小者胜。
        // 不带该裁决时，胜者由 HashMap 迭代/BFS 顺序决定，同输入可能产出不同结果。
        let mut slot_winners: HashMap<String, (i64, &str)> = HashMap::new();
        let mut processed = HashSet::new();
        let mut queue: VecDeque<&str> = event_ids.iter().copied().collect();
        let mut hops = 0;

        while let Some(event_id) = queue.pop_front() {
            if hops > STATE_RESOLUTION_MAX_HOPS * 10 {
                tracing::warn!("State resolution exceeded max hops, stopping");
                break;
            }

            if processed.contains(event_id) {
                continue;
            }
            processed.insert(event_id);

            if let Some(event) = events.get(event_id) {
                if let Some(state_key) = event.state_key.as_ref() {
                    let state_key_str = state_key.as_str().unwrap_or("");
                    // Empty state_key is valid for events like m.room.name
                    if let Some(content) = event.content.as_ref() {
                        let slot = format!("{}:{}", event.event_type, state_key_str);
                        let wins = match slot_winners.get(&slot) {
                            None => true,
                            Some(&(ts, eid)) => {
                                event.origin_server_ts > ts
                                    || (event.origin_server_ts == ts && event.event_id.as_str() < eid)
                            }
                        };
                        if wins {
                            slot_winners.insert(slot.clone(), (event.origin_server_ts, event.event_id.as_str()));
                            state.insert(slot, content);
                        }
                    }
                }

                for auth_eid in &event.auth_events {
                    if !processed.contains(auth_eid.as_str()) {
                        queue.push_back(auth_eid);
                    }
                }
            }
            hops += 1;
        }

        state
    }

    /// **Iterative auth checks** — the replay step shared by state resolution
    /// v2 and v2.1.
    ///
    /// Spec algorithm: walk `ordered_event_ids` in order; for each event, ensure
    /// the state it is checked against contains the keys its `auth_events` name
    /// — *"If a (event_type, state_key) key that is required for checking the
    /// authorization rules is not present in the state, then the appropriate
    /// state event from the event's `auth_events` is used if the auth event is
    /// not rejected"* — then, if the event is authorised, insert it into the
    /// state.
    ///
    /// # The v2 / v2.1 difference lives entirely in `start_state`
    ///
    /// MSC4297 Modification 1 changes only what this function is *seeded* with:
    /// v2 passes the **unconflicted** state map, v2.1 passes an **empty** map, so
    /// that the replay is driven by each event's own `auth_events` history rather
    /// than by a possibly-stale unconflicted state (the MSC's "Problem A"). This
    /// function therefore takes the start map as a parameter and makes no
    /// assumption about which one it gets — the caller owns that decision, which
    /// is exactly where v2.1 must be distinguishable from v2.
    ///
    /// # The authorisation predicate is injected
    ///
    /// `is_authorised` is the `_check_event_auth` half. This crate has no
    /// spec auth-rules engine that operates on a state *map* (`event_auth::rules`
    /// authorises a single inbound event against its own `auth_events`), so it is
    /// a parameter rather than a duplicated rule set: the resolver supplies the
    /// rules, this function owns the replay mechanics.
    ///
    /// `rejected` holds event IDs the caller already rejected; they are never
    /// used to fill a missing key, per the spec's "if the auth event is not
    /// rejected".
    pub fn iterative_auth_checks<F>(
        &self,
        ordered_event_ids: &[String],
        start_state: &HashMap<String, String>,
        events: &HashMap<String, EventData>,
        rejected: &HashSet<String>,
        is_authorised: F,
    ) -> HashMap<String, String>
    where
        F: Fn(&EventData, &HashMap<String, String>) -> bool,
    {
        let mut resolved = start_state.clone();

        for event_id in ordered_event_ids {
            let Some(event) = events.get(event_id) else { continue };

            // Fill every key the event's auth chain names, walking it
            // transitively: the auth event that carries a key may itself be
            // reached through another auth event.
            let mut stack: Vec<&String> = event.auth_events.iter().collect();
            let mut visited: HashSet<&str> = HashSet::new();
            while let Some(auth_id) = stack.pop() {
                if !visited.insert(auth_id.as_str()) || rejected.contains(auth_id) {
                    continue;
                }
                let Some(auth_event) = events.get(auth_id) else { continue };
                if let Some(key) = Self::state_map_key(auth_event) {
                    resolved.entry(key).or_insert_with(|| auth_id.clone());
                }
                for next in &auth_event.auth_events {
                    stack.push(next);
                }
            }

            if is_authorised(event, &resolved) {
                if let Some(key) = Self::state_map_key(event) {
                    resolved.insert(key, event_id.clone());
                }
            }
        }

        resolved
    }

    /// See [`resolve_state_v2`.
    /// Resolve conflicting state (state resolution v2.1, MSC4297).
    ///
    /// `is_authorised` is the `_check_event_auth` half injected by the caller —
    /// see [`Self::iterative_auth_checks`] for why it is a parameter.
    ///
    /// Mechanics: split the state sets into unconflicted and conflicted keys,
    /// build the **full conflicted set** (conflicted ∪ conflicted state subgraph
    /// ∪ auth difference), order it, **replay** it with iterative auth checks
    /// starting from an **empty** state map (v2.1 Modification 1), then overlay
    /// the unconflicted state (spec step 5).
    pub fn resolve_state_v2<F>(
        &self,
        state_sets: &[&HashMap<String, &Value>],
        events: &HashMap<String, EventData>,
        is_authorised: F,
    ) -> HashMap<String, Value>
    where
        F: Fn(&EventData, &HashMap<String, String>) -> bool,
    {
        self.resolve_state_with_start(state_sets, events, &HashMap::new(), is_authorised)
    }

    /// Resolve conflicting state under `room_version`.
    ///
    /// MSC4297 (state resolution v2.1) is a room v12 change: MSC4304 folds it
    /// into v12. The **only** difference from v2 is what the iterative auth
    /// checks are seeded with, so the version dispatch is exactly this choice:
    ///
    /// * **v12+** — replay from an **empty** state map (v2.1 Modification 1);
    /// * **v1–v11** — replay from the **unconflicted** state map (v2), unchanged.
    ///
    /// F-3's contract: v2.1 must not leak into earlier room versions, and v2 must
    /// not be silently upgraded for them.
    pub fn resolve_state_for_version<F>(
        &self,
        room_version: &str,
        state_sets: &[&HashMap<String, &Value>],
        events: &HashMap<String, EventData>,
        is_authorised: F,
    ) -> HashMap<String, Value>
    where
        F: Fn(&EventData, &HashMap<String, String>) -> bool,
    {
        if synapse_common::room_versions::room_version_at_least(room_version, 12) {
            // v2.1: empty start map.
            self.resolve_state_with_start(state_sets, events, &HashMap::new(), is_authorised)
        } else {
            // v2: the unconflicted state seeds the replay.
            let mut unconflicted: HashMap<String, String> = HashMap::new();
            if let Some(first) = state_sets.first() {
                for key in first.keys() {
                    let first_val = first.get(key).copied();
                    if state_sets.iter().all(|s| s.get(key).copied() == first_val) {
                        if let Some(event_id) = first_val.and_then(|v| v.get("event_id")).and_then(|v| v.as_str()) {
                            unconflicted.insert(key.clone(), event_id.to_string());
                        }
                    }
                }
            }
            self.resolve_state_with_start(state_sets, events, &unconflicted, is_authorised)
        }
    }

    /// Resolve conflicting state with the repository's own authorisation rules —
    /// [`super::super::state_map_auth::is_authorised_against_state`] — instead of a
    /// caller-supplied predicate.
    ///
    /// This is the entry point a wiring caller should reach for: the version
    /// dispatch is the same as [`Self::resolve_state_for_version`], and the
    /// predicate is the real one rather than a test double.
    pub fn resolve_state_for_version_with_rules(
        &self,
        room_version: &str,
        state_sets: &[&HashMap<String, &Value>],
        events: &HashMap<String, EventData>,
    ) -> HashMap<String, Value> {
        self.resolve_state_for_version(room_version, state_sets, events, |event, state| {
            super::super::state_map_auth::is_authorised_against_state(event, state, events, room_version)
        })
    }

    /// The shared implementation: `replay_start` is the state map the iterative
    /// auth checks begin from — empty for v2.1, the unconflicted map for v2.
    fn resolve_state_with_start<F>(
        &self,
        state_sets: &[&HashMap<String, &Value>],
        events: &HashMap<String, EventData>,
        replay_start: &HashMap<String, String>,
        is_authorised: F,
    ) -> HashMap<String, Value>
    where
        F: Fn(&EventData, &HashMap<String, String>) -> bool,
    {
        let mut resolved: HashMap<String, Value> = HashMap::new();
        let mut unconflicted: HashMap<String, &Value> = HashMap::new();
        let mut conflicted_keys: HashSet<String> = HashSet::new();

        if state_sets.is_empty() {
            return resolved;
        }

        let first_set = state_sets[0];
        for key in first_set.keys() {
            let first_val = first_set.get(key).copied();
            let all_same = state_sets.iter().all(|s| {
                let a = s.get(key).copied();
                let b = first_val;
                a == b
            });

            if all_same {
                if let Some(val) = first_val {
                    unconflicted.insert(key.clone(), val);
                }
            } else {
                conflicted_keys.insert(key.clone());
            }
        }

        for (key, val) in &unconflicted {
            resolved.insert(key.clone(), (*val).clone());
        }

        if conflicted_keys.is_empty() {
            return resolved;
        }

        // 收集所有冲突事件 (event_id), 按状态键分组.
        let mut conflicted_events_by_key: HashMap<String, Vec<String>> = HashMap::new();
        for key in &conflicted_keys {
            let mut candidates: Vec<String> = Vec::new();
            for state_set in state_sets {
                if let Some(val) = state_set.get(key) {
                    if let Some(event_id) = val.get("event_id").and_then(|v| v.as_str()) {
                        if !candidates.contains(&event_id.to_string()) {
                            candidates.push(event_id.to_string());
                        }
                    }
                }
            }
            conflicted_events_by_key.insert(key.clone(), candidates);
        }

        // MSC4297: every candidate named by a conflicted key is conflicted —
        // including keys only one state set carries (present in one, absent in
        // another is a conflict too, and v2 replays it).
        let conflicted_set: HashSet<String> = conflicted_events_by_key.values().flatten().cloned().collect();
        if conflicted_set.is_empty() {
            return resolved;
        }

        // The **full conflicted set** (v2.1): conflicted ∪ conflicted state
        // subgraph ∪ auth difference. A state set's full auth chain is the union
        // of the auth chains of the events it contains.
        let full_auth_chain = |state_set: &HashMap<String, &Value>| -> Vec<String> {
            let mut chain: Vec<String> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            for value in state_set.values() {
                let Some(event_id) = value.get("event_id").and_then(|v| v.as_str()) else {
                    continue;
                };
                for id in self.build_auth_chain_from_events(events, event_id) {
                    if seen.insert(id.clone()) {
                        chain.push(id);
                    }
                }
            }
            chain
        };

        let auth_difference = if state_sets.len() >= 2 {
            self.calculate_auth_difference(events, &full_auth_chain(state_sets[0]), &full_auth_chain(state_sets[1]))
        } else {
            HashSet::new()
        };

        let all_conflicted_eids: Vec<String> =
            self.full_conflicted_set(&conflicted_set, &auth_difference, events).into_iter().collect();

        // P0-11: the power levels map (user_id -> level) from the deepest
        // power_levels event available.
        let power_levels: HashMap<String, i64> = {
            let mut pl_events: Vec<&EventData> =
                events.values().filter(|e| e.event_type == "m.room.power_levels").collect();
            pl_events.sort_by(|a, b| b.depth.cmp(&a.depth).then_with(|| b.origin_server_ts.cmp(&a.origin_server_ts)));
            let mut map: HashMap<String, i64> = HashMap::new();
            if let Some(pl_event) = pl_events.first() {
                if let Some(content) = &pl_event.content {
                    if let Some(users) = content.get("users").and_then(|u| u.as_object()) {
                        for (user_id, power) in users {
                            if let Some(p) = power.as_i64() {
                                map.insert(user_id.clone(), p);
                            }
                        }
                    }
                }
            }
            map
        };

        // The mainline: the `m.room.power_levels` sequence reachable from
        // `m.room.create` along `auth_events`.
        let room_create = events.iter().find(|(_, e)| e.event_type == "m.room.create").map(|(eid, _)| eid.clone());
        let mainline =
            if let Some(create_id) = &room_create { self.compute_mainline(events, create_id) } else { Vec::new() };

        let auth_event_types: &[&str] = &[
            "m.room.create",
            "m.room.member",
            "m.room.power_levels",
            "m.room.join_rules",
            "m.room.history_visibility",
        ];
        let is_auth_event =
            |eid: &str| -> bool { events.get(eid).is_some_and(|e| auth_event_types.contains(&e.event_type.as_str())) };

        let auth_eids: Vec<String> = all_conflicted_eids.iter().filter(|e| is_auth_event(e)).cloned().collect();
        let non_auth_eids: Vec<String> = all_conflicted_eids.iter().filter(|e| !is_auth_event(e)).cloned().collect();

        // Conflicted power/auth events use **reverse topological power ordering**
        // (the sender's power level comes from the resolved power levels map);
        // the rest use **mainline ordering**.
        let power_of = |event: &EventData| -> i64 { power_levels.get(&event.sender).copied().unwrap_or(0) };
        let sorted_auth = self.reverse_topological_power_ordering(events, &auth_eids, power_of);
        let sorted_non_auth = self.mainline_ordering(events, &non_auth_eids, &mainline);

        let mut ordered_all: Vec<String> = sorted_auth;
        ordered_all.extend(sorted_non_auth);

        // MSC4297 Modification 1: replay from an **empty** state map, so each
        // event is authorised from its own `auth_events` history rather than from
        // the (possibly stale) unconflicted state — "Problem A".
        let replayed = self.iterative_auth_checks(&ordered_all, replay_start, events, &HashSet::new(), is_authorised);

        // Spec step 5: the unconflicted state wins for the keys it covers.
        for (key, val) in &unconflicted {
            resolved.insert(key.clone(), (*val).clone());
        }

        // Materialise the replayed state, skipping the keys step 5 settled.
        // The value is the full state event (not just its `content`): the result
        // is a `(type, state_key) -> winning event` map, so a caller must be able
        // to read the winner's `event_id` from every entry — a content-only entry
        // is unusable as state.
        for (key, event_id) in &replayed {
            if resolved.contains_key(key) {
                continue;
            }
            if let Some(event) = events.get(event_id) {
                resolved.insert(key.clone(), event.to_state_event_value());
            }
        }

        resolved
    }
}
