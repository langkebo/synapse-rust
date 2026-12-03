//! Batch user updates (split from `storage.rs`).

use super::UserStorage;

impl UserStorage {
    /// See [`update_displayname_batch`].
    pub async fn update_displayname_batch(&self, updates: &[(String, Option<String>)]) -> Result<u64, sqlx::Error> {
        if updates.is_empty() {
            return Ok(0);
        }

        // BE-12: 单条语句完成批量更新。`unnest` 把两个并行数组展开成行，
        // 避免逐条 UPDATE 的 N 次往返；单条语句本身即原子，无需显式事务。
        let user_ids: Vec<&str> = updates.iter().map(|(user_id, _)| user_id.as_str()).collect();
        let displaynames: Vec<Option<&str>> = updates.iter().map(|(_, displayname)| displayname.as_deref()).collect();

        let result = sqlx::query!(
            r#"
            UPDATE users AS u
            SET displayname = v.displayname
            FROM unnest($1::text[], $2::text[]) AS v(user_id, displayname)
            WHERE u.user_id = v.user_id
            "#,
            &user_ids as &[&str],
            &displaynames as &[Option<&str>]
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected())
    }
}
