//! `auth_secrets.token_signing` 密钥轮换状态存储与应急轮换吊销。
//!
//! 将最近一次生效的 `active_kid` 持久化在 `db_metadata`；启动时对比当前运行时
//! 密钥环：
//! - `active_kid` 变化且旧 `active_kid` 仍在密钥环中 → 正常轮换，仅更新记录，
//!   旧 `kid` 签发的会话题票继续可校验；
//! - `active_kid` 变化且旧 `active_kid` 已从密钥环移除 → 应急轮换，在同一事务内
//!   删除全部 `token_client_bindings`、删除全部 access token 并吊销全部 refresh token
//!   （全局强制重新登录；此时存量会话均由旧 `active_kid` 签发），随后更新记录的
//!   `active_kid`。事务提交后由调用方清理缓存并写入审计记录。

use sqlx::{FromRow, PgPool};

/// `db_metadata` 中记录最近一次生效 `token_signing.active_kid` 的键。
pub const TOKEN_SIGNING_ACTIVE_KID_META_KEY: &str = "auth_secrets.token_signing.active_kid";

const REVOKED_REASON_EMERGENCY_ROTATION: &str = "token_signing_emergency_rotation";

/// 启动时核对 `token_signing` 密钥状态的结果。
#[derive(Debug, Clone, Default)]
pub struct TokenSigningRotationOutcome {
    /// 上一次记录的 `active_kid`（首次记录或未变化时为 `None`）。
    pub previous_active_kid: Option<String>,
    /// 是否判定为应急轮换并已执行吊销。
    pub emergency_rotation: bool,
    /// 已删除的 Token 绑定数量。
    pub deleted_bindings: usize,
    /// 已删除的 access token 数量。
    pub deleted_access_tokens: usize,
    /// 已吊销的 refresh token 数量。
    pub revoked_refresh_tokens: usize,
    /// 需清理 `client:binding:*` 缓存的绑定哈希（`sha256(token)` 十六进制）。
    pub binding_hashes: Vec<String>,
    /// 需清理 `client:installation:*` 缓存的公钥指纹。
    pub installation_key_ids: Vec<String>,
    /// 需清理 `token:revocation_ok:*` 缓存的落库哈希。
    pub revocation_hashes: Vec<String>,
    /// 需写入 `user:logout_all:*` 标记的用户 ID。
    pub affected_user_ids: Vec<String>,
}

/// `token_signing` 密钥轮换状态存储。
#[derive(Debug, Clone)]
pub struct TokenSigningStateStorage {
    pool: PgPool,
}

impl TokenSigningStateStorage {
    /// 构造存储。
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// 核对并记录当前 `active_kid`，必要时执行应急轮换吊销。
    ///
    /// `configured_kids` 为当前运行时密钥环内全部 `kid`；`now_ms` 为毫秒时间戳。
    /// 事务通过 `db_metadata` 行锁串行化，多个实例同时启动时只有首个实例执行吊销。
    pub async fn reconcile_active_kid(
        &self,
        current_active_kid: &str,
        configured_kids: &[String],
        now_ms: i64,
    ) -> Result<TokenSigningRotationOutcome, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO db_metadata (key, value, created_ts, updated_ts) VALUES ($1, $2, $3, $3) \
             ON CONFLICT (key) DO NOTHING",
        )
        .bind(TOKEN_SIGNING_ACTIVE_KID_META_KEY)
        .bind(current_active_kid)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        let previous: String = sqlx::query_scalar("SELECT value FROM db_metadata WHERE key = $1 FOR UPDATE")
            .bind(TOKEN_SIGNING_ACTIVE_KID_META_KEY)
            .fetch_one(&mut *tx)
            .await?;
        if previous == current_active_kid {
            tx.commit().await?;
            return Ok(TokenSigningRotationOutcome::default());
        }
        if configured_kids.iter().any(|kid| kid == &previous) {
            sqlx::query("UPDATE db_metadata SET value = $2, updated_ts = $3 WHERE key = $1")
                .bind(TOKEN_SIGNING_ACTIVE_KID_META_KEY)
                .bind(current_active_kid)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(TokenSigningRotationOutcome {
                previous_active_kid: Some(previous),
                emergency_rotation: false,
                ..Default::default()
            });
        }

        #[derive(FromRow)]
        struct BindingRow {
            token_hash: String,
            key_id: String,
            token_store_hash: String,
        }
        #[derive(FromRow)]
        struct TokenRow {
            token_hash: String,
            user_id: String,
        }

        let bindings = sqlx::query_as::<_, BindingRow>(
            "DELETE FROM token_client_bindings RETURNING token_hash, key_id, token_store_hash",
        )
        .fetch_all(&mut *tx)
        .await?;
        let access_tokens = sqlx::query_as::<_, TokenRow>("DELETE FROM access_tokens RETURNING token_hash, user_id")
            .fetch_all(&mut *tx)
            .await?;
        let refresh_tokens = sqlx::query_as::<_, TokenRow>(
            "UPDATE refresh_tokens \
             SET is_revoked = TRUE, revoked_reason = $1 \
             WHERE is_revoked IS NOT TRUE \
             RETURNING token_hash, user_id",
        )
        .bind(REVOKED_REASON_EMERGENCY_ROTATION)
        .fetch_all(&mut *tx)
        .await?;

        sqlx::query("UPDATE db_metadata SET value = $2, updated_ts = $3 WHERE key = $1")
            .bind(TOKEN_SIGNING_ACTIVE_KID_META_KEY)
            .bind(current_active_kid)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let mut binding_hashes = Vec::with_capacity(bindings.len());
        let mut installation_key_ids: Vec<String> = Vec::new();
        let mut revocation_hashes: Vec<String> = Vec::new();
        let mut affected_user_ids: Vec<String> = Vec::new();
        for binding in bindings {
            binding_hashes.push(binding.token_hash);
            if !installation_key_ids.contains(&binding.key_id) {
                installation_key_ids.push(binding.key_id);
            }
            if !binding.token_store_hash.is_empty() {
                revocation_hashes.push(binding.token_store_hash);
            }
        }
        for row in access_tokens.iter().chain(refresh_tokens.iter()) {
            revocation_hashes.push(row.token_hash.clone());
            if !affected_user_ids.contains(&row.user_id) {
                affected_user_ids.push(row.user_id.clone());
            }
        }
        revocation_hashes.sort();
        revocation_hashes.dedup();
        Ok(TokenSigningRotationOutcome {
            previous_active_kid: Some(previous),
            emergency_rotation: true,
            deleted_bindings: binding_hashes.len(),
            deleted_access_tokens: access_tokens.len(),
            revoked_refresh_tokens: refresh_tokens.len(),
            binding_hashes,
            installation_key_ids,
            revocation_hashes,
            affected_user_ids,
        })
    }
}
