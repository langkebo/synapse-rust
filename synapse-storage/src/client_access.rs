//! 官方客户端设备安装与 Token 绑定存储（TJG-Client-Proof v1）。
//!
//! 两张表 `client_installations` / `token_client_bindings` 与现有
//! `access_tokens` / `refresh_tokens` 解耦，仅记录设备公钥与签发 Token 的归属，
//! 不改变现有 Token 校验查询。

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

/// 设备安装记录。
#[derive(Debug, Clone, FromRow)]
pub struct ClientInstallation {
    /// 客户端每安装实例唯一 ID。
    pub install_id: String,
    /// 绑定的用户 ID。
    pub user_id: String,
    /// 客户端平台（如 `macos` / `windows` / `android` / `ios`）。
    pub platform: String,
    /// 客户端版本。
    pub app_version: String,
    /// 公钥指纹。
    pub key_id: String,
    /// 规范化公钥 JWK JSON。
    pub public_key_jwk: String,
    /// 签名算法，当前固定 `ES256`。
    pub algorithm: String,
    /// 状态：`active` 或 `revoked`。
    pub status: String,
    /// 创建时间。
    pub created_at: DateTime<Utc>,
    /// 最近一次通过 Proof 校验的时间。
    pub last_seen_at: Option<DateTime<Utc>>,
    /// 吊销时间。
    pub revoked_at: Option<DateTime<Utc>>,
    /// 吊销原因。
    pub revoke_reason: Option<String>,
}

/// Token 与设备安装的绑定记录。
#[derive(Debug, Clone, FromRow)]
pub struct TokenClientBinding {
    /// `sha256(token)` 小写十六进制。
    pub token_hash: String,
    /// 绑定的安装 ID。
    pub install_id: String,
    /// 绑定的公钥指纹。
    pub key_id: String,
    /// Token 类型：`access` 或 `refresh`。
    pub token_kind: String,
    /// 绑定创建时间。
    pub created_at: DateTime<Utc>,
}

/// upsert 安装记录的入参。
#[derive(Debug, Clone)]
pub struct ClientInstallationUpsert {
    /// 设备安装 ID。
    pub install_id: String,
    /// 用户 ID。
    pub user_id: String,
    /// 平台。
    pub platform: String,
    /// 应用版本。
    pub app_version: String,
    /// 公钥指纹。
    pub key_id: String,
    /// 公钥 JWK JSON。
    pub public_key_jwk: String,
    /// 算法名。
    pub algorithm: String,
}

/// `client_installations` / `token_client_bindings` 的 PostgreSQL 存储。
#[derive(Debug, Clone)]
pub struct ClientAccessStorage {
    pool: PgPool,
}

