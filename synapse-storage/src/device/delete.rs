use super::*;

impl DeviceStorage {
    /// See [`delete_device`].
    ///
    /// ## 为什么是一笔事务（CODE-03）
    ///
    /// 这里原本是"删设备 → 清 `lazy_loaded_members` → 记 device_lists 变更"三步各自 autocommit，
    /// 后两步失败只 `warn!`。当时的理由是"行已经删了，重试也补不回来"，但那个理由只在**非事务**
    /// 的前提下成立：剩下的 `lazy_loaded_members` 行会让 `/sync` 把这些成员当成"客户端已知"
    /// 而抑制状态事件（用户看不到本该出现的成员变更），而 device_lists 少一条则让其它设备
    /// 永远不知道这个设备没了。
    ///
    /// 放进同一笔事务后，失败即整体回滚：设备还在、可以重试，也不会留下半截状态 —— 于是
    /// 那两条 `warn!` 变成了不该存在的分支，直接用 `?` 传播。
    ///
    /// 顺带把"先查后删"的 TOCTOU 收进事务：`existing` 只是用来拿 `user_id`，
    /// 真正决定是否记账的是事务内 `DELETE` 的 `rows_affected()` —— 若设备在这两步之间
    /// 已被并发删除，这一笔就什么都不做（由抢先的那笔负责记账，不重复也不遗漏）。
    pub async fn delete_device(&self, device_id: &str) -> Result<(), sqlx::Error> {
        let existing = self.get_device(device_id).await?;
        let mut tx = self.pool.begin().await?;

        let rows_affected = sqlx::query!(
            r#"
            DELETE FROM devices WHERE device_id = $1
            "#,
            device_id
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();

        if rows_affected > 0 {
            if let Some(device) = existing {
                Self::delete_lazy_loaded_members_for_device_tx(&mut tx, &device.user_id, device_id).await?;
                Self::record_device_list_change_tx(&mut tx, &device.user_id, Some(device_id), "deleted").await?;
            }
        }

        tx.commit().await?;
        Ok(())
    }

    /// See [`delete_user_device`].
    pub async fn delete_user_device(&self, user_id: &str, device_id: &str) -> Result<u64, sqlx::Error> {
        let mut tx = self.pool.begin().await?;

        let rows_affected = sqlx::query!(
            r#"
            DELETE FROM devices
            WHERE device_id = $1 AND user_id = $2
            "#,
            device_id,
            user_id
        )
        .execute(&mut *tx)
        .await
        .map(|result| result.rows_affected())?;

        if rows_affected > 0 {
            Self::delete_lazy_loaded_members_for_device_tx(&mut tx, user_id, device_id).await?;
            // 与 `delete_device` 共用同一个 `_tx` 实现，不再内联一份 SQL。
            Self::record_device_list_change_tx(&mut tx, user_id, Some(device_id), "deleted").await?;
        }

        tx.commit().await?;
        Ok(rows_affected)
    }

    /// See [`delete_user_devices`].
    pub async fn delete_user_devices(&self, user_id: &str) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;

        // 取 id 列表与删设备放进同一笔事务：原来在事务外先 `SELECT` 再 `DELETE`，
        // 中间新建/删除的设备会漏记或错记 device_lists 变更。
        // （SQL 文本与事务外版本逐字相同，只是换了执行器 —— 这样 `.sqlx` 缓存无需重生成。）
        let device_ids: Vec<String> = sqlx::query_scalar!(
            r#"
            SELECT device_id FROM devices WHERE user_id = $1
            "#,
            user_id
        )
        .fetch_all(&mut *tx)
        .await?;

        let rows_affected = sqlx::query!(
            r#"
            DELETE FROM devices WHERE user_id = $1
            "#,
            user_id
        )
        .execute(&mut *tx)
        .await
        .map(|result| result.rows_affected())?;

        if rows_affected > 0 {
            // CODE-03：清理与变更记录原来是"失败只 warn"，导致 stale `lazy_loaded_members`
            // 让 `/sync` 抑制成员状态事件。放进事务后失败即回滚，用 `?` 直接传播。
            Self::delete_lazy_loaded_members_for_user_tx(&mut tx, user_id).await?;
            Self::record_device_list_changes_batch_tx(&mut tx, user_id, &device_ids, "deleted").await?;
        }

        tx.commit().await?;
        Ok(())
    }

