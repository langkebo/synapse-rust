//! `PushStoreApi` trait impl for [`PushStorage`] (extracted from `push/mod.rs` for the
//! file-size ratchet), plus the ERR-03 投递失败重试队列的读写。

use super::*;
use async_trait::async_trait;
use serde_json::Value;

#[async_trait]
impl PushStoreApi for PushStorage {
    async fn get_pushers(&self, user_id: &str, device_id: Option<&str>) -> Result<Vec<PusherRow>, sqlx::Error> {
        self.get_pushers(user_id, device_id).await
    }

    async fn upsert_pusher(
        &self,
        user_id: &str,
        device_id: &str,
        pushkey: &str,
        kind: &str,
        app_id: &str,
        app_display_name: &str,
        device_display_name: &str,
        profile_tag: &Option<String>,
        lang: &str,
        data: &Option<Value>,
        now: i64,
    ) -> Result<(), sqlx::Error> {
        self.upsert_pusher(
            user_id,
            device_id,
            pushkey,
            kind,
            app_id,
            app_display_name,
            device_display_name,
            profile_tag,
            lang,
            data,
            now,
        )
        .await
    }

    async fn delete_pusher(&self, user_id: &str, device_id: &str, pushkey: &str) -> Result<(), sqlx::Error> {
        self.delete_pusher(user_id, device_id, pushkey).await
    }

    async fn delete_all_pushers_for_user(&self, user_id: &str) -> Result<u64, sqlx::Error> {
        self.delete_all_pushers_for_user(user_id).await
    }

    async fn upsert_push_rule(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
        rule_id: &str,
        pattern: &Option<String>,
        conditions: &Option<Value>,
        actions: &Value,
        before: Option<&str>,
        after: Option<&str>,
        now: i64,
    ) -> Result<(), PushRuleWriteError> {
        self.upsert_push_rule(user_id, scope, kind, rule_id, pattern, conditions, actions, before, after, now).await
    }

    async fn delete_push_rule(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
        rule_id: &str,
    ) -> Result<u64, sqlx::Error> {
        self.delete_push_rule(user_id, scope, kind, rule_id).await
    }

    async fn update_push_rule_actions(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
        rule_id: &str,
        actions: &Value,
    ) -> Result<(), sqlx::Error> {
        self.update_push_rule_actions(user_id, scope, kind, rule_id, actions).await
    }

    async fn count_push_rules_excluding(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
        rule_id: &str,
    ) -> Result<i64, sqlx::Error> {
        self.count_push_rules_excluding(user_id, scope, kind, rule_id).await
    }

    async fn get_push_rule_enabled(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
        rule_id: &str,
    ) -> Result<Option<bool>, sqlx::Error> {
        self.get_push_rule_enabled(user_id, scope, kind, rule_id).await
    }

    async fn set_push_rule_enabled(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
        rule_id: &str,
        enabled: bool,
    ) -> Result<(), sqlx::Error> {
        self.set_push_rule_enabled(user_id, scope, kind, rule_id, enabled).await
    }

    async fn get_user_push_rules(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
    ) -> Result<Vec<PushRuleRow>, sqlx::Error> {
        self.get_user_push_rules(user_id, scope, kind).await
    }

    async fn get_all_push_rules(&self, user_id: &str) -> Result<Vec<PushRuleScopedRow>, sqlx::Error> {
        self.get_all_push_rules(user_id).await
    }

    async fn get_notifications(
        &self,
        user_id: &str,
        query: &NotificationPageQuery,
    ) -> Result<Vec<NotificationRow>, sqlx::Error> {
        self.get_notifications(user_id, query).await
    }

    async fn record_notification(
        &self,
        user_id: &str,
        event_id: Option<&str>,
        room_id: Option<&str>,
        notification_type: &str,
        ts: i64,
    ) -> Result<(), sqlx::Error> {
        self.record_notification(user_id, event_id, room_id, notification_type, ts).await
    }

