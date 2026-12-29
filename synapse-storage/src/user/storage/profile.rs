//! 用户资料、密码与账号状态更新及批量读取。
//!
//! 从 `user/storage.rs` 按域拆出（RD-10）。

use super::*;

impl UserStorage {
    /// See [`update_password`].
    pub async fn update_password(&self, user_id: &str, password_hash: &str) -> Result<(), sqlx::Error> {
        tracing::info!(user_id = %user_id, "Updating user password");
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"UPDATE users SET password_hash = $1, password_changed_ts = $2 WHERE user_id = $3"#,
            password_hash,
            now,
            user_id
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// See [`update_displayname`].
    /// B-4204: Updates `updated_ts` to enable profile_update EDU push via sliding sync.
    pub async fn update_displayname(&self, user_id: &str, displayname: Option<&str>) -> Result<(), sqlx::Error> {
        tracing::info!(user_id = %user_id, "Updating user displayname");
        let now = synapse_common::current_timestamp_millis();
        sqlx::query!(
            r#"UPDATE users SET displayname = $1, updated_ts = $2 WHERE user_id = $3"#,
            displayname,
            now,
            user_id
        )
        .execute(&*self.pool)
        .await?;

        self.cache.delete(&format!("user:profile:{user_id}")).await;
        match self.get_user_profile(user_id).await {
            Ok(Some(profile)) => {
                let key = format!("user:profile:{user_id}");
                if let Err(e) = self.cache.set(&key, &profile, USER_PROFILE_CACHE_TTL).await {
                    ::tracing::warn!(target: "cache", user_id = %user_id, cache_key = %key, error = %e, "Failed to cache updated user displayname profile");
                }
            }
            Ok(None) => {}
            Err(e) => {
                ::tracing::warn!(target: "cache", user_id = %user_id, error = %e, "Failed to reload profile after displayname update; cached profile may be stale");
            }
        }

        Ok(())
    }

    /// See [`update_avatar_url`].
    /// B-4204: Updates `updated_ts` to enable profile_update EDU push via sliding sync.
    pub async fn update_avatar_url(&self, user_id: &str, avatar_url: Option<&str>) -> Result<(), sqlx::Error> {
        let now = synapse_common::current_timestamp_millis();
        sqlx::query!(
            r#"UPDATE users SET avatar_url = $1, updated_ts = $2 WHERE user_id = $3"#,
            avatar_url,
            now,
            user_id
        )
        .execute(&*self.pool)
        .await?;

        self.cache.delete(&format!("user:profile:{user_id}")).await;
        match self.get_user_profile(user_id).await {
            Ok(Some(profile)) => {
                let key = format!("user:profile:{user_id}");
                if let Err(e) = self.cache.set(&key, &profile, USER_PROFILE_CACHE_TTL).await {
                    ::tracing::warn!(target: "cache", user_id = %user_id, cache_key = %key, error = %e, "Failed to cache updated user avatar profile");
                }
            }
            Ok(None) => {}
            Err(e) => {
                ::tracing::warn!(target: "cache", user_id = %user_id, error = %e, "Failed to reload profile after avatar update; cached profile may be stale");
            }
        }

        Ok(())
    }

    /// MSC4262: Persist a profile update received from a remote homeserver.
    ///
    /// This is an `UPDATE`-only operation: it only refreshes `displayname` and
    /// `avatar_url` for users that already exist in the local `users` table.
    ///
    /// We deliberately do **not** `INSERT` a placeholder row for remote users
    /// that are unknown locally, because:
    /// 1. The `users.username` column has a global `UNIQUE` constraint — two
    ///    remote users from different homeservers could collide on the same
    ///    localpart (e.g. `@alice:a.example` vs `@alice:b.example`).
    /// 2. MSC4262 semantics are "invalidate/refresh cached profile data", not
    ///    "materialize unknown remote accounts". If we have never seen the
    ///    user there is nothing to cache or refresh.
    ///
    /// Returns `true` if a local row was updated, `false` if the user does not
    /// exist locally (in which case the cache is simply invalidated).
    pub async fn apply_profile_update_from_federation(
        &self,
        user_id: &str,
        displayname: Option<&str>,
        avatar_url: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        let now = synapse_common::current_timestamp_millis();
        let result = sqlx::query!(
            r#"
            UPDATE users
               SET displayname = COALESCE($1, displayname),
                   avatar_url = COALESCE($2, avatar_url),
                   updated_ts = $3
             WHERE user_id = $4
            "#,
            displayname,
            avatar_url,
            now,
            user_id
        )
        .execute(&*self.pool)
        .await?;

        if result.rows_affected() == 0 {
            return Ok(false);
        }

        // Refresh the profile cache so subsequent lookups return the new value.
        self.cache.delete(&format!("user:profile:{user_id}")).await;
        match self.get_user_profile(user_id).await {
            Ok(Some(profile)) => {
                let key = format!("user:profile:{user_id}");
                if let Err(e) = self.cache.set(&key, &profile, USER_PROFILE_CACHE_TTL).await {
                    ::tracing::warn!(target: "cache", user_id = %user_id, cache_key = %key, error = %e, "Failed to cache upserted profile");
                }
            }
            Ok(None) => {}
            Err(e) => {
                ::tracing::warn!(target: "cache", user_id = %user_id, error = %e, "Failed to reload profile after profile upsert; cached profile may be stale");
            }
        }

        tracing::info!(user_id = %user_id, "Applied profile update from federation");
        Ok(true)
    }

    /// See [`set_deactivation_status`].
    pub async fn set_deactivation_status(&self, user_id: &str, is_deactivated: bool) -> Result<bool, sqlx::Error> {
        tracing::info!(user_id = %user_id, is_deactivated, "Updating user deactivation status");
        let result =
            sqlx::query!(r#"UPDATE users SET is_deactivated = $1 WHERE user_id = $2"#, is_deactivated, user_id)
                .execute(&*self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    /// B-1.2: Batch counterpart of [`set_deactivation_status`].
    ///
    /// Replaces the N-round-trip loop in `batch_deactivate_users` with a single
    /// `UPDATE ... WHERE user_id = ANY($1) RETURNING user_id` so that admin
    /// deactivation of N users is always O(1) DB round-trips regardless of batch size.
    ///
    /// Returns the set of `user_id`s that were actually updated (existed in the DB).
    /// The service layer derives "failed" as "input minus returned".
    pub async fn set_deactivation_status_batch(
        &self,
        user_ids: &[String],
        is_deactivated: bool,
    ) -> Result<HashSet<String>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(HashSet::new());
        }
        tracing::info!(count = user_ids.len(), is_deactivated, "Batch updating user deactivation status");
        let rows = sqlx::query_scalar!(
            r#"UPDATE users SET is_deactivated = $1 WHERE user_id = ANY($2) RETURNING user_id"#,
            is_deactivated,
            user_ids
        )
        .fetch_all(&*self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// See [`deactivate_user`].
    pub async fn deactivate_user(&self, user_id: &str) -> Result<(), sqlx::Error> {
        let _ = self.set_deactivation_status(user_id, true).await?;
        Ok(())
    }

    /// See [`set_admin_status`].
    pub async fn set_admin_status(&self, user_id: &str, is_admin: bool) -> Result<(), sqlx::Error> {
        sqlx::query!(r#"UPDATE users SET is_admin = $1 WHERE user_id = $2"#, is_admin, user_id)
            .execute(&*self.pool)
            .await?;
        Ok(())
    }

    /// See [`set_shadow_ban`].
    pub async fn set_shadow_ban(&self, user_id: &str, is_shadow_banned: bool) -> Result<bool, sqlx::Error> {
        let result =
            sqlx::query!(r#"UPDATE users SET is_shadow_banned = $1 WHERE user_id = $2"#, is_shadow_banned, user_id)
                .execute(&*self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    /// See [`get_user_profile`].
    pub async fn get_user_profile(&self, user_id: &str) -> Result<Option<UserProfile>, sqlx::Error> {
        tracing::debug!(user_id = %user_id, "Querying user profile");
        let key = format!("user:profile:{user_id}");

        if let Ok(Some(profile)) = self.cache.get::<UserProfile>(&key).await {
            return Ok(Some(profile));
        }

        let result = sqlx::query_as!(
            UserProfile,
            r#"
            SELECT user_id, username, COALESCE(displayname, username) as displayname, avatar_url, created_ts, updated_ts
            FROM users
            WHERE user_id = $1 AND COALESCE(is_deactivated, FALSE) = FALSE
            "#,
            user_id
        )
        .fetch_optional(&*self.pool)
        .await?;

        if let Some(profile) = &result {
            if let Err(e) = self.cache.set(&key, profile, USER_PROFILE_CACHE_TTL).await {
                ::tracing::warn!(target: "cache", user_id = %user_id, cache_key = %key, error = %e, "Failed to cache user profile");
            }
        }

        Ok(result)
    }

    /// See [`get_user_profiles_batch`].
    pub async fn get_user_profiles_batch(&self, user_ids: &[String]) -> Result<Vec<UserProfile>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(vec![]);
        }

        let mut cached_profiles = Vec::new();
        let mut missing_ids = Vec::new();

        for uid in user_ids {
            let key = format!("user:profile:{uid}");
            if let Ok(Some(profile)) = self.cache.get::<UserProfile>(&key).await {
                cached_profiles.push(profile);
            } else {
                missing_ids.push(uid.clone());
            }
        }

        if missing_ids.is_empty() {
            return Ok(cached_profiles);
        }

        let fetched = sqlx::query_as!(
            UserProfile,
            r#"
            SELECT user_id, username, COALESCE(displayname, username) as displayname, avatar_url, created_ts, updated_ts
            FROM users
            WHERE user_id = ANY($1) AND COALESCE(is_deactivated, FALSE) = FALSE
            "#,
            &missing_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        for profile in &fetched {
            let key = format!("user:profile:{}", profile.user_id);
            if let Err(e) = self.cache.set(&key, profile, USER_PROFILE_BATCH_CACHE_TTL).await {
                ::tracing::warn!(target: "cache", user_id = %profile.user_id, cache_key = %key, error = %e, "Failed to cache batch user profile");
            }
        }

        let mut all_profiles = cached_profiles;
        all_profiles.extend(fetched);
        Ok(all_profiles)
    }

    /// See [`get_user_profiles_map`].
    pub async fn get_user_profiles_map(
        &self,
        user_ids: &[String],
    ) -> Result<std::collections::HashMap<String, UserProfile>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let profiles = self.get_user_profiles_batch(user_ids).await?;

        Ok(profiles.into_iter().map(|p| (p.user_id.clone(), p)).collect())
    }

    /// B-4204: Get user profiles that have been updated since the given timestamp.
    pub async fn get_user_profiles_updated_since(
        &self,
        user_ids: &[String],
        since_ts: i64,
    ) -> Result<std::collections::HashMap<String, UserProfile>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let profiles = sqlx::query_as!(
            UserProfile,
            r#"
            SELECT user_id, username, COALESCE(displayname, username) as displayname, avatar_url, created_ts, updated_ts
            FROM users
            WHERE user_id = ANY($1)
              AND COALESCE(is_deactivated, FALSE) = FALSE
              AND updated_ts > $2
            "#,
            user_ids,
            since_ts
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(profiles.into_iter().map(|p| (p.user_id.clone(), p)).collect())
    }

    /// See [`get_users_batch`].
    pub async fn get_users_batch(&self, user_ids: &[String]) -> Result<Vec<User>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(vec![]);
        }

        sqlx::query_as!(
            User,
            r#"
            SELECT user_id, username, password_hash, displayname, avatar_url,
                   is_admin AS "is_admin!", is_deactivated AS "is_deactivated!",
                   is_guest AS "is_guest!", is_shadow_banned AS "is_shadow_banned!",
                   created_ts, updated_ts, generation, consent_version,
                   appservice_id, user_type, invalid_update_at, migration_state,
                   email, phone, password_changed_ts,
                   failed_login_attempts AS "failed_login_attempts!",
                   locked_until
            FROM users
            WHERE user_id = ANY($1)
            "#,
            user_ids
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_users_map`].
    pub async fn get_users_map(
        &self,
        user_ids: &[String],
    ) -> Result<std::collections::HashMap<String, User>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let users = self.get_users_batch(user_ids).await?;

        Ok(users.into_iter().map(|u| (u.user_id.clone(), u)).collect())
    }
}
