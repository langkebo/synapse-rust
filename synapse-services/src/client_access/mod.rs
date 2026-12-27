//! 官方客户端接入控制：TJG-Client-Proof v1 校验、设备安装与 Token 绑定。
//!
//! 仅在 `client_access.mode` 为 `audit`/`app_only` 时由路由层调用；默认
//! `matrix_open` 不挂载中间件，本模块不会产生任何每请求开销。
mod attestation;
mod binding_ops;
/// Proof 协议解析与 P-256 验签。
pub mod proof;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
pub use proof::{
    key_id_for_jwk, parse_public_key_jwk, sha256_hex, verify_proof_headers, ClientProofError, ClientProofHeaders,
    VerifiedProof, ANONYMOUS_TOKEN_HASH, HEADER_ATTESTATION, HEADER_INSTALL_ID, HEADER_KEY_BACKING, HEADER_KEY_ID,
    HEADER_NONCE, HEADER_PLATFORM, HEADER_PROOF, HEADER_PROOF_VERSION, HEADER_PUBLIC_KEY, HEADER_TIMESTAMP,
    HEADER_TOKEN_HASH,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use synapse_cache::CacheManager;
use synapse_common::config::ClientAccessConfig;
pub use synapse_storage::ClientAccessStorage;
use synapse_storage::{ClientInstallation, ClientInstallationUpsert, TokenClientBinding};
const CACHE_TTL_SECS: u64 = 60;
const LAST_SEEN_THROTTLE_SECS: i64 = 300;
const INSTALLATION_CACHE_PREFIX: &str = "client:installation:";
const BINDING_CACHE_PREFIX: &str = "client:binding:";
const LAST_SEEN_CACHE_PREFIX: &str = "client:seen:";
fn record_binding_conflict(reason: &str) {
    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
        metrics.record_client_access_binding_conflict(reason);
    }
}
/// 路由语义分类，决定 `token_hash` 的期望值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofRouteKind {
    /// 登录/注册等匿名入口，期望 `token_hash = anonymous`。
    Anonymous,
    /// 普通已认证请求，期望 `token_hash = sha256(access_token)`。
    Access,
    /// 刷新 Token 请求，期望 `token_hash = sha256(refresh_token)`。
    Refresh,
}
/// 服务层错误：Proof 校验失败或内部存储/系统错误。
#[derive(Debug)]
pub enum ClientAccessError {
    /// 客户端 Proof/绑定校验失败（映射为 401/403 Matrix 错误码）。
    Proof(ClientProofError),
    /// 服务端内部错误（映射为 500）。
    Internal(String),
}
impl From<ClientProofError> for ClientAccessError {
    fn from(value: ClientProofError) -> Self {
        Self::Proof(value)
    }
}
/// 供 handler 绑定 Token 使用的已校验设备身份（放入请求 extensions）。
#[derive(Debug, Clone)]
pub struct ClientProofContext {
    /// 安装 ID。
    pub install_id: String,
    /// 公钥指纹。
    pub key_id: String,
    /// 规范化公钥 JWK JSON。
    pub public_key_jwk: String,
    /// 本次请求 Proof 中的 Token 哈希。
    pub token_hash: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedInstallation {
    install_id: String,
    user_id: String,
    key_id: String,
    public_key_jwk: String,
    algorithm: String,
    status: String,
}
impl From<&ClientInstallation> for CachedInstallation {
    fn from(row: &ClientInstallation) -> Self {
        Self {
            install_id: row.install_id.clone(),
            user_id: row.user_id.clone(),
            key_id: row.key_id.clone(),
            public_key_jwk: row.public_key_jwk.clone(),
            algorithm: row.algorithm.clone(),
            status: row.status.clone(),
        }
    }
}
impl CachedInstallation {
    fn is_active(&self) -> bool {
        self.status == "active"
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedBinding {
    install_id: String,
    key_id: String,
    token_kind: String,
}
impl From<&TokenClientBinding> for CachedBinding {
    fn from(row: &TokenClientBinding) -> Self {
        Self { install_id: row.install_id.clone(), key_id: row.key_id.clone(), token_kind: row.token_kind.clone() }
    }
}
/// Token 绑定时记录到设备安装上的客户端环境信息。
pub struct ClientBindingMetadata<'a> {
    /// 客户端平台标识。
    pub platform: &'a str,
    /// 客户端版本号。
    pub app_version: &'a str,
}
/// 客户端接入服务：组合配置、缓存与 PostgreSQL 存储。
#[derive(Clone)]
pub struct ClientAccessService {
    storage: ClientAccessStorage,
    cache: Arc<CacheManager>,
    config: ClientAccessConfig,
    http: reqwest::Client,
}
impl ClientAccessService {
    /// 构造服务。
    pub fn new(storage: ClientAccessStorage, cache: Arc<CacheManager>, config: ClientAccessConfig) -> Self {
        // 验证器请求附带 Bearer token；禁止跟随重定向，避免凭据被转发到其他主机。
        let http = synapse_common::http_client::no_redirect_client_with_timeout(Duration::from_secs(30));
        Self { storage, cache, config, http }
    }
    /// 当前配置引用。
    pub fn config(&self) -> &ClientAccessConfig {
        &self.config
    }
    /// 校验一次请求的 Proof 与设备/Token 绑定，返回可放入 extensions 的身份上下文。
    pub async fn verify_request(
        &self,
        headers: &ClientProofHeaders,
        route_kind: ProofRouteKind,
        method: &str,
        path_with_query: &str,
        access_token: Option<&str>,
        now_ms: i64,
    ) -> Result<ClientProofContext, ClientAccessError> {
        let (expected_token_hash, public_key_jwk, installation_for_seen) = match route_kind {
            ProofRouteKind::Anonymous => {
                let public_key = headers.public_key.as_deref().map(str::trim).filter(|v| !v.is_empty());
                let public_key_jwk = if let Some(encoded_key) = public_key {
                    let key_json = URL_SAFE_NO_PAD
                        .decode(encoded_key.trim_end_matches('='))
                        .map_err(|_| ClientProofError::ProofRequired("X-Tjg-Public-Key is not base64url".into()))?;
                    let key_json = String::from_utf8(key_json)
                        .map_err(|_| ClientProofError::ProofRequired("X-Tjg-Public-Key is not UTF-8 JSON".into()))?;
                    let (key_id, canonical, _) = parse_public_key_jwk(&key_json)?;
                    let header_key_id = headers.key_id.as_deref().map(str::trim).unwrap_or_default().to_string();
                    if key_id != header_key_id {
                        return Err(ClientProofError::ProofRequired(
                            "X-Tjg-Key-Id does not match X-Tjg-Public-Key".into(),
                        )
                        .into());
                    }
                    self.ensure_anonymous_installation_binding(headers, &key_id).await?;
                    canonical
                } else {
                    // 首次绑定之后，登录/注册可只带 install_id/key_id，公钥取自已存安装记录。
                    let install_id =
                        headers.install_id.as_deref().map(str::trim).filter(|v| !v.is_empty()).ok_or_else(|| {
                            ClientProofError::ProofRequired(
                                "X-Tjg-Install-Id is required when X-Tjg-Public-Key is omitted".into(),
                            )
                        })?;
                    let key_id =
                        headers.key_id.as_deref().map(str::trim).filter(|v| !v.is_empty()).ok_or_else(|| {
                            ClientProofError::ProofRequired(
                                "X-Tjg-Key-Id is required when X-Tjg-Public-Key is omitted".into(),
                            )
                        })?;
                    let existing = self.get_installation_by_key_id(key_id).await?.ok_or_else(|| {
                        ClientProofError::ProofRequired(
                            "unknown client installation; X-Tjg-Public-Key is required for first binding".into(),
                        )
                    })?;
                    if existing.install_id != install_id {
                        return Err(ClientProofError::BindingMismatch.into());
                    }
                    if !existing.is_active() {
                        return Err(ClientProofError::Revoked.into());
                    }
                    existing.public_key_jwk
                };
                (ANONYMOUS_TOKEN_HASH.to_string(), public_key_jwk, None)
            }
            ProofRouteKind::Access => {
                let token = access_token.ok_or_else(|| {
                    ClientProofError::ProofRequired("missing bearer access token for proof verification".into())
                })?;
                let token_hash = sha256_hex(token);
                let Some(binding) = self.get_binding(&token_hash).await? else {
                    return Err(self.missing_binding_error(headers).await?);
                };
                if binding.token_kind != "access" {
                    return Err(ClientProofError::BindingMismatch.into());
                }
                let installation = self.resolve_bound_installation(headers, &binding).await?;
                let jwk = installation.public_key_jwk.clone();
                (token_hash, jwk, Some(installation))
            }
            ProofRouteKind::Refresh => {
                let expected = headers
                    .token_hash
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or_else(|| {
                        ClientProofError::ProofRequired(
                            "X-Tjg-Token-Hash must be sha256(refresh_token) hex for refresh requests".into(),
                        )
                    })?
                    .to_ascii_lowercase();
                let Some(binding) = self.get_binding(&expected).await? else {
                    return Err(self.missing_binding_error(headers).await?);
                };
                if binding.token_kind != "refresh" {
                    return Err(ClientProofError::BindingMismatch.into());
                }
                let installation = self.resolve_bound_installation(headers, &binding).await?;
                let jwk = installation.public_key_jwk.clone();
                (expected, jwk, Some(installation))
            }
        };

        let verified: VerifiedProof = verify_proof_headers(
            headers,
            &public_key_jwk,
            &expected_token_hash,
            method,
            path_with_query,
            self.config.proof_max_clock_skew_seconds,
            now_ms,
        )?;

        let nonce_key = format!("client:proof:nonce:{}:{}", verified.key_id, verified.nonce);
        let ttl = Duration::from_secs(self.config.proof_nonce_ttl_seconds);
        match self.cache.claim_client_proof_nonce_strict(&nonce_key, ttl, self.config.enforce()).await {
            synapse_cache::NonceClaim::Claimed => {}
            synapse_cache::NonceClaim::Replayed => return Err(ClientProofError::Replay.into()),
            synapse_cache::NonceClaim::Unavailable => {
                tracing::error!(
                    key_id = %verified.key_id,
                    nonce = %verified.nonce,
                    "Client proof nonce store unavailable; failing closed"
                );
                return Err(ClientAccessError::Internal(
                    "client proof nonce store unavailable; retry later".to_string(),
                ));
            }
        }

        let attestation_request = attestation::AttestationRequest {
            attestation: headers.attestation.as_deref(),
            install_id: &verified.install_id,
            key_id: &verified.key_id,
            nonce: &verified.nonce,
            timestamp_ms: verified.timestamp_ms,
            now_ms,
            method,
            path_with_query,
            platform: headers.platform.as_deref().unwrap_or("unknown"),
        };
        attestation::verify_attestation(&self.http, &self.cache, &self.config, &attestation_request).await?;

        if let Some(installation) = installation_for_seen {
            self.touch_last_seen_throttled(&installation.install_id);
        }

        Ok(ClientProofContext {
            install_id: verified.install_id,
            key_id: verified.key_id,
            public_key_jwk: verified.public_key_jwk,
            token_hash: verified.token_hash,
        })
    }

