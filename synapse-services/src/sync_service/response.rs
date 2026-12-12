use super::types::*;
use super::SyncService;
use crate::room::messaging::history_visibility::HistoryCut;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use synapse_common::current_timestamp_millis;
use synapse_common::map_internal;
use synapse_common::*;
use synapse_storage::event::SinceFilter;
use synapse_storage::event::{RoomEvent, StateEvent};

impl SyncService {
    /// See [`build_sync_response`].
    pub(crate) async fn build_sync_response(
        &self,
        request: BuildSyncResponseRequest<'_>,
    ) -> ApiResult<serde_json::Value> {
        let BuildSyncResponseRequest {
            user_id,
            device_id,
            room_ids,
            room_sections,
            room_events,
            response_filter,
            timeline_limit,
            since_token,
            is_incremental,
            use_state_after,
            state_after_is_unstable,
            requested_room_count,
        } = request;
        let room_filter = response_filter.and_then(|filter| filter.room.as_ref());
        let event_fields = response_filter.and_then(|filter| filter.event_fields.as_deref());
        let event_format = response_filter.map(|filter| filter.event_format).unwrap_or_default();
        let lazy_load_members = Self::room_filter_requests_lazy_members(room_filter);

        // MSC4222: the room-level `state` ↔ `state_after` rename is applied in
        // `build_room_sync_value`; no extra query is needed because the local
        // state batch is already `stream_ordering > since` **without an upper
        // bound** (see `get_state_events_since_batch`), i.e. it already covers
        // the whole timeline — exactly what `state_after` means.
        let since_ts = Self::event_since_ts(since_token);
        // S6: always use StreamOrdering. Timestamp-based tokens are converted
        // to 0 for a full resync, eliminating the OriginServerTs path.
        let since_stream_ordering = since_token.as_ref().map(|t| {
            if t.stream_id > 0 && t.stream_id < Self::TIMESTAMP_TOKEN_MIN {
                t.stream_id
            } else {
                0
            }
        });
        let (changed_members_by_room, state_change_ts_by_room) = if is_incremental {
            let state_ts_result = self
                .event_reader
                .get_state_change_timestamps_batch(
                    room_ids,
                    SinceFilter::StreamOrdering(since_stream_ordering.unwrap_or(0)),
                )
                .await
                .map_err(ApiError::from)?;
            if lazy_load_members {
                let changed_members = self
                    .event_reader
                    .get_membership_state_keys_since_batch(
                        room_ids,
                        SinceFilter::StreamOrdering(since_stream_ordering.unwrap_or(0)),
                    )
                    .await
                    .map_err(ApiError::from)?;
                (changed_members, state_ts_result)
            } else {
                (HashMap::<String, HashSet<String>>::new(), state_ts_result)
            }
        } else {
            (HashMap::<String, HashSet<String>>::new(), HashMap::<String, i64>::new())
        };
        let rooms_to_include = Self::rooms_to_include(
            room_ids,
            &room_events,
            &changed_members_by_room,
            &state_change_ts_by_room,
            is_incremental,
            self.performance.sync_max_initial_rooms,
        );
        let omitted = Self::initial_rooms_omitted(requested_room_count, rooms_to_include.len(), is_incremental);
        let changed_members_by_room = if is_incremental && lazy_load_members {
            changed_members_by_room
                .into_iter()
                .filter(|(room_id, _)| rooms_to_include.iter().any(|candidate| candidate == room_id))
                .collect::<HashMap<_, _>>()
        } else {
            HashMap::new()
        };
        let state_change_ts_by_room = if is_incremental {
            state_change_ts_by_room
                .into_iter()
                .filter(|(room_id, _)| rooms_to_include.iter().any(|candidate| candidate == room_id))
                .collect::<HashMap<_, _>>()
        } else {
            HashMap::new()
        };
        // The response's position, computed **before** the room loop because the
        // lazy-load bookkeeping needs it: every membership handed over below is
        // recorded against the very token the client will present next, and the
        // two must be the same number (upstream #20289 records `now_token`).
        let stream_id = Self::next_event_stream_id(since_token, &room_events, Some(&state_change_ts_by_room));
        // `m.room.history_visibility` is resolved **before** the room data because
        // it now feeds two consumers: the timeline filter *and* the unread counts'
        // floor. The counts must consult the very same boundary the filter used —
        // resolving it inside the join would let the two read a different member
        // event and disagree. The cost is nil in the common case: one state batch
        // for all rooms, plus a boundary read only for the restrictive ones.
        let history_cuts = self.history_cuts(&rooms_to_include, user_id).await?;

        let (
            state_by_room,
            ephemeral_by_room,
            room_account_data_by_room,
            unread_counts_by_room,
            presence_events,
            account_data_events,
            (to_device_events, to_device_stream_id),
            (device_lists, device_list_stream_id),
        ) = tokio::try_join!(
            self.get_state_events_for_sync_batch(
                &rooms_to_include,
                event_format,
                StateEventsBatchParams { since_ts, since_stream_ordering, is_incremental, lazy_load_members, user_id },
            ),
            self.get_room_ephemeral_events_batch(&rooms_to_include),
            self.get_room_account_data_events_batch(user_id, &rooms_to_include),
            self.get_unread_counts_batch(&rooms_to_include, user_id, &history_cuts),
            self.get_presence_events(user_id, since_token),
            self.get_account_data_events(user_id),
            self.get_to_device_events(user_id, device_id, since_token),
            self.get_device_lists(user_id, since_token),
        )?;

        // MSC4354: pre-fetch the rooms **in this response** with pins the user can see —
        // own rows ∪ federation's room-level rows (`user_id NOT LIKE '@%'`). Bounded by
        // `rooms_to_include`: with room-level rows in scope an unbounded prefetch would
        // degenerate into "every room any peer ever pinned". Fail-open on error.
        let sticky_rooms: HashSet<String> =
            self.get_sticky_event_rooms(user_id, &rooms_to_include).await.into_iter().collect();
        let presence_events = Self::apply_sync_filter_to_values(
            presence_events,
            response_filter.and_then(|filter| filter.presence.as_ref()),
        );
        let presence_events = Self::apply_event_fields_to_values(presence_events, event_fields);
        let account_data_events = Self::apply_event_fields_to_values(account_data_events, event_fields);
        let to_device_events = Self::apply_event_fields_to_values(to_device_events, event_fields);

        let mut joined_rooms = Map::new();
        let mut left_rooms = Map::new();
        let mut invited_rooms = Map::new();
        let mut knocked_rooms = Map::new();

        // P3-fix: collect the stripped-state rooms (invite + knock) and pre-fetch
        // their state in one batch per section, instead of issuing 8 queries per
        // room inside the loop below.
        let rooms_in_section = |section: SyncRoomSection| -> Vec<String> {
            rooms_to_include
                .iter()
                .filter(|room_id| room_sections.get(*room_id).copied() == Some(section))
                .cloned()
                .collect()
        };
        let invited_room_ids = rooms_in_section(SyncRoomSection::Invite);
        let knocked_room_ids = rooms_in_section(SyncRoomSection::Knock);
        let mut invited_stripped: HashMap<String, Vec<synapse_storage::event::StateEvent>> =
            if invited_room_ids.is_empty() {
                HashMap::new()
            } else {
                self.build_rooms_stripped_state(&invited_room_ids).await
            };
        let mut knocked_stripped: HashMap<String, Vec<synapse_storage::event::StateEvent>> =
            if knocked_room_ids.is_empty() {
                HashMap::new()
            } else {
                self.build_rooms_stripped_state(&knocked_room_ids).await
            };

        for room_id in &rooms_to_include {
            // MSC4311: invited/knocked rooms get stripped state (including
            // m.room.create) instead of full room sync. Skip the full sync
            // pipeline for them — a knocked room must never be rendered as joined.
            match room_sections.get(room_id).copied() {
                Some(SyncRoomSection::Invite) => {
                    let events = invited_stripped.remove(room_id).unwrap_or_default();
                    Self::insert_room_stripped_state(
                        &mut invited_rooms,
                        room_id,
                        &events,
                        user_id,
                        "invite_state",
                        "invite",
                    );
                    continue;
                }
                Some(SyncRoomSection::Knock) => {
                    let events = knocked_stripped.remove(room_id).unwrap_or_default();
                    Self::insert_room_stripped_state(
                        &mut knocked_rooms,
                        room_id,
                        &events,
                        user_id,
                        "knock_state",
                        "knock",
                    );
                    continue;
                }
                _ => {}
            }

            let events = room_events.get(room_id).cloned().unwrap_or_default();
            // `m.room.history_visibility`: drop the entries this caller is not
            // entitled to see *before* the timeline limit is applied, so `limited`
            // describes the slice the caller can actually read rather than one the
            // server just refused to hand over.
            let events =
                Self::apply_history_cut(events, history_cuts.get(room_id).copied().unwrap_or(HistoryCut::Unrestricted));
            let (timeline_events, timeline_limited) = Self::apply_timeline_limit(&events, timeline_limit);
            let state_events = Self::apply_sync_filter_to_values(
                state_by_room.get(room_id).cloned().unwrap_or_default(),
                room_filter.and_then(|filter| filter.state.as_ref()),
            );

            let state_events = self
                .apply_lazy_load_members(LazyLoadMembersRequest {
                    state_events,
                    timeline_events: &timeline_events,
                    user_id,
                    device_id,
                    room_id,
                    room_filter,
                    changed_member_ids: changed_members_by_room.get(room_id),
                    timeline_limited,
                    state_after: use_state_after,
                    enabled: lazy_load_members,
                    response_position: stream_id,
                    since_position: since_stream_ordering,
                })
                .await;
            let state_events = Self::apply_event_fields_to_values(state_events, event_fields);
            let ephemeral_events = Self::apply_sync_filter_to_values(
                ephemeral_by_room.get(room_id).cloned().unwrap_or_default(),
                room_filter.and_then(|filter| filter.ephemeral.as_ref()),
            );
            let ephemeral_events = Self::apply_event_fields_to_values(ephemeral_events, event_fields);
            let account_data_events = Self::apply_sync_filter_to_values(
                room_account_data_by_room.get(room_id).cloned().unwrap_or_default(),
                room_filter.and_then(|filter| filter.account_data.as_ref()),
            );
            let account_data_events = Self::apply_event_fields_to_values(account_data_events, event_fields);
            let (highlight_count, notification_count) = unread_counts_by_room.get(room_id).copied().unwrap_or((0, 0));
            let mut room_sync = Self::build_room_sync_value(BuildRoomSyncValueRequest {
                events,
                state_list: state_events,
                ephemeral_events,
                account_data_events,
                timeline_limit,
                counts: RoomSyncCounts { highlight_count, notification_count },
                event_fields,
                event_format,
                use_state_after,
                state_after_is_unstable,
            });

            // MSC4354: inject sticky_events. Only fetch for rooms flagged by the
            // pre-fetch above, so a wide initial sync does not query every room.
            // 注入逻辑与错误处理见 `sticky_inject`（BE-11）。
            if let Some(storage) = self.sticky_event_storage.as_ref() {
                if sticky_rooms.iter().any(|r| r == room_id) {
                    super::sticky_inject::inject_room_sticky_events(&mut room_sync, storage, room_id, user_id).await;
                }
            }

            if room_sync.is_object() && !room_sync.as_object().is_some_and(|o| o.is_empty()) {
                match room_sections.get(room_id).copied().unwrap_or(SyncRoomSection::Join) {
                    SyncRoomSection::Join => {
                        joined_rooms.insert(room_id.clone(), room_sync);
                    }
                    SyncRoomSection::Leave => {
                        left_rooms.insert(room_id.clone(), room_sync);
                    }
                    // MSC4311: Invite/Knock rooms are handled above via stripped
                    // state and never reach this match. The arms are unreachable
                    // but required for exhaustiveness; fail-closed by ignoring.
                    SyncRoomSection::Invite | SyncRoomSection::Knock => {}
                }
            }
        }

        let device_one_time_keys_count = self.build_device_one_time_keys_count(user_id, device_id).await?;

        let device_unused_fallback_key_types = self.build_device_unused_fallback_key_types(user_id, device_id).await?;

        let key_rotation_needed = self.build_key_rotation_needed(user_id).await?;

        let device_list_changes = self.build_device_list_changes(user_id, &device_lists).await?;

        let body = json!({
            "next_batch": SyncToken {
                stream_id,
                room_id: None,
                event_type: None,
                to_device_stream_id: Some(to_device_stream_id),
                device_list_stream_id: Some(device_list_stream_id),
            }.encode(),
            "rooms": {
                "join": joined_rooms,
                "invite": invited_rooms,
                "knock": knocked_rooms,
                "leave": left_rooms
            },
            "presence": { "events": presence_events },
            "account_data": { "events": account_data_events },
            "to_device": { "events": to_device_events },
            "device_lists": device_lists,
            "device_one_time_keys_count": device_one_time_keys_count,
            "device_unused_fallback_key_types": device_unused_fallback_key_types,
            "key_rotation_needed": key_rotation_needed,
            "device_list_changes": device_list_changes
        });
        Ok(SyncService::with_initial_rooms_omitted(body, omitted))
    }

