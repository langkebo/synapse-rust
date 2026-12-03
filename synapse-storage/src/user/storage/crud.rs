//! 用户的创建、读取与分页查询。
//!
//! 从 `user/storage.rs` 按域拆出（RD-10）。

use super::*;

impl UserStorage {
    /// Creates a new user in the database.
    pub async fn create_user(
        &self,
        user_id: &str,
        username: &str,
        password_hash: Option<&str>,
        is_admin: bool,
    ) -> Result<User, sqlx::Error> {
        tracing::info!(user_id = %user_id, username = %username, is_admin = is_admin, "Creating user");
        let now = current_timestamp_millis();
        let generation = now;
        sqlx::query_as!(
            User,
            r#"
            INSERT INTO users (user_id, username, password_hash, is_admin, created_ts, generation)
            VALUES ($1, $2, $3, $4, $5, $6)
            RETURNING user_id, username, password_hash, is_admin AS "is_admin!",
                      is_guest AS "is_guest!", is_shadow_banned AS "is_shadow_banned!",
                      is_deactivated AS "is_deactivated!",
                      created_ts, updated_ts, displayname, avatar_url, email, phone, generation, consent_version,
                      appservice_id, user_type, invalid_update_at, migration_state, password_changed_ts,
                      failed_login_attempts AS "failed_login_attempts!",
                      locked_until
            "#,
            user_id,
            username,
            password_hash,
            is_admin,
            now,
            generation
        )
        .fetch_one(&*self.pool)
        .await
    }

    /// See [`UserStore::ensure_remote_user`].
    pub async fn ensure_remote_user(&self, user_id: &str) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        // Remote users never log in locally, so `username` only needs to be
        // unique, not a valid localpart. Derive from the localpart; fall back to
        // the full user_id when there is no localpart to extract.
        let username =
            user_id.strip_prefix('@').and_then(|u| u.split(':').next()).filter(|s| !s.is_empty()).unwrap_or(user_id);
        // R1：这里是**字面量动态调用**（`sqlx::query("…")`）—— 静态化战役的 literal 棘轮会把它算作
        // 新增的生产区字面量站点（2026-09-30 实测：literal 36 → 37、dynamic_production 103 → 104）。
        // 改成编译期宏后，列名/类型/可空性都由真库 catalog 校验。
        sqlx::query!(
            r#"INSERT INTO users (user_id, username, created_ts)
               VALUES ($1, $2, $3)
               ON CONFLICT (user_id) DO NOTHING"#,
            user_id,
            username,
            now,
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }

