//! In-memory service wiring for sealed sender delivery routes (Top 10 #8).
//!
//! The service owns the relay-token store, recipient X25519 public keys,
//! bounded per-recipient inboxes and a bounded metadata-minimized delivery log.
//! It is intentionally single-process PoC state: production deployments must
//! move tokens/inboxes to shared storage before enabling sealed sender on more
//! than one worker.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::Serialize;

use crate::sealed_sender::{
    IssuedRelayToken, RelayTokenStore, SealedDeliveryLog, SealedEnvelope, SealedSenderError, SEALED_MAX_PLAINTEXT_LEN,
    SEALED_PADDING_BUCKET,
};

/// Runtime bounds for sealed sender tokens and delivery storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedSenderLimits {
    /// Lifetime of an issued relay token in milliseconds.
    pub token_ttl_ms: i64,
    /// Maximum redemptions per token.
    pub token_max_uses: u32,
    /// Maximum issuances per room within one window.
    pub tokens_per_window: u32,
    /// Issuance rate-limit window in milliseconds.
    pub token_window_ms: i64,
    /// Maximum pending envelopes retained per recipient.
    pub max_pending_per_recipient: usize,
    /// Maximum delivery log entries retained for abuse investigation.
    pub max_delivery_logs: usize,
}

impl SealedSenderLimits {
    /// Validate all positive bounds before the service is constructed.
    pub fn validate(&self) -> Result<(), String> {
        if self.token_ttl_ms <= 0 {
            return Err("sealed_sender.token_ttl_secs must be positive".to_string());
        }
        if self.token_max_uses == 0 {
            return Err("sealed_sender.token_max_uses must be positive".to_string());
        }
        if self.tokens_per_window == 0 {
            return Err("sealed_sender.tokens_per_window must be positive".to_string());
        }
        if self.token_window_ms <= 0 {
            return Err("sealed_sender.token_window_secs must be positive".to_string());
        }
        if self.max_pending_per_recipient == 0 {
            return Err("sealed_sender.max_pending_per_recipient must be positive".to_string());
        }
        if self.max_delivery_logs == 0 {
            return Err("sealed_sender.max_delivery_logs must be positive".to_string());
        }
        Ok(())
    }
}

/// Result returned to the sender after an envelope is accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeliveryReceipt {
    /// Public token identifier (never the bearer token).
    pub token_id: String,
    /// Remaining redemptions for this token.
    pub remaining_uses: u32,
    /// Server receive timestamp in milliseconds.
    pub received_at_ms: i64,
}

/// A sealed envelope waiting in a recipient's inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingSealedMessage {
    /// Room scope bound to the issuing relay token.
    pub room_id: String,
    /// Server receive timestamp in milliseconds.
    pub received_at_ms: i64,
    /// Opaque sealed envelope; only the recipient can decrypt it.
    pub envelope: SealedEnvelope,
}

struct SealedSenderInner {
    tokens: RelayTokenStore,
    keys: HashMap<String, [u8; 32]>,
    inboxes: HashMap<String, VecDeque<PendingSealedMessage>>,
    delivery_logs: VecDeque<SealedDeliveryLog>,
}

/// Shared sealed sender state attached to `E2eeServices`.
pub struct SealedSenderService {
    limits: SealedSenderLimits,
    inner: Mutex<SealedSenderInner>,
}

impl std::fmt::Debug for SealedSenderService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedSenderService").field("limits", &self.limits).finish_non_exhaustive()
    }
}