    /// 匿名入口（登录/注册）检查已有安装是否吊销或公钥/安装 ID 被占用。
    async fn ensure_anonymous_installation_binding(
        &self,
        headers: &ClientProofHeaders,
        key_id: &str,
    ) -> Result<(), ClientAccessError> {
        let install_id = headers.install_id.as_deref().map(str::trim).unwrap_or_default();
        if let Some(by_key) = self.get_installation_by_key_id(key_id).await? {
            if by_key.install_id != install_id {
                record_binding_conflict("anonymous_key_conflict");
                return Err(ClientProofError::ProofRequired(
                    "public key is already bound to a different install_id".into(),
                )
                .into());
            }
            if !by_key.is_active() {
                return Err(ClientProofError::Revoked.into());
            }
        }
        let existing = self
            .storage
            .find_installation_by_install_id(install_id)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("load installation failed: {e}")))?;
        if let Some(existing) = existing {
            if existing.key_id != key_id {
                record_binding_conflict("anonymous_install_conflict");
                return Err(ClientProofError::ProofRequired(
                    "install_id is already bound to another public key".into(),
                )
                .into());
            }
            if existing.status != "active" {
                return Err(ClientProofError::Revoked.into());
            }
        }
        Ok(())
    }

    async fn resolve_bound_installation(
        &self,
        headers: &ClientProofHeaders,
        binding: &CachedBinding,
    ) -> Result<CachedInstallation, ClientAccessError> {
        let install_id = headers.install_id.as_deref().map(str::trim).unwrap_or_default();
        let key_id = headers.key_id.as_deref().map(str::trim).unwrap_or_default();
        if binding.install_id != install_id || binding.key_id != key_id {
            record_binding_conflict("token_binding_mismatch");
            return Err(ClientProofError::BindingMismatch.into());
        }
        let Some(installation) = self.get_installation_by_key_id(&binding.key_id).await? else {
            record_binding_conflict("missing_installation");
            return Err(ClientProofError::BindingMismatch.into());
        };
        if installation.install_id != binding.install_id {
            record_binding_conflict("installation_mismatch");
            return Err(ClientProofError::BindingMismatch.into());
        }
        if !installation.is_active() {
            return Err(ClientProofError::Revoked.into());
        }
        Ok(installation)
    }