    /// BUS-01：把初始同步的省略计数写进 namespaced 扩展字段。
    /// 计数为 0 时不写，保持标准响应最小化。
    pub(crate) fn with_initial_rooms_omitted(mut body: serde_json::Value, omitted: usize) -> serde_json::Value {
        if omitted > 0 {
            body["org.synapse_rust.sync.initial_rooms_omitted"] = serde_json::json!(omitted);
        }
        body
    }

    async fn build_device_one_time_keys_count(&self, user_id: &str, device_id: Option<&str>) -> ApiResult<Value> {
        let Some(device_id) = device_id else {
            return Ok(json!({}));
        };

        let counts = self
            .device_key_storage
            .get_one_time_keys_count_by_algorithm(user_id, device_id)
            .await
            .map_err(map_internal!("Failed to load one-time key count"))?;

        let mut result = serde_json::Map::new();
        for (algo, count) in counts {
            result.insert(algo, json!(count));
        }

        Ok(Value::Object(result))
    }

    async fn build_device_unused_fallback_key_types(&self, user_id: &str, device_id: Option<&str>) -> ApiResult<Value> {
        let Some(device_id) = device_id else {
            return Ok(json!([]));
        };

        let types = self
            .device_key_storage
            .get_unused_fallback_key_types(user_id, device_id)
            .await
            .map_err(map_internal!("Failed to load unused fallback key types"))?;

        Ok(json!(types))
    }

