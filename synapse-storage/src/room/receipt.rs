//! 回执（receipts）与回执流日志的读写路径。
//!
//! 2026-12-11（CQ-04）：从 `room/mod.rs` 拆出，行为不变。

use super::*;
use serde_json::json;
use synapse_common::current_timestamp_millis;

impl RoomStorage {
    /// See [`add_receipt`].
    pub async fn add_receipt(
        &self,
        user_id: &str,
        _sent_to: &str,
        room_id: &str,
        event_id: &str,
        receipt_type: &str,
        data: &serde_json::Value,
    ) -> Result<(), sqlx::Error> {
        let now: i64 = current_timestamp_millis();
        let receipt_data = if data.is_object() { data.clone() } else { json!({}) };

        // STO-02: DELETE + INSERT 必须在同一事务中，否则 DELETE 成功而 INSERT
        // 失败时用户已读状态被静默清空
        let mut tx = self.pool.begin().await?;

        sqlx::query!(
            r"
            DELETE FROM event_receipts
            WHERE room_id = $1
              AND user_id = $2
              AND receipt_type = $3
              AND event_id <> $4
            ",
            room_id,
            user_id,
            receipt_type,
            event_id
        )
        .execute(&mut *tx)
        .await?;

        sqlx::query!(
            r"
            INSERT INTO event_receipts (event_id, room_id, user_id, receipt_type, ts, data, created_ts, updated_ts)
            VALUES ($1, $2, $3, $4, $5, $6, $5, $5)
            ON CONFLICT (event_id, room_id, user_id, receipt_type) DO UPDATE
            SET ts = EXCLUDED.ts, data = EXCLUDED.data, updated_ts = EXCLUDED.updated_ts
            ",
            event_id,
            room_id,
            user_id,
            receipt_type,
            now,
            &receipt_data
        )
        .execute(&mut *tx)
        .await?;

        // 上面的当前状态行不能当流位置用（更新会重写同一行、`id` 不前移），
        // 因此每次变更都同时往日志表追加一行。必须与状态行同一事务：状态表可见
        // 而日志缺失的回执，会让所有桥接永久看不到这次变更。
        sqlx::query!(
            r"
            INSERT INTO event_receipts_stream (room_id, event_id, user_id, receipt_type, ts, data, created_ts)
            VALUES ($1, $2, $3, $4, $5, $6, $5)
            ",
            room_id,
            event_id,
            user_id,
            receipt_type,
            now,
            &receipt_data
        )
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }

    /// See [`get_receipts`].
    pub async fn get_receipts(
        &self,
        room_id: &str,
        receipt_type: &str,
        event_id: &str,
    ) -> Result<Vec<Receipt>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT user_id, event_id, receipt_type, ts, data AS "data!" FROM event_receipts
            WHERE room_id = $1 AND receipt_type = $2 AND event_id = $3
            "#,
            room_id,
            receipt_type,
            event_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| Receipt {
                user_id: r.user_id,
                event_id: r.event_id,
                receipt_type: r.receipt_type,
                ts: r.ts,
                data: r.data,
            })
            .collect())
    }

    /// Returns the current head of the receipt stream log (max `stream_id`), or 0
    /// when no receipt exists. Used as the `new_token` upper bound for MSC2409
    /// appservice ephemeral (receipt) delivery.
    ///
    /// This must read `event_receipts_stream`, not `event_receipts`: the
    /// current-state table rewrites a row in place on update without moving its
    /// `id`, so a cursor over it would miss every re-receipt of the same
    /// `(event_id, room_id, user_id, receipt_type)`.
    pub async fn get_latest_receipt_position(&self) -> Result<i64, sqlx::Error> {
        let position: Option<i64> =
            sqlx::query_scalar!(r#"SELECT COALESCE(MAX(stream_id), 0) AS "max!" FROM event_receipts_stream"#)
                .fetch_optional(&*self.pool)
                .await?;

        Ok(position.unwrap_or(0))
    }

    /// Fetches the page of receipt-stream rows in `(from_exclusive, to_inclusive]`,
    /// ordered ascending, capped at `limit`. Mirrors upstream Synapse's
    /// `_handle_receipts` paging (bounded batch → `reached_token`).
    pub async fn get_receipts_since(
        &self,
        from_exclusive: i64,
        to_inclusive: i64,
        limit: i64,
    ) -> Result<Vec<ReceiptStreamEntry>, sqlx::Error> {
        sqlx::query_as!(
            ReceiptStreamEntry,
            r#"
            SELECT stream_id, room_id, user_id, event_id, receipt_type, ts, data
            FROM event_receipts_stream
            WHERE stream_id > $1 AND stream_id <= $2
            ORDER BY stream_id ASC
            LIMIT $3
            "#,
            from_exclusive,
            to_inclusive,
            limit
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// 注销清理：删除该用户在所有房间的回执。
    ///
    /// 两张表必须同事务：`event_receipts` 是当前态，`event_receipts_stream` 是
    /// MSC2409 的递增日志；只删前者会让 appservice 继续从日志里读到已注销用户的
    /// 回执。返回 `(event_receipts, event_receipts_stream)` 分表计数，供审计日志
    /// 指出是哪张表仍有残留。
    pub async fn delete_all_receipts_for_user(&self, user_id: &str) -> Result<(u64, u64), sqlx::Error> {
        let mut tx = self.pool.begin().await?;

        let receipts = sqlx::query!("DELETE FROM event_receipts WHERE user_id = $1", user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();

        let stream = sqlx::query!("DELETE FROM event_receipts_stream WHERE user_id = $1", user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();

        tx.commit().await?;
        Ok((receipts, stream))
    }
}
