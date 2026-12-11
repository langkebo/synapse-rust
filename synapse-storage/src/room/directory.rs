//! 房间目录（room_directory）的读写路径。
//!
//! 2026-12-11（CQ-04）：从 `room/mod.rs` 拆出，行为不变。

use super::*;
use synapse_common::current_timestamp_millis;

impl RoomStorage {
    /// See [`is_room_in_directory`].
    pub async fn is_room_in_directory(&self, room_id: &str) -> Result<bool, sqlx::Error> {
        let result: Option<bool> =
            sqlx::query_scalar!(r#"SELECT is_public AS "is_public!" FROM room_directory WHERE room_id = $1"#, room_id)
                .fetch_optional(&*self.pool)
                .await?;
        Ok(result.is_some_and(|v| v))
    }

    /// See [`set_room_directory`].
    ///
    /// `room_directory` is the authoritative membership set of **public** rooms:
    /// a public room has a row, a private room has none. This keeps the standard
    /// visibility path (`PUT /directory/list/room/{id}`) consistent with the admin
    /// path (`set_room_private_with_directory`, which deletes the row), so that an
    /// `EXISTS (SELECT 1 FROM room_directory ...)` check reports the same
    /// "in directory" state regardless of which write path was used. Setting the
    /// room private therefore deletes the directory row rather than upserting
    /// `is_public = false`.
    pub async fn set_room_directory(&self, room_id: &str, is_public: bool) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        if is_public {
            sqlx::query!(
                r"
                INSERT INTO room_directory (room_id, is_public, added_ts)
                VALUES ($1, TRUE, $2)
                ON CONFLICT (room_id) DO UPDATE SET is_public = TRUE
                ",
                room_id,
                now
            )
            .execute(&*self.pool)
            .await?;
        } else {
            // 复用既有的 `remove_room_directory`（铁律 2：同一职责只允许一份实现），
            // 避免为同一句 DELETE 维护第二份 SQL。
            self.remove_room_directory(room_id).await?;
        }

        sqlx::query!(
            r"
            UPDATE rooms SET is_public = $1 WHERE room_id = $2
            ",
            is_public,
            room_id
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// See [`remove_room_directory`].
    pub async fn remove_room_directory(&self, room_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            DELETE FROM room_directory WHERE room_id = $1
            ",
            room_id
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }
}
