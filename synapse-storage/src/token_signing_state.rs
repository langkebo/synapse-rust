//! `auth_secrets.token_signing` 密钥轮换状态存储与应急轮换吊销。
//!
//! 将最近一次生效的 `active_kid` 与密钥环内全部 `kid` 持久化在 `db_metadata`；启动时
//! 按密钥环集合差异对账：
//! - `active_kid` 变化且旧 `active_kid` 仍在密钥环中 → 正常轮换，仅更新记录，旧 `kid`
//!   签发的会话题票继续可校验；
//! - `active_kid` 变化且旧 `active_kid` 已从密钥环移除 → 应急轮换，在同一事务内删除
//!   全部 `token_client_bindings`、显式吊销全部 access token（保留行并写入黑名单）并
//!   吊销全部 refresh token（全局强制重新登录），随后更新记录；
//! - 仅移除非 active 的旧 `kid` → 定向清理该 `kid` 对应的绑定及其关联 access/refresh
//!   token（旧 access token 已无法验签，绑定会话不再允许 refresh 换新 access）。
//!
//! 事务提交后由调用方清理缓存并写入审计记录。

use sqlx::{FromRow, PgPool};
use std::collections::HashSet;

/// `db_metadata` 中记录最近一次生效 `token_signing.active_kid` 的键。
pub const TOKEN_SIGNING_ACTIVE_KID_META_KEY: &str = "auth_secrets.token_signing.active_kid";
/// `db_metadata` 中记录最近一次密钥环全部 `kid` 的键（逗号分隔）。
pub const TOKEN_SIGNING_CONFIGURED_KIDS_META_KEY: &str = "auth_secrets.token_signing.configured_kids";

const REVOKED_REASON_EMERGENCY_ROTATION: &str = "token_signing_emergency_rotation";
const REVOKED_REASON_KID_REMOVED: &str = "token_signing_kid_removed";

/// 启动时核对 `token_signing` 密钥状态的结果。
#[derive(Debug, Clone, Default)]
pub struct TokenSigningRotationOutcome {
    /// 上一次记录的 `active_kid`（首次记录或未变化时为 `None`）。
    pub previous_active_kid: Option<String>,
    /// 是否判定为应急轮换并已执行全量吊销。
    pub emergency_rotation: bool,
    /// 本次从密钥环移除的 `kid`（即使 `active_kid` 未变化也会触发定向清理）。
    pub removed_kids: Vec<String>,
    /// 已删除的 Token 绑定数量。
    pub deleted_bindings: usize,
    /// 已显式吊销的 access token 数量。
    pub revoked_access_tokens: usize,
    /// 已吊销的 refresh token 数量。
    pub revoked_refresh_tokens: usize,
    /// 需清理 `client:binding:*` 缓存的绑定哈希（`sha256(token)` 十六进制）。
    pub binding_hashes: Vec<String>,
    /// 需清理 `client:installation:*` 缓存的公钥指纹。
    pub installation_key_ids: Vec<String>,
    /// 需清理 `token:revocation_ok:*` 缓存的落库哈希。
    pub revocation_hashes: Vec<String>,
    /// 需写入 `user:logout_all:*` 标记的用户 ID（仅应急轮换使用）。
    pub affected_user_ids: Vec<String>,
}

/// 事务内记录结果的累计器。
#[derive(Default)]
struct CleanupCollector {
    deleted_bindings: usize,
    revoked_access_tokens: usize,
    revoked_refresh_tokens: usize,
    binding_hashes: Vec<String>,
    installation_key_ids: Vec<String>,
    revocation_hashes: Vec<String>,
    affected_user_ids: Vec<String>,
}

impl CleanupCollector {
    fn push_key_id(&mut self, key_id: &str) {
        if !key_id.is_empty() && !self.installation_key_ids.iter().any(|existing| existing == key_id) {
            self.installation_key_ids.push(key_id.to_string());
        }
    }

    fn push_revocation_hash(&mut self, hash: &str) {
        if !hash.is_empty() && !self.revocation_hashes.iter().any(|existing| existing == hash) {
            self.revocation_hashes.push(hash.to_string());
        }
    }

    fn push_user_id(&mut self, user_id: &str) {
        if !user_id.is_empty() && !self.affected_user_ids.iter().any(|existing| existing == user_id) {
            self.affected_user_ids.push(user_id.to_string());
        }
    }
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