    async fn build_key_rotation_needed(&self, user_id: &str) -> ApiResult<Value> {
        let rooms = self
            .key_rotation_storage
            .get_rooms_needing_key_rotation(user_id)
            .await
            .map_err(map_internal!("Failed to get rooms needing key rotation"))?;

        Ok(json!({
            "rooms": rooms
        }))
    }

    async fn build_device_list_changes(&self, _user_id: &str, device_lists: &Value) -> ApiResult<Value> {
        let changed_users: Vec<String> = device_lists
            .get("changed")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();

        let left_users: Vec<String> = device_lists
            .get("left")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();

        let mut user_device_counts = serde_json::Map::new();

        if !changed_users.is_empty() {
            let counts = match self.device_key_storage.get_device_counts_batch(&changed_users).await {
                Ok(counts) => counts,
                Err(error) => {
                    ::tracing::warn!(
                        user_count = changed_users.len(),
                        error = %error,
                        "Failed to load device counts for device list changes; omitting device_count"
                    );
                    HashMap::new()
                }
            };
            for uid in &changed_users {
                if let Some(count) = counts.get(uid) {
                    user_device_counts.insert(
                        uid.clone(),
                        json!({
                            "device_count": count,
                            "change_type": "changed"
                        }),
                    );
                }
            }
        }

        for uid in &left_users {
            user_device_counts.insert(
                uid.clone(),
                json!({
                    "change_type": "left"
                }),
            );
        }

        Ok(json!({
            "users": serde_json::Value::Object(user_device_counts),
            "changed_count": changed_users.len(),
            "left_count": left_users.len()
        }))
    }

