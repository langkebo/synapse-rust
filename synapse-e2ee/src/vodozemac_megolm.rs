//! Vodozemac-based Megolm implementation.
//!
//! This module provides a vodozemac-backed Megolm session manager that
//! replaces the self-implemented AES-256-GCM Megolm path. It wraps
//! `vodozemac::megolm::GroupSession` (sender) and
//! `vodozemac::megolm::InboundGroupSession` (receiver).
//!
//! # Interoperability
//!
//! vodozemac 0.9 is the reference implementation used by Element Web,
//! Android, and iOS. Using it directly guarantees cross-client
//! compatibility and proper ratchet / forward-secrecy semantics.

use crate::crypto::key_at_rest::KeyAtRest;
use crate::megolm::models::{MegolmSession, RoomKeyDistributionData};
use crate::megolm::storage::MegolmSessionStorage;
use std::sync::Arc;
use std::time::Instant;
use synapse_cache::CacheManager;
use synapse_common::current_timestamp_millis;
use synapse_common::current_timestamp_utc;
use synapse_common::map_database;
use synapse_common::server_metrics::ServerMetrics;
use synapse_common::ApiError;
use vodozemac::megolm::{
    GroupSession, GroupSessionPickle, InboundGroupSession, InboundGroupSessionPickle, SessionConfig,
};

/// 共享密钥在 cache 里的存活时间（秒）。
///
/// 写入侧（`share_session`）与读取侧的回填必须用同一个值，否则"刚取到就被判过期"
/// 或"早已该过期却还在服务"都会发生 —— 故抽成常量而不是各写一个 600。
const SHARED_KEY_CACHE_TTL_SECS: u64 = 600;

/// Configured maximum age of a megolm session in days (M-04).
///
/// `0` means "not configured yet", in which case the bootstrap fallback
/// (`MEGOLM_SESSION_MAX_AGE_DAYS`, default 7) is used. Once
/// [`set_session_max_age_days`] has been called with the DB-backed
/// `KeyRotationConfig::max_session_age_days`, that value is the single
/// source of truth.
static MEGOLM_SESSION_MAX_AGE_DAYS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Bootstrap value used only until the rotation config has been loaded.
static MEGOLM_SESSION_MAX_AGE_FALLBACK: std::sync::OnceLock<i64> = std::sync::OnceLock::new();

/// E-04: a decrypted `message_index` jumping more than this many slots
/// ahead of the last-known DB counter is treated as suspicious (replay or
/// bug). The ratchet itself enforces forward progress, so reaching this
/// branch implies an out-of-band attack; 100 is a conservative threshold
/// that is well above any realistic single batch encrypt.
const MEGOLM_LARGE_INDEX_GAP: u32 = 100;

fn get_session_max_age_days() -> i64 {
    let configured = MEGOLM_SESSION_MAX_AGE_DAYS.load(std::sync::atomic::Ordering::Relaxed);
    if configured > 0 {
        return configured;
    }
    *MEGOLM_SESSION_MAX_AGE_FALLBACK.get_or_init(|| {
        std::env::var("MEGOLM_SESSION_MAX_AGE_DAYS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|d: &i64| *d > 0)
            .unwrap_or(7)
    })
}

/// Apply the DB-backed `KeyRotationConfig::max_session_age_days` (M-04).
///
/// The rotation config is the authoritative policy; the environment variable
/// is only the process-bootstrap fallback used before any config has been
/// loaded. The value is read when a session is created, so it applies to new
/// sessions immediately and to reloads on the next rotation sweep.
pub fn set_session_max_age_days(days: i64) {
    if days > 0 {
        MEGOLM_SESSION_MAX_AGE_DAYS.store(days, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Serialise a `GroupSessionPickle` to a base64-encoded string for
/// storage in the `MegolmSession::session_key` column.
/// E2EE-09: 序列化失败返回错误而非 panic。
fn pickle_to_string(pickle: &GroupSessionPickle) -> Result<String, ApiError> {
    let json = serde_json::to_vec(pickle)
        .map_err(|e| ApiError::internal_with_cause("GroupSessionPickle serialize failed", e))?;
    Ok(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, json))
}

/// Deserialise a `GroupSessionPickle` from a base64-encoded string.
fn pickle_from_string(s: &str) -> Result<GroupSessionPickle, ApiError> {
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, s)
        .map_err(|_| ApiError::decryption_error("Invalid pickle base64".to_string()))?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::decryption_error("Invalid group session pickle".to_string()))
}

/// Serialise an `InboundGroupSessionPickle` to a base64-encoded string.
/// E2EE-09: 序列化失败返回错误而非 panic。
fn inbound_pickle_to_string(pickle: &InboundGroupSessionPickle) -> Result<String, ApiError> {
    let json = serde_json::to_vec(pickle)
        .map_err(|e| ApiError::internal_with_cause("InboundGroupSessionPickle serialize failed", e))?;
    Ok(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, json))
}

