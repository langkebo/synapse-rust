//! Sealed sender, relay tokens and metadata minimization PoC (Top 10 #8).
//!
//! The homeserver only sees an opaque relay token, an ephemeral X25519 public
//! key and a fixed-bucket padded ciphertext. Sender identity, room and event
//! type live inside the encrypted payload and are only recoverable by the
//! recipient (or by moderators through an explicit user-initiated abuse report).
//!
//! Security properties covered by tests:
//! - relay tokens are stored hashed, single/multi use, short-lived, scoped to
//!   room + recipient, revocable and rate-limited;
//! - sealed envelopes hide the sender from wire contents and server logs;
//! - replayed, expired, revoked, cross-room and cross-recipient deliveries fail
//!   closed.

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use chacha20poly1305::aead::{Aead as _, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit as _, Nonce};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use rand::TryRngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, VecDeque};
use thiserror::Error;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};
use zeroize::Zeroize as _;

/// Length of an opaque relay token in bytes.
pub const RELAY_TOKEN_BYTES: usize = 32;
/// Fixed padding bucket for sealed ciphertexts (bytes).
pub const SEALED_PADDING_BUCKET: usize = 256;
/// Maximum serialized sealed payload size before padding.
pub const SEALED_MAX_PLAINTEXT_LEN: usize = 64 * 1024;
/// Default relay token issuance rate limit per room window.
pub const DEFAULT_TOKENS_PER_WINDOW: u32 = 60;
/// Default relay token rate limit window in milliseconds.
pub const DEFAULT_TOKEN_WINDOW_MS: i64 = 60_000;
const SEALED_VERSION: u8 = 1;