    async fn write_metadata(
        conn: &mut sqlx::PgConnection,
        key: &str,
        value: &str,
        now_ms: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query!(
            r#"INSERT INTO db_metadata (key, value, created_ts, updated_ts) VALUES ($1, $2, $3, $3)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_ts = EXCLUDED.updated_ts"#,
            key,
            value,
            now_ms,
        )
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// 应急轮换：吊销全部会话、清空全部绑定。
    async fn revoke_all_sessions(
        tx: &mut sqlx::PgConnection,
        reason: &str,
        collector: &mut CleanupCollector,
        clear_installations: bool,
    ) -> Result<(), sqlx::Error> {
        let bindings = sqlx::query_as!(
            BindingRow,
            "DELETE FROM token_client_bindings RETURNING token_hash, key_id, token_store_hash"
        )
        .fetch_all(&mut *tx)
        .await?;
        for binding in bindings {
            collector.deleted_bindings += 1;
            collector.binding_hashes.push(binding.token_hash);
            if clear_installations {
                collector.push_key_id(&binding.key_id);
            }
            collector.push_revocation_hash(&binding.token_store_hash);
        }

        // 黑名单兜底：即使后续 access_tokens 行被清理/跨实例缓存仍能拒绝旧 token。
        sqlx::query!(
            r#"INSERT INTO token_blacklist
             (token_hash, token, token_type, user_id, is_revoked, expires_at, reason)
             SELECT token_hash, NULL, 'access', user_id, TRUE, NULLIF(expires_at, 0), $1
             FROM access_tokens WHERE is_revoked IS NOT TRUE
             ON CONFLICT (token_hash) DO NOTHING"#,
            reason
        )
        .execute(&mut *tx)
        .await?;
        let access_tokens = sqlx::query_as!(
            TokenRow,
            r#"UPDATE access_tokens SET is_revoked = TRUE WHERE is_revoked IS NOT TRUE
             RETURNING token_hash, user_id"#
        )
        .fetch_all(&mut *tx)
        .await?;
        let refresh_tokens = sqlx::query_as!(
            TokenRow,
            r#"UPDATE refresh_tokens SET is_revoked = TRUE, revoked_reason = $1
             WHERE is_revoked IS NOT TRUE RETURNING token_hash, user_id"#,
            reason
        )
        .fetch_all(&mut *tx)
        .await?;

        for row in access_tokens.iter().chain(refresh_tokens.iter()) {
            collector.push_revocation_hash(&row.token_hash);
            collector.push_user_id(&row.user_id);
        }
        collector.revoked_access_tokens += access_tokens.len();
        collector.revoked_refresh_tokens += refresh_tokens.len();
        Ok(())
    }

    /// 仅移除非 active 旧 kid：定向清理该 kid 对应的绑定与关联 token。
    async fn revoke_kid_sessions(
        tx: &mut sqlx::PgConnection,
        removed_kids: &[String],
        collector: &mut CleanupCollector,
    ) -> Result<(), sqlx::Error> {
        let bindings = sqlx::query_as!(
            BindingRow,
            r#"DELETE FROM token_client_bindings WHERE signing_kid = ANY($1::TEXT[])
             RETURNING token_hash, key_id, token_store_hash"#,
            removed_kids
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut store_hashes: Vec<String> = Vec::new();
        for binding in bindings {
            collector.deleted_bindings += 1;
            collector.binding_hashes.push(binding.token_hash);
            if !binding.token_store_hash.is_empty() && !store_hashes.contains(&binding.token_store_hash) {
                store_hashes.push(binding.token_store_hash.clone());
            }
            collector.push_revocation_hash(&binding.token_store_hash);
        }
        if store_hashes.is_empty() {
            return Ok(());
        }

        sqlx::query!(
            r#"INSERT INTO token_blacklist
             (token_hash, token, token_type, user_id, is_revoked, expires_at, reason)
             SELECT token_hash, NULL, 'access', user_id, TRUE, NULLIF(expires_at, 0), $2
             FROM access_tokens WHERE token_hash = ANY($1::TEXT[]) AND is_revoked IS NOT TRUE
             ON CONFLICT (token_hash) DO NOTHING"#,
            &store_hashes,
            REVOKED_REASON_KID_REMOVED,
        )
        .execute(&mut *tx)
        .await?;
        let access_tokens = sqlx::query_as!(
            TokenRow,
            r#"UPDATE access_tokens SET is_revoked = TRUE
             WHERE token_hash = ANY($1::TEXT[]) AND is_revoked IS NOT TRUE
             RETURNING token_hash, user_id"#,
            &store_hashes
        )
        .fetch_all(&mut *tx)
        .await?;
        let refresh_tokens = sqlx::query_as!(
            TokenRow,
            r#"UPDATE refresh_tokens SET is_revoked = TRUE, revoked_reason = $2
             WHERE token_hash = ANY($1::TEXT[]) AND is_revoked IS NOT TRUE
             RETURNING token_hash, user_id"#,
            &store_hashes,
            REVOKED_REASON_KID_REMOVED,
        )
        .fetch_all(&mut *tx)
        .await?;
        for row in access_tokens.iter().chain(refresh_tokens.iter()) {
            collector.push_revocation_hash(&row.token_hash);
        }
        collector.revoked_access_tokens += access_tokens.len();
        collector.revoked_refresh_tokens += refresh_tokens.len();
        Ok(())
    }

    /// 核对并记录当前 `active_kid` 与密钥环集合，必要时执行吊销清理。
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
        sqlx::query!(
            r#"INSERT INTO db_metadata (key, value, created_ts, updated_ts) VALUES ($1, $2, $3, $3)
             ON CONFLICT (key) DO NOTHING"#,
            TOKEN_SIGNING_ACTIVE_KID_META_KEY,
            current_active_kid,
            now_ms,
        )
        .execute(&mut *tx)
        .await?;
        let previous: String = sqlx::query_scalar!(
            "SELECT value FROM db_metadata WHERE key = $1 FOR UPDATE",
            TOKEN_SIGNING_ACTIVE_KID_META_KEY
        )
        .fetch_one(&mut *tx)
        .await?;

        let configured_value = configured_kids.join(",");
        let previous_kids_row: Option<String> =
            sqlx::query_scalar!("SELECT value FROM db_metadata WHERE key = $1", TOKEN_SIGNING_CONFIGURED_KIDS_META_KEY)
                .fetch_optional(&mut *tx)
                .await?;
        let current_set: HashSet<&str> = configured_kids.iter().map(String::as_str).collect();
        let removed_kids: Vec<String> = previous_kids_row
            .as_deref()
            .map(|value| {
                value
                    .split(',')
                    .filter(|kid| !kid.is_empty())
                    .filter(|kid| !current_set.contains(kid))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let active_removed = previous != current_active_kid && !current_set.contains(previous.as_str());
        let previous_active_kid = (previous != current_active_kid).then_some(previous);
        let merged = &mut *tx;

        if active_removed {
            let mut collector = CleanupCollector::default();
            Self::revoke_all_sessions(merged, REVOKED_REASON_EMERGENCY_ROTATION, &mut collector, true).await?;
            Self::write_metadata(merged, TOKEN_SIGNING_ACTIVE_KID_META_KEY, current_active_kid, now_ms).await?;
            Self::write_metadata(merged, TOKEN_SIGNING_CONFIGURED_KIDS_META_KEY, &configured_value, now_ms).await?;
            tx.commit().await?;
            return Ok(TokenSigningRotationOutcome {
                previous_active_kid,
                emergency_rotation: true,
                removed_kids,
                deleted_bindings: collector.deleted_bindings,
                revoked_access_tokens: collector.revoked_access_tokens,
                revoked_refresh_tokens: collector.revoked_refresh_tokens,
                binding_hashes: collector.binding_hashes,
                installation_key_ids: collector.installation_key_ids,
                revocation_hashes: collector.revocation_hashes,
                affected_user_ids: collector.affected_user_ids,
            });
        }

        let mut collector = CleanupCollector::default();
        if !removed_kids.is_empty() {
            Self::revoke_kid_sessions(merged, &removed_kids, &mut collector).await?;
        }
        if previous_active_kid.is_some() || previous_kids_row.as_deref() != Some(configured_value.as_str()) {
            Self::write_metadata(merged, TOKEN_SIGNING_CONFIGURED_KIDS_META_KEY, &configured_value, now_ms).await?;
        }
        if previous_active_kid.is_some() {
            Self::write_metadata(merged, TOKEN_SIGNING_ACTIVE_KID_META_KEY, current_active_kid, now_ms).await?;
        }
        tx.commit().await?;

        Ok(TokenSigningRotationOutcome {
            previous_active_kid,
            emergency_rotation: false,
            removed_kids,
            deleted_bindings: collector.deleted_bindings,
            revoked_access_tokens: collector.revoked_access_tokens,
            revoked_refresh_tokens: collector.revoked_refresh_tokens,
            binding_hashes: collector.binding_hashes,
            installation_key_ids: collector.installation_key_ids,
            revocation_hashes: collector.revocation_hashes,
            affected_user_ids: collector.affected_user_ids,
        })
    }
}
