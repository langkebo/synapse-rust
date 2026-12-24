//! presence 与 typing 的存储层。
//!
//! 2026-12-11（CQ-04）：本文件原 1632 行，按职责拆为 `snapshot`（行快照结构）、
//! `batch`（多用户读）、`subscriptions`（订阅读）、`test_support` 与三个 `db_tests*`
//! 测试文件；行为不变。`set_presence_batch` 刻意留在本模块 —— 它是本文件唯一的
//! 生产动态 SQL 站点（`scripts/ci/sqlx_dynamic_ratio_baseline` 按文件聚合计数），
//! 跨文件搬动会让该口径漂移。

/// The `api` module.
pub(crate) mod api;
mod batch;
mod snapshot;
mod subscriptions;
pub use api::PresenceStoreApi;
pub use snapshot::{effective_presence_state, PresenceSnapshot};

use sqlx::{Pool, Postgres};
use std::sync::Arc;
use synapse_cache::{CacheKeyBuilder, CacheManager, CacheTtl};
use synapse_common::current_timestamp_millis;
use tracing;

/// The `PresenceStorage` struct.
#[derive(Clone)]
pub struct PresenceStorage {
    pool: Arc<Pool<Postgres>>,
    cache: Arc<CacheManager>,
    /// K-74：超过该时长没有活跃心跳的 online 读取时判定为 offline；0 表示关闭。
    idle_timeout_ms: i64,
}

impl PresenceStorage {
    /// See [`new`].
    pub fn new(pool: Arc<Pool<Postgres>>, cache: Arc<CacheManager>) -> Self {
        Self { pool, cache, idle_timeout_ms: 0 }
    }

    /// K-74：按 homeserver `server.idle_timeout` 配置强杀/断网后的离线超时判定。
    pub fn with_idle_timeout(mut self, idle_timeout_ms: u64) -> Self {
        self.idle_timeout_ms = idle_timeout_ms as i64;
        self
    }

    /// 将行内存储状态换算为对外生效状态（读取路径统一经过此函数）。
    pub(crate) fn effective_presence(&self, presence: &str, last_active_ts: Option<i64>) -> String {
        effective_presence_state(presence, last_active_ts, current_timestamp_millis(), self.idle_timeout_ms)
    }

    /// 对快照应用空闲超时判定。
    pub(crate) fn effective_snapshot(&self, mut snapshot: PresenceSnapshot) -> PresenceSnapshot {
        snapshot.presence = self.effective_presence(&snapshot.presence, snapshot.last_active_ts);
        snapshot
    }

    /// See [`set_presence`].
    pub async fn set_presence(
        &self,
        user_id: &str,
        presence: &str,
        status_msg: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        tracing::debug!(user_id = %user_id, presence = %presence, "Setting presence");
        let now = current_timestamp_millis();
        sqlx::query!(
            r"
            INSERT INTO presence (user_id, presence, status_msg, last_active_ts, created_ts, updated_ts)
            VALUES ($1, $2, $3, $4, $4, $4)
            ON CONFLICT (user_id) DO UPDATE SET
                presence = EXCLUDED.presence,
                status_msg = EXCLUDED.status_msg,
                last_active_ts = EXCLUDED.last_active_ts,
                updated_ts = EXCLUDED.updated_ts
            ",
            user_id,
            presence,
            status_msg,
            now,
        )
        .execute(&*self.pool)
        .await?;

        let snapshot = PresenceSnapshot {
            user_id: user_id.to_string(),
            presence: presence.to_string(),
            status_msg: status_msg.map(|s| s.to_string()),
            last_active_ts: Some(now),
        };
        let key = CacheKeyBuilder::user_presence(user_id);
        let ttl = CacheTtl::user_presence().as_secs();
        if let Err(e) = self.cache.set(&key, &snapshot, ttl).await {
            tracing::warn!(target: "cache", "Failed to cache presence for {}: {}", user_id, e);
        }

        Ok(())
    }

    /// BE-11: Refresh only the activity part of a user's presence.
    ///
    /// Unlike [`set_presence`], this leaves an existing `status_msg` untouched:
    /// a `/sync` (or the initial sliding-sync tick) is not an explicit presence
    /// update, so it must not wipe a status message the user set via
    /// `PUT /_matrix/client/v3/presence/{userId}/status`.
    ///
    /// A brand-new row still gets `status_msg = NULL` (nothing to preserve).
    pub async fn touch_presence(&self, user_id: &str, presence: &str) -> Result<(), sqlx::Error> {
        tracing::debug!(user_id = %user_id, presence = %presence, "Touching presence");
        let now = current_timestamp_millis();
        let row = sqlx::query!(
            r"
            INSERT INTO presence (user_id, presence, status_msg, last_active_ts, created_ts, updated_ts)
            VALUES ($1, $2, NULL, $3, $3, $3)
            ON CONFLICT (user_id) DO UPDATE SET
                presence = EXCLUDED.presence,
                last_active_ts = EXCLUDED.last_active_ts,
                updated_ts = EXCLUDED.updated_ts
            RETURNING presence, status_msg, last_active_ts
            ",
            user_id,
            presence,
            now,
        )
        .fetch_one(&*self.pool)
        .await?;

        let snapshot = PresenceSnapshot {
            user_id: user_id.to_string(),
            presence: row.presence,
            status_msg: row.status_msg,
            last_active_ts: Some(row.last_active_ts),
        };
        let key = CacheKeyBuilder::user_presence(user_id);
        let ttl = CacheTtl::user_presence().as_secs();
        if let Err(e) = self.cache.set(&key, &snapshot, ttl).await {
            tracing::warn!(target: "cache", "Failed to cache presence for {}: {}", user_id, e);
        }

        Ok(())
    }

