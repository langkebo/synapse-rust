use super::*;
use synapse_common::current_timestamp_millis;

#[async_trait::async_trait]
impl crate::event::reader::EventReader for InMemoryEventStore {
    fn pool(&self) -> &Arc<sqlx::PgPool> {
        &self.pool
    }

    async fn get_event(&self, event_id: &str) -> Result<Option<crate::event::RoomEvent>, sqlx::Error> {
        Ok(self.events.read().await.get(event_id).cloned())
    }

    async fn get_room_events(&self, room_id: &str, limit: i64) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        matched.truncate(limit as usize);
        Ok(matched)
    }

    async fn get_room_events_paginated(
        &self,
        room_id: &str,
        _from: Option<i64>,
        limit: i64,
        _direction: &str,
    ) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        matched.truncate(limit as usize);
        Ok(matched)
    }

    async fn get_room_events_paginated_cursor(
        &self,
        room_id: &str,
        from: Option<(i64, Option<i64>)>,
        limit: i64,
        direction: &str,
    ) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let Some((ts, Some(stream))) = from else {
            let from_ts = from.map(|(ts, _)| ts);
            return crate::event::reader::EventReader::get_room_events_paginated(
                self, room_id, from_ts, limit, direction,
            )
            .await;
        };
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        if direction == "f" {
            matched.retain(|e| (e.origin_server_ts, e.stream_ordering.unwrap_or(0)) > (ts, stream));
            matched.sort_by_key(|e| (e.origin_server_ts, e.stream_ordering.unwrap_or(0)));
        } else {
            matched.retain(|e| (e.origin_server_ts, e.stream_ordering.unwrap_or(0)) < (ts, stream));
            matched.sort_by_key(|e| std::cmp::Reverse((e.origin_server_ts, e.stream_ordering.unwrap_or(0))));
        }
        matched.truncate(limit as usize);
        Ok(matched)
    }

    async fn get_room_events_batch(
        &self,
        room_ids: &[String],
        limit_per_room: i64,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::RoomEvent>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
        for event in events.values() {
            if let Some(bucket) = result.get_mut(&event.room_id) {
                if bucket.len() < limit_per_room as usize {
                    bucket.push(event.clone());
                }
            }
        }
        for bucket in result.values_mut() {
            bucket.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        }
        Ok(result)
    }

    async fn get_room_events_batch_since(
        &self,
        room_ids: &[String],
        since: crate::event::SinceFilter,
        limit_per_room: i64,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        Ok(super::reader_batches::room_events_batch_since(&events, room_ids, since, limit_per_room))
    }

    async fn get_room_events_batch_since_filtered(
        &self,
        room_ids: &[String],
        since: crate::event::SinceFilter,
        limit_per_room: i64,
        _filter: &crate::event::EventQueryFilter,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        self.get_room_events_batch_since(room_ids, since, limit_per_room).await
    }

    async fn get_state_event(
        &self,
        room_id: &str,
        event_type: &str,
        state_key: &str,
    ) -> Result<Option<crate::event::StateEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let found = events
            .values()
            .filter(|e| e.room_id == room_id && e.event_type == event_type && e.state_key.as_deref() == Some(state_key))
            .max_by_key(|e| e.origin_server_ts)
            .cloned();
        Ok(found.map(|e| to_state_event(&e)))
    }

    async fn get_state_events(&self, room_id: &str) -> Result<Vec<crate::event::StateEvent>, sqlx::Error> {
        // The in-memory store has no `state_groups` at all, so its "current state"
        // *is* the derivation — which is what the seeding write path reads.
        self.derive_state_from_event_log(room_id).await
    }

    async fn derive_state_from_event_log(&self, room_id: &str) -> Result<Vec<crate::event::StateEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let matched: Vec<_> =
            events.values().filter(|e| e.room_id == room_id && e.state_key.is_some()).map(to_state_event).collect();
        Ok(matched)
    }

    async fn get_state_events_by_type(
        &self,
        room_id: &str,
        event_type: &str,
    ) -> Result<Vec<crate::event::StateEvent>, sqlx::Error> {
        let events = self.events.read().await;
        Ok(latest_state_events(&events, |e| e.room_id == room_id && e.event_type == event_type))
    }

    async fn get_state_events_at_or_before(
        &self,
        room_id: &str,
        origin_server_ts: i64,
    ) -> Result<Vec<crate::event::StateEvent>, sqlx::Error> {
        let events = self.events.read().await;
        Ok(latest_state_events(&events, |e| e.room_id == room_id && e.origin_server_ts <= origin_server_ts))
    }

    async fn get_events_map(
        &self,
        event_ids: &[String],
    ) -> Result<HashMap<String, crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        Ok(event_ids.iter().filter_map(|id| events.get(id).map(|e| (id.clone(), e.clone()))).collect())
    }

    async fn get_max_origin_server_ts_for_room(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let events = self.events.read().await;
        Ok(events.values().filter(|e| e.room_id == room_id).map(|e| e.origin_server_ts).max().unwrap_or(0))
    }

    async fn get_latest_event_ids_in_room(&self, room_id: &str, limit: i64) -> Result<Vec<String>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        matched.truncate(limit as usize);
        Ok(matched.into_iter().map(|e| e.event_id).collect())
    }

    async fn count_room_events_by_status(&self, room_id: &str, status: &str) -> Result<i64, sqlx::Error> {
        let events = self.events.read().await;
        Ok(events.values().filter(|e| e.room_id == room_id && e.status.as_deref() == Some(status)).count() as i64)
    }

    async fn get_room_stats(&self, room_id: &str) -> Result<crate::event::RoomEventStats, sqlx::Error> {
        let events = self.events.read().await;
        let mut stats = crate::event::RoomEventStats::default();
        for event in events.values().filter(|e| e.room_id == room_id) {
            stats.total_events += 1;
            if event.state_key.is_some() {
                stats.total_state_events += 1;
            }
            if event.event_type == "m.room.message" {
                stats.total_messages += 1;
                if event
                    .content
                    .get("msgtype")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| t == "m.image" || t == "m.video" || t == "m.file" || t == "m.audio")
                {
                    stats.total_media += 1;
                }
            }
        }
        Ok(stats)
    }

    async fn get_ephemeral_events(
        &self,
        _room_id: &str,
        _now: i64,
        _limit: i64,
    ) -> Result<Vec<crate::event::RoomEphemeralEvent>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn get_ephemeral_events_batch(
        &self,
        room_ids: &[String],
        _now: i64,
        _limit: i64,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEphemeralEvent>>, sqlx::Error> {
        Ok(room_ids.iter().map(|id| (id.clone(), Vec::new())).collect())
    }

    async fn get_state_events_batch(
        &self,
        room_ids: &[String],
    ) -> Result<HashMap<String, Vec<crate::event::StateEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::StateEvent>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
        for event in events.values() {
            if let Some(bucket) = result.get_mut(&event.room_id) {
                if event.state_key.is_some() {
                    bucket.push(to_state_event(event));
                }
            }
        }
        Ok(result)
    }

    async fn get_state_events_by_type_batch(
        &self,
        room_ids: &[String],
        event_type: &str,
    ) -> Result<HashMap<String, Vec<crate::event::StateEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::StateEvent>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
        for event in events.values() {
            if let Some(bucket) = result.get_mut(&event.room_id) {
                if event.state_key.is_some() && event.event_type == event_type {
                    bucket.push(to_state_event(event));
                }
            }
        }
        Ok(result)
    }

    async fn get_state_events_since_batch(
        &self,
        room_ids: &[String],
        since: crate::event::SinceFilter,
    ) -> Result<HashMap<String, Vec<crate::event::StateEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let filter_by = match since {
            crate::event::SinceFilter::OriginServerTs(ts) => {
                Box::new(move |e: &&crate::event::RoomEvent| e.state_key.is_some() && e.origin_server_ts > ts)
                    as Box<dyn Fn(&&crate::event::RoomEvent) -> bool>
            }
            crate::event::SinceFilter::StreamOrdering(ord) => Box::new(move |e: &&crate::event::RoomEvent| {
                e.state_key.is_some() && e.stream_ordering.unwrap_or(0) > ord
            }),
        };
        let mut result: HashMap<String, Vec<crate::event::StateEvent>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
        for event in events.values().filter(filter_by) {
            if let Some(bucket) = result.get_mut(&event.room_id) {
                bucket.push(to_state_event(event));
            }
        }
        Ok(result)
    }

    async fn get_membership_state_keys_since_batch(
        &self,
        room_ids: &[String],
        _since: crate::event::SinceFilter,
    ) -> Result<HashMap<String, HashSet<String>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, HashSet<String>> =
            room_ids.iter().map(|id| (id.clone(), HashSet::new())).collect();
        for event in events.values() {
            if event.event_type == "m.room.member" {
                if let Some(ref state_key) = event.state_key {
                    if let Some(bucket) = result.get_mut(&event.room_id) {
                        bucket.insert(state_key.clone());
                    }
                }
            }
        }
        Ok(result)
    }

    async fn get_state_change_timestamps_batch(
        &self,
        room_ids: &[String],
        _since: crate::event::SinceFilter,
    ) -> Result<HashMap<String, i64>, sqlx::Error> {
        Ok(room_ids.iter().map(|id| (id.clone(), 0)).collect())
    }

    async fn get_room_events_batch_filtered(
        &self,
        room_ids: &[String],
        limit_per_room: i64,
        _filter: &crate::event::EventQueryFilter,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        self.get_room_events_batch(room_ids, limit_per_room).await
    }

    async fn has_room_events_since(&self, room_ids: &[String], since: i64) -> Result<bool, sqlx::Error> {
        let events = self.events.read().await;
        for event in events.values() {
            if room_ids.contains(&event.room_id) {
                if let Some(so) = event.stream_ordering {
                    if so > since {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    async fn find_missing_event_ids(&self, event_ids: &[String]) -> Result<Vec<String>, sqlx::Error> {
        let events = self.events.read().await;
        Ok(event_ids.iter().filter(|id| !events.contains_key(*id)).cloned().collect())
    }

    async fn get_missing_events_between(
        &self,
        _room_id: &str,
        _earliest_events: &[String],
        _latest_events: &[String],
        _limit: i64,
    ) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn get_forward_extremities_count(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let events = self.events.read().await;
        Ok(events.values().filter(|e| e.room_id == room_id).count() as i64)
    }

    async fn get_event_graph_fields(
        &self,
        event_id: &str,
    ) -> Result<Option<crate::event::PersistedGraphFields>, sqlx::Error> {
        // The in-memory store models `depth` but not `prev_events` /
        // `auth_events` (its `create_event_with_graph` drops them), so those stay
        // `None` — consumers must see an incomplete row, exactly as they would
        // for a real row written by the plain path.
        let events = self.events.read().await;
        Ok(events.get(event_id).map(|event| crate::event::PersistedGraphFields {
            depth: Some(event.depth),
            prev_events: None,
            auth_events: None,
        }))
    }

    async fn find_event_id_by_timestamp(
        &self,
        room_id: &str,
        ts: i64,
        forward: bool,
    ) -> Result<Option<(String, i64)>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).collect();
        if forward {
            matched.sort_by_key(|e| e.origin_server_ts);
        } else {
            matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        }
        let found = if forward {
            matched.iter().find(|e| e.origin_server_ts >= ts)
        } else {
            matched.iter().find(|e| e.origin_server_ts <= ts)
        };
        Ok(found.map(|e| (e.event_id.clone(), e.origin_server_ts)))
    }

    async fn get_events_before_context(
        &self,
        _room_id: &str,
        _before_ts: i64,
        _limit: i64,
    ) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn get_events_after_context(
        &self,
        _room_id: &str,
        _after_ts: i64,
        _limit: i64,
    ) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn get_room_events_by_type(
        &self,
        room_id: &str,
        event_type: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> =
            events.values().filter(|e| e.room_id == room_id && e.event_type == event_type).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        Ok(matched.into_iter().skip(offset as usize).take(limit as usize).collect())
    }

    async fn get_pending_room_events(
        &self,
        room_id: &str,
        limit: i64,
    ) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        matched.truncate(limit as usize);
        Ok(matched)
    }

    async fn get_daily_message_count(&self) -> Result<i64, sqlx::Error> {
        let one_day_ago = current_timestamp_millis() - 86_400_000;
        let events = self.events.read().await;
        Ok(events.values().filter(|e| e.origin_server_ts >= one_day_ago).count() as i64)
    }

    async fn get_event_signatures(&self, _event_id: &str) -> Result<Vec<crate::event::EventSignature>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn search_room_messages_admin(
        &self,
        _room_id: &str,
        _search_pattern: &str,
        _limit: i64,
        _start_ts: Option<i64>,
        _end_ts: Option<i64>,
    ) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn check_room_has_encryption(&self, room_id: &str) -> Result<bool, sqlx::Error> {
        let events = self.events.read().await;
        Ok(events
            .values()
            .any(|e| e.room_id == room_id && e.event_type == "m.room.encryption" && e.state_key.is_some()))
    }

    async fn get_room_events_after_stream_ordering(
        &self,
        room_id: &str,
        after: i64,
        limit: i64,
    ) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events
            .values()
            .filter(|e| e.room_id == room_id && e.stream_ordering.unwrap_or(0) > after)
            .cloned()
            .collect();
        matched.sort_by_key(|e| e.stream_ordering.unwrap_or(0));
        // 与真实实现语义一致：超限时保留最新的 limit 条
        if matched.len() > limit as usize {
            matched = matched.split_off(matched.len() - limit as usize);
        }
        Ok(matched)
    }

    async fn get_room_events_latest_batch(
        &self,
        rooms: &[(String, i64)],
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::RoomEvent>> = HashMap::new();
        for (room_id, limit) in rooms {
            let mut matched: Vec<_> = events.values().filter(|e| &e.room_id == room_id).cloned().collect();
            matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
            matched.truncate(*limit as usize);
            if !matched.is_empty() {
                result.insert(room_id.clone(), matched);
            }
        }
        Ok(result)
    }

    async fn get_room_events_after_stream_ordering_batch(
        &self,
        rooms: &[(String, i64)],
        after: i64,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::RoomEvent>> = HashMap::new();
        for (room_id, limit) in rooms {
            let mut matched: Vec<_> = events
                .values()
                .filter(|e| &e.room_id == room_id && e.stream_ordering.unwrap_or(0) > after)
                .cloned()
                .collect();
            matched.sort_by_key(|e| std::cmp::Reverse(e.stream_ordering.unwrap_or(0)));
            matched.truncate(*limit as usize);
            matched.reverse();
            if !matched.is_empty() {
                result.insert(room_id.clone(), matched);
            }
        }
        Ok(result)
    }

    async fn get_max_stream_ordering(&self) -> Result<i64, sqlx::Error> {
        let events = self.events.read().await;
        Ok(events.values().filter_map(|e| e.stream_ordering).max().unwrap_or(0))
    }

    async fn get_event_id_by_txn(
        &self,
        user_id: &str,
        room_id: &str,
        txn_id: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let dedup = self.txn_dedup.read().await;
        Ok(dedup.get(&(user_id.to_string(), room_id.to_string(), txn_id.to_string())).cloned())
    }

    // ── unread counts / room state copy (moved from RoomStorage) ───────

    async fn get_unread_counts(
        &self,
        room_id: &str,
        _user_id: &str,
        _visibility_floor_ts: i64,
    ) -> Result<crate::room::RoomUnreadCounts, sqlx::Error> {
        Ok(crate::room::RoomUnreadCounts { room_id: room_id.to_string(), highlight_count: 0, notification_count: 0 })
    }

    async fn get_unread_counts_batch(
        &self,
        room_floors: &[(String, i64)],
        _user_id: &str,
    ) -> Result<Vec<crate::room::RoomUnreadCounts>, sqlx::Error> {
        Ok(super::reader_batches::unread_counts_batch(room_floors))
    }

    async fn calculate_event_depth(&self, _room_id: &str, _prev_events: &[String]) -> Result<i64, sqlx::Error> {
        // In-memory mock returns depth 1
        Ok(1)
    }

    async fn get_forward_extremities_in_room(&self, _room_id: &str, _limit: i64) -> Result<Vec<String>, sqlx::Error> {
        // In-memory mock returns empty extremities
        Ok(vec![])
    }

    async fn get_membership_boundary(
        &self,
        room_id: &str,
        user_id: &str,
        include_invites: bool,
    ) -> Result<Option<crate::event::MembershipBoundary>, sqlx::Error> {
        // Mirrors the SQL: the earliest `m.room.member` event for `user_id` whose
        // `content.membership` is one of the allowed values, returning **both**
        // coordinates of that one row. `None` when the mock holds no such event,
        // which callers read as "never entitled".
        let events = self.events.read().await;
        let boundary = events
            .values()
            .filter(|event| {
                event.room_id == room_id
                    && event.event_type == "m.room.member"
                    && event.state_key.as_deref() == Some(user_id)
            })
            .filter(|event| match event.content.get("membership").and_then(|v| v.as_str()) {
                Some("join") => true,
                Some("invite") => include_invites,
                _ => false,
            })
            .filter_map(|event| {
                event.stream_ordering.map(|stream_ordering| crate::event::MembershipBoundary {
                    stream_ordering,
                    origin_server_ts: event.origin_server_ts,
                })
            })
            .min_by_key(|boundary| boundary.stream_ordering);
        Ok(boundary)
    }
}
