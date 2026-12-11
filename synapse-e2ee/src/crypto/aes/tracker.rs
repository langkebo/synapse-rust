use crate::crypto::CryptoError;
use dashmap::DashSet;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Maximum number of nonces retained in the tracker before pruning.
const NONCE_HISTORY_SIZE: usize = 10000;
/// Maximum counter value before overflow (32-bit counter space).
///
/// Only the XChaCha path embeds the counter in the nonce, and that path is
/// test-only. The AES-GCM path draws all 96 bits at random and has no counter
/// space to exhaust, so it needs no overflow guard.
#[cfg(test)]
pub(super) const NONCE_COUNTER_MAX: u64 = (1u64 << 32) - 1;
/// Longest nonce the tracker accepts (XChaCha20-Poly1305 uses 24 bytes;
/// AES-GCM uses 12). Anything longer is rejected rather than truncated.
const MAX_NONCE_LEN: usize = 24;
/// How many of the oldest entries a single registration may evict once the
/// tracker is full. Bounding the batch amortizes eviction: the previous
/// "drain half the set in one go" approach stalled the encrypt path for
/// thousands of removals every `NONCE_HISTORY_SIZE` messages (audit #5).
const NONCE_PRUNE_BATCH: usize = 256;

/// Tracks used nonces to detect and prevent nonce reuse in AES-256-GCM.
///
/// AES-256-GCM nonce reuse is catastrophic: reusing a nonce with the same key
/// reveals the authentication key and allows forgery. This tracker maintains
/// a bounded set of recently-used nonces and raises `NonceReuseDetected` on
/// collision.
/// Fixed-size key for the nonce reuse tracker.
///
/// The previous `Vec<u8>` key cost one heap allocation per encrypted message.
/// `len` is stored alongside the bytes so a 12-byte AES-GCM nonce can never
/// collide with a 24-byte XChaCha nonce that merely shares its prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct NonceKey {
    len: u8,
    bytes: [u8; MAX_NONCE_LEN],
}

/// Implementation of [`NonceKey`] methods.
impl NonceKey {
    /// Returns `None` when the nonce is empty or longer than [`MAX_NONCE_LEN`],
    /// so oversized input is rejected instead of silently truncated.
    fn new(nonce: &[u8]) -> Option<Self> {
        if nonce.is_empty() || nonce.len() > MAX_NONCE_LEN {
            return None;
        }
        let mut bytes = [0u8; MAX_NONCE_LEN];
        bytes[..nonce.len()].copy_from_slice(nonce);
        Some(Self { len: nonce.len() as u8, bytes })
    }
}

#[derive(Debug)]
/// The `NonceTracker` type.
pub struct NonceTracker {
    pub(super) used_nonces: DashSet<NonceKey>,
    /// Insertion order of the tracked nonces, so eviction can drop the
    /// *oldest* entries. Iterating the `DashSet` yields hash order, which is
    /// what the previous implementation did — it evicted a random subset and
    /// silently dropped reuse protection for recently used nonces.
    order: Mutex<VecDeque<NonceKey>>,
    counter: AtomicU64,
    max_history_size: usize,
}

/// Implementation of [`NonceTracker`] methods.
impl NonceTracker {
    /// See [`new`].
    pub fn new() -> Self {
        Self::with_history_size(NONCE_HISTORY_SIZE)
    }

    /// See [`with_history_size`].
    pub fn with_history_size(max_history_size: usize) -> Self {
        Self {
            used_nonces: DashSet::new(),
            order: Mutex::new(VecDeque::new()),
            counter: AtomicU64::new(0),
            max_history_size,
        }
    }

    /// See [`check_and_record`].
    pub fn check_and_record(&self, nonce: &[u8]) -> Result<(), CryptoError> {
        let key = NonceKey::new(nonce).ok_or(CryptoError::InvalidNonceLength)?;

        if !self.used_nonces.insert(key) {
            return Err(CryptoError::NonceReuseDetected);
        }

        let mut order = self.order.lock().unwrap_or_else(|e| e.into_inner());
        order.push_back(key);
        drop(order);

        if self.used_nonces.len() >= self.max_history_size {
            self.prune_old_nonces();
        }

        self.counter.fetch_add(1, Ordering::SeqCst);

        Ok(())
    }

    /// Evicts the oldest entries, at most [`NONCE_PRUNE_BATCH`] per call.
    ///
    /// The bound keeps a single registration from paying for draining the
    /// whole overflow; because it runs on every registration once the tracker
    /// is full, the set still converges back to `max_history_size / 2`.
    fn prune_old_nonces(&self) {
        // Always retain at least one entry so the just-registered nonce
        // survives even with a degenerate `max_history_size` of 1.
        let target = (self.max_history_size / 2).max(1);
        let mut order = self.order.lock().unwrap_or_else(|e| e.into_inner());

        let mut evicted = 0;
        while self.used_nonces.len() > target && evicted < NONCE_PRUNE_BATCH {
            let Some(oldest) = order.pop_front() else { break };
            self.used_nonces.remove(&oldest);
            evicted += 1;
        }
    }

    /// See [`counter`].
    pub fn counter(&self) -> u64 {
        self.counter.load(Ordering::SeqCst)
    }

    /// See [`is_nonce_used`].
    pub fn is_nonce_used(&self, nonce: &[u8]) -> bool {
        NonceKey::new(nonce).is_some_and(|key| self.used_nonces.contains(&key))
    }

    /// See [`clear`].
    pub fn clear(&self) {
        let mut order = self.order.lock().unwrap_or_else(|e| e.into_inner());
        order.clear();
        self.used_nonces.clear();
        self.counter.store(0, Ordering::SeqCst);
    }
}

/// Default implementation for [`NonceTracker`].
impl Default for NonceTracker {
    fn default() -> Self {
        Self::new()
    }
}