/// Errors produced by relay token issuance, redemption and sealed envelopes.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SealedSenderError {
    /// OS randomness was unavailable.
    #[error("sealed sender randomness unavailable")]
    RandomnessUnavailable,
    /// A required field was empty.
    #[error("sealed sender field is empty: {0}")]
    EmptyField(&'static str),
    /// Token lifetime was not positive.
    #[error("relay token ttl must be positive")]
    InvalidTtl,
    /// Token max uses was zero.
    #[error("relay token max uses must be positive")]
    InvalidMaxUses,
    /// Issuance rate limit exceeded for the room.
    #[error("relay token issuance rate limited for room")]
    RateLimited,
    /// Token was unknown or malformed.
    #[error("unknown relay token")]
    UnknownToken,
    /// Token was revoked.
    #[error("relay token revoked")]
    TokenRevoked,
    /// Token was expired.
    #[error("relay token expired")]
    TokenExpired,
    /// Token was already fully consumed.
    #[error("relay token already consumed")]
    TokenConsumed,
    /// Token does not match the requested room/recipient scope.
    #[error("relay token scope mismatch: {0}")]
    ScopeMismatch(&'static str),
    /// Recipient public key was all-zero.
    #[error("invalid recipient public key")]
    InvalidRecipientKey,
    /// Recipient has not published a sealed-sender public key.
    #[error("recipient sealed sender key not found")]
    RecipientKeyNotFound,
    /// Recipient inbox reached its configured bound.
    #[error("recipient sealed sender inbox is full")]
    InboxFull,
    /// In-memory sealed sender state lock was poisoned.
    #[error("sealed sender state unavailable")]
    StateUnavailable,
    /// Payload exceeded the maximum allowed size.
    #[error("sealed payload too large: max {max} bytes")]
    PayloadTooLarge {
        /// Maximum size.
        max: usize,
    },
    /// Envelope was structurally malformed.
    #[error("malformed sealed envelope: {0}")]
    MalformedEnvelope(&'static str),
    /// AEAD decryption failed (tampered, wrong key or wrong token binding).
    #[error("sealed envelope decryption failed")]
    DecryptionFailed,
    /// Crypto backend refused the operation.
    #[error("sealed sender crypto error: {0}")]
    CryptoFailed(&'static str),
}

/// Public identity of an issued relay token. The plaintext token is returned
/// once to the sender; only its SHA-256 hash is retained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedRelayToken {
    /// Opaque bearer token (base64url, no padding).
    pub token: String,
    /// Public identifier for revocation/logging.
    pub token_id: String,
    /// Expiry timestamp in milliseconds.
    pub expires_at_ms: i64,
}

/// Successful redemption result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedeemedRelay {
    /// Public token identifier for metadata-minimized delivery logs.
    pub token_id: String,
    /// Remaining uses after this redemption.
    pub remaining_uses: u32,
}

#[derive(Debug, Clone)]
struct RelayTokenRecord {
    recipient_user_id: String,
    room_id: String,
    expires_at_ms: i64,
    max_uses: u32,
    uses: u32,
    revoked: bool,
}

fn token_hash(token: &str) -> Result<[u8; 32], SealedSenderError> {
    let decoded = URL_SAFE_NO_PAD.decode(token).map_err(|_| SealedSenderError::UnknownToken)?;
    if decoded.len() != RELAY_TOKEN_BYTES {
        return Err(SealedSenderError::UnknownToken);
    }
    Ok(Sha256::digest(&decoded).into())
}

fn check_record_usable(record: &RelayTokenRecord, now_ms: i64) -> Result<(), SealedSenderError> {
    if record.revoked {
        return Err(SealedSenderError::TokenRevoked);
    }
    if now_ms >= record.expires_at_ms {
        return Err(SealedSenderError::TokenExpired);
    }
    if record.uses >= record.max_uses {
        return Err(SealedSenderError::TokenConsumed);
    }
    Ok(())
}

/// In-memory relay token store keyed by SHA-256(token).
#[derive(Debug)]
pub struct RelayTokenStore {
    records: HashMap<[u8; 32], RelayTokenRecord>,
    ids: HashMap<String, [u8; 32]>,
    issued_per_room: HashMap<String, VecDeque<i64>>,
    max_per_window: u32,
    window_ms: i64,
}

impl Default for RelayTokenStore {
    fn default() -> Self {
        Self::new()
    }
}

impl RelayTokenStore {
    /// Create a store with the default per-room issuance rate limit.
    pub fn new() -> Self {
        Self::with_rate_limit(DEFAULT_TOKENS_PER_WINDOW, DEFAULT_TOKEN_WINDOW_MS)
    }

    /// Create a store with a custom per-room issuance rate limit.
    pub fn with_rate_limit(max_per_window: u32, window_ms: i64) -> Self {
        Self {
            records: HashMap::new(),
            ids: HashMap::new(),
            issued_per_room: HashMap::new(),
            max_per_window: max_per_window.max(1),
            window_ms: window_ms.max(1),
        }
    }

    /// Issue a relay token scoped to `room_id` and `recipient_user_id`.
    pub fn issue(
        &mut self,
        recipient_user_id: &str,
        room_id: &str,
        now_ms: i64,
        ttl_ms: i64,
        max_uses: u32,
    ) -> Result<IssuedRelayToken, SealedSenderError> {
        if recipient_user_id.is_empty() {
            return Err(SealedSenderError::EmptyField("recipient_user_id"));
        }
        if room_id.is_empty() {
            return Err(SealedSenderError::EmptyField("room_id"));
        }
        if ttl_ms <= 0 {
            return Err(SealedSenderError::InvalidTtl);
        }
        if max_uses == 0 {
            return Err(SealedSenderError::InvalidMaxUses);
        }
        let issued = self.issued_per_room.entry(room_id.to_string()).or_default();
        while issued.front().is_some_and(|ts| now_ms.saturating_sub(*ts) >= self.window_ms) {
            issued.pop_front();
        }
        if issued.len() >= self.max_per_window as usize {
            return Err(SealedSenderError::RateLimited);
        }
        issued.push_back(now_ms);

        let mut token_bytes = [0u8; RELAY_TOKEN_BYTES];
        OsRng.try_fill_bytes(&mut token_bytes).map_err(|_| SealedSenderError::RandomnessUnavailable)?;
        let token = URL_SAFE_NO_PAD.encode(token_bytes);
        let hash: [u8; 32] = Sha256::digest(token_bytes).into();
        let token_id = URL_SAFE_NO_PAD.encode(&hash[..16]);
        token_bytes.zeroize();

        self.records.insert(
            hash,
            RelayTokenRecord {
                recipient_user_id: recipient_user_id.to_string(),
                room_id: room_id.to_string(),
                expires_at_ms: now_ms.saturating_add(ttl_ms),
                max_uses,
                uses: 0,
                revoked: false,
            },
        );
        self.ids.insert(token_id.clone(), hash);
        Ok(IssuedRelayToken { token, token_id, expires_at_ms: now_ms.saturating_add(ttl_ms) })
    }

    /// Revoke a token by public token ID; further redemptions fail closed.
    pub fn revoke(&mut self, token_id: &str) -> Result<(), SealedSenderError> {
        let hash = self.ids.get(token_id).ok_or(SealedSenderError::UnknownToken)?;
        let record = self.records.get_mut(hash).ok_or(SealedSenderError::UnknownToken)?;
        record.revoked = true;
        Ok(())
    }

    /// Revoke a token only when it belongs to `recipient_user_id`.
    pub fn revoke_for_recipient(&mut self, token_id: &str, recipient_user_id: &str) -> Result<(), SealedSenderError> {
        let hash = self.ids.get(token_id).ok_or(SealedSenderError::UnknownToken)?;
        let record = self.records.get_mut(hash).ok_or(SealedSenderError::UnknownToken)?;
        if record.recipient_user_id != recipient_user_id {
            return Err(SealedSenderError::ScopeMismatch("recipient"));
        }
        record.revoked = true;
        Ok(())
    }

    /// Redeem a relay token for a delivery to `recipient_user_id` in `room_id`.
    pub fn redeem(
        &mut self,
        token: &str,
        room_id: &str,
        recipient_user_id: &str,
        now_ms: i64,
    ) -> Result<RedeemedRelay, SealedSenderError> {
        let hash = token_hash(token)?;
        let record = self.records.get_mut(&hash).ok_or(SealedSenderError::UnknownToken)?;
        check_record_usable(record, now_ms)?;
        if record.room_id != room_id {
            return Err(SealedSenderError::ScopeMismatch("room"));
        }
        if record.recipient_user_id != recipient_user_id {
            return Err(SealedSenderError::ScopeMismatch("recipient"));
        }
        record.uses += 1;
        let token_id = self
            .ids
            .iter()
            .find_map(|(id, h)| if h == &hash { Some(id.clone()) } else { None })
            .ok_or(SealedSenderError::UnknownToken)?;
        Ok(RedeemedRelay { token_id, remaining_uses: record.max_uses - record.uses })
    }

    /// Read the room/recipient scope of a currently usable token without
    /// consuming a use. Delivery uses this to check inbox capacity before the
    /// token is atomically redeemed.
    pub fn peek_delivery_scope(&self, token: &str, now_ms: i64) -> Result<(String, String), SealedSenderError> {
        let hash = token_hash(token)?;
        let record = self.records.get(&hash).ok_or(SealedSenderError::UnknownToken)?;
        check_record_usable(record, now_ms)?;
        Ok((record.room_id.clone(), record.recipient_user_id.clone()))
    }

    /// Redeem a token without being told its scope, returning the authoritative
    /// room and recipient stored at issuance.
    pub fn redeem_for_delivery(
        &mut self,
        token: &str,
        now_ms: i64,
    ) -> Result<(RedeemedRelay, String, String), SealedSenderError> {
        let hash = token_hash(token)?;
        let record = self.records.get_mut(&hash).ok_or(SealedSenderError::UnknownToken)?;
        check_record_usable(record, now_ms)?;
        record.uses += 1;
        let token_id = self
            .ids
            .iter()
            .find_map(|(id, h)| if h == &hash { Some(id.clone()) } else { None })
            .ok_or(SealedSenderError::UnknownToken)?;
        Ok((
            RedeemedRelay { token_id, remaining_uses: record.max_uses - record.uses },
            record.room_id.clone(),
            record.recipient_user_id.clone(),
        ))
    }

    /// Whether the store retains the raw bearer token bytes as a storage key.
    pub fn retains_plaintext_token(&self, token: &str) -> bool {
        let Ok(decoded) = URL_SAFE_NO_PAD.decode(token) else {
            return false;
        };
        if decoded.len() != RELAY_TOKEN_BYTES {
            return false;
        }
        let mut raw = [0u8; RELAY_TOKEN_BYTES];
        raw.copy_from_slice(&decoded);
        self.records.contains_key(&raw) || self.ids.keys().any(|id| id == token)
    }
}

/// Recipient X25519 key pair for sealed sender delivery.
pub struct SealedSenderKeys {
    secret: X25519StaticSecret,
}

impl std::fmt::Debug for SealedSenderKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedSenderKeys").finish_non_exhaustive()
    }
}