    /// C-3: Batch set presence for multiple users in a single SQL statement.
    ///
    /// Each entry is `(user_id, presence, status_msg)`. Uses `UNNEST` to
    /// batch the INSERT ... ON CONFLICT DO UPDATE, eliminating N+1 SQL
    /// round-trips when updating presence for many users at once. The caller is the inbound
    /// federation `m.presence` EDU handler, where one EDU can carry many updates
    /// (D-32); the "bulk presence import" case named here previously did not exist.
    ///
    /// Cache entries are also written in a single `set_batch` pipeline.
    pub async fn set_presence_batch(&self, entries: &[(String, String, Option<String>)]) -> Result<(), sqlx::Error> {
        if entries.is_empty() {
            return Ok(());
        }

        tracing::info!(count = entries.len(), "Batch setting presence");

        let now = current_timestamp_millis();
        let user_ids: Vec<&str> = entries.iter().map(|(uid, _, _)| uid.as_str()).collect();
        let presences: Vec<&str> = entries.iter().map(|(_, p, _)| p.as_str()).collect();
        let status_msgs: Vec<Option<&str>> = entries.iter().map(|(_, _, s)| s.as_deref()).collect();
        let nows: Vec<i64> = vec![now; entries.len()];

        // C17: 保持动态 —— `$3::TEXT[]` 的 Rust 侧类型是 `&[Option<&str>]`（status_msg 允许
        // 为 NULL），而宏只接受精确的 `&[String]`（元素非 Option）⇒ 该语句无法用
        // `sqlx::query!` 绑定（结构性限制，见 docs/audit/…§7 D-13）。旧 `.bind()` 两种都收。
        sqlx::query(
            r"
            INSERT INTO presence (user_id, presence, status_msg, last_active_ts, created_ts, updated_ts)
            SELECT u, p, s, n, n, n
            FROM UNNEST($1::TEXT[], $2::TEXT[], $3::TEXT[], $4::BIGINT[])
            AS t(u, p, s, n)
            ON CONFLICT (user_id) DO UPDATE SET
                presence = EXCLUDED.presence,
                status_msg = EXCLUDED.status_msg,
                last_active_ts = EXCLUDED.last_active_ts,
                updated_ts = EXCLUDED.updated_ts
            ",
        )
        .bind(&user_ids)
        .bind(&presences)
        .bind(&status_msgs)
        .bind(&nows)
        .execute(&*self.pool)
        .await?;

        // C-3: Batch cache populate — single pipeline instead of N SET calls.
        let ttl = CacheTtl::user_presence().as_secs();
        let cache_entries: Vec<(String, PresenceSnapshot, u64)> = entries
            .iter()
            .map(|(uid, presence, status_msg)| {
                let key = CacheKeyBuilder::user_presence(uid);
                let snapshot = PresenceSnapshot {
                    user_id: uid.clone(),
                    presence: presence.clone(),
                    status_msg: status_msg.clone(),
                    last_active_ts: Some(now),
                };
                (key, snapshot, ttl)
            })
            .collect();
        if let Err(e) = self.cache.set_batch(&cache_entries).await {
            tracing::warn!(target: "cache", "Failed to batch cache {} presence entries: {}", cache_entries.len(), e);
        }

        Ok(())
    }

    /// See [`get_presence`].
    pub async fn get_presence(&self, user_id: &str) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
        tracing::debug!(user_id = %user_id, "Querying presence");
        let key = CacheKeyBuilder::user_presence(user_id);
        if let Ok(Some(snapshot)) = self.cache.get::<PresenceSnapshot>(&key).await {
            let presence = self.effective_presence(&snapshot.presence, snapshot.last_active_ts);
            return Ok(Some((presence, snapshot.status_msg)));
        }

        let result =
            sqlx::query!("SELECT presence, status_msg, last_active_ts FROM presence WHERE user_id = $1", user_id)
                .fetch_optional(&*self.pool)
                .await?
                .map(|row| (row.presence, row.status_msg, Some(row.last_active_ts)));

