//! 删除、访客与用户类型等管理操作。
//!
//! 从 `user/storage.rs` 按域拆出（RD-10）。

use super::*;

impl UserStorage {
    /// See [`delete_user`].
    pub async fn delete_user(&self, user_id: &str) -> Result<(), sqlx::Error> {
        tracing::info!(user_id = %user_id, "Deleting user");
        // room_sticky_events 已无 users 外键（UG-7）⇒ 置顶行清理改为显式、与删用户同事务。
        let mut tx = self.pool.begin().await?;
        sqlx::query!(r#"DELETE FROM room_sticky_events WHERE user_id = $1"#, user_id).execute(&mut *tx).await?;
        sqlx::query!(r#"DELETE FROM users WHERE user_id = $1"#, user_id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// See [`set_guest_status`].
    pub async fn set_guest_status(&self, user_id: &str, is_guest: bool) -> Result<(), sqlx::Error> {
        sqlx::query!(r#"UPDATE users SET is_guest = $1 WHERE user_id = $2"#, is_guest, user_id)
            .execute(&*self.pool)
            .await?;

        let guest_cache_key = format!("user:guest:{user_id}");
        self.cache.delete(&guest_cache_key).await;
        Ok(())
    }

    /// See [`set_user_type`].
    pub async fn set_user_type(&self, user_id: &str, user_type: Option<&str>) -> Result<(), sqlx::Error> {
        sqlx::query!(r"UPDATE users SET user_type = $1 WHERE user_id = $2", user_type, user_id)
            .execute(&*self.pool)
            .await?;
        Ok(())
    }

    /// See [`upgrade_guest_account`].
    pub async fn upgrade_guest_account(
        &self,
        user_id: &str,
        username: &str,
        password_hash: &str,
    ) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        sqlx::query!(
            r#"
            UPDATE users
            SET username = $1,
                is_guest = FALSE,
                password_hash = $2,
                password_changed_ts = $3
            WHERE user_id = $4
            "#,
            username,
            password_hash,
            now,
            user_id
        )
        .execute(&*self.pool)
        .await?;

        let guest_cache_key = format!("user:guest:{user_id}");
        self.cache.delete(&guest_cache_key).await;
        Ok(())
    }
}
