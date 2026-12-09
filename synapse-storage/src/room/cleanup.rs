//! 2-R1: remove room-scoped rows from tables that have no `rooms` foreign key.
//!
//! `event_receipts`, `event_receipts_stream` and `notifications` are append-only
//! tables without a `room_id` FK, so `DELETE FROM rooms` cannot cascade them and
//! hard-deleting a room used to leave orphans behind. Deletion is batched so a
//! large room keeps the same short-transaction, resumable properties as events.

use sqlx::{Pool, Postgres};

use super::RoomStorage;

const BATCH_SIZE: i64 = 1000;

/// 无 `rooms` 外键、需要显式清理的房间级表。
///
/// 表名不能作为绑定参数，SQL 只能运行期拼装；取值来自这份固定列表，不接受
/// 外部输入。这正是字面量棘轮允许的 `runtime` 形态（`format!` 拼装），
/// 也避免把同一段 DELETE 复制三遍。
const AUXILIARY_TABLES: [&str; 3] = ["event_receipts", "event_receipts_stream", "notifications"];

impl RoomStorage {
    /// Batch-delete receipts and notifications for `room_id` before the room row
    /// is removed. Safe to re-run after an interrupted delete.
    pub(super) async fn delete_room_auxiliary_rows(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let pool: &Pool<Postgres> = &self.pool;
        let mut deleted = 0;
        for table in AUXILIARY_TABLES {
            deleted += delete_in_batches(pool, table, room_id).await?;
        }
        Ok(deleted)
    }
}

/// 按 `BATCH_SIZE` 分批删除 `table` 中 `room_id` 的行，返回删除总数。
async fn delete_in_batches(pool: &Pool<Postgres>, table: &str, room_id: &str) -> Result<i64, sqlx::Error> {
    let sql = format!(
        "DELETE FROM {table} WHERE ctid IN \
         (SELECT ctid FROM {table} WHERE room_id = $1 LIMIT $2)"
    );
    let mut deleted = 0;
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .bind(room_id)
            .bind(BATCH_SIZE)
            .execute(pool)
            .await?
            .rows_affected() as i64;
        deleted += rows;
        if rows < BATCH_SIZE {
            break;
        }
    }
    Ok(deleted)
}