    /// 绑定缺失时优先识别"设备已吊销"，否则返回绑定不匹配。
    async fn missing_binding_error(
        &self,
        headers: &ClientProofHeaders,
    ) -> Result<ClientAccessError, ClientAccessError> {
        if let Some(key_id) = headers.key_id.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
            if let Some(installation) = self.get_installation_by_key_id(key_id).await? {
                if !installation.is_active() {
                    return Ok(ClientProofError::Revoked.into());
                }
            }
        }
        record_binding_conflict("missing_binding");
        Ok(ClientProofError::BindingMismatch.into())
    }

    /// 从缓存或数据库读取安装记录。
    async fn get_installation_by_key_id(&self, key_id: &str) -> Result<Option<CachedInstallation>, ClientAccessError> {
        let cache_key = format!("{INSTALLATION_CACHE_PREFIX}{key_id}");
        if let Some(raw) = self.cache.get_raw_shared(&cache_key).await {
            match serde_json::from_str::<CachedInstallation>(&raw) {
                Ok(parsed) => return Ok(Some(parsed)),
                Err(error) => {
                    tracing::debug!(%error, key_id = %key_id, "invalid cached client installation; reloading from storage");
                }
            }
        }
        let row = self
            .storage
            .find_installation_by_key_id(key_id)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("load installation failed: {e}")))?;
        if let Some(row) = &row {
            let cached = CachedInstallation::from(row);
            match serde_json::to_string(&cached) {
                Ok(raw) => self.cache.set_raw(&cache_key, &raw, CACHE_TTL_SECS).await,
                Err(error) => tracing::warn!(%error, key_id = %key_id, "encode client installation cache failed"),
            }
            return Ok(Some(cached));
        }
        Ok(None)
    }

    async fn get_binding(&self, token_hash: &str) -> Result<Option<CachedBinding>, ClientAccessError> {
        let cache_key = format!("{BINDING_CACHE_PREFIX}{token_hash}");
        if let Some(raw) = self.cache.get_raw_shared(&cache_key).await {
            match serde_json::from_str::<CachedBinding>(&raw) {
                Ok(parsed) => return Ok(Some(parsed)),
                Err(error) => {
                    tracing::debug!(%error, token_hash = %token_hash, "invalid cached token binding; reloading from storage");
                }
            }
        }
        let row = self
            .storage
            .find_binding(token_hash)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("load token binding failed: {e}")))?;
        if let Some(row) = &row {
            let cached = CachedBinding::from(row);
            match serde_json::to_string(&cached) {
                Ok(raw) => self.cache.set_raw(&cache_key, &raw, CACHE_TTL_SECS).await,
                Err(error) => tracing::warn!(%error, "encode token binding cache failed"),
            }
            return Ok(Some(cached));
        }
        Ok(None)
    }

    fn touch_last_seen_throttled(&self, install_id: &str) {
        let cache = self.cache.clone();
        let storage = self.storage.clone();
        let install_id = install_id.to_string();
        let marker_key = format!("{LAST_SEEN_CACHE_PREFIX}{install_id}");
        tokio::spawn(async move {
            if cache.get_raw_shared(&marker_key).await.is_some() {
                return;
            }
            cache.set_raw(&marker_key, "1", LAST_SEEN_THROTTLE_SECS as u64).await;
            if let Err(error) = storage.touch_last_seen(&install_id, LAST_SEEN_THROTTLE_SECS).await {
                tracing::debug!(%error, install_id = %install_id, "client installation last_seen update failed");
            }
        });
    }

    /// 登录/注册/刷新成功后写入设备安装与 Token 绑定。
    pub async fn bind_issued_tokens(
        &self,
        proof: &ClientProofContext,
        user_id: &str,
        device_id: &str,
        metadata: ClientBindingMetadata<'_>,
        tokens: &[(&str, &str)],
    ) -> Result<(), ClientAccessError> {
        let storage = self.storage.clone();
        let input = ClientInstallationUpsert {
            install_id: proof.install_id.clone(),
            user_id: user_id.to_string(),
            platform: metadata.platform.to_string(),
            app_version: metadata.app_version.to_string(),
            key_id: proof.key_id.clone(),
            public_key_jwk: proof.public_key_jwk.clone(),
            algorithm: "ES256".to_string(),
        };
        let upserted = storage
            .upsert_installation(&input)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("upsert client installation failed: {e}")))?;
        if !upserted {
            record_binding_conflict("upsert_conflict");
            return Err(ClientProofError::BindingMismatch.into());
        }
        let cached_installation = CachedInstallation {
            install_id: proof.install_id.clone(),
            user_id: user_id.to_string(),
            key_id: proof.key_id.clone(),
            public_key_jwk: proof.public_key_jwk.clone(),
            algorithm: "ES256".to_string(),
            status: "active".to_string(),
        };
        let installation_key = format!("{INSTALLATION_CACHE_PREFIX}{}", proof.key_id);
        match serde_json::to_string(&cached_installation) {
            Ok(raw) => self.cache.set_raw(&installation_key, &raw, CACHE_TTL_SECS).await,
            Err(error) => tracing::warn!(%error, "encode client installation cache failed"),
        }
        let signing_kid = synapse_common::auth_secrets_runtime::token_signing_active_kid();
        for (raw_token, kind) in tokens {
            let token_hash = sha256_hex(raw_token);
            let token_store_hash = synapse_common::crypto::hash_token(raw_token);
            storage
                .bind_token(
                    &token_hash,
                    &proof.install_id,
                    &proof.key_id,
                    kind,
                    signing_kid.as_deref(),
                    &token_store_hash,
                    user_id,
                    device_id,
                )
                .await
                .map_err(|e| ClientAccessError::Internal(format!("bind token failed: {e}")))?;
            let cached = CachedBinding {
                install_id: proof.install_id.clone(),
                key_id: proof.key_id.clone(),
                token_kind: (*kind).to_string(),
            };
            let binding_key = format!("{BINDING_CACHE_PREFIX}{token_hash}");
            match serde_json::to_string(&cached) {
                Ok(raw) => self.cache.set_raw(&binding_key, &raw, CACHE_TTL_SECS).await,
                Err(error) => tracing::warn!(%error, "encode token binding cache failed"),
            }
        }
        Ok(())
    }

    /// Refresh 场景：按当前会话所属用户写入轮换后的新 Token 绑定。
    ///
    /// 同一设备可登录多个账号，因此归属用户必须取自本次 refresh token 的会话，
    /// 不能复用安装记录的首次绑定账号。
    pub async fn bind_refreshed_tokens(
        &self,
        proof: &ClientProofContext,
        user_id: &str,
        device_id: &str,
        platform: &str,
        app_version: &str,
        tokens: &[(&str, &str)],
    ) -> Result<(), ClientAccessError> {
        let existing = self
            .storage
            .find_installation_by_key_id(&proof.key_id)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("load installation failed: {e}")))?;
        let Some(existing) = existing else {
            record_binding_conflict("missing_installation");
            return Err(ClientProofError::BindingMismatch.into());
        };
        if existing.install_id != proof.install_id || existing.status != "active" {
            return Err(ClientProofError::Revoked.into());
        }
        let platform = if platform.is_empty() || platform == "unknown" { existing.platform.as_str() } else { platform };
        let app_version = if app_version.is_empty() || app_version == "unknown" {
            existing.app_version.as_str()
        } else {
            app_version
        };
        self.bind_issued_tokens(proof, user_id, device_id, ClientBindingMetadata { platform, app_version }, tokens)
            .await
    }

    /// 删除单个原始 Token 的绑定（登出、Refresh Token 轮换）。
    pub async fn unbind_token(&self, raw_token: &str) -> Result<(), ClientAccessError> {
        let token_hash = sha256_hex(raw_token);
        self.storage
            .delete_binding(&token_hash)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("delete token binding failed: {e}")))?;
        self.cache.delete(&format!("{BINDING_CACHE_PREFIX}{token_hash}")).await;
        Ok(())
    }

    /// 列出设备安装记录。
    pub async fn list_installations(
        &self,
        user_id: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ClientInstallation>, ClientAccessError> {
        self.storage
            .list_installations(user_id, limit, offset)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("list client installations failed: {e}")))
    }

    /// 统计设备安装数量。
    pub async fn count_installations(&self, user_id: Option<&str>) -> Result<i64, ClientAccessError> {
        self.storage
            .count_installations(user_id)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("count client installations failed: {e}")))
    }

    /// 吊销设备安装并清理缓存与绑定；返回被吊销的安装记录（未命中时为 `None`）。
    ///
    /// 同时失效 `client:installation:*` 与全部 `client:binding:*` 缓存（含跨实例广播），
    /// 不依赖 60 秒 TTL 兜底。
    pub async fn revoke_installation(
        &self,
        install_id: &str,
        reason: &str,
    ) -> Result<Option<ClientInstallation>, ClientAccessError> {
        let existing = self
            .storage
            .find_installation_by_install_id(install_id)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("load installation failed: {e}")))?;
        let Some(existing) = existing else {
            return Ok(None);
        };
        let (_revoked, binding_hashes) = self
            .storage
            .revoke_installation(install_id, reason)
            .await
            .map_err(|e| ClientAccessError::Internal(format!("revoke installation failed: {e}")))?;
        let mut keys: Vec<String> = binding_hashes.iter().map(|hash| format!("{BINDING_CACHE_PREFIX}{hash}")).collect();
        keys.push(format!("{INSTALLATION_CACHE_PREFIX}{}", existing.key_id));
        self.cache.delete_batch(&keys).await;
        Ok(Some(existing))
    }
}
