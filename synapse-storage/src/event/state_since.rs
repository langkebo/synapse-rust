//! `SinceFilter`-scoped batch state readers.
//!
//! 2026-12-03（第六批）：原来这三个方法用 `format!("... {col} ...")` 把列名
//! （`origin_server_ts` / `stream_ordering`）拼进 SQL，属于 D-14 桶的"真动态"。
//! `SinceFilter` 只有两个变体，因此改成**按变体各写一条静态 SQL**：宏可以校验
//! 列类型，`{col}` 也不再出现在生产代码里。
//!
//! 从 `state.rs` 拆出单独成文件，是因为 `state.rs` 已贴着 600 行体积上限
//! （两个变体意味着 SQL 文本要写两遍）；这里同样遵守该上限。

use super::state::STATE_BATCH_MAX_ROWS;
use super::{EventStorage, SinceFilter, StateEvent};

impl EventStorage {
    /// See [`super::state::EventStorage::get_state_events_since_batch`].
    pub async fn get_state_events_since_batch(
        &self,
        room_ids: &[String],
        since: SinceFilter,
    ) -> Result<std::collections::HashMap<String, Vec<StateEvent>>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let after = since.value();

        let events: Vec<StateEvent> = match since {
            SinceFilter::OriginServerTs(_) => sqlx::query_as!(
                StateEvent,
                r#"SELECT event_id, room_id, COALESCE(sender, user_id) AS "sender!", event_type, content, state_key, COALESCE(unsigned, '{}'::jsonb) AS unsigned,
             COALESCE(is_redacted, false) AS is_redacted, COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
             depth, NULL::BIGINT AS "processed_ts: i64", not_before, status, origin, user_id, stream_ordering, prev_events, auth_events, signatures, hashes
             FROM (
                 SELECT DISTINCT ON (room_id, event_type, state_key)
                        event_id, room_id, COALESCE(sender, user_id) as sender, event_type, content, state_key, unsigned, is_redacted,
                  origin_server_ts, depth, not_before, status, origin, user_id, stream_ordering, prev_events, auth_events, signatures, hashes
                 FROM events
                 WHERE room_id = ANY($1)
                   AND state_key IS NOT NULL
                   AND origin_server_ts > $2
                 ORDER BY room_id, event_type, state_key, origin_server_ts DESC
             ) s
             ORDER BY room_id, origin_server_ts DESC
             LIMIT 50000"#,
                room_ids,
                after
            )
            .fetch_all(&*self.pool)
            .await?,
            SinceFilter::StreamOrdering(_) => sqlx::query_as!(
                StateEvent,
                r#"SELECT event_id, room_id, COALESCE(sender, user_id) AS "sender!", event_type, content, state_key, COALESCE(unsigned, '{}'::jsonb) AS unsigned,
             COALESCE(is_redacted, false) AS is_redacted, COALESCE(origin_server_ts, 0) AS "origin_server_ts!",
             depth, NULL::BIGINT AS "processed_ts: i64", not_before, status, origin, user_id, stream_ordering, prev_events, auth_events, signatures, hashes
             FROM (
                 SELECT DISTINCT ON (room_id, event_type, state_key)
                        event_id, room_id, COALESCE(sender, user_id) as sender, event_type, content, state_key, unsigned, is_redacted,
                  origin_server_ts, depth, not_before, status, origin, user_id, stream_ordering, prev_events, auth_events, signatures, hashes
                 FROM events
                 WHERE room_id = ANY($1)
                   AND state_key IS NOT NULL
                   AND stream_ordering > $2
                 ORDER BY room_id, event_type, state_key, stream_ordering DESC
             ) s
             ORDER BY room_id, stream_ordering DESC
             LIMIT 50000"#,
                room_ids,
                after
            )
            .fetch_all(&*self.pool)
            .await?,
        };

