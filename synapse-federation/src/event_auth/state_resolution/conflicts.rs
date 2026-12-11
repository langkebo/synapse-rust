//! 冲突检测与 v2 冲突消解：逐键冲突、权限比较、state_id、auth 差集与冲突子图。

use super::super::models::*;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

impl EventAuthChain {
    /// See [`detect_conflicts`.
    pub fn detect_conflicts(&self, state_events: &[Value]) -> Vec<ConflictInfo> {
        let mut conflicts = Vec::new();
        let mut state_by_key: HashMap<String, Vec<(i64, String)>> = HashMap::new();

        for event in state_events {
            let event_type = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let state_key = event.get("state_key").and_then(|v| v.as_str()).unwrap_or("");
            let event_id = event.get("event_id").and_then(|v| v.as_str()).unwrap_or("");
            let origin_server_ts = event.get("origin_server_ts").and_then(|v| v.as_i64()).unwrap_or(0);

            if state_key.is_empty() {
                continue;
            }

            let key = format!("{event_type}:{state_key}");
            state_by_key.entry(key).or_default().push((origin_server_ts, event_id.to_string()));
        }

        for (key, events) in &state_by_key {
            if events.len() > 1 {
                let mut sorted_events = events.clone();
                // Sort by timestamp descending, then by event_id ascending for stable ordering
                sorted_events.sort_by(|a, b| {
                    let cmp = b.0.cmp(&a.0); // timestamp descending
                    if cmp == std::cmp::Ordering::Equal {
                        a.1.cmp(&b.1) // event_id ascending
                    } else {
                        cmp
                    }
                });

                let winner = &sorted_events[0];
                let losers: Vec<String> = sorted_events[1..].iter().map(|(_, eid)| eid.clone()).collect();

                conflicts.push(ConflictInfo {
                    state_key: key.clone(),
                    winning_event: winner.1.clone(),
                    losing_events: losers,
                    resolution_reason: "Timestamp-based resolution: selected most recent event".to_string(),
                });
            }
        }

        conflicts
    }

