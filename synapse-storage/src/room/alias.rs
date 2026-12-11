//! 房间别名的读写路径（含 server_name 规范化，见 B-7）。
//!
//! 2026-12-11（CQ-04）：从 `room/mod.rs` 拆出，行为不变。

use super::*;
use synapse_common::current_timestamp_millis;

impl RoomStorage {
    /// See [`set_room_alias`].
    pub async fn set_room_alias(&self, room_id: &str, alias: &str, _created_by: &str) -> Result<(), sqlx::Error> {
        let creation_ts = current_timestamp_millis();
        // B-7: Lowercase the server_name portion of the alias so that
        // `#Foo:Example.com` and `#foo:example.com` collide on the same row.
        // Matches Matrix spec v1.11 § 4.3 and element-hq/synapse's
        // `RoomAlias.create` behavior. The `localpart` is left untouched.
        let normalized_alias = Self::normalize_alias_server(alias);
        let server_name: String = normalized_alias
            .rsplit_once(':')
            .map(|(_, s)| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "localhost".to_string());
        // ELEMENTSEC-2026-1729: an alias that already points at another room must
        // never be silently repointed. `DO NOTHING` turns the clash into a
        // *detectable* conflict — zero rows affected — which the caller maps to
        // 409 `M_ROOM_IN_USE` instead of moving the alias out from under its
        // current room.
        let result = sqlx::query!(
            r"
            INSERT INTO room_aliases (room_alias, room_id, server_name, created_ts)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (room_alias) DO NOTHING
            ",
            normalized_alias,
            room_id,
            server_name,
            creation_ts
        )
        .execute(&*self.pool)
        .await?;
        if result.rows_affected() == 0 {
            tracing::warn!(
                alias = %normalized_alias,
                room_id,
                "refusing to repoint room alias already bound to another room"
            );
            return Err(sqlx::Error::RowNotFound);
        }
        Ok(())
    }

    /// See [`remove_room_alias`].
    pub async fn remove_room_alias(&self, room_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            DELETE FROM room_aliases WHERE room_id = $1
            ",
            room_id
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// See [`remove_room_alias_by_name`].
    pub async fn remove_room_alias_by_name(&self, alias: &str) -> Result<(), sqlx::Error> {
        // B-7: Normalize the alias before deleting so that
        // `remove_room_alias_by_name("#foo:EXAMPLE.com")` still removes the
        // canonical row stored under `#foo:example.com`.
        let normalized = RoomStorage::normalize_alias_server(alias);
        sqlx::query!(
            r"
            DELETE FROM room_aliases WHERE room_alias = $1
            ",
            normalized
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// See [`get_room_alias`].
    pub async fn get_room_alias(&self, room_id: &str) -> Result<Option<String>, sqlx::Error> {
        let alias: Option<String> =
            sqlx::query_scalar!(r"SELECT room_alias FROM room_aliases WHERE room_id = $1 LIMIT 1", room_id)
                .fetch_optional(&*self.pool)
                .await?;
        Ok(alias)
    }

    /// See [`get_room_aliases`].
    pub async fn get_room_aliases(&self, room_id: &str) -> Result<Vec<String>, sqlx::Error> {
        let aliases: Vec<String> =
            sqlx::query_scalar!(r"SELECT room_alias FROM room_aliases WHERE room_id = $1", room_id)
                .fetch_all(&*self.pool)
                .await?;
        Ok(aliases)
    }

    /// See [`get_room_by_alias`].
    pub async fn get_room_by_alias(&self, alias: &str) -> Result<Option<String>, sqlx::Error> {
        // B-7: Normalize the alias so that `#foo:example.com` queries match rows
        // stored under `#Foo:EXAMPLE.com` (and vice versa).
        let normalized = RoomStorage::normalize_alias_server(alias);
        let room_id: Option<String> =
            sqlx::query_scalar!(r"SELECT room_id FROM room_aliases WHERE room_alias = $1", normalized)
                .fetch_optional(&*self.pool)
                .await?;
        Ok(room_id)
    }
}
