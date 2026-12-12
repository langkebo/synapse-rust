//! MSC2228（IMP-01）自毁事件的调度表存储。
//!
//! 事件内容里的 `m.self_destruct.expiry_ts` 只是**声明**；"到期后抹除"依赖本模块维护的
//! `event_self_destruct` 表。生命周期：
//!
//! * 发送路径在**同一条事务**里调用 [`schedule`]，把待办物化进表；
//! * 后台 sweeper 用 [`fetch_due`] 取到期行，抹除成功后 [`mark_done`]；
//! * 事件行已经不在（保留期清理 / 房间 purge 先删了它）时 [`mark_vanished`]；
//! * 抹除失败按 [`record_failure`] 记退避与错误，超过 `max_retry` 即死信。
//!
//! 三种终态（`is_done` / `vanished_ts` / `retry_count >= max_retry`），到期查询只走
//! `idx_event_self_destruct_due` 部分索引。`vanished_ts` 这一支是上游 #20493 的教训：
//! 事件被 retention 提前删掉后，若那行还留在到期索引里反复重试，就会拖住后续所有自毁事件。

use sqlx::{PgConnection, PgPool};

/// 一行待处理的自毁事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueSelfDestruct {
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    /// 已失败次数；调用方用它决定是继续退避还是转死信。
    pub retry_count: i32,
}

/// 在**调用方事务**内登记一条自毁事件。
///
/// `ON CONFLICT DO NOTHING`：同一 `event_id` 重复登记（例如事务重试）不报错，
/// 也不会把已终结的行重新激活。
pub async fn schedule(
    conn: &mut PgConnection,
    event_id: &str,
    room_id: &str,
    expiry_ts: i64,
    created_ts: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        r#"
        INSERT INTO event_self_destruct (event_id, room_id, expiry_ts, created_ts)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (event_id) DO NOTHING
        "#,
        event_id,
        room_id,
        expiry_ts,
        created_ts
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// 取一批到期、且尚未终结的行。
///
/// * `next_retry_ts <= now`：失败退避中的行要等到退避结束才重新出现（成功路径恒为 0）；
/// * `retry_count < max_retry`：死信不再被取出，留在表里供运维按 `last_error` 排查；
/// * `ORDER BY expiry_ts ASC, event_id ASC`：决胜键是仓库 `check_ts_order_tiebreak.py`
///   的硬性要求 —— 同毫秒的行没有稳定顺序会让"处理了哪些、漏了哪些"不可复现。
pub async fn fetch_due(
    pool: &PgPool,
    now: i64,
    batch_size: i64,
    max_retry: i32,
) -> Result<Vec<DueSelfDestruct>, sqlx::Error> {
    sqlx::query_as!(
        DueSelfDestruct,
        r#"
        SELECT event_id, room_id, retry_count
        FROM event_self_destruct
        WHERE expiry_ts <= $1
          AND next_retry_ts <= $1
          AND is_done = FALSE
          AND vanished_ts IS NULL
          AND retry_count < $3
        ORDER BY expiry_ts ASC, event_id ASC
        LIMIT $2
        "#,
        now,
        batch_size,
        max_retry
    )
    .fetch_all(pool)
    .await
}

/// 标记已成功抹除。
pub async fn mark_done(pool: &PgPool, event_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query!(
        r#"
        UPDATE event_self_destruct
        SET is_done = TRUE, last_error = NULL
        WHERE event_id = $1
        "#,
        event_id
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// 标记事件行已不存在（保留期清理 / 房间 purge 先一步删掉了它）。
///
/// 只写 `vanished_ts`、**不置 `is_done`**：`is_done` 专表"自毁动作已完成"，抹除次数与
/// 消失事件数才能分开统计；两支都已被到期索引排除，sweeper 不会重复处理。
pub async fn mark_vanished(pool: &PgPool, event_id: &str, vanished_ts: i64) -> Result<(), sqlx::Error> {
    sqlx::query!(
        r#"
        UPDATE event_self_destruct
        SET vanished_ts = $2
        WHERE event_id = $1 AND is_done = FALSE AND vanished_ts IS NULL
        "#,
        event_id,
        vanished_ts
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// 记录一次失败：累加 `retry_count`、写入退避时刻与错误摘要。
///
/// 达到 `max_retry` 后调用方仍写一个退避时刻，但 `fetch_due` 的 `retry_count < max_retry`
/// 会让它不再出现 —— 这就是"死信"，行留在表里而不是被静默删除。
pub async fn record_failure(
    pool: &PgPool,
    event_id: &str,
    next_retry_ts: i64,
    last_error: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        r#"
        UPDATE event_self_destruct
        SET retry_count = retry_count + 1, next_retry_ts = $2, last_error = $3
        WHERE event_id = $1 AND is_done = FALSE AND vanished_ts IS NULL
        "#,
        event_id,
        next_retry_ts,
        last_error
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// 事件行是否还在。
///
/// 用它区分"抹除失败"与"事件已被保留期清理删掉"：后者不是错误，记 `vanished_ts` 即可。
/// 刻意**不**靠 redact 的报错来区分 —— 两者都可能是 `sqlx::Error`，混为一谈就退化成 #20493。
pub async fn is_live_event(pool: &PgPool, event_id: &str) -> Result<bool, sqlx::Error> {
    let exists =
        sqlx::query_scalar!(r#"SELECT EXISTS(SELECT 1 FROM events WHERE event_id = $1) AS "exists!""#, event_id)
            .fetch_one(pool)
            .await?;
    Ok(exists)
}

/// 房间整体删除（`delete_room` / 空房间清理）时的批量标记。
///
/// 与 [`mark_vanished_for_events`] 等价，但按 `room_id` 一条语句搞定 —— 整房 purge 可能
/// 涉及百万级事件，逐批 `RETURNING event_id` 再回传会白白多传两遍 ID。
pub async fn mark_vanished_for_room(
    conn: &mut PgConnection,
    room_ids: &[String],
    vanished_ts: i64,
) -> Result<u64, sqlx::Error> {
    if room_ids.is_empty() {
        return Ok(0);
    }
    let result = sqlx::query!(
        r#"
        UPDATE event_self_destruct
        SET vanished_ts = $2
        WHERE room_id = ANY($1) AND is_done = FALSE AND vanished_ts IS NULL
        "#,
        room_ids,
        vanished_ts
    )
    .execute(conn)
    .await?;
    Ok(result.rows_affected())
}

/// 这是 #20493 的**主路径**修复（计划 §5.1.6 方案 A）：清理方知道确切删掉了哪些事件，
/// 一次 `UPDATE … WHERE event_id = ANY($1)` 就能把调度行移出到期索引；sweeper 侧的
/// [`is_live_event`] 探测是兜底（方案 B），防其它删除路径遗漏。
pub async fn mark_vanished_for_events(
    pool: &PgPool,
    event_ids: &[String],
    vanished_ts: i64,
) -> Result<u64, sqlx::Error> {
    if event_ids.is_empty() {
        return Ok(0);
    }
    let result = sqlx::query!(
        r#"
        UPDATE event_self_destruct
        SET vanished_ts = $2
        WHERE event_id = ANY($1) AND is_done = FALSE AND vanished_ts IS NULL
        "#,
        event_ids,
        vanished_ts
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}
