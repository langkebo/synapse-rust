use serde::{Deserialize, Serialize};
use sqlx::{Pool, Postgres};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

/// The `BeaconInfo` struct.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct BeaconInfo {
    /// The `id` field.
    pub id: i64,
    /// The `room_id` field.
    pub room_id: String,
    /// The `event_id` field.
    pub event_id: String,
    /// The `state_key` field.
    pub state_key: String,
    /// The `sender` field.
    pub sender: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `timeout` field.
    pub timeout: i64,
    /// The `is_live` field.
    pub is_live: bool,
    /// The `asset_type` field.
    pub asset_type: String,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `updated_ts` field.
    pub updated_ts: Option<i64>,
    /// The `expires_at` field.
    pub expires_at: Option<i64>,
}

/// The `CreateBeaconInfoParams` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateBeaconInfoParams {
    /// The `room_id` field.
    pub room_id: String,
    /// The `event_id` field.
    pub event_id: String,
    /// The `state_key` field.
    pub state_key: String,
    /// The `sender` field.
    pub sender: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `timeout` field.
    pub timeout: i64,
    /// The `is_live` field.
    pub is_live: bool,
    /// The `asset_type` field.
    pub asset_type: String,
    /// The `created_ts` field.
    pub created_ts: i64,
}

/// The `BeaconLocation` struct.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct BeaconLocation {
    /// The `id` field.
    pub id: i64,
    /// The `room_id` field.
    pub room_id: String,
    /// The `event_id` field.
    pub event_id: String,
    /// The `beacon_info_id` field.
    pub beacon_info_id: String,
    /// The `sender` field.
    pub sender: String,
    /// The `uri` field.
    pub uri: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `timestamp` field.
    pub timestamp: i64,
    /// The `accuracy` field.
    pub accuracy: Option<i64>,
    /// The `created_ts` field.
    pub created_ts: i64,
}

/// The `CreateBeaconLocationParams` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateBeaconLocationParams {
    /// The `room_id` field.
    pub room_id: String,
    /// The `event_id` field.
    pub event_id: String,
    /// The `beacon_info_id` field.
    pub beacon_info_id: String,
    /// The `sender` field.
    pub sender: String,
    /// The `uri` field.
    pub uri: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `timestamp` field.
    pub timestamp: i64,
    /// The `accuracy` field.
    pub accuracy: Option<i64>,
    /// The `created_ts` field.
    pub created_ts: i64,
}

/// The `BeaconInfoWithLocations` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeaconInfoWithLocations {
    /// The `beacon_info` field.
    pub beacon_info: BeaconInfo,
    /// The `locations` field.
    pub locations: Vec<BeaconLocation>,
}

/// The `BeaconStorage` struct.
pub struct BeaconStorage {
    pool: Arc<Pool<Postgres>>,
}

impl BeaconStorage {
    /// See [`new`].
    pub fn new(pool: Arc<Pool<Postgres>>) -> Self {
        Self { pool }
    }