impl SealedSenderKeys {
    /// Generate a recipient key pair from OS randomness.
    pub fn generate() -> Result<Self, SealedSenderError> {
        let mut seed = [0u8; 32];
        OsRng.try_fill_bytes(&mut seed).map_err(|_| SealedSenderError::RandomnessUnavailable)?;
        let secret = X25519StaticSecret::from(seed);
        seed.zeroize();
        Ok(Self { secret })
    }

    /// Derive a recipient key pair from a fixed 32-byte seed (tests/recovery).
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self { secret: X25519StaticSecret::from(seed) }
    }

    /// Recipient public key bytes.
    pub fn public_key(&self) -> [u8; 32] {
        X25519PublicKey::from(&self.secret).to_bytes()
    }
}

/// Plaintext sealed inside the encrypted envelope. Only the recipient can
/// decrypt it; sender identity is intentionally absent from the outer wire
/// envelope so the homeserver cannot attribute the message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedPayload {
    /// Wire version, currently `1`.
    pub version: u8,
    /// Authenticated sender user ID (visible after decryption, for abuse reports).
    pub sender_user_id: String,
    /// Authenticated sender device ID.
    pub sender_device_id: String,
    /// Target room (checked again after decryption).
    pub room_id: String,
    /// Matrix event type.
    pub event_type: String,
    /// Client timestamp in milliseconds.
    pub timestamp_ms: i64,
    /// Opaque event content (JSON string).
    pub content: String,
}