    async fn ack_notification(&self, id: i64, user_id: &str, now: i64) -> Result<Option<i64>, sqlx::Error> {
        self.ack_notification(id, user_id, now).await
    }
}

// ── ERR-03：HTTP pusher 投递失败的持久化重试队列 ──────────────────────────
//
// `HttpPusher::deliver_event` 是 best-effort 的：事件已落库，投递失败只记 warn。
// 问题是 pusher 的 `data.url` 由客户端登记，对端重启、瞬时 5xx、网关抖动都在
// 正常运维范围内 —— 只记日志意味着这些窗口里的通知**永久丢失**。
//
// 这里只负责队列表的读写，策略（退避序列、重试上限、实际重投）在
// `synapse_services::push::retry_worker`。认领语义是 `DELETE ... RETURNING`
// 一条语句完成「取走并删除」：删除本身排他，多实例并发下同一行只会被一个实例
// 拿到，因此不需要 `FOR UPDATE SKIP LOCKED` + 独立事务。

/// 一条待重投的 HTTP pusher 通知（`push_delivery_retries` 行）。
#[derive(Debug, Clone)]
pub struct PushDeliveryRetry {
    /// 行 id（仅用于日志）。
    pub id: i64,
    /// pusher 所属用户。
    pub user_id: String,
    /// pusher 的 `device_id`。
    pub device_id: String,
    /// 客户端登记的 `data.url`。
    pub url: String,
    /// 首次投递时的通知整包（重投必须补发同一条，不能按事件重新构造）。
    pub payload: Value,
    /// 已失败次数（首次失败为 0，重投后再失败则 +1）。
    pub retry_count: i32,
    /// 首次入队时间。
    pub created_ts: i64,
}

/// 新入队的重投项。
#[derive(Debug, Clone)]
pub struct NewPushDeliveryRetry<'a> {
    /// pusher 所属用户。
    pub user_id: &'a str,
    /// pusher 的 `device_id`。
    pub device_id: &'a str,
    /// 客户端登记的 `data.url`。
    pub url: &'a str,
    /// 通知整包。
    pub payload: &'a Value,
    /// 已失败次数。
    pub retry_count: i32,
    /// 下次可重投的时间（毫秒时间戳）。
    pub next_retry_ts: i64,
    /// 最近一次失败原因。
    pub last_error: Option<&'a str>,
}

impl PushStorage {
    /// 入队一条待重投通知。
    pub async fn enqueue_push_delivery_retry(&self, entry: &NewPushDeliveryRetry<'_>) -> Result<(), sqlx::Error> {
        let now = synapse_common::current_timestamp_millis();
        sqlx::query!(
            r"
            INSERT INTO push_delivery_retries (
                user_id, device_id, url, payload, retry_count, next_retry_ts, last_error, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ",
            entry.user_id,
            entry.device_id,
            entry.url,
            entry.payload,
            entry.retry_count,
            entry.next_retry_ts,
            entry.last_error,
            now
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// 认领至多 `limit` 条到期行：取走即删除，返回给调用方重投。
    ///
    /// 崩溃语义：进程在「认领」与「重投」之间退出会丢这一条 —— 通知是 best-effort，
    /// 用一次额外事务换 at-least-once 不划算；反过来，先重投后删会让多实例重复投递。
    pub async fn claim_due_push_delivery_retries(
        &self,
        limit: i64,
        now: i64,
    ) -> Result<Vec<PushDeliveryRetry>, sqlx::Error> {
        let rows = sqlx::query_as!(
            PushDeliveryRetry,
            r"
            DELETE FROM push_delivery_retries
            WHERE id IN (
                SELECT id
                FROM push_delivery_retries
                WHERE next_retry_ts <= $1
                ORDER BY next_retry_ts, id
                LIMIT $2
            )
            RETURNING id, user_id, device_id, url, payload, retry_count, created_ts
            ",
            now,
            limit
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }
}
