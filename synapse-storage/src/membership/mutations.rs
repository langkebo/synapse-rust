//! 成员行的变更操作：`remove_member` / `forget_member`。
//!
//! 2026-12-05（STO-14）从 `membership/mod.rs` 拆出：主文件已到体积棘轮上限，
//! 且这两个方法共用「有事务走事务、否则走连接池」的分支与影响行数校验。

use super::RoomMemberStorage;
use synapse_common::current_timestamp_millis;

impl RoomMemberStorage {
    /// Remove (leave) a member. When `tx` is provided the UPDATE runs in the
    /// caller's transaction (used by MSC4267 leave+forget to bundle the
    /// leave+forget mutations atomically). When `tx` is `None` the existing
    /// pool-backed path is used.
    pub async fn remove_member(
        &self,
        room_id: &str,
        user_id: &str,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        let query = sqlx::query!(
            r"
            UPDATE room_memberships
            SET membership = 'leave',
                left_ts = $3,
                updated_ts = $3,
                is_banned = false
            WHERE room_id = $1 AND user_id = $2 AND membership IN ('join', 'ban', 'invite')
            ",
            room_id,
            user_id,
            now,
        );
        // STO-14: 0 行 = 该成员本就不在可变更集合，原先静默 no-op。
        if exec_opt_tx(query, tx, &self.pool).await? == 0 {
            tracing::warn!(%room_id, %user_id, "remove_member: no-op");
        }
        Ok(())
    }

    /// Mark a membership as 'forget'. When `tx` is provided the UPDATE runs
    /// in the caller's transaction (used by MSC4267 leave+forget).
    pub async fn forget_member(
        &self,
        room_id: &str,
        user_id: &str,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        let query = sqlx::query!(
            r"
            UPDATE room_memberships
            SET membership = 'forget',
                left_ts = $3,
                updated_ts = $3
            WHERE room_id = $1 AND user_id = $2 AND membership IN ('leave', 'invite')
            ",
            room_id,
            user_id,
            now,
        );
        // STO-14: 同 `remove_member`。
        if exec_opt_tx(query, tx, &self.pool).await? == 0 {
            tracing::warn!(%room_id, %user_id, "forget_member: no-op");
        }
        Ok(())
    }
}

/// STO-14: 在可选事务里执行 UPDATE，返回影响行数。
///
/// `remove_member` / `forget_member` 都需要「有事务就用事务，否则用连接池」
/// 这一分支；原先两处各自展开，且都忽略影响行数。
async fn exec_opt_tx(
    query: sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments>,
    tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    pool: &sqlx::PgPool,
) -> Result<u64, sqlx::Error> {
    match tx {
        Some(tx) => Ok(query.execute(&mut **tx).await?.rows_affected()),
        None => Ok(query.execute(pool).await?.rows_affected()),
    }
}
