//! refresh token 会话链（family）级吊销。
//!
//! S4：检测到 refresh token 重放时只作废对应的会话链，而不是把该用户所有
//! 设备都踢下线。这两个方法从 `mod.rs` 拆出，以维持文件尺寸棘轮。

use super::{CreateRefreshTokenRequest, RefreshToken, RefreshTokenStorage};
use synapse_common::current_timestamp_millis;

/// B-06：刷新轮换事务内的撤销结果。
#[derive(Debug, Clone, Default)]
pub struct RotationRevocationOutcome {
    /// 旧 access token 的落库哈希（`hash_token`），用于清理撤销检查缓存。
    pub old_access_token_hash: Option<String>,
    /// 是否显式吊销了旧 access token 行。
    pub revoked_old_access_token: bool,
    /// 已解绑的 `token_client_bindings.token_hash` 列表（用于清理绑定缓存）。
    pub deleted_binding_hashes: Vec<String>,
}

impl RefreshTokenStorage {
    /// CONC-02: atomically rotate a refresh token.
    ///
    /// Performs the compare-and-swap revocation of the old token, the insertion
    /// of the new token, and the rotation-log/family-counter update inside a
    /// single transaction. Returns:
    ///   * `Ok(Some(new_token))` when this call won the CAS and rotated, or
    ///   * `Ok(None)` when the old token was already revoked (CAS miss), in
    ///     which case nothing is written and the caller applies its replay /
    ///     benign-race policy.
    pub async fn rotate_token_atomic(
        &self,
        old_token_hash: &str,
        revoke_reason: &str,
        new_token: CreateRefreshTokenRequest,
        family_id: &str,
        rotation_reason: &str,
    ) -> Result<Option<RefreshToken>, sqlx::Error> {
        let now = current_timestamp_millis();
        let mut tx = self.pool.begin().await?;

        if !Self::revoke_token_cas_on(&mut tx, old_token_hash, revoke_reason).await? {
            tx.rollback().await?;
            return Ok(None);
        }

        let row = Self::insert_refresh_token(&mut tx, &new_token, now).await?;
        Self::record_rotation_on(&mut tx, family_id, Some(old_token_hash), &new_token.token_hash, rotation_reason, now)
            .await?;

        tx.commit().await?;
        Ok(Some(row))
    }

    /// B-06：刷新轮换时在同一事务内显式吊销旧 access token、写入黑名单并解绑旧绑定。
    ///
    /// 旧 access token 保留 `access_tokens` 行并置 `is_revoked = TRUE`，避免行被删除后
    /// `is_token_revoked` 查不到记录；同时写 `token_blacklist` 作为兜底。旧 refresh/access
    /// 的 `token_client_bindings` 在同一事务内删除，CAS 失败返回 `Ok(None)`。
    pub async fn revoke_on_rotation(
        &self,
        old_refresh_token_hash: &str,
        old_access_token_hash: Option<&str>,
        binding_hashes: &[String],
        user_id: &str,
        reason: &str,
        blacklist_expires_at_ms: i64,
    ) -> Result<Option<RotationRevocationOutcome>, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        if !Self::revoke_token_cas_on(&mut tx, old_refresh_token_hash, reason).await? {
            tx.rollback().await?;
            return Ok(None);
        }

        let mut outcome = RotationRevocationOutcome {
            old_access_token_hash: old_access_token_hash.map(str::to_string),
            ..Default::default()
        };

        if let Some(access_hash) = old_access_token_hash {
            let result =
                sqlx::query("UPDATE access_tokens SET is_revoked = TRUE WHERE token_hash = $1 AND is_revoked = FALSE")
                    .bind(access_hash)
                    .execute(&mut *tx)
                    .await?;
            outcome.revoked_old_access_token = result.rows_affected() > 0;
            sqlx::query(
                "INSERT INTO token_blacklist \
                 (token_hash, token, token_type, user_id, is_revoked, expires_at, reason) \
                 VALUES ($1, NULL, 'access', $2, TRUE, $3, $4) \
                 ON CONFLICT (token_hash) DO NOTHING",
            )
            .bind(access_hash)
            .bind(user_id)
            .bind(blacklist_expires_at_ms)
            .bind(reason)
            .execute(&mut *tx)
            .await?;
        }

        outcome.deleted_binding_hashes = sqlx::query_scalar::<_, String>(
            "DELETE FROM token_client_bindings WHERE token_hash = ANY($1) RETURNING token_hash",
        )
        .bind(binding_hashes)
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(Some(outcome))
    }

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
