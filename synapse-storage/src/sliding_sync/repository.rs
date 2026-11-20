use super::models::*;
use sqlx::{Pool, Postgres, QueryBuilder};
use std::sync::Arc;

mod account_data;
mod admin;
mod connections;
mod lists;
mod room_materialization;
mod room_mutations;
mod rooms;
mod tokens;

/// Event types that bump a room's `bump_stamp` when the client does not supply
/// an explicit `bump_event_types`. Includes `m.beacon_info` and its two
/// unstable MSC names so live location-sharing updates move the room up in
/// `by_recency` order (task A3).
const DEFAULT_BUMP_EVENT_TYPES: &[&str] = &[
    "m.room.create",
    "m.room.message",
    "m.room.encrypted",
    "m.sticker",
    "m.call.invite",
    "m.poll.start",
    "m.beacon_info",
    "org.matrix.msc3672.beacon_info",
    "org.matrix.msc3489.beacon_info",
];

/// The `SlidingSyncStorage` struct.
#[derive(Clone)]
pub struct SlidingSyncStorage {
    pool: Arc<Pool<Postgres>>,
}

impl SlidingSyncStorage {
    /// B9: 每条连接保留多少个已签发位点供续传。
    ///
    /// 对齐上游 Synapse `SlidingSyncConnection` 的有界 token 列表语义：最近若干个
    /// 位点仍可复用（客户端重放/乱序重试），更早的位点淘汰后回 `M_UNKNOWN_POS`
    /// 让客户端 resetup。窗口越大越宽容，但每连接多留几行宽表成本可忽略。
    const RESUME_TOKEN_WINDOW: i64 = 20;

    /// See [`new`].
    pub fn new(pool: Arc<Pool<Postgres>>) -> Self {
        Self { pool }
    }

    /// Append the list-membership predicate that selects rooms belonging to
    /// the given connection/list, *including* rooms materialised into the
    /// default pool (NULL `conn_id` / NULL `list_key`). Both
    /// `get_rooms_for_list` and `count_rooms_for_list` must use this helper
    /// so their result sets stay aligned — see P0-2.
    fn push_list_membership_filter<'a>(
        query: &mut QueryBuilder<'a, Postgres>,
        conn_id: Option<&'a str>,
        list_key: &'a str,
    ) {
        query.push(" AND (conn_id = ");
        query.push_bind(conn_id);
        query.push(" OR conn_id IS NULL) AND (list_key = ");
        query.push_bind(list_key);
        query.push(" OR list_key IS NULL)");
    }

    /// See [`push_room_filters`].
    pub(crate) fn push_room_filters(query: &mut QueryBuilder<Postgres>, filters: Option<&SlidingSyncFilters>) {
        let Some(filters) = filters else {
            return;
        };

        if let Some(is_dm) = filters.is_dm {
            query.push(" AND is_dm = ");
            query.push_bind(is_dm);
        }

        if let Some(is_encrypted) = filters.is_encrypted {
            query.push(" AND is_encrypted = ");
            query.push_bind(is_encrypted);
        }

        if let Some(is_invite) = filters.is_invite {
            query.push(" AND is_invited = ");
            query.push_bind(is_invite);
        }

        if let Some(is_tombstoned) = filters.is_tombstoned {
            query.push(" AND is_tombstoned = ");
            query.push_bind(is_tombstoned);
        }

        if let Some(room_name_like) = filters.room_name_like.as_deref() {
            query.push(" AND COALESCE(name, '') ILIKE ");
            query.push_bind(format!("%{room_name_like}%"));
        }

        // B7 / MSC3575: `room_types` / `not_room_types` match the room's
        // `m.room.create` `type` (`m.space`, custom app types, …), projected
        // into `sliding_sync_rooms.room_type` at materialisation time.
        // Ordinary conversations have no type, i.e. a NULL `room_type`:
        // - `room_types` 只匹配列出的类型，NULL 永不命中（`NULL = ANY` 为 NULL）；
        // - `not_room_types` 必须显式放行 NULL，否则普通房间会被 `NOT NULL` 隐式排除。
        if let Some(room_types) = filters.room_types.as_ref() {
            query.push(" AND room_type = ANY(");
            query.push_bind(room_types.clone());
            query.push(")");
        }

        if let Some(not_room_types) = filters.not_room_types.as_ref() {
            query.push(" AND (room_type IS NULL OR NOT room_type = ANY(");
            query.push_bind(not_room_types.clone());
            query.push("))");
        }
    }
}

#[cfg(test)]
mod tests {
    /// C-2: ensure_schema 空壳已删除（schema 校验归启动期 migration）。
    /// 源码扫描守卫：禁止重新引入逐方法空调用。模式用 concat! 拼接避免自匹配。
    #[test]
    fn c2_no_ensure_schema_noop_call() {
        let source = include_str!("repository.rs");
        let call_pattern = concat!("self.ensure", "_schema()");
        let fn_pattern = concat!("fn ensure", "_schema");
        assert_eq!(source.matches(call_pattern).count(), 0, "ensure_schema 空调用不得重新引入");
        assert_eq!(source.matches(fn_pattern).count(), 0, "ensure_schema 空壳函数不得重新引入");
    }
}
