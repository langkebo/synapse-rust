use super::*;

impl DeviceStorage {
    /// See [`create_device`].
    pub async fn create_device(
        &self,
        device_id: &str,
        user_id: &str,
        display_name: Option<&str>,
    ) -> Result<Device, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let device = self.create_device_tx(&mut tx, device_id, user_id, display_name).await?;
        tx.commit().await?;
        Ok(device)
    }

    /// Creates a new device in the database within a transaction.
    pub async fn create_device_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        device_id: &str,
        user_id: &str,
        display_name: Option<&str>,
    ) -> Result<Device, sqlx::Error> {
        let now = current_timestamp_millis();
        let device = sqlx::query_as!(
            Device,
            r#"
            INSERT INTO devices (device_id, user_id, display_name, first_seen_ts, last_seen_ts, created_ts)
            VALUES ($1, $2, $3, $4, $5, $6)
            RETURNING device_id, user_id, display_name, device_key, last_seen_ts, last_seen_ip, created_ts, first_seen_ts, user_agent, appservice_id, ignored_user_list
            "#,
            device_id,
            user_id,
            display_name,
            now,
            now,
            now
        )
        .fetch_one(&mut **tx)
        .await?;

        Self::delete_lazy_loaded_members_for_device_tx(tx, user_id, device_id).await?;

        let stream_id: i64 = sqlx::query_scalar!(
            r#"
            INSERT INTO device_lists_stream (user_id, device_id, created_ts)
            VALUES ($1, $2, $3)
            RETURNING stream_id
            "#,
            user_id,
            device_id,
            now
        )
        .fetch_one(&mut **tx)
        .await?;

        sqlx::query!(
            r#"
            INSERT INTO device_lists_changes (user_id, device_id, change_type, stream_id, created_ts)
            VALUES ($1, $2, 'changed', $3, $4)
            "#,
            user_id,
            device_id,
            stream_id,
            now
        )
        .execute(&mut **tx)
        .await?;

        Ok(device)
    }

    /// See [`get_device`].
    pub async fn get_device(&self, device_id: &str) -> Result<Option<Device>, sqlx::Error> {
        sqlx::query_as!(
            Device,
            r#"
            SELECT device_id, user_id, display_name, device_key, last_seen_ts, last_seen_ip, created_ts, first_seen_ts, user_agent, appservice_id, ignored_user_list
            FROM devices WHERE device_id = $1
            "#,
            device_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`get_user_devices`].
    pub async fn get_user_devices(&self, user_id: &str) -> Result<Vec<Device>, sqlx::Error> {
        sqlx::query_as!(
            Device,
            r#"
            SELECT device_id, user_id, display_name, device_key, last_seen_ts, last_seen_ip, created_ts, first_seen_ts, user_agent, appservice_id, ignored_user_list
            FROM devices WHERE user_id = $1 ORDER BY last_seen_ts DESC, device_id DESC
            "#,
            user_id
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`update_device_display_name`].
    pub async fn update_device_display_name(&self, device_id: &str, display_name: &str) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"
            UPDATE devices SET display_name = $1 WHERE device_id = $2
            "#,
            display_name,
            device_id
        )
        .execute(&*self.pool)
        .await?;

        if let Some(device) = self.get_device(device_id).await? {
            // D-37: was `let _ = …`. A dropped device-list change hides the rename from every
            // peer that tracks this device; `?` is safe because a retry re-runs the UPDATE and
            // this notification together, so the retry repairs the stream.
            self.record_device_list_change(&device.user_id, Some(device_id), "changed").await?;
        }
        Ok(())
    }

    /// See [`update_user_device_display_name`].
    pub async fn update_user_device_display_name(
        &self,
        user_id: &str,
        device_id: &str,
        display_name: &str,
    ) -> Result<u64, sqlx::Error> {
        let rows_affected = sqlx::query!(
            r#"
            UPDATE devices
            SET display_name = $1
            WHERE device_id = $2 AND user_id = $3
            "#,
            display_name,
            device_id,
            user_id
        )
        .execute(&*self.pool)
        .await
        .map(|result| result.rows_affected())?;

        if rows_affected > 0 {
            // D-37: same reasoning as `update_device_display_name` — retry re-runs both.
            self.record_device_list_change(user_id, Some(device_id), "changed").await?;
        }

        Ok(rows_affected)
    }

    /// See [`update_device_last_seen`].
    pub async fn update_device_last_seen(&self, device_id: &str) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"
            UPDATE devices SET last_seen_ts = $1 WHERE device_id = $2
            "#,
            now,
            device_id
        )
        .execute(&*self.pool)
        .await?;
        Ok(())
    }
}