    /// See [`build_room_sync`].
    pub(crate) async fn build_room_sync(&self, request: BuildRoomSyncRequest<'_>) -> ApiResult<serde_json::Value> {
        let BuildRoomSyncRequest {
            room_id,
            user_id,
            device_id,
            events,
            since_token,
            is_incremental,
            room_filter,
            use_state_after,
            state_after_is_unstable,
            history_cut,
            response_position,
        } = request;
        let since_ts = Self::event_since_ts(&since_token.cloned());
        // S6: always use StreamOrdering for membership state key queries.
        let since_stream_ord = since_token.as_ref().map_or(0, |t| {
            if t.stream_id > 0 && t.stream_id < Self::TIMESTAMP_TOKEN_MIN {
                t.stream_id
            } else {
                0
            }
        });

        // `m.room.history_visibility`: applied here, at the one place a per-room
        // timeline is assembled, and **before** the timeline limit below — so
        // `limited` describes the page the caller may actually read rather than a
        // page that gets trimmed afterwards. It used to be applied only on the
        // whole-account `/sync` path, which left `GET /rooms/{roomId}/sync`
        // serving the room's pre-join history to a new member.
        let events = Self::apply_history_cut(events, history_cut);

        let (
            changed_member_ids,
            state_list,
            ephemeral_events,
            account_data_events,
            (highlight_count, notification_count),
        ) = tokio::try_join!(
            async {
                let lazy_load_members = Self::room_filter_requests_lazy_members(room_filter);
                if is_incremental && lazy_load_members {
                    self.event_reader
                        .get_membership_state_keys_since_batch(
                            &[room_id.to_string()],
                            SinceFilter::StreamOrdering(since_stream_ord),
                        )
                        .await
                        .map(|mut room_map| room_map.remove(room_id).unwrap_or_default())
                        .map_err(Into::into)
                } else {
                    Ok(HashSet::new())
                }
            },
            async {
                let lazy_load_members = Self::room_filter_requests_lazy_members(room_filter);
                let state_by_room = self
                    .get_state_events_for_sync_batch(
                        &[room_id.to_string()],
                        SyncEventFormat::Client,
                        StateEventsBatchParams {
                            since_ts,
                            since_stream_ordering: Some(since_stream_ord),
                            is_incremental,
                            lazy_load_members,
                            user_id,
                        },
                    )
                    .await?;
                Ok(state_by_room.get(room_id).cloned().unwrap_or_default())
            },
            self.get_room_ephemeral_events(room_id, user_id),
            self.get_room_account_data_events(room_id, user_id),
            // Same `history_cut` as the timeline above: one resolution, two axes.
            self.get_unread_counts(room_id, user_id, history_cut.unread_floor_ts()),
        )?;

        let (timeline_events, timeline_limited) = Self::apply_timeline_limit(&events, self.sync_event_limit());
        let lazy_load_members = Self::room_filter_requests_lazy_members(room_filter);
        let state_list = Self::apply_sync_filter_to_values(state_list, room_filter.and_then(|f| f.state.as_ref()));
        let state_list = self
            .apply_lazy_load_members(LazyLoadMembersRequest {
                state_events: state_list,
                timeline_events: &timeline_events,
                user_id,
                device_id,
                room_id,
                room_filter,
                changed_member_ids: Some(&changed_member_ids),
                timeline_limited,
                state_after: use_state_after,
                enabled: lazy_load_members,
                response_position,
                since_position: Some(since_stream_ord),
            })
            .await;
        // state_list already contains the delta computed by
        // get_state_events_for_sync_batch above; pass it through unchanged.
        // (Previously this line cleared the list for incremental syncs, which
        // broke MSC3967 incremental-state semantics on the per-room code path.)
        let ephemeral_events =
            Self::apply_sync_filter_to_values(ephemeral_events, room_filter.and_then(|f| f.ephemeral.as_ref()));
        let account_data_events =
            Self::apply_sync_filter_to_values(account_data_events, room_filter.and_then(|f| f.account_data.as_ref()));

        Ok(Self::build_room_sync_value(BuildRoomSyncValueRequest {
            events,
            state_list,
            ephemeral_events,
            account_data_events,
            timeline_limit: self.sync_event_limit(),
            counts: RoomSyncCounts { highlight_count, notification_count },
            event_fields: None,
            event_format: SyncEventFormat::Client,
            use_state_after,
            state_after_is_unstable,
        }))
    }