        if let Some((presence, status_msg, last_active_ts)) = &result {
            let snapshot = PresenceSnapshot {
                user_id: user_id.to_string(),
                presence: presence.clone(),
                status_msg: status_msg.clone(),
                last_active_ts: *last_active_ts,
            };
            let ttl = CacheTtl::user_presence().as_secs();
            if let Err(e) = self.cache.set(&key, &snapshot, ttl).await {
                tracing::warn!(target: "cache", "Failed to cache presence for {}: {}", user_id, e);
            }
        }

        Ok(result.map(|(presence, status_msg, last_active_ts)| {
            (self.effective_presence(&presence, last_active_ts), status_msg)
        }))
    }

    /// See [`get_presence_with_meta`].
    pub async fn get_presence_with_meta(
        &self,
        user_id: &str,
    ) -> Result<Option<(String, Option<String>, Option<i64>)>, sqlx::Error> {
        let key = CacheKeyBuilder::user_presence(user_id);
        if let Ok(Some(snapshot)) = self.cache.get::<PresenceSnapshot>(&key).await {
            let presence = self.effective_presence(&snapshot.presence, snapshot.last_active_ts);
            return Ok(Some((presence, snapshot.status_msg, snapshot.last_active_ts)));
        }

        let result =
            sqlx::query!("SELECT presence, status_msg, last_active_ts FROM presence WHERE user_id = $1", user_id)
                .fetch_optional(&*self.pool)
                .await?
                .map(|row| (row.presence, row.status_msg, Some(row.last_active_ts)));

        if let Some((presence, status_msg, last_active_ts)) = &result {
            let snapshot = PresenceSnapshot {
                user_id: user_id.to_string(),
                presence: presence.clone(),
                status_msg: status_msg.clone(),
                last_active_ts: *last_active_ts,
            };
            let ttl = CacheTtl::user_presence().as_secs();
            if let Err(e) = self.cache.set(&key, &snapshot, ttl).await {
                tracing::warn!(target: "cache", "Failed to cache presence for {}: {}", user_id, e);
            }
        }

        Ok(result.map(|(presence, status_msg, last_active_ts)| {
            (self.effective_presence(&presence, last_active_ts), status_msg, last_active_ts)
        }))
    }

    /// See [`set_typing`].
    pub async fn set_typing(&self, room_id: &str, user_id: &str, typing: bool) -> Result<(), sqlx::Error> {
        if typing {
            let now = current_timestamp_millis();
            sqlx::query!(
                r"
                INSERT INTO typing (user_id, room_id, is_typing, last_active_ts)
                VALUES ($1, $2, $3, $4)
                ON CONFLICT (user_id, room_id)
                DO UPDATE SET is_typing = EXCLUDED.is_typing, last_active_ts = EXCLUDED.last_active_ts
                ",
                user_id,
                room_id,
                typing,
                now,
            )
            .execute(&*self.pool)
            .await?;
        } else {
            sqlx::query!(
                r"
                DELETE FROM typing WHERE user_id = $1 AND room_id = $2
                ",
                user_id,
                room_id,
            )
            .execute(&*self.pool)
            .await?;
        }
        Ok(())
    }

    /// See [`add_subscription`].
    pub async fn add_subscription(&self, subscriber_id: &str, target_id: &str) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        // D-30: this used to fall back to `(user_id, friend_id)` when the statement failed
        // with 42703. Those columns never existed in any merged schema, so the fallback was
        // unreachable *and* itself broken; it only blocked macro conversion. Plain `?`.
        sqlx::query!(
            r"
            INSERT INTO presence_subscriptions (subscriber_id, target_id, created_ts)
            VALUES ($1, $2, $3)
            ON CONFLICT (subscriber_id, target_id) DO NOTHING
            ",
            subscriber_id,
            target_id,
            now,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// See [`remove_subscription`].
    pub async fn remove_subscription(&self, subscriber_id: &str, target_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r"
            DELETE FROM presence_subscriptions
            WHERE subscriber_id = $1 AND target_id = $2
            ",
            subscriber_id,
            target_id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(())
    }

    /// 注销清理：删除该用户的 presence 行并使其缓存条目失效。
    ///
    /// 缓存必须一起清：`get_presence` / `get_presence_with_meta` 先读
    /// `CacheKeyBuilder::user_presence`，只删库不留一次失效会让已注销账号继续以
    /// "在线"出现在订阅者的 presence 结果里，直到 TTL 到期。
    pub async fn delete_all_presence_for_user(&self, user_id: &str) -> Result<u64, sqlx::Error> {
        let result = sqlx::query!(r"DELETE FROM presence WHERE user_id = $1", user_id).execute(&*self.pool).await?;

        self.cache.delete(&CacheKeyBuilder::user_presence(user_id)).await;

        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod db_tests;
#[cfg(test)]
mod db_tests_batch;
#[cfg(test)]
mod db_tests_subscriptions;
#[cfg(test)]
mod test_support;