/// Wire-visible sealed envelope: relay token, ephemeral key and padded ciphertext.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedEnvelope {
    /// Opaque relay token authorizing delivery.
    pub relay_token: String,
    /// Ephemeral X25519 public key (base64 standard, 32 bytes).
    pub ephemeral_key: String,
    /// AEAD ciphertext over padded payload (base64 standard).
    pub ciphertext: String,
}

fn token_aad(relay_token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"synapse.sealed_sender.v1 aad");
    hasher.update(relay_token.as_bytes());
    hasher.finalize().into()
}

fn derive_key_and_nonce(
    shared: &[u8; 32],
    ephemeral_public: &[u8; 32],
    recipient_public: &[u8; 32],
    token_hash: &[u8; 32],
) -> Result<([u8; 32], [u8; 12]), SealedSenderError> {
    if shared.iter().all(|b| *b == 0) {
        return Err(SealedSenderError::InvalidRecipientKey);
    }
    let mut transcript = Sha256::new();
    transcript.update(b"synapse.sealed_sender.v1 transcript");
    transcript.update(ephemeral_public);
    transcript.update(recipient_public);
    transcript.update(token_hash);
    let transcript: [u8; 32] = transcript.finalize().into();
    let hk = Hkdf::<Sha256>::new(Some(&transcript), shared);
    let mut key = [0u8; 32];
    let mut nonce = [0u8; 12];
    hk.expand(b"synapse.sealed_sender.v1 key", &mut key).map_err(|_| SealedSenderError::CryptoFailed("kdf key"))?;
    hk.expand(b"synapse.sealed_sender.v1 nonce", &mut nonce)
        .map_err(|_| SealedSenderError::CryptoFailed("kdf nonce"))?;
    Ok((key, nonce))
}