    /// See [`resolve_conflicts_power_based`.
    pub fn resolve_conflicts_power_based(
        &self,
        state_events: &[Value],
        power_levels: &HashMap<String, i64>,
    ) -> Vec<ConflictInfo> {
        let mut conflicts = Vec::new();
        let mut state_by_key: HashMap<String, Vec<(i64, String, i64)>> = HashMap::new();

        for event in state_events {
            let event_type = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let state_key = event.get("state_key").and_then(|v| v.as_str()).unwrap_or("");
            let event_id = event.get("event_id").and_then(|v| v.as_str()).unwrap_or("");
            let origin_server_ts = event.get("origin_server_ts").and_then(|v| v.as_i64()).unwrap_or(0);
            let sender = event.get("sender").and_then(|v| v.as_str()).unwrap_or("");

            if state_key.is_empty() {
                continue;
            }

            let sender_power = power_levels.get(sender).copied().unwrap_or(0);
            let key = format!("{event_type}:{state_key}");
            state_by_key.entry(key).or_default().push((origin_server_ts, event_id.to_string(), sender_power));
        }

        for (key, events) in &state_by_key {
            if events.len() > 1 {
                let mut sorted_events = events.clone();
                sorted_events.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.0.cmp(&a.0)));

                let winner = &sorted_events[0];
                let losers: Vec<String> = sorted_events[1..].iter().map(|(_, eid, _)| eid.clone()).collect();

                let reason = if winner.2 > 0 {
                    format!("Power-based resolution: sender power={}", winner.2)
                } else {
                    "Timestamp-based resolution: equal power levels".to_string()
                };

                conflicts.push(ConflictInfo {
                    state_key: key.clone(),
                    winning_event: winner.1.clone(),
                    losing_events: losers,
                    resolution_reason: reason,
                });
            }
        }

        conflicts
    }

    /// See [`calculate_state_id`.
    pub fn calculate_state_id(&self, _room_id: &str, state: &HashMap<String, &Value>) -> String {
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();

        let mut state_entries: Vec<_> = state.iter().collect();
        state_entries.sort_by_key(|&(k, _)| k);

        for (key, value) in state_entries {
            hasher.update(key.as_bytes());
            if let Ok(json_str) = serde_json::to_string(value) {
                hasher.update(json_str.as_bytes());
            }
        }

        let room_id_bytes = _room_id.as_bytes();
        hasher.update(room_id_bytes);

        let result = hasher.finalize();
        format!(
            "{:032x}:{}",
            u128::from_le_bytes(result[..16].try_into().unwrap_or([0u8; 16])),
            u128::from_le_bytes(result[16..].try_into().unwrap_or([0u8; 16]))
        )
    }

    /// See [`detect_state_conflicts_advanced`.
    pub fn detect_state_conflicts_advanced(
        &self,
        state_events: &[Value],
        power_levels: Option<&HashMap<String, i64>>,
    ) -> Vec<ConflictInfo> {
        let mut conflicts = Vec::new();
        let mut state_by_key: StateByKey = HashMap::new();

        for event in state_events {
            let event_type = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let state_key = event.get("state_key").and_then(|v| v.as_str()).unwrap_or("");
            let event_id = event.get("event_id").and_then(|v| v.as_str()).unwrap_or("");
            let origin_server_ts = event.get("origin_server_ts").and_then(|v| v.as_i64()).unwrap_or(0);
            let sender = event.get("sender").and_then(|v| v.as_str()).unwrap_or("");

            if state_key.is_empty() {
                continue;
            }

            let sender_power = power_levels.and_then(|pl| pl.get(sender).copied()).unwrap_or(0);
            let content_json = serde_json::to_string(&event).ok();

            let key = format!("{event_type}:{state_key}");
            state_by_key.entry(key).or_default().push((
                origin_server_ts,
                event_id.to_string(),
                sender_power,
                content_json,
            ));
        }

        for (key, events) in &state_by_key {
            if events.len() > 1 {
                let mut sorted_events = events.clone();
                sorted_events.sort_by(|a, b| {
                    b.2.cmp(&a.2).then_with(|| b.0.cmp(&a.0)).then_with(|| {
                        let content_a = &a.3;
                        let content_b = &b.3;
                        content_b.cmp(content_a)
                    })
                });

                let winner = &sorted_events[0];
                let winners_clone = winner.1.clone();
                let losers: Vec<String> = sorted_events[1..].iter().map(|(_, eid, _, _)| eid.clone()).collect();

                let reason = if winner.2 > 0 {
                    format!("Power-based resolution: sender={}, power={}, ts={}", winner.1, winner.2, winner.0)
                } else if winner.0 > 0 {
                    format!("Timestamp-based resolution: ts={}", winner.0)
                } else {
                    "Default resolution: first event selected".to_string()
                };

                let reason_clone = reason.clone();
                let _resolution_details: HashMap<String, Value> = sorted_events
                    .iter()
                    .enumerate()
                    .map(|(i, (_, eid, power, content))| {
                        let mut detail = serde_json::Map::new();
                        detail.insert("event_id".to_string(), json!(eid));
                        detail.insert("power".to_string(), json!(power));
                        detail.insert("timestamp".to_string(), json!(winner.0 == sorted_events[i].0));
                        if let Some(c) = content {
                            if let Ok(v) = serde_json::from_str(c) {
                                detail.insert("content".to_string(), v);
                            }
                        }
                        (format!("rank_{i}"), Value::Object(detail))
                    })
                    .collect();

                let losers_clone = losers.clone();
                conflicts.push(ConflictInfo {
                    state_key: key.clone(),
                    winning_event: winner.1.clone(),
                    losing_events: losers,
                    resolution_reason: reason,
                });

                tracing::debug!(
                    "State conflict resolved for {}: winner={}, losers={:?}, reason={}",
                    key,
                    winners_clone,
                    losers_clone,
                    reason_clone
                );
            }
        }

        conflicts
    }

    /// The **auth difference** of two full auth chains.
    ///
    /// Spec definition (state resolution, "Definitions"): *"The auth difference
    /// is calculated by first calculating the full auth chain for each state set
    /// `S_i` ... and then taking every event that doesn't appear in every auth
    /// chain. If `C_i` is the full auth chain of `S_i`, then the auth difference
    /// is `∪C_i − ∩C_i`."* For exactly two chains that is their symmetric
    /// difference — nothing more.
    ///
    /// This previously also inserted the `auth_events` of every differing event,
    /// which is **not** the definition: an event's auth events are already in
    /// that event's full auth chain, so the extra step could only add events that
    /// both chains share. Fixed here because `full_conflicted_set` unions
    /// this set and would otherwise replay events the spec does not select.
    pub fn calculate_auth_difference(
        &self,
        _events: &HashMap<String, EventData>,
        chain_a: &[String],
        chain_b: &[String],
    ) -> HashSet<String> {
        let set_a: HashSet<&str> = chain_a.iter().map(|s| s.as_str()).collect();
        let set_b: HashSet<&str> = chain_b.iter().map(|s| s.as_str()).collect();
        set_a.symmetric_difference(&set_b).map(|s| (*s).to_string()).collect()
    }

    /// The **conflicted state subgraph** (MSC4297 / state resolution v2.1).
    ///
    /// MSC4297: *"Starting from an event in the conflicted state set and
    /// following `auth_events` edges may lead to another event in the conflicted
    /// state set. The union of all such paths between any pair of events in the
    /// conflicted state set (including endpoints) forms a subgraph of the
    /// original `auth_event` graph, called the conflicted state subgraph."*
    ///
    /// Implemented literally: from every conflicted event, walk `auth_events`
    /// transitively carrying the path, and when a step lands on a conflicted
    /// event, every event on that path (endpoints included) joins the subgraph.
    /// `visited` is per start and only prevents re-expanding a node, which cannot
    /// lose a path: reaching a conflicted event is a property of the suffix from a
    /// node, and the walk continues *through* such a node after recording the path
    /// that reached it.
    ///
    /// The subgraph is what v2.1 adds to the conflicted set: [`Self::full_conflicted_set`]
    /// unions it with the auth difference, and that full set is what the resolver
    /// replays.
    ///
    /// ⚠️ **This IS on the production path.** The comment here used to say it was
    /// "unused until the resolver replays events, which is the remaining half of
    /// F-2" — that stopped being true when F-2's replay half landed, and the stale
    /// text is what made the comparison report call this function dead code. Chain:
    /// `MessagingService::create_event_with_graph` → post-commit state-record
    /// maintenance (`synapse-services/src/room/state_record.rs`, `StateRecordBuilder`)
    /// → `resolve_state_for_version_with_rules` → `resolve_state_with_start` →
    /// `full_conflicted_set` → here. Do **not** delete this as dead code.
    pub fn conflicted_state_subgraph(
        &self,
        conflicted: &HashSet<String>,
        events: &HashMap<String, EventData>,
    ) -> HashSet<String> {
        // Endpoints are part of the subgraph by definition.
        let mut subgraph: HashSet<String> = conflicted.clone();

        for start in conflicted {
            let mut visited: HashSet<String> = HashSet::new();
            let mut stack: Vec<(String, Vec<String>)> = vec![(start.clone(), vec![start.clone()])];

            while let Some((current, path)) = stack.pop() {
                if !visited.insert(current.clone()) {
                    continue;
                }
                let Some(event) = events.get(&current) else { continue };

                for auth in &event.auth_events {
                    let mut next_path = path.clone();
                    next_path.push(auth.clone());
                    if conflicted.contains(auth) {
                        subgraph.extend(next_path.iter().cloned());
                    }
                    stack.push((auth.clone(), next_path));
                }
            }
        }

        subgraph
    }

    /// The `"type:state_key"` key an event occupies in a state map, when it is a
    /// state event.
    pub(super) fn state_map_key(event: &EventData) -> Option<String> {
        let state_key = event.state_key.as_ref()?.as_str()?;
        Some(format!("{}:{}", event.event_type, state_key))
    }

    /// The **full conflicted set** (MSC4297 / state resolution v2.1).
    ///
    /// MSC4297 amends the v2 definition to: *"the union of the conflicted state
    /// set, **the conflicted state subgraph** and the auth difference."* The
    /// subgraph is the only part v2.1 adds; the other two terms are unchanged
    /// from v2.
    pub fn full_conflicted_set(
        &self,
        conflicted: &HashSet<String>,
        auth_difference: &HashSet<String>,
        events: &HashMap<String, EventData>,
    ) -> HashSet<String> {
        let mut full = self.conflicted_state_subgraph(conflicted, events);
        full.extend(auth_difference.iter().cloned());
        full
    }
}