    /// See [`event_to_json`].
    pub(crate) fn event_to_json(event: &RoomEvent, event_format: SyncEventFormat) -> Value {
        let mut obj = crate::sync_helpers::room_event_to_json(event);
        if event_format == SyncEventFormat::Federation {
            obj["depth"] = json!(event.depth);
            obj["origin"] = json!(event.origin);
        }
        obj
    }

    /// See [`state_event_to_json`].
    pub(crate) fn state_event_to_json(event: &StateEvent, event_format: SyncEventFormat) -> Value {
        let mut obj = crate::sync_helpers::state_event_to_json(event);
        if event_format == SyncEventFormat::Federation {
            obj["depth"] = json!(event.depth);
            obj["origin"] = json!(event.origin);
        }
        obj
    }

    /// See [`build_room_sync_value`].
    pub(crate) fn build_room_sync_value(request: BuildRoomSyncValueRequest<'_>) -> Value {
        let BuildRoomSyncValueRequest {
            events,
            state_list,
            ephemeral_events,
            account_data_events,
            timeline_limit,
            counts,
            event_fields,
            event_format,
            use_state_after,
            state_after_is_unstable,
        } = request;
        let (events, limited) = Self::apply_timeline_limit(&events, timeline_limit);
        let event_list: Vec<Value> = events
            .iter()
            .map(|event| Self::filter_event_fields(Self::event_to_json(event, event_format), event_fields))
            .collect();
        let prev_batch = events.first().map_or_else(
            || generate_pagination_token(current_timestamp_millis(), None),
            |event| generate_pagination_token(event.origin_server_ts, event.stream_ordering),
        );

        // MSC4222: with `?use_state_after=true` the room carries `state_after`
        // (state changes up to the **end** of this timeline) **instead of**
        // `state` (changes up to its start), and the field MUST be present even
        // when empty. The payload is the same one the `state` section would
        // carry: the local state batch is `stream_ordering > since` with no upper
        // bound, so it already spans the whole timeline — do not compute it twice.
        let state_key = if use_state_after {
            if state_after_is_unstable {
                "org.matrix.msc4222.state_after"
            } else {
                "state_after"
            }
        } else {
            "state"
        };

        let mut value = json!({
            "state": {
                "events": state_list
            },
            "timeline": {
                "events": event_list,
                "limited": limited,
                "prev_batch": prev_batch
            },
            "ephemeral": {
                "events": ephemeral_events
            },
            "account_data": {
                "events": account_data_events
            },
            "unread_notifications": {
                "highlight_count": counts.highlight_count,
                "notification_count": counts.notification_count
            }
        });
        if state_key != "state" {
            if let Some(object) = value.as_object_mut() {
                if let Some(state) = object.remove("state") {
                    object.insert(state_key.to_string(), state);
                }
            }
        }
        value
    }

