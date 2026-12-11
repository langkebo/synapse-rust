//! 房间元数据更新路径（名称 / 主题 / 头像 / 别名 / 成员计数 / 可见性 / 版本）。
//!
//! 2026-12-11（CQ-04）：从 `room/mod.rs` 拆出，行为不变。

use super::*;
use sqlx::Postgres;
use synapse_common::current_timestamp_millis;

impl RoomStorage {
    /// See [`update_room_name`].
    pub async fn update_room_name(&self, room_id: &str, name: &str) -> Result<(), sqlx::Error> {
        Self::update_room_name_with_executor(&*self.pool, room_id, name).await
    }

    /// See [`update_room_name_in_tx`].
    pub async fn update_room_name_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, Postgres>,
        room_id: &str,
        name: &str,
    ) -> Result<(), sqlx::Error> {
        Self::update_room_name_with_executor(&mut **tx, room_id, name).await
    }

    async fn update_room_name_with_executor<'a, E>(executor: E, room_id: &str, name: &str) -> Result<(), sqlx::Error>
    where
        E: sqlx::Executor<'a, Database = Postgres>,
    {
        sqlx::query!(
            r"
            UPDATE rooms SET name = $1 WHERE room_id = $2
            ",
            name,
            room_id
        )
        .execute(executor)
        .await?;
        Ok(())
    }

    /// See [`update_room_topic`].
    pub async fn update_room_topic(&self, room_id: &str, topic: &str) -> Result<(), sqlx::Error> {
        Self::update_room_topic_with_executor(&*self.pool, room_id, topic).await
    }

    /// See [`update_room_topic_in_tx`].
    pub async fn update_room_topic_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, Postgres>,
        room_id: &str,
        topic: &str,
    ) -> Result<(), sqlx::Error> {
        Self::update_room_topic_with_executor(&mut **tx, room_id, topic).await
    }

    async fn update_room_topic_with_executor<'a, E>(executor: E, room_id: &str, topic: &str) -> Result<(), sqlx::Error>
    where
        E: sqlx::Executor<'a, Database = Postgres>,
    {
        sqlx::query!(
            r"
            UPDATE rooms SET topic = $1 WHERE room_id = $2
            ",
            topic,
            room_id
        )
        .execute(executor)
        .await?;
        Ok(())
    }

    /// See [`update_room_avatar`].
    pub async fn update_room_avatar(&self, room_id: &str, avatar_url: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            UPDATE rooms SET avatar_url = $1 WHERE room_id = $2
            ",
            avatar_url,
            room_id
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// See [`set_canonical_alias`].
    pub async fn set_canonical_alias(&self, room_id: &str, alias: Option<&str>) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            UPDATE rooms SET canonical_alias = $1 WHERE room_id = $2
            ",
            alias,
            room_id
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// See [`update_join_rule_in_tx`].
    pub async fn update_join_rule_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, Postgres>,
        room_id: &str,
        join_rule: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            UPDATE rooms SET join_rules = $1 WHERE room_id = $2
            ",
            join_rule,
            room_id
        )
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// See [`update_canonical_alias`].
    pub async fn update_canonical_alias(&self, room_id: &str, alias: &str) -> Result<(), sqlx::Error> {
        self.set_canonical_alias(room_id, Some(alias)).await
    }

    /// See [`increment_member_count`].
    pub async fn increment_member_count(
        &self,
        room_id: &str,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<(), sqlx::Error> {
        // v11: removed `joined_member_count = joined_member_count + 1` and
        // `member_count = member_count + 1` updates. These counts are now
        // maintained by the `trg_sync_member_count` trigger on
        // `room_memberships`. We only update `updated_ts` here.
        // When `tx` is provided the UPDATE runs in the caller's transaction
        // (used by join so the summary refresh stays atomic with the
        // add_member write).
        let query = sqlx::query!(
            r"
            UPDATE room_summaries
            SET updated_ts = $2
            WHERE room_id = $1
            ",
            room_id,
            current_timestamp_millis()
        );
        if let Some(tx) = tx {
            query.execute(&mut **tx).await?;
        } else {
            query.execute(&*self.pool).await?;
        }
        Ok(())
    }

    /// See [`decrement_member_count`].
    pub async fn decrement_member_count(
        &self,
        room_id: &str,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<(), sqlx::Error> {
        // v11: see `increment_member_count` for the trigger-based design.
        // When `tx` is provided the UPDATE runs in the caller's transaction
        // (used by MSC4267 leave+forget so the count decrement stays atomic
        // with the remove_member + forget_member writes).
        let query = sqlx::query!(
            r"
            UPDATE room_summaries
            SET updated_ts = $2
            WHERE room_id = $1
            ",
            room_id,
            current_timestamp_millis()
        );
        if let Some(tx) = tx {
            query.execute(&mut **tx).await?;
        } else {
            query.execute(&*self.pool).await?;
        }
        Ok(())
    }

    /// See [`set_room_visibility`].
    pub async fn set_room_visibility(&self, room_id: &str, visibility: &str) -> Result<(), sqlx::Error> {
        // Normalize the visibility string and derive the boolean is_public
        // flag from it. `is_public` is what most callers actually read, so we
        // keep it in sync with the visibility column.
        let (visibility_value, is_public) = match visibility {
            "public" => ("public", true),
            "private" => ("private", false),
            _ => ("private", false),
        };
        sqlx::query!(
            r"
            UPDATE rooms SET visibility = $1, is_public = $2 WHERE room_id = $3
            ",
            visibility_value,
            is_public,
            room_id
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// See [`set_room_version`].
    pub async fn set_room_version(&self, room_id: &str, version: &str) -> Result<(), sqlx::Error> {
        sqlx::query!("UPDATE rooms SET room_version = $1 WHERE room_id = $2", version, room_id)
            .execute(&*self.pool)
            .await?;
        Ok(())
    }
}
