use super::*;

impl DeviceStorage {
    /// Get the maximum stream ID from the device_lists_stream table.
    /// Returns 0 if the table is empty.
    pub async fn get_max_device_list_stream_id(&self) -> Result<i64, sqlx::Error> {
        let max_id: i64 = sqlx::query_scalar!(
            r#"
            SELECT COALESCE(MAX(stream_id), 0) AS "max_id!" FROM device_lists_stream
            "#
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(max_id)
    }

    /// See [`get_max_device_list_stream_id_for_user`].
    pub async fn get_max_device_list_stream_id_for_user(&self, user_id: &str) -> Result<i64, sqlx::Error> {
        let max_id: i64 = sqlx::query_scalar!(
            r#"
            SELECT COALESCE(MAX(stream_id), 0) AS "max_id!"
            FROM device_lists_stream
            WHERE user_id = $1
            "#,
            user_id
        )
        .fetch_one(&*self.pool)
        .await?;

        Ok(max_id)
    }

    /// See [`has_device_list_updates_since`].
    pub async fn has_device_list_updates_since(&self, since_stream_id: i64) -> Result<bool, sqlx::Error> {
        Ok(self.get_max_device_list_stream_id().await? > since_stream_id)
    }

    /// See [`get_device_list_changed_users_since`].
    pub async fn get_device_list_changed_users_since(
        &self,
        since_stream_id: i64,
        exclude_user_id: &str,
    ) -> Result<(Vec<String>, i64), sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT user_id, MAX(stream_id) AS "max_id!"
            FROM device_lists_stream
            WHERE stream_id > $1
              AND user_id != $2
            GROUP BY user_id
            ORDER BY MAX(stream_id) ASC
            LIMIT 100
            "#,
            since_stream_id,
            exclude_user_id
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut max_stream_id = since_stream_id;
        let changed = rows
            .into_iter()
            .map(|row| {
                let user_id = row.user_id;
                let stream_id = row.max_id;
                if stream_id > max_stream_id {
                    max_stream_id = stream_id;
                }
                user_id
            })
            .collect();

        Ok((changed, max_stream_id))
    }