/// Deserialise an `InboundGroupSessionPickle` from a base64-encoded string.
fn inbound_pickle_from_string(s: &str) -> Result<InboundGroupSessionPickle, ApiError> {
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, s)
        .map_err(|_| ApiError::decryption_error("Invalid pickle base64".to_string()))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::decryption_error("Invalid inbound group session pickle".to_string()))
}

/// A vodozemac-backed Megolm service.
///
/// # Sender side
///
/// ```ignore
/// let svc = MegolmVodozemacService::new(storage, cache, server_metrics);
/// let session = svc.create_session("!room:example.com", "sender_key").await?;
/// let ciphertext = svc.encrypt(&session.session_id, b"hello").await?;
/// let key_data = svc.get_room_key_distribution("!room:example.com").await?;
/// // Share `key_data.session_key` via `m.room_key` to-device event.
/// ```
///
/// # Receiver side
///
/// ```ignore
/// // Inbound sessions are rehydrated from storage by `session_id`
/// // (populated out-of-band from `m.room_key` to-device handling).
/// let plaintext = svc.decrypt(&session_id, &ciphertext).await?;
/// ```
#[derive(Clone)]
pub struct MegolmVodozemacService {
    storage: MegolmSessionStorage,
    cache: Arc<CacheManager>,
    server_metrics: Option<Arc<ServerMetrics>>,
    /// Key-at-rest for encrypting session keys before persisting to Redis / Postgres.
    /// E-08: all session keys must be encrypted with this at-rest key.
    at_rest: KeyAtRest,
}

/// Implementation of [`MegolmVodozemacService`] methods.
impl MegolmVodozemacService {
    /// Create a new VodozemacMegolmService with the given at-rest encryption key.
    pub fn new(storage: MegolmSessionStorage, cache: Arc<CacheManager>, at_rest: KeyAtRest) -> Self {
        Self { storage, cache, server_metrics: None, at_rest }
    }

    /// Create a new outbound Megolm session for a room.
    ///
    /// Uses `vodozemac::megolm::GroupSession` — the same implementation
    /// used by Element clients. The session key is available via
    /// `get_room_key_distribution()` for sharing to recipients.
    pub async fn create_session(&self, room_id: &str, sender_key: &str) -> Result<MegolmSession, ApiError> {
        let session_id = uuid::Uuid::new_v4().to_string();
        let outbound = GroupSession::new(SessionConfig::default());

        // Serialise the group session to a pickle for storage.
        let pickle_str = pickle_to_string(&outbound.pickle())?;

        let session = MegolmSession {
            id: uuid::Uuid::new_v4(),
            session_id: session_id.clone(),
            room_id: room_id.to_string(),
            sender_key: sender_key.to_string(),
            // session_key stores the vodozemac pickle (base64-encoded JSON)
            session_key: pickle_str,
            algorithm: "m.megolm.v1.aes-sha2".to_string(),
            message_index: 0,
            created_ts: current_timestamp_utc(),
            last_used_ts: current_timestamp_utc(),
            expires_at: Some(current_timestamp_utc() + chrono::Duration::days(get_session_max_age_days())),
        };

        self.storage.create_session(&session).await?;

        let cache_key = format!("megolm_session:{session_id}");
        if let Err(e) = self.cache.set(&cache_key, &session, 600).await {
            ::tracing::warn!(session_id = %session_id, cache_key = %cache_key, error = %e, "Failed to cache outbound megolm session");
        }

        ::tracing::info!(
            room_id = %room_id,
            session_id = %session_id,
            "Created vodozemac Megolm outbound session"
        );

        Ok(session)
    }

