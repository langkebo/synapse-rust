//! Bounded room enumeration for `/sync` (PRF-03).
//!
//! Split out of `data_fetch.rs` so the paging loop — the part that decides how
//! many rooms one sync may materialise — stays reviewable next to its budget
//! instead of inside the event-fetching file.

use super::types::RoomFilter;
use super::SyncService;
use synapse_common::ApiResult;
use synapse_storage::{SyncRoomsCursor, UserRoomMembership, SYNC_ROOMS_PAGE_SIZE};

impl SyncService {
    /// PRF-03: enumerate the user's `/sync` rooms with a bounded fetch.
    ///
    /// Returns the memberships already narrowed by `room_filter`, plus the number
    /// of rooms the request *would* have covered before the ceiling kicked in
    /// (`initial_rooms_omitted` is derived from it).
    ///
    /// The initial-sync ceiling (`performance.sync_max_initial_rooms`, `0` =
    /// unlimited) is applied **while paging**, so a user in tens of thousands of
    /// rooms never materialises them all: the cap counts rooms that survive the
    /// filter, which keeps the "most recently active rooms first" selection equal
    /// to what an unbounded fetch + truncate would have produced. Incremental
    /// syncs need the complete room list (a room only shows up if it changed), so
    /// they drain every page.
    pub(crate) async fn collect_sync_room_memberships(
        &self,
        user_id: &str,
        include_leave: bool,
        room_filter: Option<&RoomFilter>,
        is_incremental: bool,
    ) -> ApiResult<(Vec<UserRoomMembership>, usize)> {
        let cap = if is_incremental { 0 } else { self.performance.sync_max_initial_rooms as usize };
        let mut rooms: Vec<UserRoomMembership> = Vec::new();
        let mut after: Option<SyncRoomsCursor> = None;
        loop {
            // Never ask for more than the remaining budget: that is what makes the
            // ceiling a fetch bound rather than a post-hoc truncation.
            let remaining = if cap == 0 {
                SYNC_ROOMS_PAGE_SIZE
            } else {
                (cap.saturating_sub(rooms.len()).max(1).min(SYNC_ROOMS_PAGE_SIZE as usize)) as i64
            };
            let page =
                self.member_storage.get_sync_rooms_page(user_id, include_leave, remaining, after.as_ref()).await?;
            rooms.extend(Self::filter_sync_rooms(page.rooms, room_filter));
            match page.next {
                // Keep paging while we still owe the caller more (unlimited, or the
                // filter dropped rows and left the budget unfilled).
                Some(cursor) if cap == 0 || rooms.len() < cap => after = Some(cursor),
                _ => break,
            }
        }
        if cap > 0 && rooms.len() > cap {
            rooms.truncate(cap);
        }

        // Only when the ceiling was actually reached is the pre-cap total needed
        // for `initial_rooms_omitted`; one `COUNT(*)` avoids materialising the
        // omitted rows. With a room filter this counts every sync room (not just
        // the ones the filter keeps), which can only over-report rooms the client
        // filtered out anyway.
        let requested = if cap > 0 && rooms.len() == cap {
            let total = self.member_storage.count_sync_rooms(user_id, include_leave).await?;
            total.max(cap as i64) as usize
        } else {
            rooms.len()
        };
        Ok((rooms, requested))
    }
}
