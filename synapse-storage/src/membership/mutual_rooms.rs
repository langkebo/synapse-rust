//! MSC2666: mutual rooms (rooms in common with another user).
//!
//! 从 `membership/mod.rs` 拆出：主文件已到体积棘轮上限，且该查询与其余
//! 成员关系读写没有共享状态。

use super::RoomMemberStorage;

impl RoomMemberStorage {
    /// PRF-06: bounded variant of [`Self::get_shared_room_users`] for presence
    /// fan-out, which only ever spends a fixed per-sync target budget.
    ///
    /// Same self-join, but the ceiling lives in SQL: a user in a few huge rooms
    /// no longer materialises every co-member in the process just to have the
    /// caller truncate the list afterwards. `ORDER BY user_id` keeps the kept
    /// subset deterministic (and equal to what sort-then-truncate picked).
    pub async fn get_shared_users_limited(&self, user_id: &str, limit: i64) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar!(
            r#"
            SELECT DISTINCT m2.user_id
            FROM room_memberships m1
            JOIN room_memberships m2 ON m1.room_id = m2.room_id
            WHERE m1.user_id = $1 AND m1.membership = 'join'
              AND m2.membership = 'join'
              AND m2.user_id != $1
            ORDER BY m2.user_id
            LIMIT $2
            "#,
            user_id,
            limit,
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// Returns rooms where both users have `join` membership.
    /// Uses keyset pagination for O(n) intersection of sorted room lists.
    ///
    /// Returns `(rooms, next_batch_token)` where `next_batch_token` is the
    /// last room_id in the batch (for pagination via `after_room_id`).
    /// If `after_room_id` is None, starts from the beginning.
    pub async fn get_mutual_rooms_between(
        &self,
        user_id: &str,
        other_user_id: &str,
        limit: i64,
        after_room_id: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), sqlx::Error> {
        // Self-join to find rooms where BOTH users are members with 'join' status
        let rows = sqlx::query_scalar!(
            r#"
            SELECT a.room_id
              FROM room_memberships AS a
              JOIN room_memberships AS b ON a.room_id = b.room_id
             WHERE a.user_id = $1
               AND a.membership = 'join'
               AND b.user_id = $2
               AND b.membership = 'join'
               AND ($3::text IS NULL OR a.room_id > $3::text)
          ORDER BY a.room_id
             LIMIT $4
            "#,
            user_id,
            other_user_id,
            after_room_id,
            limit + 1, // fetch one extra to detect has_more
        )
        .fetch_all(&*self.pool)
        .await?;

        let has_more = rows.len() as i64 > limit;
        let rooms: Vec<String> = if has_more { rows.into_iter().take(limit as usize).collect() } else { rows };
        let next_batch_token = if has_more { rooms.last().cloned() } else { None };
        Ok((rooms, next_batch_token))
    }
}
