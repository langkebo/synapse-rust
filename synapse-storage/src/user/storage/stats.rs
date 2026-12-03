//! 用户计数、活跃度与存在性统计。
//!
//! 从 `user/storage.rs` 按域拆出（RD-10）。

use super::*;

impl UserStorage {
    /// See [`get_user_count`].
    pub async fn get_user_count(&self) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar!(r#"SELECT COALESCE(COUNT(*), 0) as "count!" FROM users"#).fetch_one(&*self.pool).await
    }

    /// B-6: Count users optionally filtered by a `username` substring match.
    ///
    /// When `name_filter` is `None` this is identical to [`Self::get_user_count`].
    /// When `name_filter` is `Some(pat)` the SQL is:
    ///
    /// ```sql
    /// SELECT COUNT(*) FROM users WHERE username LIKE '%' || $1 || '%'
    /// ```
    ///
    /// Note: this pattern can NOT use a B-tree index efficiently because it
    /// starts with a wildcard.  This is acceptable for an admin endpoint that
    /// is called infrequently.  A future optimisation is to add a `pg_trgm`
    /// GIN index for fuzzy username searches.
    pub async fn count_users_matching(&self, name_filter: Option<&str>) -> Result<i64, sqlx::Error> {
        if let Some(pat) = name_filter {
            sqlx::query_scalar!(
                r#"
                SELECT COALESCE(COUNT(*), 0) as "count!"
                FROM users
                WHERE username LIKE '%' || $1 || '%'
                "#,
                pat
            )
            .fetch_one(&*self.pool)
            .await
        } else {
            self.get_user_count().await
        }
    }

    /// Count users that are NOT deactivated.
    /// Mirrors Synapse's `non_deactivated_user_count` admin statistic.
    pub async fn count_non_deactivated_users(&self) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar!(
            r#"
            SELECT COALESCE(COUNT(*), 0) as "count!" FROM users WHERE COALESCE(is_deactivated, FALSE) = FALSE
            "#
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// Count non-deactivated users grouped by `appservice_id`.
    ///
    /// Users with `appservice_id IS NULL` are grouped under the empty
    /// string key `""`. Only groups with at least one non-deactivated
    /// user are returned (SQL GROUP BY naturally omits empty groups).
    pub async fn count_non_deactivated_users_by_app_service(&self) -> Result<HashMap<String, i64>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT COALESCE(appservice_id, '') AS "appservice_id!", COUNT(*) AS "count!"
            FROM users
            WHERE COALESCE(is_deactivated, FALSE) = FALSE
            GROUP BY appservice_id
            "#
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut map = HashMap::with_capacity(rows.len());
        for row in rows {
            map.insert(row.appservice_id, row.count);
        }
        Ok(map)
    }

    /// Count daily active users (users with a device seen in the last 24h).
    pub async fn get_daily_active_users(&self) -> Result<i64, sqlx::Error> {
        let cutoff = current_timestamp_millis() - 24 * 60 * 60 * 1000;
        sqlx::query_scalar!(
            r#"
            SELECT COUNT(DISTINCT user_id) as "count!" FROM devices
            WHERE last_seen_ts IS NOT NULL AND last_seen_ts >= $1
            "#,
            cutoff
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// Count monthly active users (users with a device seen in the last 30d).
    pub async fn get_monthly_active_users(&self) -> Result<i64, sqlx::Error> {
        let cutoff = current_timestamp_millis() - 30 * 24 * 60 * 60 * 1000;
        sqlx::query_scalar!(
            r#"
            SELECT COUNT(DISTINCT user_id) as "count!" FROM devices
            WHERE last_seen_ts IS NOT NULL AND last_seen_ts >= $1
            "#,
            cutoff
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// Count R30 users: users active today who were also active 30 days ago.
    /// This is a simplified retention metric matching Synapse's r30_users.
    pub async fn get_r30_users(&self) -> Result<i64, sqlx::Error> {
        let now = current_timestamp_millis();
        let thirty_days_ago = now - 30 * 24 * 60 * 60 * 1000;
        let thirty_one_days_ago = now - 31 * 24 * 60 * 60 * 1000;
        sqlx::query_scalar!(
            r#"
            SELECT COUNT(DISTINCT user_id) as "count!" FROM devices
            WHERE last_seen_ts IS NOT NULL
              AND last_seen_ts >= $1
              AND user_id IN (
                  SELECT DISTINCT user_id FROM devices
                  WHERE last_seen_ts IS NOT NULL
                    AND last_seen_ts >= $2 AND last_seen_ts < $1
              )
            "#,
            thirty_days_ago,
            thirty_one_days_ago
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`get_user_stats_summary`].
    pub async fn get_user_stats_summary(&self) -> Result<UserStatsSummary, sqlx::Error> {
        sqlx::query_as!(
            UserStatsSummary,
            r#"
            SELECT
                COUNT(*) AS "total_users!",
                COUNT(*) FILTER (WHERE COALESCE(is_deactivated, FALSE) = FALSE) AS "active_users!",
                COUNT(*) FILTER (WHERE COALESCE(is_admin, FALSE) = TRUE) AS "admin_users!",
                COUNT(*) FILTER (WHERE COALESCE(is_deactivated, FALSE) = TRUE) AS "deactivated_users!",
                COUNT(*) FILTER (WHERE COALESCE(is_guest, FALSE) = TRUE) AS "guest_users!"
            FROM users
            "#
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`count_sent_messages`].
    pub async fn count_sent_messages(&self, user_id: &str) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) as "count!"
            FROM events
            WHERE sender = $1 AND event_type = 'm.room.message' AND is_redacted = false
              AND soft_failed = FALSE
            "#,
            user_id
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`user_exists`].
    ///
    /// Row-existence predicate — **true for deactivated accounts too**.
    ///
    /// ⚠️ **Upstream 1.161 (#20172)**: "this now **succeeds for existing (e.g. deactivated) users**
    /// and returns a 404 error if the user does not exist"
    /// ⇒ no `is_deactivated` filter here, so callers that need "an account that
    /// can act" must use [`Self::active_user_exists`] instead.
    pub async fn user_exists(&self, user_id: &str) -> Result<bool, sqlx::Error> {
        let exists = sqlx::query_scalar!(r#"SELECT 1 FROM users WHERE user_id = $1 LIMIT 1"#, user_id)
            .fetch_optional(&*self.pool)
            .await?;
        Ok(exists.is_some())
    }

    /// See [`active_user_exists`].
    ///
    /// `true` only when the row exists **and** the account is not deactivated.
    /// `is_deactivated` is nullable with a `FALSE` default, so the predicate
    /// uses `COALESCE(…, FALSE)` (same shape as [`Self::filter_existing_users`]).
    pub async fn active_user_exists(&self, user_id: &str) -> Result<bool, sqlx::Error> {
        let exists = sqlx::query_scalar!(
            r#"SELECT 1 FROM users WHERE user_id = $1 AND COALESCE(is_deactivated, FALSE) = FALSE LIMIT 1"#,
            user_id
        )
        .fetch_optional(&*self.pool)
        .await?;
        Ok(exists.is_some())
    }

    /// See [`filter_existing_users`].
    pub async fn filter_existing_users(&self, user_ids: &[String]) -> Result<Vec<String>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query_scalar!(
            r#"SELECT user_id FROM users WHERE user_id = ANY($1) AND COALESCE(is_deactivated, FALSE) = FALSE"#,
            user_ids
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(rows)
    }
}
