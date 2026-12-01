//! refresh token 会话链（family）级吊销。
//!
//! S4：检测到 refresh token 重放时只作废对应的会话链，而不是把该用户所有
//! 设备都踢下线。这两个方法从 `mod.rs` 拆出，以维持文件尺寸棘轮。

use super::RefreshTokenStorage;

impl RefreshTokenStorage {
    /// See [`revoke_all_user_tokens`].
    pub async fn revoke_all_user_tokens(&self, user_id: &str, reason: &str) -> Result<i64, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            UPDATE refresh_tokens SET
                is_revoked = TRUE,
                revoked_reason = $2
            WHERE user_id = $1 AND is_revoked = FALSE
            "#,
            user_id,
            reason
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() as i64)
    }

    /// S4：吊销某个 refresh token family 的全部 refresh token，并连带吊销其
    /// 换出的 access token。
    ///
    /// 用于「检测到 refresh token 重放」时只作废这一条会话链，而不是把该用户
    /// 所有设备都踢下线。family 内的 token hash 取自轮换日志的 old/new 两端。
    pub async fn revoke_family_tokens(&self, family_id: &str, reason: &str) -> Result<i64, sqlx::Error> {
        let mut tx = self.pool.begin().await?;

        let revoked = sqlx::query!(
            r#"
            UPDATE refresh_tokens SET
                is_revoked = TRUE,
                revoked_reason = $2
            WHERE is_revoked = FALSE
              AND token_hash IN (
                  SELECT new_token_hash FROM refresh_token_rotations WHERE family_id = $1
                  UNION
                  SELECT old_token_hash FROM refresh_token_rotations
                  WHERE family_id = $1 AND old_token_hash IS NOT NULL
              )
            RETURNING access_token_id
            "#,
            family_id,
            reason
        )
        .fetch_all(&mut *tx)
        .await?;

        let access_token_ids: Vec<String> = revoked.iter().filter_map(|row| row.access_token_id.clone()).collect();
        if !access_token_ids.is_empty() {
            sqlx::query!(
                r#"
                UPDATE access_tokens SET is_revoked = TRUE
                WHERE id::text = ANY($1) AND is_revoked = FALSE
                "#,
                &access_token_ids,
            )
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(revoked.len() as i64)
    }
}