        Ok(Self::group_state_events(room_ids, events))
    }

    /// See [`super::state::EventStorage::get_state_change_timestamps_batch`].
    pub async fn get_state_change_timestamps_batch(
        &self,
        room_ids: &[String],
        since: SinceFilter,
    ) -> Result<std::collections::HashMap<String, i64>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let after = since.value();

        let rows: Vec<(String, i64)> = match since {
            SinceFilter::OriginServerTs(_) => sqlx::query!(
                r#"SELECT room_id, MAX(origin_server_ts) AS "latest_ts!"
                   FROM events
                   WHERE room_id = ANY($1) AND state_key IS NOT NULL AND origin_server_ts > $2
                   GROUP BY room_id"#,
                room_ids,
                after
            )
            .fetch_all(&*self.pool)
            .await?
            .into_iter()
            .map(|row| (row.room_id, row.latest_ts))
            .collect(),
            SinceFilter::StreamOrdering(_) => sqlx::query!(
                r#"SELECT room_id, MAX(stream_ordering) AS "latest_ts!"
                   FROM events
                   WHERE room_id = ANY($1) AND state_key IS NOT NULL AND stream_ordering > $2
                   GROUP BY room_id"#,
                room_ids,
                after
            )
            .fetch_all(&*self.pool)
            .await?
            .into_iter()
            .map(|row| (row.room_id, row.latest_ts))
            .collect(),
        };

        Ok(rows.into_iter().collect())
    }

    /// See [`super::state::EventStorage::get_membership_state_keys_since_batch`].
    pub async fn get_membership_state_keys_since_batch(
        &self,
        room_ids: &[String],
        since: SinceFilter,
    ) -> Result<std::collections::HashMap<String, std::collections::HashSet<String>>, sqlx::Error> {
        if room_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let after = since.value();

        let rows: Vec<(String, String)> = match since {
            SinceFilter::OriginServerTs(_) => sqlx::query!(
                r#"SELECT room_id, recent_membership.state_key AS "state_key!"
                   FROM (
                       SELECT DISTINCT ON (room_id, state_key) room_id, state_key
                       FROM events
                       WHERE room_id = ANY($1)
                         AND origin_server_ts > $2
                         AND event_type = 'm.room.member'
                         AND state_key IS NOT NULL
                       ORDER BY room_id, state_key, origin_server_ts DESC
                   ) recent_membership
                   LIMIT 50000"#,
                room_ids,
                after
            )
            .fetch_all(&*self.pool)
            .await?
            .into_iter()
            .map(|row| (row.room_id, row.state_key))
            .collect(),
            SinceFilter::StreamOrdering(_) => sqlx::query!(
                r#"SELECT room_id, recent_membership.state_key AS "state_key!"
                   FROM (
                       SELECT DISTINCT ON (room_id, state_key) room_id, state_key
                       FROM events
                       WHERE room_id = ANY($1)
                         AND stream_ordering > $2
                         AND event_type = 'm.room.member'
                         AND state_key IS NOT NULL
                       ORDER BY room_id, state_key, stream_ordering DESC
                   ) recent_membership
                   LIMIT 50000"#,
                room_ids,
                after
            )
            .fetch_all(&*self.pool)
            .await?
            .into_iter()
            .map(|row| (row.room_id, row.state_key))
            .collect(),
        };

        if rows.len() >= STATE_BATCH_MAX_ROWS {
            tracing::warn!(
                room_count = room_ids.len(),
                returned = rows.len(),
                cap = STATE_BATCH_MAX_ROWS,
                "get_membership_state_keys_since_batch hit the defensive row cap; sync membership keys may be truncated"
            );
        }

        let mut result: std::collections::HashMap<String, std::collections::HashSet<String>> =
            room_ids.iter().map(|room_id| (room_id.clone(), std::collections::HashSet::new())).collect();

        for (room_id, state_key) in rows {
            result.entry(room_id).or_default().insert(state_key);
        }

        Ok(result)
    }
}
