//! Pure room-selection helpers for building a `/sync` response.
//!
//! These [`SyncService`](super::SyncService) methods only filter, order and cap
//! the room list; they hold no state and touch no storage.

use super::types::{RoomFilter, SyncRoomSection};
use super::SyncService;
use std::collections::{HashMap, HashSet};
use synapse_storage::{RoomEvent, UserRoomMembership};

impl SyncService {
    /// BUS-01：初始同步被房间上限截断时，返回未下发的房间数。
    /// 增量同步按“有变化才出现”过滤，上限不生效，因此恒为 0。
    pub(crate) fn initial_rooms_omitted(requested: usize, included: usize, is_incremental: bool) -> usize {
        if is_incremental {
            0
        } else {
            requested.saturating_sub(included)
        }
    }

    /// See [`rooms_to_include`].
    ///
    /// BUS-01: an initial sync (no `since`) includes every room. `max_rooms`
    /// caps how many rooms get state + timeline materialised in one response
    /// (`0` = unlimited); truncated rooms are logged and surface on a later
    /// incremental sync once they see activity. Incremental syncs are already
    /// bounded by "only changed rooms", so the cap does not apply to them.
    pub(crate) fn rooms_to_include(
        room_ids: &[String],
        room_events: &HashMap<String, Vec<RoomEvent>>,
        changed_members_by_room: &HashMap<String, HashSet<String>>,
        state_change_ts_by_room: &HashMap<String, i64>,
        is_incremental: bool,
        max_rooms: u32,
    ) -> Vec<String> {
        if !is_incremental {
            let limit = max_rooms as usize;
            if limit == 0 || room_ids.len() <= limit {
                return room_ids.to_vec();
            }
            ::tracing::warn!(
                total_rooms = room_ids.len(),
                limit,
                "Initial /sync truncated to the configured room ceiling; \
                 omitted rooms surface on a later incremental sync"
            );
            return room_ids[..limit].to_vec();
        }

        room_ids
            .iter()
            .filter(|room_id| {
                room_events.get(*room_id).is_some_and(|events| !events.is_empty())
                    || changed_members_by_room.get(*room_id).is_some_and(|members| !members.is_empty())
                    || state_change_ts_by_room.get(*room_id).is_some_and(|&ts| ts > 0)
            })
            .cloned()
            .collect()
    }

    /// See [`filter_sync_rooms`].
    pub(crate) fn filter_sync_rooms(
        memberships: Vec<UserRoomMembership>,
        room_filter: Option<&RoomFilter>,
    ) -> Vec<UserRoomMembership> {
        let allowed_rooms = room_filter.and_then(|filter| filter.rooms.as_ref());
        let disallowed_rooms = room_filter.and_then(|filter| filter.not_rooms.as_ref());
        let not_memberships = room_filter.and_then(|filter| filter.not_membership.as_ref());

        memberships
            .into_iter()
            .filter(|membership| {
                if let Some(rooms) = allowed_rooms {
                    if !rooms.is_empty() && !rooms.iter().any(|room| room == &membership.room_id) {
                        return false;
                    }
                }

                if let Some(not_rooms) = disallowed_rooms {
                    if not_rooms.iter().any(|room| room == &membership.room_id) {
                        return false;
                    }
                }

                // MSC4502: Filter by not_membership
                if let Some(not_mems) = not_memberships {
                    if not_mems.iter().any(|m| m == &membership.membership) {
                        return false;
                    }
                }

                true
            })
            .collect()
    }

    /// BUS-01：房间列表顺序必须来自存储层（`get_sync_rooms` 的
    /// `ORDER BY updated_ts DESC NULLS LAST, room_id ASC`），不能从 `HashMap`
    /// 的键迭代顺序重建——后者会打乱初始同步截断时的取舍。
    pub(crate) fn ordered_room_ids(memberships: &[UserRoomMembership]) -> Vec<String> {
        memberships.iter().map(|membership| membership.room_id.clone()).collect()
    }

    /// See [`room_sections_from_memberships`].
    pub(crate) fn room_sections_from_memberships(
        memberships: &[UserRoomMembership],
    ) -> HashMap<String, SyncRoomSection> {
        memberships
            .iter()
            .map(|membership| {
                let section = match membership.membership.as_str() {
                    "leave" => SyncRoomSection::Leave,
                    "invite" => SyncRoomSection::Invite,
                    // A knocked room is neither joined nor invited: `/sync` has a
                    // dedicated `knock` section (C-S spec `rooms.knock`). Leaving
                    // it to the catch-all rendered it as a joined room.
                    "knock" => SyncRoomSection::Knock,
                    _ => SyncRoomSection::Join,
                };
                (membership.room_id.clone(), section)
            })
            .collect()
    }
}