impl ClientAccessStorage {
    /// 构造存储。
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// 创建或更新安装记录，并建立 `install_id` 与当前用户的关联。
    ///
    /// 同一设备可被多个账号使用：`client_installations.user_id` 保留首次绑定账号，
    /// 其他账号关系写入 `client_installation_users`。若设备已吊销（`revoked`），
    /// 不再允许通过重新绑定"复活"，返回 `false`。
    pub async fn upsert_installation(&self, input: &ClientInstallationUpsert) -> Result<bool, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            "INSERT INTO client_installations \
             (install_id, user_id, platform, app_version, key_id, public_key_jwk, algorithm, status, last_seen_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'active', NOW()) \
             ON CONFLICT (install_id) DO UPDATE SET \
               platform = EXCLUDED.platform, \
               app_version = EXCLUDED.app_version, \
               key_id = EXCLUDED.key_id, \
               public_key_jwk = EXCLUDED.public_key_jwk, \
               algorithm = EXCLUDED.algorithm, \
               last_seen_at = NOW() \
             WHERE client_installations.status <> 'revoked'",
        )
        .bind(&input.install_id)
        .bind(&input.user_id)
        .bind(&input.platform)
        .bind(&input.app_version)
        .bind(&input.key_id)
        .bind(&input.public_key_jwk)
        .bind(&input.algorithm)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() == 0 {
            tx.commit().await?;
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO client_installation_users (install_id, user_id) \
             VALUES ($1, $2) \
             ON CONFLICT (install_id, user_id) DO NOTHING",
        )
        .bind(&input.install_id)
        .bind(&input.user_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// 按 `key_id` 查询安装记录。
    pub async fn find_installation_by_key_id(&self, key_id: &str) -> Result<Option<ClientInstallation>, sqlx::Error> {
        let row = sqlx::query_as::<_, ClientInstallation>(
            "SELECT install_id, user_id, platform, app_version, key_id, public_key_jwk, algorithm, status, \
                    created_at, last_seen_at, revoked_at, revoke_reason \
             FROM client_installations WHERE key_id = $1",
        )
        .bind(key_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// 按 `install_id` 查询安装记录。
    pub async fn find_installation_by_install_id(
        &self,
        install_id: &str,
    ) -> Result<Option<ClientInstallation>, sqlx::Error> {
        let row = sqlx::query_as::<_, ClientInstallation>(
            "SELECT install_id, user_id, platform, app_version, key_id, public_key_jwk, algorithm, status, \
                    created_at, last_seen_at, revoked_at, revoke_reason \
             FROM client_installations WHERE install_id = $1",
        )
        .bind(install_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// 写入或覆盖一条 Token 绑定。
    ///
    /// `signing_kid` 为签发该会话 token 时 `token_signing` 的 `active_kid`（未配置时为空串），
    /// `token_store_hash` 为 `access_tokens` / `refresh_tokens` 落库使用的哈希，
    /// 用于应急轮换吊销底层会话与过期清理时判断 token 是否仍有效。
    #[allow(clippy::too_many_arguments)] // SQL 绑定参数平铺，拆结构体需额外映射且调用面仅内部几处
    pub async fn bind_token(
        &self,
        token_hash: &str,
        install_id: &str,
        key_id: &str,
        token_kind: &str,
        signing_kid: Option<&str>,
        token_store_hash: &str,
        user_id: &str,
        device_id: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO token_client_bindings \
             (token_hash, install_id, key_id, token_kind, signing_kid, token_store_hash, user_id, device_id) \
             VALUES ($1, $2, $3, $4, COALESCE($5::TEXT, ''), $6, $7, $8) \
             ON CONFLICT (token_hash) DO UPDATE SET \
               install_id = EXCLUDED.install_id, \
               key_id = EXCLUDED.key_id, \
               token_kind = EXCLUDED.token_kind, \
               signing_kid = EXCLUDED.signing_kid, \
               token_store_hash = EXCLUDED.token_store_hash, \
               user_id = EXCLUDED.user_id, \
               device_id = EXCLUDED.device_id, \
               created_at = NOW()",
        )
        .bind(token_hash)
        .bind(install_id)
        .bind(key_id)
        .bind(token_kind)
        .bind(signing_kid)
        .bind(token_store_hash)
        .bind(user_id)
        .bind(device_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 清理已失效的 Token 绑定（后台定时任务调用）。
    ///
    /// 删除满足以下任一条件的绑定：
    /// - 已记录 `token_store_hash`，但对应 `access_tokens` / `refresh_tokens` 行已不存在、
    ///   已吊销或已过期（按 `now_ms` 毫秒时间戳比较）；
    /// - 历史行未记录 `token_store_hash` 且创建时间超过 `legacy_grace_secs` 秒。
    pub async fn cleanup_expired_bindings(&self, now_ms: i64, legacy_grace_secs: i64) -> Result<u64, sqlx::Error> {
        // 回收已不存在安装记录的账号关联（孤儿安装关系）。
        sqlx::query(
            "DELETE FROM client_installation_users ciu \
             WHERE NOT EXISTS (SELECT 1 FROM client_installations ci WHERE ci.install_id = ciu.install_id)",
        )
        .execute(&self.pool)
        .await?;
        let result = sqlx::query(
            "DELETE FROM token_client_bindings b \
             WHERE ( \
               b.token_store_hash <> '' AND NOT ( \
                 (b.token_kind = 'access' AND EXISTS ( \
                   SELECT 1 FROM access_tokens a \
                   WHERE a.token_hash = b.token_store_hash \
                     AND a.is_revoked IS NOT TRUE \
                     AND (a.expires_at IS NULL OR a.expires_at >= $1) \
                 )) \
                 OR (b.token_kind = 'refresh' AND EXISTS ( \
                   SELECT 1 FROM refresh_tokens r \
                   WHERE r.token_hash = b.token_store_hash \
                     AND r.is_revoked IS NOT TRUE \
                     AND (r.expires_at IS NULL OR r.expires_at >= $1) \
                 )) \
               ) \
             ) \
             OR (b.token_store_hash = '' AND b.created_at < NOW() - ($2::BIGINT * INTERVAL '1 second'))",
        )
        .bind(now_ms)
        .bind(legacy_grace_secs)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// 查询 Token 绑定。
    pub async fn find_binding(&self, token_hash: &str) -> Result<Option<TokenClientBinding>, sqlx::Error> {
        let row = sqlx::query_as::<_, TokenClientBinding>(
            "SELECT token_hash, install_id, key_id, token_kind, created_at \
             FROM token_client_bindings WHERE token_hash = $1",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// 删除单条 Token 绑定。
    pub async fn delete_binding(&self, token_hash: &str) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM token_client_bindings WHERE token_hash = $1")
            .bind(token_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 删除某设备安装的全部 Token 绑定，返回被删除绑定的 `token_hash`（用于清理缓存）。
    pub async fn delete_bindings_for_install(&self, install_id: &str) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar("DELETE FROM token_client_bindings WHERE install_id = $1 RETURNING token_hash")
            .bind(install_id)
            .fetch_all(&self.pool)
            .await
    }

    /// 删除某用户在所有设备上的 Token 绑定，返回被删除绑定的 `token_hash`（用于清理缓存）。
    ///
    /// 按绑定自身的 `user_id` 精确清理，避免同一设备上其他账号的绑定被连带删除。
    pub async fn delete_bindings_for_user(&self, user_id: &str) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar("DELETE FROM token_client_bindings WHERE user_id = $1 RETURNING token_hash")
            .bind(user_id)
            .fetch_all(&self.pool)
            .await
    }

    /// 删除某用户除指定设备外的全部 Token 绑定（改密保留当前设备时使用）。
    pub async fn delete_bindings_for_user_except_device(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "DELETE FROM token_client_bindings \
             WHERE user_id = $1 AND device_id <> $2 \
             RETURNING token_hash",
        )
        .bind(user_id)
        .bind(device_id)
        .fetch_all(&self.pool)
        .await
    }

    /// 删除某用户在指定设备上的全部 Token 绑定（单设备登出/设备删除时使用）。
    pub async fn delete_bindings_for_device(&self, user_id: &str, device_id: &str) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "DELETE FROM token_client_bindings \
             WHERE user_id = $1 AND device_id = $2 \
             RETURNING token_hash",
        )
        .bind(user_id)
        .bind(device_id)
        .fetch_all(&self.pool)
        .await
    }

    /// 吊销设备安装并清理其全部 Token 绑定；返回是否命中未吊销记录与被删除绑定的 `token_hash`。
    pub async fn revoke_installation(
        &self,
        install_id: &str,
        reason: &str,
    ) -> Result<(bool, Vec<String>), sqlx::Error> {
        let result = sqlx::query(
            "UPDATE client_installations \
             SET status = 'revoked', revoked_at = NOW(), revoke_reason = $2 \
             WHERE install_id = $1 AND status <> 'revoked'",
        )
        .bind(install_id)
        .bind(reason)
        .execute(&self.pool)
        .await?;
        let binding_hashes = self.delete_bindings_for_install(install_id).await?;
        Ok((result.rows_affected() > 0, binding_hashes))
    }

    /// 列出设备安装；`user_id` 为 `None` 时返回全部用户。
    pub async fn list_installations(
        &self,
        user_id: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ClientInstallation>, sqlx::Error> {
        let rows = sqlx::query_as::<_, ClientInstallation>(
            "SELECT install_id, user_id, platform, app_version, key_id, public_key_jwk, algorithm, status, \
                    created_at, last_seen_at, revoked_at, revoke_reason \
             FROM client_installations ci \
             WHERE ($1::TEXT IS NULL OR EXISTS ( \
               SELECT 1 FROM client_installation_users ciu \
               WHERE ciu.install_id = ci.install_id AND ciu.user_id = $1 \
             )) \
             ORDER BY ci.created_at DESC \
             LIMIT $2 OFFSET $3",
        )
        .bind(user_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// 统计设备安装数量。
    pub async fn count_installations(&self, user_id: Option<&str>) -> Result<i64, sqlx::Error> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM client_installations ci \
             WHERE ($1::TEXT IS NULL OR EXISTS ( \
               SELECT 1 FROM client_installation_users ciu \
               WHERE ciu.install_id = ci.install_id AND ciu.user_id = $1 \
             ))",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }

    /// 统计处于 `active` 状态的设备安装数量（指标用）。
    pub async fn count_active_installations(&self) -> Result<i64, sqlx::Error> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM client_installations WHERE status = 'active'")
            .fetch_one(&self.pool)
            .await?;
        Ok(count)
    }

    /// 节流更新 `last_seen_at`：仅当距上次更新超过 `min_interval_secs` 秒时写入。
    pub async fn touch_last_seen(&self, install_id: &str, min_interval_secs: i64) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE client_installations \
             SET last_seen_at = NOW() \
             WHERE install_id = $1 \
               AND (last_seen_at IS NULL OR last_seen_at < NOW() - ($2 * INTERVAL '1 second'))",
        )
        .bind(install_id)
        .bind(min_interval_secs)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