    /// Creates a new user in the database within a transaction.
    pub async fn create_user_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
        username: &str,
        password_hash: Option<&str>,
        is_admin: bool,
    ) -> Result<User, sqlx::Error> {
        tracing::info!(user_id = %user_id, username = %username, is_admin = is_admin, "Creating user in transaction");
        let now = current_timestamp_millis();
        let generation = now;
        sqlx::query_as!(
            User,
            r#"
            INSERT INTO users (user_id, username, password_hash, is_admin, created_ts, generation)
            VALUES ($1, $2, $3, $4, $5, $6)
            RETURNING user_id, username, password_hash, is_admin AS "is_admin!",
                      is_guest AS "is_guest!", is_shadow_banned AS "is_shadow_banned!",
                      is_deactivated AS "is_deactivated!",
                      created_ts, updated_ts, displayname, avatar_url, email, phone, generation, consent_version,
                      appservice_id, user_type, invalid_update_at, migration_state, password_changed_ts,
                      failed_login_attempts AS "failed_login_attempts!",
                      locked_until
            "#,
            user_id,
            username,
            password_hash,
            is_admin,
            now,
            generation
        )
        .fetch_one(&mut **tx)
        .await
    }

    /// 原子地写入一次注册的全部数据（PERF-02）。
    ///
    /// 为什么需要它：注册原本是 user → displayname → device → access_token →
    /// refresh_token 五次独立提交，任一步失败都会留下"用户已存在但拿不到会话"的
    /// 半成品账号。这里在**同一个事务**里完成全部写入，失败整体回滚。
    pub async fn create_registration(&self, registration: NewRegistration) -> Result<User, sqlx::Error> {
        let mut tx = self.pool.begin().await?;

        let user = self
            .create_user_tx(
                &mut tx,
                &registration.user_id,
                &registration.username,
                registration.password_hash.as_deref(),
                registration.is_admin,
            )
            .await?;

        let user = match registration.displayname.as_deref() {
            Some(name) => {
                Self::update_displayname_tx(&mut tx, &user.user_id, Some(name)).await?;
                User { displayname: Some(name.to_string()), ..user }
            }
            None => user,
        };

        crate::device::DeviceStorage::new(&self.pool)
            .create_device_tx(
                &mut tx,
                &registration.device_id,
                &user.user_id,
                registration.device_display_name.as_deref(),
            )
            .await?;

        crate::token::AccessTokenStorage::new(&self.pool)
            .create_token_tx(
                &mut tx,
                &registration.access_token,
                &user.user_id,
                Some(&registration.device_id),
                registration.access_token_expires_at,
            )
            .await?;

        let refresh_request = crate::refresh_token::CreateRefreshTokenRequest {
            token_hash: registration.refresh_token_hash,
            user_id: user.user_id.clone(),
            device_id: Some(registration.device_id),
            access_token_id: Some(registration.access_token),
            scope: None,
            expires_at: registration.refresh_token_expires_at,
            client_info: None,
            ip_address: None,
            user_agent: None,
        };
        crate::refresh_token::RefreshTokenStorage::new(&self.pool).create_token_tx(&mut tx, refresh_request).await?;

        tx.commit().await?;
        Ok(user)
    }

    /// [`update_displayname`] 的事务版本：只写数据库，**不刷新缓存**。
    ///
    /// 缓存必须在事务提交后再写，否则回滚会留下脏缓存；当前唯一调用方是注册路径，
    /// 它创建的是全新用户，提交前其 profile 不会被任何读路径缓存。
    pub async fn update_displayname_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
        displayname: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"UPDATE users SET displayname = $1, updated_ts = $2 WHERE user_id = $3"#,
            displayname,
            now,
            user_id
        )
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// See [`get_user_by_id`].
    pub async fn get_user_by_id(&self, user_id: &str) -> Result<Option<User>, sqlx::Error> {
        tracing::debug!(user_id = %user_id, "Querying user by id");
        sqlx::query_as!(
            User,
            r#"
            SELECT user_id, username, password_hash, is_admin AS "is_admin!",
                   is_guest AS "is_guest!", is_shadow_banned AS "is_shadow_banned!",
                   is_deactivated AS "is_deactivated!",
                   created_ts, updated_ts, displayname, avatar_url, email, phone, generation, consent_version,
                   appservice_id, user_type, invalid_update_at, migration_state, password_changed_ts,
                   failed_login_attempts AS "failed_login_attempts!",
                   locked_until
            FROM users
            WHERE user_id = $1
            "#,
            user_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_user_by_username`].
    pub async fn get_user_by_username(&self, username: &str) -> Result<Option<User>, sqlx::Error> {
        sqlx::query_as!(
            User,
            r#"
            SELECT user_id, username, password_hash, is_admin AS "is_admin!",
                   is_guest AS "is_guest!", is_shadow_banned AS "is_shadow_banned!",
                   is_deactivated AS "is_deactivated!",
                   created_ts, updated_ts, displayname, avatar_url, email, phone, generation, consent_version,
                   appservice_id, user_type, invalid_update_at, migration_state, password_changed_ts,
                   failed_login_attempts AS "failed_login_attempts!",
                   locked_until
            FROM users
            WHERE username = $1
            "#,
            username
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_user_by_email`].
    pub async fn get_user_by_email(&self, email: &str) -> Result<Option<User>, sqlx::Error> {
        sqlx::query_as!(
            User,
            r#"
            SELECT user_id, username, password_hash, is_admin AS "is_admin!",
                   is_guest AS "is_guest!", is_shadow_banned AS "is_shadow_banned!",
                   is_deactivated AS "is_deactivated!",
                   created_ts, updated_ts, displayname, avatar_url, email, phone, generation, consent_version,
                   appservice_id, user_type, invalid_update_at, migration_state, password_changed_ts,
                   failed_login_attempts AS "failed_login_attempts!",
                   locked_until
            FROM users
            WHERE email = $1 AND COALESCE(is_deactivated, FALSE) = FALSE
            "#,
            email
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_user_by_identifier`].
    pub async fn get_user_by_identifier(&self, identifier: &str) -> Result<Option<User>, sqlx::Error> {
        if identifier.starts_with('@') && identifier.contains(':') {
            self.get_user_by_id(identifier).await
        } else {
            self.get_user_by_username(identifier).await
        }
    }

    /// See [`get_all_users`].
    pub async fn get_all_users(&self, limit: i64) -> Result<Vec<User>, sqlx::Error> {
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
            ORDER BY created_ts DESC, user_id DESC
            LIMIT $1
            "#,
            limit
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_users_paginated`].
    pub async fn get_users_paginated(
        &self,
        limit: i64,
        since_ts: Option<i64>,
        since_user_id: Option<&str>,
    ) -> Result<Vec<User>, sqlx::Error> {
        if let (Some(ts), Some(user_id)) = (since_ts, since_user_id) {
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
                WHERE (created_ts < $2 OR (created_ts = $2 AND user_id < $3))
                ORDER BY created_ts DESC, user_id DESC
                LIMIT $1
                "#,
                limit,
                ts,
                user_id
            )
            .fetch_all(&*self.pool)
            .await
        } else {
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
                ORDER BY created_ts DESC, user_id DESC
                LIMIT $1
                "#,
                limit
            )
            .fetch_all(&*self.pool)
            .await
        }
    }

    /// See [`list_users`].
    pub async fn list_users(
        &self,
        limit: i64,
        from_ts: Option<i64>,
        from_user_id: Option<&str>,
        name_filter: Option<&str>,
    ) -> Result<Vec<User>, sqlx::Error> {
        let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            r"
            SELECT user_id, username, password_hash, is_admin, is_guest, is_shadow_banned, is_deactivated,
                   created_ts, updated_ts, displayname, avatar_url, email, phone, generation, consent_version,
                   appservice_id, user_type, invalid_update_at, migration_state, password_changed_ts,
                   failed_login_attempts, locked_until
            FROM users WHERE 1=1
            ",
        );

        if let Some(name) = name_filter {
            query.push(" AND username LIKE ");
            query.push_bind(format!("%{}%", name));
        }

        if let (Some(ts), Some(user_id)) = (from_ts, from_user_id) {
            query.push(" AND (created_ts < ");
            query.push_bind(ts);
            query.push(" OR (created_ts = ");
            query.push_bind(ts);
            query.push(" AND user_id < ");
            query.push_bind(user_id);
            query.push("))");
        }

        query.push(" ORDER BY created_ts DESC, user_id DESC LIMIT ");
        query.push_bind(limit);

        query.build_query_as::<User>().fetch_all(&*self.pool).await
    }
}