fn pad_payload(payload: &[u8]) -> Result<Vec<u8>, SealedSenderError> {
    if payload.len() > SEALED_MAX_PLAINTEXT_LEN {
        return Err(SealedSenderError::PayloadTooLarge { max: SEALED_MAX_PLAINTEXT_LEN });
    }
    let total = payload.len() + 4;
    let padded_len = total.div_ceil(SEALED_PADDING_BUCKET) * SEALED_PADDING_BUCKET;
    let mut padded = Vec::with_capacity(padded_len);
    padded.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    padded.extend_from_slice(payload);
    padded.resize(padded_len, 0);
    Ok(padded)
}

fn unpad_payload(padded: &[u8]) -> Result<Vec<u8>, SealedSenderError> {
    if padded.len() < 4 || !padded.len().is_multiple_of(SEALED_PADDING_BUCKET) {
        return Err(SealedSenderError::MalformedEnvelope("bad padding length"));
    }
    let len = u32::from_be_bytes([padded[0], padded[1], padded[2], padded[3]]) as usize;
    if len > SEALED_MAX_PLAINTEXT_LEN || len + 4 > padded.len() {
        return Err(SealedSenderError::MalformedEnvelope("invalid payload length"));
    }
    Ok(padded[4..4 + len].to_vec())
}

/// Seal a payload to a recipient public key using an issued relay token.
pub fn seal_envelope(
    recipient_public: &[u8; 32],
    payload: &SealedPayload,
    relay_token: &str,
) -> Result<SealedEnvelope, SealedSenderError> {
    if recipient_public.iter().all(|b| *b == 0) {
        return Err(SealedSenderError::InvalidRecipientKey);
    }
    if payload.sender_user_id.is_empty() {
        return Err(SealedSenderError::EmptyField("sender_user_id"));
    }
    if payload.room_id.is_empty() {
        return Err(SealedSenderError::EmptyField("room_id"));
    }
    if payload.event_type.is_empty() {
        return Err(SealedSenderError::EmptyField("event_type"));
    }
    if relay_token.is_empty() {
        return Err(SealedSenderError::EmptyField("relay_token"));
    }
    if payload.version != SEALED_VERSION {
        return Err(SealedSenderError::MalformedEnvelope("unsupported payload version"));
    }
    let plaintext = serde_json::to_vec(payload).map_err(|_| SealedSenderError::CryptoFailed("serialize payload"))?;
    let padded = pad_payload(&plaintext)?;

    let mut eph_seed = [0u8; 32];
    OsRng.try_fill_bytes(&mut eph_seed).map_err(|_| SealedSenderError::RandomnessUnavailable)?;
    let ephemeral_secret = X25519StaticSecret::from(eph_seed);
    eph_seed.zeroize();
    let ephemeral_public = X25519PublicKey::from(&ephemeral_secret).to_bytes();
    let peer = X25519PublicKey::from(*recipient_public);
    let shared = ephemeral_secret.diffie_hellman(&peer).to_bytes();
    let aad_hash = token_aad(relay_token);
    let (key, nonce) = derive_key_and_nonce(&shared, &ephemeral_public, recipient_public, &aad_hash)?;

    let cipher = ChaCha20Poly1305::new_from_slice(&key).map_err(|_| SealedSenderError::CryptoFailed("cipher init"))?;
    let nonce_array = Nonce::try_from(nonce.as_slice()).map_err(|_| SealedSenderError::CryptoFailed("nonce"))?;
    let mut aad = Vec::with_capacity(64);
    aad.extend_from_slice(b"synapse.sealed_sender.v1");
    aad.extend_from_slice(&aad_hash);
    let ciphertext = cipher
        .encrypt(&nonce_array, Payload { msg: &padded, aad: &aad })
        .map_err(|_| SealedSenderError::CryptoFailed("encrypt"))?;
    Ok(SealedEnvelope {
        relay_token: relay_token.to_string(),
        ephemeral_key: STANDARD.encode(ephemeral_public),
        ciphertext: STANDARD.encode(ciphertext),
    })
}