    /// See [`delete_devices_batch`].
    pub async fn delete_devices_batch(&self, device_ids: &[String]) -> Result<u64, sqlx::Error> {
        if device_ids.is_empty() {
            return Ok(0);
        }

        let mut tx = self.pool.begin().await?;

        // 取 (user_id, device_id) 与删设备在同一笔事务里：原来在事务外先 `SELECT` 再 `DELETE`，
        // 并发删同一批设备时会重复记账或漏记。
        let rows = sqlx::query!(
            r"
            SELECT user_id, device_id FROM devices WHERE device_id = ANY($1)
            ",
            device_ids
        )
        .fetch_all(&mut *tx)
        .await?;

        let rows_affected = sqlx::query!(r#"DELETE FROM devices WHERE device_id = ANY($1)"#, device_ids)
            .execute(&mut *tx)
            .await
            .map(|result| result.rows_affected())?;

        if rows_affected > 0 {
            // Group deleted devices by user_id for batch side-effect writes
            let mut by_user: HashMap<&str, Vec<String>> = HashMap::new();
            for row in &rows {
                by_user.entry(row.user_id.as_str()).or_default().push(row.device_id.clone());
            }
            for (user_id, user_device_ids) in &by_user {
                // CODE-03：原来"失败只 warn"，stale `lazy_loaded_members` 会让 `/sync`
                // 抑制成员状态事件；现在同一笔事务，失败即回滚。
                Self::delete_lazy_loaded_members_for_devices_batch_tx(&mut tx, user_id, user_device_ids).await?;
                Self::record_device_list_changes_batch_tx(&mut tx, user_id, user_device_ids, "deleted").await?;
            }
        }

        tx.commit().await?;
        Ok(rows_affected)
    }

    /// See [`delete_user_devices_batch`].
    pub async fn delete_user_devices_batch(&self, user_id: &str, device_ids: &[String]) -> Result<u64, sqlx::Error> {
        if device_ids.is_empty() {
            return Ok(0);
        }

        let mut tx = self.pool.begin().await?;
        let rows_affected =
            sqlx::query!(r#"DELETE FROM devices WHERE user_id = $1 AND device_id = ANY($2)"#, user_id, device_ids)
                .execute(&mut *tx)
                .await
                .map(|result| result.rows_affected())?;

        if rows_affected > 0 {
            // CODE-03：同上，放进事务后不再有"删了但没清干净"的半截状态。
            Self::delete_lazy_loaded_members_for_devices_batch_tx(&mut tx, user_id, device_ids).await?;
            Self::record_device_list_changes_batch_tx(&mut tx, user_id, device_ids, "deleted").await?;
        }

        tx.commit().await?;
        Ok(rows_affected)
    }

    /// See [`device_exists`].
    pub async fn device_exists(&self, device_id: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query_scalar!(
            r#"
            SELECT 1 AS "exists!" FROM devices WHERE device_id = $1 LIMIT 1
            "#,
            device_id
        )
        .fetch_optional(&*self.pool)
        .await?;
        Ok(result.is_some())
    }

    /// See [`get_devices_batch`].
    pub async fn get_devices_batch(&self, device_ids: &[String]) -> Result<Vec<Device>, sqlx::Error> {
        if device_ids.is_empty() {
            return Ok(Vec::new());
        }

        sqlx::query_as!(
            Device,
            r#"
            SELECT device_id, user_id, display_name, device_key, last_seen_ts, last_seen_ip, created_ts, first_seen_ts, user_agent, appservice_id, ignored_user_list
            FROM devices WHERE device_id = ANY($1)
            ORDER BY last_seen_ts DESC, device_id DESC
            "#,
            device_ids
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`get_users_devices_batch`].
    pub async fn get_users_devices_batch(
        &self,
        user_ids: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<Device>>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let devices: Vec<Device> = sqlx::query_as!(
            Device,
            r"
            SELECT device_id, user_id, display_name, device_key, last_seen_ts, last_seen_ip, created_ts, first_seen_ts, user_agent, appservice_id, ignored_user_list
            FROM devices WHERE user_id = ANY($1)
            ORDER BY user_id, last_seen_ts DESC
            ",
            user_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut result: std::collections::HashMap<String, Vec<Device>> =
            user_ids.iter().map(|id| (id.clone(), Vec::new())).collect();

        for device in devices {
            if let Some(user_devices) = result.get_mut(&device.user_id) {
                user_devices.push(device);
            }
        }

        Ok(result)
    }

    /// See [`get_device_keys_for_users`].
    pub async fn get_device_keys_for_users(
        &self,
        user_ids: &[String],
    ) -> Result<std::collections::HashMap<String, std::collections::HashMap<String, Device>>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }

        let devices: Vec<Device> = sqlx::query_as!(
            Device,
            r"
            SELECT device_id, user_id, display_name, device_key, last_seen_ts, last_seen_ip, created_ts, first_seen_ts, user_agent, appservice_id, ignored_user_list
            FROM devices
            WHERE user_id = ANY($1) AND device_key IS NOT NULL
            ",
            user_ids
        )
        .fetch_all(&*self.pool)
        .await?;

        let mut result: std::collections::HashMap<String, std::collections::HashMap<String, Device>> =
            user_ids.iter().map(|id| (id.clone(), std::collections::HashMap::new())).collect();

        for device in devices {
            if let Some(user_devices) = result.get_mut(&device.user_id) {
                user_devices.insert(device.device_id.clone(), device);
            }
        }

        Ok(result)
    }

    /// See [`get_device_count`].
    pub async fn get_device_count(&self, user_id: &str) -> Result<i64, sqlx::Error> {
        let count = sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) AS "count!" FROM devices WHERE user_id = $1
            "#,
            user_id
        )
        .fetch_one(&*self.pool)
        .await?;
        Ok(count)
    }