    /// See [`get_device_list_left_users_since`].
    pub async fn get_device_list_left_users_since(
        &self,
        since_stream_id: i64,
        exclude_user_id: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT DISTINCT dl.user_id
            FROM device_lists_stream dl
            LEFT JOIN room_memberships rm ON rm.user_id = dl.user_id
            WHERE dl.stream_id > $1
              AND dl.user_id != $2
              AND rm.user_id IS NULL
            ORDER BY dl.user_id
            LIMIT 100
            "#,
            since_stream_id,
            exclude_user_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|row| row.user_id).collect())
    }

    /// Get device lists changes with shared room permission checks
    pub async fn get_device_lists_since_with_shared_rooms(
        &self,
        since_stream_id: i64,
        exclude_user_id: &str,
    ) -> Result<(Vec<String>, Vec<String>), sqlx::Error> {
        let changed_rows = sqlx::query!(
            r#"
            SELECT DISTINCT dls.user_id
            FROM device_lists_stream dls
            INNER JOIN room_memberships rm1 ON rm1.user_id = dls.user_id AND rm1.membership = 'join'
            INNER JOIN room_memberships rm2 ON rm2.room_id = rm1.room_id AND rm2.user_id = $2 AND rm2.membership = 'join'
            WHERE dls.stream_id > $1
              AND dls.user_id != $2
            ORDER BY dls.user_id
            LIMIT 100
            "#,
            since_stream_id,
            exclude_user_id
        )
        .fetch_all(&*self.pool)
        .await?;

        let changed: Vec<String> = changed_rows.into_iter().map(|row| row.user_id).collect();
        // We only persist current room membership, not a stream-aware history of
        // "shared room -> no shared room" transitions for the requesting user.
        // Returning `left` based only on current membership would leak isolated
        // users that never shared a room in the first place. Be conservative and
        // suppress `left` until we can derive it from a proper membership delta.
        let left = Vec::new();

        Ok((changed, left))
    }

    /// See [`get_device_list_changes`].
    pub async fn get_device_list_changes(
        &self,
        since: i64,
        to: i64,
        user_ids: &[String],
    ) -> Result<Vec<(String, Option<String>, String, i64)>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }

        let rows = sqlx::query!(
            r"
            SELECT user_id, device_id, change_type, stream_id
            FROM device_lists_changes
            WHERE stream_id > $1
              AND stream_id <= $2
              AND user_id = ANY($3)
            ORDER BY stream_id ASC
            ",
            since,
            to,
            user_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|row| (row.user_id, row.device_id, row.change_type, row.stream_id)).collect())
    }

    /// See [`get_devices_by_user_device_pairs`].
    pub async fn get_devices_by_user_device_pairs(
        &self,
        user_ids: &[&str],
        device_ids: &[&str],
    ) -> Result<Vec<(String, String, Option<String>, Option<i64>)>, sqlx::Error> {
        if user_ids.is_empty() || device_ids.is_empty() {
            return Ok(Vec::new());
        }

        // `query!` 的类型检查要求实参类型与推断出的参数类型精确一致（`&[String]`）；
        // `&[&str]` 只有动态 `.bind()` 才接受，因此这里转成 owned 切片再传入。
        let user_ids: Vec<String> = user_ids.iter().map(|id| (*id).to_owned()).collect();
        let device_ids: Vec<String> = device_ids.iter().map(|id| (*id).to_owned()).collect();

        let rows = sqlx::query!(
            r"
            SELECT user_id, device_id, display_name, last_seen_ts
            FROM devices
            WHERE (user_id, device_id) = ANY(SELECT * FROM UNNEST($1::text[], $2::text[]))
            ",
            &user_ids[..],
            &device_ids[..]
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|row| (row.user_id, row.device_id, row.display_name, row.last_seen_ts)).collect())
    }

    /// Get the distinct user IDs whose device lists changed in the given stream
    /// range, excluding the requesting user.
    pub async fn get_device_list_changed_users(
        &self,
        from: i64,
        to: i64,
        exclude_user_id: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT DISTINCT user_id
            FROM device_lists_stream
            WHERE stream_id > $1
              AND stream_id <= $2
              AND user_id != $3
            ORDER BY user_id
            LIMIT 100
            "#,
            from,
            to,
            exclude_user_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|row| row.user_id).collect())
    }

    /// Get the distinct user IDs who left (no room membership) in the given
    /// stream range, excluding the requesting user.
    pub async fn get_device_list_left_users(
        &self,
        from: i64,
        to: i64,
        exclude_user_id: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        let rows = sqlx::query!(
            r#"
            SELECT DISTINCT dl.user_id
            FROM device_lists_stream dl
            LEFT JOIN room_memberships rm ON rm.user_id = dl.user_id
            WHERE dl.stream_id > $1
              AND dl.stream_id <= $2
              AND dl.user_id != $3
              AND rm.user_id IS NULL
            ORDER BY dl.user_id
            LIMIT 100
            "#,
            from,
            to,
            exclude_user_id
        )
        .fetch_all(&*self.pool)
        .await?;

        Ok(rows.into_iter().map(|row| row.user_id).collect())
    }
}

impl DeviceStorage {
    /// Adapter: trait `get_device_by_id(device_id)` → inherent `get_device(device_id)`
    pub async fn get_device_by_id(&self, device_id: &str) -> Result<Option<Device>, sqlx::Error> {
        self.get_device(device_id).await
    }

    /// Adapter: trait `delete_device_returning_count(user_id, device_id)` → inherent `delete_user_device`
    pub async fn delete_device_returning_count(&self, user_id: &str, device_id: &str) -> Result<u64, sqlx::Error> {
        self.delete_user_device(user_id, device_id).await
    }

    /// Adapter: trait `delete_all_devices(user_id)` → inherent `delete_user_devices`
    pub async fn delete_all_devices(&self, user_id: &str) -> Result<(), sqlx::Error> {
        self.delete_user_devices(user_id).await
    }
}
