use super::*;

impl WidgetStorage {
    /// See [`new`].
    pub fn new(pool: Arc<PgPool>) -> Self {
        Self { pool }
    }

    /// See [`create_widget`].
    pub async fn create_widget(&self, params: CreateWidgetParams) -> Result<Widget, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            Widget,
            r#"
            INSERT INTO widgets (widget_id, room_id, user_id, widget_type, url, name, data, created_ts, is_active)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, TRUE)
            RETURNING id, widget_id, room_id, user_id, widget_type, url, name, data, created_ts, updated_ts, is_active
            "#,
            &params.widget_id,
            &params.room_id,
            &params.user_id,
            &params.widget_type,
            &params.url,
            &params.name,
            &params.data,
            now,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_widget`].
    pub async fn get_widget(&self, widget_id: &str) -> Result<Option<Widget>, sqlx::Error> {
        let row = sqlx::query_as!(
            Widget,
            r#"
            SELECT id, widget_id, room_id, user_id, widget_type, url, name, data, created_ts, updated_ts, is_active FROM widgets WHERE widget_id = $1 AND is_active = TRUE
            "#,
            widget_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_room_widgets`].
    pub async fn get_room_widgets(&self, room_id: &str) -> Result<Vec<Widget>, sqlx::Error> {
        let rows = sqlx::query_as!(
            Widget,
            r#"
            SELECT id, widget_id, room_id, user_id, widget_type, url, name, data, created_ts, updated_ts, is_active FROM widgets WHERE room_id = $1 AND is_active = TRUE ORDER BY created_ts DESC
            "#,
            room_id,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`get_user_widgets`].
    pub async fn get_user_widgets(&self, user_id: &str) -> Result<Vec<Widget>, sqlx::Error> {
        let rows = sqlx::query_as!(
            Widget,
            r#"
            SELECT id, widget_id, room_id, user_id, widget_type, url, name, data, created_ts, updated_ts, is_active FROM widgets WHERE user_id = $1 AND is_active = TRUE ORDER BY created_ts DESC
            "#,
            user_id,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`update_widget`].
    pub async fn update_widget(
        &self,
        widget_id: &str,
        url: Option<&str>,
        name: Option<&str>,
        data: Option<&serde_json::Value>,
    ) -> Result<Option<Widget>, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            Widget,
            r#"
            UPDATE widgets
            SET url = COALESCE($2, url),
                name = COALESCE($3, name),
                data = COALESCE($4, data),
                updated_ts = $5
            WHERE widget_id = $1 AND is_active = TRUE
            RETURNING id, widget_id, room_id, user_id, widget_type, url, name, data, created_ts, updated_ts, is_active
            "#,
            widget_id,
            url,
            name,
            data,
            now,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`delete_widget`].
    pub async fn delete_widget(&self, widget_id: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            UPDATE widgets SET is_active = FALSE, updated_ts = $2 WHERE widget_id = $1 AND is_active = TRUE
            "#,
            widget_id,
            current_timestamp_millis(),
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    /// See [`set_widget_permission`].
    pub async fn set_widget_permission(
        &self,
        widget_id: &str,
        user_id: &str,
        permissions: serde_json::Value,
    ) -> Result<WidgetPermission, sqlx::Error> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            WidgetPermission,
            r#"
            INSERT INTO widget_permissions (widget_id, user_id, permissions, created_ts)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (widget_id, user_id) DO UPDATE SET
                permissions = EXCLUDED.permissions,
                updated_ts = EXCLUDED.created_ts
            RETURNING id, widget_id, user_id, permissions, created_ts, updated_ts
            "#,
            widget_id,
            user_id,
            &permissions,
            now,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_widget_permissions`].
    pub async fn get_widget_permissions(&self, widget_id: &str) -> Result<Vec<WidgetPermission>, sqlx::Error> {
        let rows = sqlx::query_as!(
            WidgetPermission,
            r#"
            SELECT id, widget_id, user_id, permissions, created_ts, updated_ts FROM widget_permissions WHERE widget_id = $1
            "#,
            widget_id,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`get_user_widget_permission`].
    pub async fn get_user_widget_permission(
        &self,
        widget_id: &str,
        user_id: &str,
    ) -> Result<Option<WidgetPermission>, sqlx::Error> {
        let row = sqlx::query_as!(
            WidgetPermission,
            r#"
            SELECT id, widget_id, user_id, permissions, created_ts, updated_ts FROM widget_permissions WHERE widget_id = $1 AND user_id = $2
            "#,
            widget_id,
            user_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`delete_widget_permission`].
    pub async fn delete_widget_permission(&self, widget_id: &str, user_id: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            DELETE FROM widget_permissions WHERE widget_id = $1 AND user_id = $2
            "#,
            widget_id,
            user_id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    /// See [`create_session`].
    pub async fn create_session(
        &self,
        session_id: &str,
        widget_id: &str,
        user_id: &str,
        device_id: Option<&str>,
        expires_in_ms: Option<i64>,
    ) -> Result<WidgetSession, sqlx::Error> {
        let now = current_timestamp_millis();
        let expires_at = expires_in_ms.map(|ms| now + ms);

        let row = sqlx::query_as!(
            WidgetSession,
            r#"
            INSERT INTO widget_sessions (session_id, widget_id, user_id, device_id, created_ts, last_active_ts, expires_at, is_active)
            VALUES ($1, $2, $3, $4, $5, $5, $6, TRUE)
            RETURNING id, session_id, widget_id, user_id, device_id, created_ts, last_active_ts, expires_at, is_active
            "#,
            session_id,
            widget_id,
            user_id,
            device_id,
            now,
            expires_at,
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`get_session`].
    pub async fn get_session(&self, session_id: &str) -> Result<Option<WidgetSession>, sqlx::Error> {
        let row = sqlx::query_as!(
            WidgetSession,
            r#"
            SELECT id, session_id, widget_id, user_id, device_id, created_ts, last_active_ts, expires_at, is_active FROM widget_sessions WHERE session_id = $1 AND is_active = TRUE
            "#,
            session_id,
        )
        .fetch_optional(&*self.pool)
        .await?;

        Ok(row)
    }

    /// See [`update_session_activity`].
    pub async fn update_session_activity(&self, session_id: &str) -> Result<bool, sqlx::Error> {
        let now = current_timestamp_millis();

        let result = sqlx::query!(
            r#"
            UPDATE widget_sessions SET last_active_ts = $2 WHERE session_id = $1 AND is_active = TRUE
            "#,
            session_id,
            now,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    /// See [`terminate_session`].
    pub async fn terminate_session(&self, session_id: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            UPDATE widget_sessions SET is_active = FALSE WHERE session_id = $1 AND is_active = TRUE
            "#,
            session_id,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    /// See [`get_widget_sessions`].
    pub async fn get_widget_sessions(&self, widget_id: &str) -> Result<Vec<WidgetSession>, sqlx::Error> {
        let now = current_timestamp_millis();

        let rows = sqlx::query_as!(
            WidgetSession,
            r#"
            SELECT id, session_id, widget_id, user_id, device_id, created_ts, last_active_ts, expires_at, is_active FROM widget_sessions
            WHERE widget_id = $1 AND is_active = TRUE AND (expires_at IS NULL OR expires_at > $2)
            ORDER BY last_active_ts DESC
            "#,
            widget_id,
            now,
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows)
    }

    /// See [`cleanup_expired_sessions`].
    pub async fn cleanup_expired_sessions(&self) -> Result<u64, sqlx::Error> {
        let now = current_timestamp_millis();

        let result = sqlx::query!(
            r#"
            UPDATE widget_sessions SET is_active = FALSE
            WHERE expires_at IS NOT NULL AND expires_at < $1 AND is_active = TRUE
            "#,
            now,
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }
}