    /// See [`get_user_device`].
    pub async fn get_user_device(&self, user_id: &str, device_id: &str) -> Result<Option<Device>, sqlx::Error> {
        sqlx::query_as!(
            Device,
            r#"
            SELECT device_id, user_id, display_name, device_key, last_seen_ts, last_seen_ip, created_ts, first_seen_ts, user_agent, appservice_id, ignored_user_list
            FROM devices WHERE user_id = $1 AND device_id = $2
            "#,
            user_id,
            device_id
        )
        .fetch_optional(&*self.pool)
        .await
    }

    /// See [`filter_existing_users`].
    pub async fn filter_existing_users(&self, user_ids: &[String]) -> Result<Vec<String>, sqlx::Error> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }

        sqlx::query_scalar!(
            r#"
            SELECT DISTINCT user_id FROM devices WHERE user_id = ANY($1)
            "#,
            user_ids
        )
        .fetch_all(&*self.pool)
        .await
    }

    /// See [`update_devices_last_seen_batch`].
    pub async fn update_devices_last_seen_batch(&self, device_ids: &[String]) -> Result<u64, sqlx::Error> {
        if device_ids.is_empty() {
            return Ok(0);
        }

        let now = current_timestamp_millis();
        let result = sqlx::query!(
            r#"
            UPDATE devices SET last_seen_ts = $1 WHERE device_id = ANY($2)
            "#,
            now,
            device_ids
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }
}