    /// See [`create_beacon_info`].
    pub async fn create_beacon_info(&self, params: CreateBeaconInfoParams) -> Result<BeaconInfo, sqlx::Error> {
        let now = current_timestamp_millis();
        let expires_at = if params.timeout > 0 { Some(params.created_ts + params.timeout) } else { None };

        let row = sqlx::query_as!(
            BeaconInfo,
            r#"
            INSERT INTO beacon_info (
                room_id, event_id, state_key, sender, description,
                timeout, is_live, asset_type, created_ts, updated_ts, expires_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
            RETURNING id, room_id, event_id, state_key, sender, description,
                      timeout, is_live, asset_type, created_ts, updated_ts, expires_at
            "#,
            params.room_id,
            params.event_id,
            params.state_key,
            params.sender,
            params.description,
            params.timeout,
            params.is_live,
            params.asset_type,
            params.created_ts,
            now,
            expires_at,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`deactivate_beacons_by_state_key`].
    pub async fn deactivate_beacons_by_state_key(&self, room_id: &str, state_key: &str) -> Result<u64, sqlx::Error> {
        let now = current_timestamp_millis();
        let result = sqlx::query!(
            r#"
            UPDATE beacon_info
            SET is_live = false, updated_ts = $3
            WHERE room_id = $1 AND state_key = $2 AND is_live = true
            "#,
            room_id,
            state_key,
            now,
        )
        .execute(&*self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// See [`get_beacon_info`].
    pub async fn get_beacon_info(&self, room_id: &str, event_id: &str) -> Result<Option<BeaconInfo>, sqlx::Error> {
        let row = sqlx::query_as!(
            BeaconInfo,
            r#"
            SELECT id, room_id, event_id, state_key, sender, description, timeout, is_live, asset_type, created_ts, updated_ts, expires_at FROM beacon_info
            WHERE room_id = $1 AND event_id = $2
            "#,
            room_id,
            event_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_beacon_info_by_state_key`].
    pub async fn get_beacon_info_by_state_key(
        &self,
        room_id: &str,
        state_key: &str,
    ) -> Result<Vec<BeaconInfo>, sqlx::Error> {
        let rows = sqlx::query_as!(
            BeaconInfo,
            r#"
            SELECT id, room_id, event_id, state_key, sender, description, timeout, is_live, asset_type, created_ts, updated_ts, expires_at FROM beacon_info
            WHERE room_id = $1 AND state_key = $2
            ORDER BY created_ts DESC, id DESC
            "#,
            room_id,
            state_key,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`get_active_beacons`].
    pub async fn get_active_beacons(&self, room_id: &str) -> Result<Vec<BeaconInfo>, sqlx::Error> {
        let now = current_timestamp_millis();

        let rows = sqlx::query_as!(
            BeaconInfo,
            r#"
            SELECT id, room_id, event_id, state_key, sender, description, timeout, is_live, asset_type, created_ts, updated_ts, expires_at FROM beacon_info
            WHERE room_id = $1
              AND is_live = true
              AND (expires_at IS NULL OR expires_at > $2)
            ORDER BY created_ts DESC, id DESC
            "#,
            room_id,
            now,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`update_beacon_info`].
    pub async fn update_beacon_info(
        &self,
        room_id: &str,
        event_id: &str,
        is_live: bool,
        timeout: Option<i64>,
    ) -> Result<Option<BeaconInfo>, sqlx::Error> {
        let now = current_timestamp_millis();

        let expires_at = timeout.map(|t| now + t);

        let row = sqlx::query_as!(
            BeaconInfo,
            r#"
            UPDATE beacon_info
            SET is_live = $3, timeout = COALESCE($4, timeout),
                expires_at = COALESCE($5, expires_at), updated_ts = $6
            WHERE room_id = $1 AND event_id = $2
            RETURNING id, room_id, event_id, state_key, sender, description,
                      timeout, is_live, asset_type, created_ts, updated_ts, expires_at
            "#,
            room_id,
            event_id,
            is_live,
            timeout,
            expires_at,
            now,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`delete_beacon_info`].
    pub async fn delete_beacon_info(&self, room_id: &str, event_id: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            DELETE FROM beacon_info
            WHERE room_id = $1 AND event_id = $2
            "#,
            room_id,
            event_id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    /// See [`create_beacon_location`].
    pub async fn create_beacon_location(
        &self,
        params: CreateBeaconLocationParams,
    ) -> Result<BeaconLocation, sqlx::Error> {
        // STO-20: 定位写入与过期时间推进必须原子提交 —— 两条语句放进同一事务，
        // 避免定位已落库但过期时间更新失败，留下「有新定位却未续期」的中间态。
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query_as!(
            BeaconLocation,
            r#"
            INSERT INTO beacon_locations (
                room_id, event_id, beacon_info_id, sender, uri,
                description, timestamp, accuracy, created_ts
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            RETURNING id, room_id, event_id, beacon_info_id, sender, uri,
                      description, timestamp, accuracy, created_ts
            "#,
            params.room_id,
            params.event_id,
            params.beacon_info_id,
            params.sender,
            params.uri,
            params.description,
            params.timestamp,
            params.accuracy,
            params.created_ts,
        )
        .fetch_one(&mut *tx)
        .await?;

        if params.timestamp > 0 {
            self.update_beacon_expiry(&mut tx, &params.beacon_info_id, params.timestamp).await?;
        }

        tx.commit().await?;
        Ok(row)
    }

    /// STO-20: 原先「先 SELECT 出 `timeout`，再按 `location_ts + timeout` UPDATE」
    /// 是 check-then-update —— 两个并发定位上报会各自算出过期时间，后写的覆盖先写的
    /// （可能把 `expires_at` 往回退）。改为**单条 UPDATE**，`expires_at` 在 SQL 内用
    /// `GREATEST` 取「当前值」与「本次应得值」的较大者，只前进不后退；`timeout = 0`
    /// （无超时的常驻 beacon）保持不更新。
    async fn update_beacon_expiry(
        &self,
        conn: &mut sqlx::PgConnection,
        beacon_info_id: &str,
        location_ts: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            UPDATE beacon_info
            SET expires_at = GREATEST(COALESCE(expires_at, 0), $2 + timeout),
                updated_ts = $3
            WHERE event_id = $1 AND timeout > 0
            "#,
            beacon_info_id,
            location_ts,
            current_timestamp_millis(),
        )
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// STO-22: 带房间约束（原先 `room_id` 从未参与查询）。
    pub async fn get_beacon_locations_in_room(
        &self,
        beacon_info_id: &str,
        room_id: Option<&str>,
        limit: Option<i64>,
    ) -> Result<Vec<BeaconLocation>, sqlx::Error> {
        sqlx::query_as!(
            BeaconLocation,
            r#"SELECT id, room_id, event_id, beacon_info_id, sender, uri, description, timestamp, accuracy, created_ts FROM beacon_locations
               WHERE beacon_info_id = $1 AND ($2::TEXT IS NULL OR room_id = $2) ORDER BY timestamp DESC LIMIT $3"#,
            beacon_info_id, room_id, limit.unwrap_or(100).clamp(1, 1000)
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// Batch variant of [`get_beacon_locations`] that fetches locations for
    /// multiple beacon info ids in a single query, respecting the same
    /// per-beacon limit via a window function.
    pub async fn get_beacon_locations_batch(
        &self,
        beacon_info_ids: &[String],
        limit: Option<i64>,
    ) -> Result<std::collections::HashMap<String, Vec<BeaconLocation>>, sqlx::Error> {
        if beacon_info_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let limit = limit.unwrap_or(100);

        let rows = sqlx::query_as!(
            BeaconLocation,
            r#"
            SELECT id, room_id, event_id, beacon_info_id, sender, uri, description, timestamp, accuracy, created_ts
            FROM (
                SELECT id, room_id, event_id, beacon_info_id, sender, uri, description, timestamp, accuracy, created_ts,
                       ROW_NUMBER() OVER (PARTITION BY beacon_info_id ORDER BY timestamp DESC) AS rn
                FROM beacon_locations
                WHERE beacon_info_id = ANY($1)
            ) t
            WHERE rn <= $2
            "#,
            beacon_info_ids,
            limit,
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut result: std::collections::HashMap<String, Vec<BeaconLocation>> =
            beacon_info_ids.iter().map(|id| (id.clone(), Vec::new())).collect();

        for location in rows {
            if let Some(locations) = result.get_mut(&location.beacon_info_id) {
                locations.push(location);
            }
        }

        Ok(result)
    }

    /// See [`get_latest_location`].
    pub async fn get_latest_location(&self, beacon_info_id: &str) -> Result<Option<BeaconLocation>, sqlx::Error> {
        let row = sqlx::query_as!(
            BeaconLocation,
            r#"
            SELECT id, room_id, event_id, beacon_info_id, sender, uri, description, timestamp, accuracy, created_ts FROM beacon_locations
            WHERE beacon_info_id = $1
            ORDER BY timestamp DESC
            LIMIT 1
            "#,
            beacon_info_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`count_locations_in_room_since`].
    pub async fn count_locations_in_room_since(&self, room_id: &str, since_ts: i64) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) AS "count!"
            FROM beacon_locations
            WHERE room_id = $1 AND created_ts >= $2
            "#,
            room_id,
            since_ts,
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`count_locations_in_room_by_sender_since`].
    pub async fn count_locations_in_room_by_sender_since(
        &self,
        room_id: &str,
        sender: &str,
        since_ts: i64,
    ) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) AS "count!"
            FROM beacon_locations
            WHERE room_id = $1 AND sender = $2 AND created_ts >= $3
            "#,
            room_id,
            sender,
            since_ts,
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`get_joined_member_count`].
    pub async fn get_joined_member_count(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        crate::membership::count_joined_room_members(&self.pool, room_id).await
    }

    /// See [`get_beacon_with_locations`].
    pub async fn get_beacon_with_locations(
        &self,
        room_id: &str,
        event_id: &str,
    ) -> Result<Option<BeaconInfoWithLocations>, sqlx::Error> {
        let beacon_info = self.get_beacon_info(room_id, event_id).await?;

        if let Some(info) = beacon_info {
            let locations = self.get_beacon_locations_in_room(&info.event_id, None, None).await?;
            Ok(Some(BeaconInfoWithLocations { beacon_info: info, locations }))
        } else {
            Ok(None)
        }
    }

    /// See [`get_room_beacons`].
    pub async fn get_room_beacons(
        &self,
        room_id: &str,
        include_expired: bool,
    ) -> Result<Vec<BeaconInfoWithLocations>, sqlx::Error> {
        let now = current_timestamp_millis();

        let beacon_infos = if include_expired {
            sqlx::query_as!(
                BeaconInfo,
                r#"
                SELECT id, room_id, event_id, state_key, sender, description, timeout, is_live, asset_type, created_ts, updated_ts, expires_at FROM beacon_info
                WHERE room_id = $1
                ORDER BY created_ts DESC, id DESC
                "#,
                room_id,
            )
            .fetch_all(&*self.pool)
            .await?
        } else {
            sqlx::query_as!(
                BeaconInfo,
                r#"
                SELECT id, room_id, event_id, state_key, sender, description, timeout, is_live, asset_type, created_ts, updated_ts, expires_at FROM beacon_info
                WHERE room_id = $1
                  AND (expires_at IS NULL OR expires_at > $2)
                ORDER BY created_ts DESC, id DESC
                "#,
                room_id,
                now,
            )
            .fetch_all(&*self.pool)
            .await?
        };

        let beacon_info_ids: Vec<String> = beacon_infos.iter().map(|info| info.event_id.clone()).collect();
        let locations_map = self.get_beacon_locations_batch(&beacon_info_ids, None).await?;

        let result = beacon_infos
            .into_iter()
            .map(|info| {
                let locations = locations_map.get(&info.event_id).cloned().unwrap_or_default();
                BeaconInfoWithLocations { beacon_info: info, locations }
            })
            .collect();

        Ok(result)
    }
}

mod cleanup;

#[cfg(test)]
mod fk_tests;

#[cfg(test)]
mod db_tests_info;
#[cfg(test)]
mod db_tests_locations;
#[cfg(test)]
mod db_tests_support;
#[cfg(test)]
mod tests;
