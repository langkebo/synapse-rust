//! presence 订阅关系的读取。
//!
//! 2026-12-05（STO-17）：从 `presence/mod.rs` 拆出。原先这两条查询一个静默
//! `LIMIT 5000`、另一个**完全没有上限**——被广泛订阅的账号会让一次 presence
//! 更新把全部订阅者读进内存并按订阅数扇出。现在统一走同一个上限，且截断时
//! 打 `warn!`（不再静默）。

use super::PresenceStorage;

/// 订阅关系单次读取上限。取值与原先写死的 5000 一致：目的不是收紧，而是把它
/// 变成有名字、可见的边界。
const PRESENCE_SUBSCRIPTION_CAP: i64 = 5000;

impl PresenceStorage {
    /// See [`PresenceStorage::get_subscriptions`].
    pub async fn get_subscriptions(&self, subscriber_id: &str) -> Result<Vec<String>, sqlx::Error> {
        // STO-17: 命中上限必须有告警（静默截断会让调用方以为拿全了）。
        let rows = sqlx::query_scalar!(
            r"SELECT target_id FROM presence_subscriptions
               WHERE subscriber_id = $1 ORDER BY target_id LIMIT $2",
            subscriber_id,
            PRESENCE_SUBSCRIPTION_CAP
        )
        .fetch_all(&*self.pool)
        .await?;

        if rows.len() >= PRESENCE_SUBSCRIPTION_CAP as usize {
            tracing::warn!(subscriber_id = %subscriber_id, "presence subscriptions hit the cap");
        }

        Ok(rows)
    }

    /// See [`PresenceStorage::get_subscribers`].
    pub async fn get_subscribers(&self, target_id: &str) -> Result<Vec<String>, sqlx::Error> {
        // STO-17: 反向查询原无任何上限。
        let rows = sqlx::query_scalar!(
            r"SELECT subscriber_id FROM presence_subscriptions
               WHERE target_id = $1 ORDER BY subscriber_id LIMIT $2",
            target_id,
            PRESENCE_SUBSCRIPTION_CAP
        )
        .fetch_all(&*self.pool)
        .await?;

        if rows.len() >= PRESENCE_SUBSCRIPTION_CAP as usize {
            tracing::warn!(target_id = %target_id, "presence subscribers hit the cap; fan-out truncated");
        }

        Ok(rows)
    }
}