impl SealedSenderService {
    /// Build the service with validated bounds.
    pub fn new(limits: SealedSenderLimits) -> Result<Self, SealedSenderError> {
        if limits.token_ttl_ms <= 0 {
            return Err(SealedSenderError::InvalidTtl);
        }
        if limits.token_max_uses == 0 {
            return Err(SealedSenderError::InvalidMaxUses);
        }
        let tokens = RelayTokenStore::with_rate_limit(limits.tokens_per_window, limits.token_window_ms);
        Ok(Self {
            limits,
            inner: Mutex::new(SealedSenderInner {
                tokens,
                keys: HashMap::new(),
                inboxes: HashMap::new(),
                delivery_logs: VecDeque::new(),
            }),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, SealedSenderInner>, SealedSenderError> {
        self.inner.lock().map_err(|_| SealedSenderError::StateUnavailable)
    }

    /// Publish or rotate the caller's X25519 sealed-sender public key.
    pub fn publish_key(&self, user_id: &str, public_key_base64: &str) -> Result<(), SealedSenderError> {
        if user_id.is_empty() {
            return Err(SealedSenderError::EmptyField("user_id"));
        }
        let decoded = STANDARD
            .decode(public_key_base64)
            .map_err(|_| SealedSenderError::MalformedEnvelope("recipient public key"))?;
        if decoded.len() != 32 {
            return Err(SealedSenderError::InvalidRecipientKey);
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&decoded);
        if key.iter().all(|byte| *byte == 0) {
            return Err(SealedSenderError::InvalidRecipientKey);
        }
        let mut inner = self.lock()?;
        inner.keys.insert(user_id.to_string(), key);
        Ok(())
    }

    /// Look up a recipient's published X25519 public key.
    pub fn recipient_public_key(&self, user_id: &str) -> Result<[u8; 32], SealedSenderError> {
        if user_id.is_empty() {
            return Err(SealedSenderError::EmptyField("user_id"));
        }
        let inner = self.lock()?;
        inner.keys.get(user_id).copied().ok_or(SealedSenderError::RecipientKeyNotFound)
    }

    /// Issue a relay token bound to the recipient and room.
    pub fn issue_token(
        &self,
        recipient_user_id: &str,
        room_id: &str,
        now_ms: i64,
    ) -> Result<IssuedRelayToken, SealedSenderError> {
        let mut inner = self.lock()?;
        inner.tokens.issue(recipient_user_id, room_id, now_ms, self.limits.token_ttl_ms, self.limits.token_max_uses)
    }

    /// Revoke a token owned by the caller.
    pub fn revoke_token(&self, recipient_user_id: &str, token_id: &str) -> Result<(), SealedSenderError> {
        if recipient_user_id.is_empty() {
            return Err(SealedSenderError::EmptyField("user_id"));
        }
        if token_id.is_empty() {
            return Err(SealedSenderError::EmptyField("token_id"));
        }
        let mut inner = self.lock()?;
        inner.tokens.revoke_for_recipient(token_id, recipient_user_id)
    }

    /// Validate an envelope without decrypting it, redeem its relay token and
    /// queue it for the token's bound recipient. Sender identity is never
    /// parsed, recorded or logged here.
    pub fn deliver(&self, envelope: SealedEnvelope, now_ms: i64) -> Result<DeliveryReceipt, SealedSenderError> {
        let ciphertext_len = validate_envelope_wire(&envelope)?;
        let mut inner = self.lock()?;
        let (_room_id, recipient_user_id) = inner.tokens.peek_delivery_scope(&envelope.relay_token, now_ms)?;
        let pending = inner.inboxes.get(&recipient_user_id).map_or(0, VecDeque::len);
        if pending >= self.limits.max_pending_per_recipient {
            return Err(SealedSenderError::InboxFull);
        }
        let (redeemed, room_id, recipient_user_id) = inner.tokens.redeem_for_delivery(&envelope.relay_token, now_ms)?;
        let log = SealedDeliveryLog::new(&redeemed.token_id, &recipient_user_id, &room_id, &envelope, now_ms)?;
        while inner.delivery_logs.len() >= self.limits.max_delivery_logs {
            inner.delivery_logs.pop_front();
        }
        inner.delivery_logs.push_back(log);
        inner.inboxes.entry(recipient_user_id).or_default().push_back(PendingSealedMessage {
            room_id,
            received_at_ms: now_ms,
            envelope,
        });
        tracing::info!(
            target: "synapse_rust::sealed_sender",
            token_id = %redeemed.token_id,
            ciphertext_len,
            padding_bucket = SEALED_PADDING_BUCKET,
            "sealed delivery accepted"
        );
        Ok(DeliveryReceipt {
            token_id: redeemed.token_id,
            remaining_uses: redeemed.remaining_uses,
            received_at_ms: now_ms,
        })
    }

    /// Atomically drain the caller's pending sealed envelopes.
    pub fn claim_inbox(&self, recipient_user_id: &str) -> Result<Vec<PendingSealedMessage>, SealedSenderError> {
        if recipient_user_id.is_empty() {
            return Err(SealedSenderError::EmptyField("user_id"));
        }
        let mut inner = self.lock()?;
        match inner.inboxes.remove(recipient_user_id) {
            Some(pending) => Ok(pending.into_iter().collect()),
            None => Ok(Vec::new()),
        }
    }

    #[cfg(test)]
    fn delivery_log_snapshot(&self) -> Vec<SealedDeliveryLog> {
        match self.lock() {
            Ok(inner) => inner.delivery_logs.iter().cloned().collect(),
            Err(_) => Vec::new(),
        }
    }
}

fn validate_envelope_wire(envelope: &SealedEnvelope) -> Result<usize, SealedSenderError> {
    if envelope.relay_token.is_empty() {
        return Err(SealedSenderError::EmptyField("relay_token"));
    }
    let ephemeral =
        STANDARD.decode(&envelope.ephemeral_key).map_err(|_| SealedSenderError::MalformedEnvelope("ephemeral_key"))?;
    if ephemeral.len() != 32 || ephemeral.iter().all(|byte| *byte == 0) {
        return Err(SealedSenderError::MalformedEnvelope("ephemeral_key"));
    }
    let ciphertext =
        STANDARD.decode(&envelope.ciphertext).map_err(|_| SealedSenderError::MalformedEnvelope("ciphertext"))?;
    let max_ciphertext_len =
        (SEALED_MAX_PLAINTEXT_LEN + 4).div_ceil(SEALED_PADDING_BUCKET) * SEALED_PADDING_BUCKET + 16;
    if ciphertext.len() < SEALED_PADDING_BUCKET + 16
        || ciphertext.len() > max_ciphertext_len
        || !(ciphertext.len() - 16).is_multiple_of(SEALED_PADDING_BUCKET)
    {
        return Err(SealedSenderError::MalformedEnvelope("ciphertext length"));
    }
    Ok(ciphertext.len())
}

#[cfg(test)]
#[path = "sealed_sender_service/tests.rs"]
mod tests;