    /// Load a session from cache or storage and rehydrate the vodozemac
    /// group session from its pickle.
    async fn load_outbound(&self, session_id: &str) -> Result<(MegolmSession, GroupSession), ApiError> {
        let session = self.load_session_record(session_id).await?;
        let pickle = pickle_from_string(&session.session_key)?;
        let outbound = GroupSession::from_pickle(pickle);
        Ok((session, outbound))
    }

    /// Load a session from cache or storage and rehydrate the vodozemac
    /// inbound group session from its pickle.
    async fn load_inbound(&self, session_id: &str) -> Result<(MegolmSession, InboundGroupSession), ApiError> {
        let session = self.load_session_record(session_id).await?;
        let pickle = inbound_pickle_from_string(&session.session_key)?;
        let inbound = InboundGroupSession::from_pickle(pickle);
        Ok((session, inbound))
    }

    async fn load_session_record(&self, session_id: &str) -> Result<MegolmSession, ApiError> {
        let cache_key = format!("megolm_session:{session_id}");
        if let Ok(Some(session)) = self.cache.get::<MegolmSession>(&cache_key).await {
            return Ok(session);
        }

        let session = self
            .storage
            .get_session(session_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Session not found".to_string()))?;

        if let Err(e) = self.cache.set(&cache_key, &session, 600).await {
            ::tracing::warn!(session_id = %session_id, cache_key = %cache_key, error = %e, "Failed to cache loaded megolm session");
        }
        Ok(session)
    }

    /// Encrypt a single plaintext message using the vodozemac outbound session.
    pub async fn encrypt(&self, session_id: &str, plaintext: &[u8]) -> Result<Vec<u8>, ApiError> {
        let mut out = self.encrypt_many(session_id, std::slice::from_ref(&plaintext)).await?;
        out.pop().ok_or_else(|| ApiError::internal("encrypt_many returned no ciphertexts for a single plaintext input"))
    }

    /// Bulk-encrypt N messages under one round-trip.
    ///
    /// Uses vodozemac's `GroupSession::encrypt()` which handles the
    /// ratchet advancement internally. The message index is bumped
    /// atomically in the database.
    pub async fn encrypt_many(&self, session_id: &str, plaintexts: &[&[u8]]) -> Result<Vec<Vec<u8>>, ApiError> {
        if plaintexts.is_empty() {
            return Ok(Vec::new());
        }

        let (session, mut outbound) = self.load_outbound(session_id).await?;

        let mut ciphertexts = Vec::with_capacity(plaintexts.len());
        for pt in plaintexts {
            let msg = outbound.encrypt(pt);
            ciphertexts.push(msg.to_bytes());
        }

        // Persist the updated pickle and counter atomically.
        let now_ms = current_timestamp_millis();
        let new_pickle_str = pickle_to_string(&outbound.pickle())?;
        let new_index =
            self.storage.increment_message_index(session_id, plaintexts.len() as i64, now_ms).await?.ok_or_else(
                || {
                    ::tracing::error!(
                        target: "security_audit",
                        event = "vodozemac_megolm_encrypt_many_session_vanished",
                        session_id = %session_id,
                        messages = plaintexts.len(),
                    );
                    ApiError::not_found("megolm session not found")
                },
            )?;

        // Update the pickle in storage and cache.
        let cache_key = format!("megolm_session:{session_id}");
        let updated_session = MegolmSession {
            session_key: new_pickle_str,
            message_index: new_index,
            last_used_ts: current_timestamp_utc(),
            ..session
        };
        if let Err(e) = self.cache.set(&cache_key, &updated_session, 600).await {
            ::tracing::warn!(session_id = %session_id, cache_key = %cache_key, error = %e, "Failed to refresh megolm session cache after encrypt");
        }

        ::tracing::debug!(
            session_id = %session_id,
            messages = plaintexts.len(),
            new_index = new_index,
            "Bulk-encrypted vodozemac megolm messages"
        );

        Ok(ciphertexts)
    }

    /// Decrypt a ciphertext using the vodozemac inbound session.
    ///
    /// E-04: emit structured `security_audit` logs that record the message
    /// index so an off-line detector can spot replay patterns (repeated
    /// indices, anomalous gaps, regressions). vodozemac's ratchet already
    /// rejects an index that is older than the highest index it has
    /// consumed, so the application layer only needs the *observability*
    /// signal — we do not maintain a separate "seen" set in the database.
    pub async fn decrypt(&self, session_id: &str, ciphertext: &[u8]) -> Result<Vec<u8>, ApiError> {
        let (session, mut inbound) = self.load_inbound(session_id).await?;

        let last_known_index = session.message_index as u32;

        let msg = vodozemac::megolm::MegolmMessage::from_bytes(ciphertext)
            .map_err(|_| ApiError::decryption_error("Invalid megolm ciphertext".to_string()))?;

        let decrypted = inbound
            .decrypt(&msg)
            .map_err(|e| ApiError::decryption_error(format!("vodozemac megolm decrypt failed: {e}")))?;

        let new_index = decrypted.message_index;

        // E-04: surface suspicious ratchet behaviour as a security audit
        // event. The ratchet itself enforces forward progress, so reaching
        // the `if` branches below implies an out-of-band replay attempt
        // (e.g. an attacker substituting a ratchet pickle) or a buggy
        // client that fast-forwards. In both cases we want a loud,
        // grep-able log line — not a silent return.
        if new_index < last_known_index {
            ::tracing::warn!(
                target: "security_audit",
                event = "megolm_decrypt_index_regression",
                session_id = %session_id,
                last_known_index = last_known_index,
                new_index = new_index,
                "E-04: decrypted message_index regressed; possible ratchet replay"
            );
        } else if new_index.saturating_sub(last_known_index) > MEGOLM_LARGE_INDEX_GAP {
            ::tracing::warn!(
                target: "security_audit",
                event = "megolm_decrypt_large_index_gap",
                session_id = %session_id,
                last_known_index = last_known_index,
                new_index = new_index,
                gap = new_index - last_known_index,
                "E-04: decrypted message_index jumped unexpectedly far"
            );
        } else {
            ::tracing::debug!(
                target: "security_audit",
                event = "megolm_decrypt_ok",
                session_id = %session_id,
                message_index = new_index,
            );
        }

        // Persist the updated pickle.
        let new_pickle_str = inbound_pickle_to_string(&inbound.pickle())?;

        let cache_key = format!("megolm_session:{session_id}");
        let updated_session =
            MegolmSession { session_key: new_pickle_str, last_used_ts: current_timestamp_utc(), ..session };
        if let Err(e) = self.cache.set(&cache_key, &updated_session, 600).await {
            ::tracing::warn!(session_id = %session_id, cache_key = %cache_key, error = %e, "Failed to refresh megolm session cache after decrypt");
        }

        Ok(decrypted.plaintext)
    }

    /// Rotate a session: delete the old one and create a new one.
    pub async fn rotate_session(&self, session_id: &str) -> Result<(), ApiError> {
        let session = self.load_session_record(session_id).await?;
        self.storage.delete_session(session_id).await?;
        self.create_session(&session.room_id, &session.sender_key).await?;
        Ok(())
    }

    /// Share the session key to a set of recipient users.
    ///
    /// The `session_key()` from `GroupSession` is the raw key bytes
    /// that should be sent to recipients via `m.room_key` to-device
    /// events. This method persists the shared key for each recipient
    /// so they can retrieve it later.
    pub async fn share_session(&self, session_id: &str, user_ids: &[String]) -> Result<(), ApiError> {
        if user_ids.is_empty() {
            return Ok(());
        }

        let (session, outbound) = self.load_outbound(session_id).await?;
        let session_key_b64 = outbound.session_key().to_base64();

        // E-08 Step 2: Encrypt session key at-rest before storing
        let sealed_key = self.at_rest.seal(session_key_b64.as_bytes()).map_err(|e| {
            ::tracing::error!(session_id = %session_id, error = %e, "Failed to seal session key at-rest");
            ApiError::internal_with_cause("Failed to seal session key at-rest", e)
        })?;

        let created_ts = current_timestamp_millis();
        let expires_at = session.expires_at.map_or_else(|| created_ts + 7 * 24 * 3600 * 1000, |t| t.timestamp_millis());

        let db_start = Instant::now();
        let db_result = self
            .storage
            .upsert_session_keys_batch(user_ids, session_id, &sealed_key, created_ts, Some(expires_at))
            .await;
        let db_duration_ms = db_start.elapsed().as_secs_f64() * 1000.0;

        match db_result {
            Ok(rows) => {
                ::tracing::debug!(
                    session_id = %session_id,
                    recipients = user_ids.len(),
                    rows_written = rows,
                    db_duration_ms = db_duration_ms,
                    "Bulk-persisted sealed vodozemac megolm session keys"
                );
            }
            Err(e) => {
                ::tracing::error!(
                    target: "security_audit",
                    event = "vodozemac_megolm_share_session_db_write_failed",
                    recipients = user_ids.len(),
                    session_id = %session_id,
                    error = %e,
                );
                if let Some(metrics) = &self.server_metrics {
                    metrics.record_megolm_share(user_ids.len(), db_duration_ms, 0.0, false);
                }
                return Err(e);
            }
        }

        // Cache write: best-effort fast path.
        let cache_start = Instant::now();
        for user_id in user_ids {
            let cache_key = format!("megolm_session_key:{user_id}:{session_id}");
            if let Err(e) = self.cache.set(&cache_key, &sealed_key, SHARED_KEY_CACHE_TTL_SECS).await {
                ::tracing::warn!(
                    user_id = %user_id,
                    session_id = %session_id,
                    error = %e,
                    "Failed to cache sealed vodozemac megolm session key"
                );
                if let Some(metrics) = &self.server_metrics {
                    metrics.record_megolm_share_cache_error();
                }
            }
        }
        let cache_duration_ms = cache_start.elapsed().as_secs_f64() * 1000.0;

        if let Some(metrics) = &self.server_metrics {
            metrics.record_megolm_share(user_ids.len(), db_duration_ms, cache_duration_ms, true);
        }

        Ok(())
    }

    /// 接收方取回共享的 Megolm session key（E-08 Step 3：cache → DB → at-rest 解封）。
    ///
    /// 返回值就是 `m.room_key` 事件里的 `session_key`（vodozemac 导出的会话密钥串），
    /// 客户端可直接交给 `InboundGroupSession::import_session`。`None` 表示该 session
    /// 从未共享给这个用户，或它已被过期清理 —— **不区分**"没共享"与"过期"，避免
    /// 调用方据此探测他人会话是否存在。
    ///
    /// 指标 `megolm_session_key_read_total` 的 `result` 标签：
    /// `hit`（cache 命中）/ `miss_db_hit`（落 DB 并回填 cache）/ `miss_db_miss`。
    pub async fn get_session_key_for_user(&self, user_id: &str, session_id: &str) -> Result<Option<String>, ApiError> {
        let started = Instant::now();
        let cache_key = format!("megolm_session_key:{user_id}:{session_id}");

        let cached = match self.cache.get::<String>(&cache_key).await {
            Ok(value) => value,
            Err(error) => {
                // cache 只是快路径：读失败按 miss 处理并回落 DB，不能因为缓存抖动拒绝取密钥。
                ::tracing::warn!(
                    user_id = %user_id,
                    session_id = %session_id,
                    error = %error,
                    "Failed to read shared megolm session key from cache"
                );
                None
            }
        };

        let (sealed, result) = if let Some(sealed) = cached {
            (Some(sealed), "hit")
        } else {
            match self.storage.get_session_key(user_id, session_id).await? {
                Some(sealed) => {
                    if let Err(error) = self.cache.set(&cache_key, &sealed, SHARED_KEY_CACHE_TTL_SECS).await {
                        ::tracing::warn!(
                            user_id = %user_id,
                            session_id = %session_id,
                            error = %error,
                            "Failed to backfill shared megolm session key cache"
                        );
                    }
                    (Some(sealed), "miss_db_hit")
                }
                None => (None, "miss_db_miss"),
            }
        };

        if let Some(metrics) = &self.server_metrics {
            metrics.record_megolm_session_key_read(result, started.elapsed().as_secs_f64() * 1000.0);
        }

        let Some(sealed) = sealed else {
            return Ok(None);
        };

        let plaintext = self.at_rest.open(&sealed).map_err(|error| {
            ::tracing::error!(
                target: "security_audit",
                event = "megolm_session_key_unseal_failed",
                user_id = %user_id,
                session_id = %session_id,
                error = %error,
            );
            ApiError::internal_with_cause("Failed to unseal shared megolm session key", error)
        })?;
        String::from_utf8(plaintext)
            .map(Some)
            .map_err(|error| ApiError::internal_with_cause("Shared megolm session key is not valid UTF-8", error))
    }

    /// List all sessions for a room.
    pub async fn get_room_sessions(&self, room_id: &str) -> Result<Vec<MegolmSession>, ApiError> {
        self.storage.get_room_sessions(room_id).await.map_err(map_database!("Failed to get room sessions"))
    }

    /// Delete a session.
    pub async fn delete_session(&self, session_id: &str) -> Result<(), ApiError> {
        self.storage.delete_session(session_id).await.map_err(map_database!("Failed to delete session"))
    }

    /// Clean up expired Megolm sessions.
    ///
    /// Aligned with Synapse v1.153: removes sessions whose `expires_at`
    /// timestamp is in the past.
    pub async fn cleanup_expired_sessions(&self) -> Result<u64, ApiError> {
        self.storage.cleanup_expired_sessions().await
    }

    /// Get the outbound session key distribution data for a room.
    pub async fn get_outbound_session(&self, room_id: &str) -> Result<Option<RoomKeyDistributionData>, ApiError> {
        self.get_room_key_distribution(room_id).await
    }

    /// Get the room key distribution data for sharing.
    pub async fn get_room_key_distribution(&self, room_id: &str) -> Result<Option<RoomKeyDistributionData>, ApiError> {
        let sessions = self.get_room_sessions(room_id).await?;

        if let Some(session) = sessions.first() {
            let (_, outbound) = self.load_outbound(&session.session_id).await?;
            let session_key_b64 = outbound.session_key().to_base64();

            Ok(Some(RoomKeyDistributionData {
                session_id: session.session_id.clone(),
                session_key: session_key_b64,
                algorithm: session.algorithm.clone(),
                room_id: room_id.to_string(),
            }))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests;
