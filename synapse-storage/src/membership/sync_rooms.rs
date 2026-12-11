//! Cursor pagination for the `/sync` room list (PRF-03).
//!
//! `/sync` needs every room the user is in, ordered by recency. The unpaginated
//! [`RoomMemberStorage::get_sync_rooms`] materialises the whole set in one query
//! and sorts it in the database, so a user with thousands of rooms pays for the
//! full sort on every sync. The keyset pagination here walks the same order one
//! page at a time; the service layer stops as soon as it hits the initial-sync
//! room ceiling.

use serde::{Deserialize, Serialize};

use super::RoomMemberStorage;

/// The `UserRoomMembership` struct.
#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct UserRoomMembership {
    /// The `room_id` field.
    pub room_id: String,
    /// The `membership` field.
    pub membership: String,
}

/// PRF-03: page size used by [`super::MemberStoreApi::get_all_sync_rooms`] when
/// draining the user's `/sync` rooms. One page is one keyset round trip; 500
/// keeps the per-query buffer small while keeping the round-trip count low for
/// normal accounts (≤ 500 rooms finish in a single query).
pub const SYNC_ROOMS_PAGE_SIZE: i64 = 500;

/// PRF-03: keyset cursor for [`RoomMemberStorage::get_sync_rooms_page`].
///
/// Matches the `ORDER BY updated_ts DESC NULLS LAST, room_id ASC` of the query, so
/// the cursor is the last row of the previous page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRoomsCursor {
    /// `updated_ts` of the last row handed out.
    pub updated_ts: i64,
    /// `room_id` of the last row handed out (tie-breaker).
    pub room_id: String,
}

/// PRF-03: one page of [`RoomMemberStorage::get_sync_rooms_page`].
#[derive(Debug, Clone)]
pub struct SyncRoomsPage {
    /// Rows in `/sync` order (`updated_ts DESC, room_id ASC`).
    pub rooms: Vec<UserRoomMembership>,
    /// Cursor for the next page; `None` when the last page was reached.
    pub next: Option<SyncRoomsCursor>,
}

/// PRF-03: raw row of the paginated `/sync` rooms query (`updated_ts` feeds the cursor).
#[derive(sqlx::FromRow)]
struct SyncRoomRow {
    room_id: String,
    membership: String,
    updated_ts: i64,
}

impl RoomMemberStorage {
    /// PRF-03: cursor-paginated variant of [`RoomMemberStorage::get_sync_rooms`].
    ///
    /// One page holds at most `limit` rows, ordered exactly like `/sync` wants
    /// (`updated_ts DESC NULLS LAST, room_id ASC`) so the caller can page through
    /// the user's rooms without ever sorting the whole set. `after` is the cursor
    /// returned in the previous [`SyncRoomsPage::next`]; `None` starts at the top.
    ///
    /// The `membership` predicate matches [`RoomMemberStorage::get_sync_rooms`]
    /// (join / invite / knock, plus leave when `include_leave`); `ban` stays
    /// excluded for the reason documented there.
    pub async fn get_sync_rooms_page(
        &self,
        user_id: &str,
        include_leave: bool,
        limit: i64,
        after: Option<&SyncRoomsCursor>,
    ) -> Result<SyncRoomsPage, sqlx::Error> {
        debug_assert!(limit > 0, "get_sync_rooms_page requires a positive page size");
        // R4 ①：`updated_ts` 在当前基线上是 `NOT NULL`（88/88），但 .sqlx 缓存对应的一版
        // schema 里它可空 ⇒ 不写 `!` 时两种库会推出不同 Rust 类型（`i64` / `Option<i64>`），
        // 无法同时编译。谁保证非空：游标列本身不可为 NULL，`ORDER BY ... NULLS LAST`
        // 只是沿用 `get_sync_rooms` 的排序口径。
        let rows = sqlx::query_as!(
            SyncRoomRow,
            r#"
            SELECT room_id, membership, updated_ts AS "updated_ts!"
            FROM room_memberships
            WHERE user_id = $1
              AND (membership IN ('join', 'invite', 'knock') OR ($2 AND membership = 'leave'))
              AND ($3::BIGINT IS NULL OR updated_ts < $3 OR (updated_ts = $3 AND room_id > $4))
            ORDER BY updated_ts DESC NULLS LAST, room_id ASC
            LIMIT $5
            "#,
            user_id,
            include_leave,
            after.map(|cursor| cursor.updated_ts),
            after.map(|cursor| cursor.room_id.as_str()),
            limit,
        )
        .fetch_all(&*self.pool)
        .await?;

        // A full page means there may be more rows; hand the caller a cursor and let
        // it ask again (a shorter page is the definitive end of the list).
        let next = if rows.len() as i64 == limit {
            rows.last().map(|row| SyncRoomsCursor { updated_ts: row.updated_ts, room_id: row.room_id.clone() })
        } else {
            None
        };
        let rooms = rows
            .into_iter()
            .map(|row| UserRoomMembership { room_id: row.room_id, membership: row.membership })
            .collect();
        Ok(SyncRoomsPage { rooms, next })
    }

    /// PRF-03: number of rooms [`RoomMemberStorage::get_sync_rooms`] would return
    /// for `user_id`.
    ///
    /// `/sync` calls this only when the initial-room ceiling was hit, to report how
    /// many rooms were omitted (`org.synapse_rust.sync.initial_rooms_omitted`)
    /// without materialising the rows.
    pub async fn count_sync_rooms(&self, user_id: &str, include_leave: bool) -> Result<i64, sqlx::Error> {
        let count = sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) AS "count!"
            FROM room_memberships
            WHERE user_id = $1
              AND (membership IN ('join', 'invite', 'knock') OR ($2 AND membership = 'leave'))
            "#,
            user_id,
            include_leave,
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(count)
    }
}
