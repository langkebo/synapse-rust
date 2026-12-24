//! presence 的多用户读取：批量查询、快照映射与「房间成员 → presence」有界视图。
//!
//! 2026-12-11（CQ-04）：从 `presence/mod.rs` 拆出，逐条查询与一批 set_batch 的
//! 语义不变（C-3 批量缓存、BUS-12 有界 join 均在原处）。

use std::collections::HashMap;
use synapse_cache::{CacheKeyBuilder, CacheTtl};

use super::{PresenceSnapshot, PresenceStorage};

impl PresenceStorage {
    /// See [`get_presences`].
    pub async fn get_presences(
        &self,
        user_ids: &[String],
    ) -> Result<HashMap<String, (String, Option<String>)>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(HashMap::new());
        }

        tracing::info!(count = user_ids.len(), "Bulk syncing presences");

        let mut map = HashMap::new();
        let mut missing_ids = Vec::new();

        let keys: Vec<String> = user_ids.iter().map(|uid| CacheKeyBuilder::user_presence(uid)).collect();
        let snapshots = match self.cache.get_batch::<PresenceSnapshot>(&keys).await {
            Ok(s) => s,
            Err(_) => vec![None; keys.len()],
        };
        for (uid, snapshot) in user_ids.iter().zip(snapshots) {
            if let Some(snapshot) = snapshot {
                let presence = self.effective_presence(&snapshot.presence, snapshot.last_active_ts);
                map.insert(uid.clone(), (presence, snapshot.status_msg));
            } else {
                missing_ids.push(uid.clone());
            }
        }

        if missing_ids.is_empty() {
            return Ok(map);
        }

        let rows = sqlx::query!(
            r"
            SELECT user_id, presence, status_msg, last_active_ts FROM presence WHERE user_id = ANY($1)
            ",
            &missing_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        // C-3: Batch cache populate — previously N individual cache.set() calls
        // (one per DB row), now a single set_batch that pipelines to Redis.
        let ttl = CacheTtl::user_presence().as_secs();
        let mut cache_entries: Vec<(String, PresenceSnapshot, u64)> = Vec::with_capacity(rows.len());
        for row in &rows {
            let snapshot = PresenceSnapshot {
                user_id: row.user_id.clone(),
                presence: row.presence.clone(),
                status_msg: row.status_msg.clone(),
                last_active_ts: Some(row.last_active_ts),
            };
            let key = CacheKeyBuilder::user_presence(&row.user_id);
            cache_entries.push((key, snapshot, ttl));
        }
        if let Err(e) = self.cache.set_batch(&cache_entries).await {
            tracing::warn!(target: "cache", "Failed to batch cache {} presence entries: {}", cache_entries.len(), e);
        }
        for row in rows {
            let presence = self.effective_presence(&row.presence, Some(row.last_active_ts));
            map.insert(row.user_id, (presence, row.status_msg));
        }

        Ok(map)
    }

    /// See [`get_presence_batch`].
    pub async fn get_presence_batch(
        &self,
        user_ids: &[String],
    ) -> Result<Vec<(String, String, Option<String>)>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }

        tracing::info!(count = user_ids.len(), "Batch querying presence");

        let mut results = Vec::new();
        let mut missing_ids = Vec::new();

        let keys: Vec<String> = user_ids.iter().map(|uid| CacheKeyBuilder::user_presence(uid)).collect();
        let snapshots = match self.cache.get_batch::<PresenceSnapshot>(&keys).await {
            Ok(s) => s,
            Err(_) => vec![None; keys.len()],
        };
        for (uid, snapshot) in user_ids.iter().zip(snapshots) {
            if let Some(snapshot) = snapshot {
                let presence = self.effective_presence(&snapshot.presence, snapshot.last_active_ts);
                results.push((snapshot.user_id, presence, snapshot.status_msg));
            } else {
                missing_ids.push(uid.clone());
            }
        }

        if missing_ids.is_empty() {
            return Ok(results);
        }

        let rows = sqlx::query!(
            r"
            SELECT user_id, presence, status_msg, last_active_ts
            FROM presence
            WHERE user_id = ANY($1)
            ",
            &missing_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        let ttl = CacheTtl::user_presence().as_secs();
        // C-3: Batch cache populate
        let mut cache_entries: Vec<(String, PresenceSnapshot, u64)> = Vec::with_capacity(rows.len());
        for row in &rows {
            let snapshot = PresenceSnapshot {
                user_id: row.user_id.clone(),
                presence: row.presence.clone(),
                status_msg: row.status_msg.clone(),
                last_active_ts: Some(row.last_active_ts),
            };
            let key = CacheKeyBuilder::user_presence(&row.user_id);
            cache_entries.push((key, snapshot, ttl));
        }
        if let Err(e) = self.cache.set_batch(&cache_entries).await {
            tracing::warn!(target: "cache", "Failed to batch cache {} presence entries: {}", cache_entries.len(), e);
        }

        results.extend(rows.into_iter().map(|row| {
            let presence = self.effective_presence(&row.presence, Some(row.last_active_ts));
            (row.user_id, presence, row.status_msg)
        }));
        Ok(results)
    }

    /// See [`get_presence_batch_with_meta`].
    pub async fn get_presence_batch_with_meta(
        &self,
        user_ids: &[String],
    ) -> Result<Vec<(String, String, Option<String>, Option<i64>)>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut results = Vec::new();
        let mut missing_ids = Vec::new();

        let keys: Vec<String> = user_ids.iter().map(|uid| CacheKeyBuilder::user_presence(uid)).collect();
        let snapshots = match self.cache.get_batch::<PresenceSnapshot>(&keys).await {
            Ok(s) => s,
            Err(_) => vec![None; keys.len()],
        };
        for (uid, snapshot) in user_ids.iter().zip(snapshots) {
            if let Some(snapshot) = snapshot {
                let presence = self.effective_presence(&snapshot.presence, snapshot.last_active_ts);
                results.push((snapshot.user_id, presence, snapshot.status_msg, snapshot.last_active_ts));
            } else {
                missing_ids.push(uid.clone());
            }
        }

        if missing_ids.is_empty() {
            return Ok(results);
        }

        let rows = sqlx::query!(
            r"
            SELECT user_id, presence, status_msg, last_active_ts
            FROM presence
            WHERE user_id = ANY($1)
            ",
            &missing_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        let ttl = CacheTtl::user_presence().as_secs();
        // C-3: Batch cache populate
        let mut cache_entries: Vec<(String, PresenceSnapshot, u64)> = Vec::with_capacity(rows.len());
        for row in &rows {
            let snapshot = PresenceSnapshot {
                user_id: row.user_id.clone(),
                presence: row.presence.clone(),
                status_msg: row.status_msg.clone(),
                last_active_ts: Some(row.last_active_ts),
            };
            let key = CacheKeyBuilder::user_presence(&row.user_id);
            cache_entries.push((key, snapshot, ttl));
        }
        if let Err(e) = self.cache.set_batch(&cache_entries).await {
            tracing::warn!(target: "cache", "Failed to batch cache {} presence entries: {}", cache_entries.len(), e);
        }

        results.extend(rows.into_iter().map(|row| {
            let presence = self.effective_presence(&row.presence, Some(row.last_active_ts));
            (row.user_id, presence, row.status_msg, Some(row.last_active_ts))
        }));
        Ok(results)
    }

    /// See [`get_presence_snapshots`].
    pub async fn get_presence_snapshots(
        &self,
        user_ids: &[String],
    ) -> Result<HashMap<String, PresenceSnapshot>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(HashMap::new());
        }

        tracing::info!(count = user_ids.len(), "Batch querying presence snapshots");

        let mut map = HashMap::new();
        let mut missing_ids = Vec::new();

        let keys: Vec<String> = user_ids.iter().map(|uid| CacheKeyBuilder::user_presence(uid)).collect();
        let snapshots = match self.cache.get_batch::<PresenceSnapshot>(&keys).await {
            Ok(s) => s,
            Err(_) => vec![None; keys.len()],
        };
        for (uid, snapshot) in user_ids.iter().zip(snapshots) {
            if let Some(snapshot) = snapshot {
                map.insert(snapshot.user_id.clone(), self.effective_snapshot(snapshot));
            } else {
                missing_ids.push(uid.clone());
            }
        }

        if missing_ids.is_empty() {
            return Ok(map);
        }

        let rows = sqlx::query_as!(
            PresenceSnapshot,
            r#"
            SELECT user_id,
                   COALESCE(presence, 'offline') as "presence!",
                   status_msg,
                   last_active_ts
            FROM presence
            WHERE user_id = ANY($1)
            "#,
            &missing_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        let ttl = CacheTtl::user_presence().as_secs();
        // C-3: Batch cache populate — previously N individual cache.set() calls
        // (one per DB row), now a single set_batch that pipelines to Redis.
        let mut cache_entries: Vec<(String, PresenceSnapshot, u64)> = Vec::with_capacity(rows.len());
        for snapshot in &rows {
            let key = CacheKeyBuilder::user_presence(&snapshot.user_id);
            cache_entries.push((key, snapshot.clone(), ttl));
        }
        if let Err(e) = self.cache.set_batch(&cache_entries).await {
            tracing::warn!(target: "cache", "Failed to batch cache {} presence entries: {}", cache_entries.len(), e);
        }

        for snapshot in rows {
            map.insert(snapshot.user_id.clone(), self.effective_snapshot(snapshot));
        }

        Ok(map)
    }

    /// Presence snapshots for the **joined** members of `room_ids`, bounded by
    /// `limit` distinct users.
    ///
    /// BUS-12: the sliding-sync presence extension used to first materialise
    /// every `room_memberships` row for every room in the response and only
    /// then look presence up. A large account could therefore pull the whole
    /// member table into memory on each sync. The join, the de-duplication and
    /// the cap all happen in SQL here, so one request loads at most `limit`
    /// presence rows and never a single membership row.
    pub async fn get_presence_snapshots_for_room_members(
        &self,
        room_ids: &[String],
        limit: i64,
    ) -> Result<Vec<PresenceSnapshot>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(Vec::new());
        }

        Ok(sqlx::query_as!(
            PresenceSnapshot,
            r#"
            SELECT DISTINCT ON (m.user_id)
                   m.user_id,
                   p.presence as "presence!",
                   p.status_msg,
                   p.last_active_ts
            FROM room_memberships m
            JOIN presence p ON p.user_id = m.user_id
            WHERE m.room_id = ANY($1)
              AND m.membership = 'join'
            ORDER BY m.user_id
            LIMIT $2
            "#,
            room_ids,
            limit,
        )
        .fetch_all(&*self.pool)
        .await?
        .into_iter()
        .map(|snapshot| self.effective_snapshot(snapshot))
        .collect::<Vec<_>>())
    }
}