    /// State event types required for stripped state per Matrix spec.
    /// `m.room.create` is first — its absence triggers the fail-closed omission.
    const STRIPPED_STATE_TYPES: &'static [&'static str] = &[
        "m.room.create",
        "m.room.join_rules",
        "m.room.name",
        "m.room.avatar",
        "m.room.topic",
        "m.room.encryption",
        "m.room.canonical_alias",
        "m.room.member",
    ];

    /// P3-fix: pre-fetch stripped state for **all** invited rooms at once.
    ///
    /// Previously the caller looped per room and each call issued
    /// `STRIPPED_STATE_TYPES.len()` (8) separate `get_state_events_by_type`
    /// queries, so a user invited to N rooms cost **8×N** queries inside one
    /// `/sync`. This hoists the lookups into one batch call per state type
    /// (**8 queries total**, plus one call per type per room-batch), i.e. the
    /// query count no longer scales with the number of invited rooms.
    ///
    /// Degradation is unchanged but now explicit: if the batch read for a type
    /// fails, the events for that type degrade to "absent" and we log it. A room
    /// that consequently has no `m.room.create` is still omitted from the invite
    /// section (MSC4311 fail-closed), matching the old per-room behaviour — but a
    /// single DB error no longer silently produces an empty stripped state with
    /// no log line.
    async fn build_rooms_stripped_state(
        &self,
        room_ids: &[String],
    ) -> HashMap<String, Vec<synapse_storage::event::StateEvent>> {
        let mut per_room: HashMap<String, Vec<synapse_storage::event::StateEvent>> = HashMap::new();

        for event_type in Self::STRIPPED_STATE_TYPES {
            match self.event_reader.get_state_events_by_type_batch(room_ids, event_type).await {
                Ok(by_room) => {
                    for (room_id, events) in by_room {
                        per_room.entry(room_id).or_default().extend(events);
                    }
                }
                Err(e) => {
                    ::tracing::warn!(
                        event_type = %event_type,
                        rooms = room_ids.len(),
                        error = %e,
                        "stripped-state batch read failed; that state type will be absent from invite_state/knock_state"
                    );
                }
            }
        }

        per_room
    }

    /// Assemble `{"<section_key>": {"events": [...]}}` from already-loaded state.
    ///
    /// Pure (no I/O) so the fail-closed rule is directly unit-testable:
    /// returns `None` when `m.room.create` is absent, because the invitee/knocker
    /// then cannot determine the room version (MSC4311).
    ///
    /// `section_key` is `invite_state` for `rooms.invite` and `knock_state` for
    /// `rooms.knock` (C-S spec: the two sections carry the same stripped shape
    /// under different keys).
    fn assemble_room_stripped_state(
        events: &[synapse_storage::event::StateEvent],
        user_id: &str,
        section_key: &str,
    ) -> Option<Value> {
        // P-18 / upstream shape: the server that invited (or was knocked at by)
        // us may have supplied the stripped state, which we stored on the
        // membership event's `unsigned.invite_room_state` /
        // `unsigned.knock_room_state`. Prefer it — for a first-contact invite the
        // room has **no state of ours** to project, and the old fail-closed rule
        // then dropped the invite from `/sync` entirely, i.e. the invitee saw
        // nothing at all.
        let unsigned_key = match section_key {
            "invite_state" => "invite_room_state",
            "knock_state" => "knock_room_state",
            _ => section_key,
        };
        if let Some(supplied) = events
            .iter()
            .find(|event| {
                event.event_type.as_deref() == Some("m.room.member")
                    && event.state_key.as_deref().is_some_and(|state_key| state_key == user_id)
            })
            .and_then(|event| event.unsigned.as_ref())
            .and_then(|unsigned| unsigned.get(unsigned_key))
            .and_then(Value::as_array)
            .filter(|entries| !entries.is_empty())
        {
            return Some(json!({
                section_key: { "events": supplied.clone() }
            }));
        }

        let mut stripped_events = Vec::new();
        let mut has_create = false;

        for event in events {
            // For m.room.member, only include the invitee's own invite event.
            if event.event_type.as_deref() == Some("m.room.member") {
                let matches_invitee = event.state_key.as_deref().is_some_and(|sk| sk == user_id);
                if !matches_invitee {
                    continue;
                }
            }

            if event.event_type.as_deref() == Some("m.room.create") {
                has_create = true;
            }

            stripped_events.push(Self::state_event_to_stripped_value(event));
        }

        if !has_create {
            return None;
        }

        Some(json!({
            section_key: {
                "events": stripped_events
            }
        }))
    }

    /// Insert one room's stripped state into its section map, fail-closed when
    /// `m.room.create` is missing (the peer then cannot know the room version).
    /// Shared by `rooms.invite` and `rooms.knock` so the two cannot drift.
    fn insert_room_stripped_state(
        target: &mut Map<String, Value>,
        room_id: &str,
        events: &[synapse_storage::event::StateEvent],
        user_id: &str,
        section_key: &str,
        section_label: &str,
    ) {
        match Self::assemble_room_stripped_state(events, user_id, section_key) {
            Some(stripped) => {
                target.insert(room_id.to_string(), stripped);
            }
            None => {
                ::tracing::warn!(
                    room_id = %room_id,
                    user_id = %user_id,
                    section = section_label,
                    "No sender-supplied stripped state and our own room state has no m.room.create; \
                     omitting from section (fail-closed) — see P-18"
                );
            }
        }
    }

    /// Convert a `StateEvent` to the stripped state event JSON format used
    /// in the `invite_state.events` / `knock_state.events` array of the sync response.
    fn state_event_to_stripped_value(event: &synapse_storage::event::StateEvent) -> Value {
        json!({
            "type": event.event_type,
            "state_key": event.state_key,
            "sender": event.sender,
            "content": event.content,
            "event_id": event.event_id,
            "origin_server_ts": event.origin_server_ts
        })
    }

    /// MSC4354 helper: out of `room_ids`, the rooms where the user sees at least one
    /// sticky event (own rows ∪ federation's room-level rows). Fail-open: a `None`
    /// storage or an error yields an empty vector, so /sync keeps working without
    /// sticky data instead of failing.
    async fn get_sticky_event_rooms(&self, user_id: &str, room_ids: &[String]) -> Vec<String> {
        match &self.sticky_event_storage {
            Some(storage) => match storage.get_rooms_with_is_sticky_events(room_ids, user_id).await {
                Ok(rooms) => rooms,
                Err(e) => {
                    ::tracing::warn!(
                        user_id = %user_id,
                        error = %e,
                        "Failed to fetch sticky event rooms; returning empty set (fail-open)"
                    );
                    Vec::new()
                }
            },
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests;