/// Open a sealed envelope with the recipient key pair and validate the inner
/// room scope.
pub fn open_envelope(
    recipient: &SealedSenderKeys,
    envelope: &SealedEnvelope,
    expected_room_id: &str,
) -> Result<SealedPayload, SealedSenderError> {
    let ephemeral_bytes =
        STANDARD.decode(&envelope.ephemeral_key).map_err(|_| SealedSenderError::MalformedEnvelope("ephemeral_key"))?;
    if ephemeral_bytes.len() != 32 {
        return Err(SealedSenderError::MalformedEnvelope("ephemeral_key length"));
    }
    let mut ephemeral_public = [0u8; 32];
    ephemeral_public.copy_from_slice(&ephemeral_bytes);
    let ciphertext =
        STANDARD.decode(&envelope.ciphertext).map_err(|_| SealedSenderError::MalformedEnvelope("ciphertext"))?;
    if ciphertext.len() < SEALED_PADDING_BUCKET + 16 {
        return Err(SealedSenderError::MalformedEnvelope("ciphertext length"));
    }
    let peer = X25519PublicKey::from(ephemeral_public);
    let shared = recipient.secret.diffie_hellman(&peer).to_bytes();
    let recipient_public = recipient.public_key();
    let aad_hash = token_aad(&envelope.relay_token);
    let (key, nonce) = derive_key_and_nonce(&shared, &ephemeral_public, &recipient_public, &aad_hash)?;
    let cipher = ChaCha20Poly1305::new_from_slice(&key).map_err(|_| SealedSenderError::CryptoFailed("cipher init"))?;
    let nonce_array = Nonce::try_from(nonce.as_slice()).map_err(|_| SealedSenderError::CryptoFailed("nonce"))?;
    let mut aad = Vec::with_capacity(64);
    aad.extend_from_slice(b"synapse.sealed_sender.v1");
    aad.extend_from_slice(&aad_hash);
    let padded = cipher
        .decrypt(&nonce_array, Payload { msg: ciphertext.as_slice(), aad: &aad })
        .map_err(|_| SealedSenderError::DecryptionFailed)?;
    let plaintext = unpad_payload(&padded)?;
    let payload: SealedPayload =
        serde_json::from_slice(&plaintext).map_err(|_| SealedSenderError::MalformedEnvelope("payload json"))?;
    if payload.version != SEALED_VERSION {
        return Err(SealedSenderError::MalformedEnvelope("unsupported payload version"));
    }
    if payload.room_id != expected_room_id {
        return Err(SealedSenderError::ScopeMismatch("payload room"));
    }
    if payload.sender_user_id.is_empty() || payload.event_type.is_empty() {
        return Err(SealedSenderError::MalformedEnvelope("payload identity"));
    }
    Ok(payload)
}

/// Metadata-minimized delivery log entry: contains no sender identity and no
/// plaintext relay token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedDeliveryLog {
    /// Public token identifier (not the bearer token).
    pub token_id: String,
    /// Recipient user ID.
    pub recipient_user_id: String,
    /// Room ID.
    pub room_id: String,
    /// Coarse padding bucket of the ciphertext.
    pub padding_bucket: usize,
    /// Ciphertext length in bytes.
    pub ciphertext_len: usize,
    /// Server receive timestamp in milliseconds.
    pub received_at_ms: i64,
}

impl SealedDeliveryLog {
    /// Build a delivery log entry from a redeemed token and envelope.
    pub fn new(
        token_id: &str,
        recipient_user_id: &str,
        room_id: &str,
        envelope: &SealedEnvelope,
        received_at_ms: i64,
    ) -> Result<Self, SealedSenderError> {
        let ciphertext_len = STANDARD
            .decode(&envelope.ciphertext)
            .map_err(|_| SealedSenderError::MalformedEnvelope("ciphertext"))?
            .len();
        Ok(Self {
            token_id: token_id.to_string(),
            recipient_user_id: recipient_user_id.to_string(),
            room_id: room_id.to_string(),
            padding_bucket: SEALED_PADDING_BUCKET,
            ciphertext_len,
            received_at_ms,
        })
    }

    /// Serialize to JSON for audit/log storage.
    pub fn to_log_json(&self) -> Result<String, SealedSenderError> {
        serde_json::to_string(self).map_err(|_| SealedSenderError::CryptoFailed("serialize delivery log"))
    }
}

#[cfg(test)]
#[path = "sealed_sender/tests.rs"]
mod tests;
