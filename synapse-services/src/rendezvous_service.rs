//! Rendezvous sessions — QR sign-in session lifecycle, access control and
//! opaque message relay.
//!
//! Three transports share one service:
//!
//! * the legacy `/_matrix/client/v1/rendezvous` JSON surface (session key or
//!   bound user authorises access, opaque `type`/`content` messages),
//! * the MSC4108 `text/plain` ETag surface (conditional `If-Match` updates), and
//! * the MSC4388 `sequence_token` surface, which is in-memory and ephemeral —
//!   see [`crate::msc4388_rendezvous`].
//!
//! The service owns access control and the storage→`ApiError` mapping; the HTTP
//! layer keeps request parsing and response/header rendering (Content-Type
//! checks, `Expires` / `Last-Modified` / `ETag` formatting, 202/304/412).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use synapse_common::crypto::constant_time_eq;
use synapse_common::ApiError;
use synapse_storage::rendezvous::{RendezvousStoreApi, StoredRendezvousMessage};
use tokio::sync::Mutex;

use crate::msc4388_rendezvous::{
    Msc4388Created, Msc4388Limits, Msc4388RendezvousStore, Msc4388SendOutcome, Msc4388Snapshot,
};

pub use synapse_storage::rendezvous::{
    clamp_expires_in_ms, CreateRendezvousSessionParams, Msc4108UpdateOutcome, RendezvousIntent, RendezvousMessage,
    RendezvousSession, RendezvousTransport, RENDEZVOUS_MAX_TTL_MS,
};

/// Header carrying the shared secret that authorises access to a session that
/// has not been bound to a user yet.
pub const RENDEZVOUS_KEY_HEADER: &str = "x-matrix-rendezvous-key";

/// MSC4108 rendezvous sessions live for 5 minutes.
const MSC4108_TTL_MS: i64 = 5 * 60 * 1000;

/// Maximum MSC4108 sessions created per process within one TTL window.
///
/// `POST /rendezvous` is unauthenticated, so without a bound a single client
/// could keep the `rendezvous_session` table growing. The storage rows expire
/// after one TTL, so accounting over the same window bounds live creates.
const MSC4108_MAX_CREATES_PER_WINDOW: usize = 1000;

/// Maximum MSC4108 sessions created from one client IP within one TTL window.
const MSC4108_MAX_CREATES_PER_IP_PER_WINDOW: usize = 20;

/// Rolling-window accounting for MSC4108 session creation.
///
/// Counts are process-local (like [`crate::msc4388_rendezvous`]); a worker
/// deployment therefore applies the cap per worker. Memory is bounded by
/// [`MSC4108_MAX_CREATES_PER_WINDOW`]: an entry is only recorded when the global
/// window has room, and every entry ages out after one TTL.
#[derive(Default)]
struct Msc4108CreateLimiter {
    global: VecDeque<i64>,
    per_ip: HashMap<String, VecDeque<i64>>,
}

impl Msc4108CreateLimiter {
    /// Record a create at `now_ms`, or reject when either window cap is reached.
    fn try_acquire(&mut self, client_ip: &str, now_ms: i64) -> Result<(), ApiError> {
        let cutoff = now_ms.saturating_sub(MSC4108_TTL_MS);
        self.purge(cutoff);

        if self.global.len() >= MSC4108_MAX_CREATES_PER_WINDOW {
            return Err(ApiError::rate_limited("Too many active MSC4108 rendezvous sessions"));
        }
        if self.per_ip.get(client_ip).is_some_and(|queue| queue.len() >= MSC4108_MAX_CREATES_PER_IP_PER_WINDOW) {
            return Err(ApiError::rate_limited("Too many active MSC4108 rendezvous sessions for this client"));
        }

        self.global.push_back(now_ms);
        self.per_ip.entry(client_ip.to_string()).or_default().push_back(now_ms);
        Ok(())
    }

    /// Drop timestamps that fell out of the accounting window; they can never
    /// correspond to a live session again, so retaining them would only waste
    /// memory.
    fn purge(&mut self, cutoff: i64) {
        while self.global.front().is_some_and(|ts| *ts <= cutoff) {
            self.global.pop_front();
        }
        self.per_ip.retain(|_, queue| {
            while queue.front().is_some_and(|ts| *ts <= cutoff) {
                queue.pop_front();
            }
            !queue.is_empty()
        });
    }
}

/// Session lifecycle, authorisation and message relay for rendezvous.
pub struct RendezvousService {
    storage: Arc<dyn RendezvousStoreApi>,
    /// MSC4388 sessions are process-local by design (see the module docs).
    msc4388: Mutex<Msc4388RendezvousStore>,
    /// Bounds unauthenticated MSC4108 creation before it reaches the database.
    msc4108_limiter: Mutex<Msc4108CreateLimiter>,
}

impl RendezvousService {
    /// See [`new`].
    pub fn new(storage: Arc<dyn RendezvousStoreApi>, msc4388_limits: Msc4388Limits) -> Self {
        Self {
            storage,
            msc4388: Mutex::new(Msc4388RendezvousStore::with_limits(msc4388_limits)),
            msc4108_limiter: Mutex::new(Msc4108CreateLimiter::default()),
        }
    }

    // ── MSC4388 sequence-token surface ───────────────────────────────────

    /// Create an MSC4388 session holding `data`.
    pub async fn msc4388_create(&self, data: String, authenticated: bool) -> Result<Msc4388Created, ApiError> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.msc4388.lock().await.create(data, authenticated, now_ms)
    }

    /// Read a live MSC4388 session.
    pub async fn msc4388_get(&self, id: &str) -> Result<Msc4388Snapshot, ApiError> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.msc4388.lock().await.get(id, now_ms)
    }

    /// Conditionally overwrite an MSC4388 session's payload.
    pub async fn msc4388_send(
        &self,
        id: &str,
        txn_id: &str,
        sequence_token: &str,
        data: String,
    ) -> Result<Msc4388SendOutcome, ApiError> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.msc4388.lock().await.send(id, txn_id, sequence_token, data, now_ms)
    }

    /// Close an MSC4388 session.
    pub async fn msc4388_delete(&self, id: &str) -> Result<(), ApiError> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.msc4388.lock().await.delete(id, now_ms)
    }

    // ── Legacy JSON surface ───────────────────────────────────────────────

    /// Create a session and return it (including the authorisation key).
    pub async fn create_session(&self, params: CreateRendezvousSessionParams) -> Result<RendezvousSession, ApiError> {
        self.storage
            .create_session(params)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create session", e))
    }

    /// Load a live session, mapping "missing or expired" to `M_NOT_FOUND`.
    pub async fn load_session(&self, session_id: &str) -> Result<RendezvousSession, ApiError> {
        self.storage
            .get_session(session_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get session", e))?
            .ok_or_else(|| ApiError::not_found("Session not found or expired".to_string()))
    }

    /// Authorise `action` on `session_id` and return the session.
    ///
    /// Two credentials are accepted: the session key (from
    /// [`RENDEZVOUS_KEY_HEADER`]) for a session that has not been bound yet, or
    /// the bound user. A presented-but-wrong key is an error rather than a
    /// fall-through, so a bad key can never be rescued by a valid login.
    pub async fn authorize(
        &self,
        session_id: &str,
        presented_key: Option<&str>,
        bound_caller: Option<&str>,
        request_id: &str,
        action: &str,
    ) -> Result<RendezvousSession, ApiError> {
        let session = self.load_session(session_id).await?;

        if let Some(session_key) = presented_key {
            // Constant-time comparison: a plain `==` short-circuits at the first
            // differing byte and leaks the matching-prefix length. `None` (no key
            // on the session) never matches.
            let matches =
                session.key.as_deref().is_some_and(|key| constant_time_eq(key.as_bytes(), session_key.as_bytes()));
            if matches {
                return Ok(session);
            }

            tracing::warn!(request_id = %request_id, session_id = %session_id, action, "Invalid rendezvous key");
            return Err(ApiError::unknown_token(format!("Invalid rendezvous key for {action}")));
        }

        if let (Some(auth_user_id), Some(bound_user_id)) = (bound_caller, session.user_id.as_deref()) {
            if auth_user_id == bound_user_id {
                return Ok(session);
            }

            tracing::warn!(
                request_id = %request_id,
                session_id = %session_id,
                action,
                auth_user_id = %auth_user_id,
                bound_user_id = %bound_user_id,
                "Forbidden rendezvous session access"
            );
            return Err(ApiError::forbidden(format!("You are not allowed to {action} this rendezvous session")));
        }

        tracing::warn!(request_id = %request_id, session_id = %session_id, action, "Missing rendezvous access credentials");
        Err(ApiError::missing_token(format!(
            "Rendezvous access to {action} requires the {RENDEZVOUS_KEY_HEADER} header or the bound user"
        )))
    }

    /// Set the session status.
    pub async fn update_status(&self, session_id: &str, status: &str) -> Result<(), ApiError> {
        self.storage
            .update_session_status(session_id, status)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update session", e))
    }

    /// Bind the authenticated user (and device) to the session.
    pub async fn bind_user(&self, session_id: &str, user_id: &str, device_id: &str) -> Result<(), ApiError> {
        self.storage
            .bind_user_to_session(session_id, user_id, device_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to bind user", e))
    }

    /// Delete a session (idempotent).
    pub async fn delete_session(&self, session_id: &str) -> Result<(), ApiError> {
        self.storage
            .delete_session(session_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete session", e))
    }

    /// Store an opaque relay message on the session.
    pub async fn store_message(
        &self,
        session_id: &str,
        direction: &str,
        message: &RendezvousMessage,
    ) -> Result<(), ApiError> {
        self.storage
            .store_message(session_id, direction, message)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to send message", e))
    }

    /// Read the relay messages stored on the session.
    pub async fn messages(&self, session_id: &str) -> Result<Vec<StoredRendezvousMessage>, ApiError> {
        self.storage
            .get_messages(session_id, None)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get messages", e))
    }

    // ── MSC4108 text/plain surface ────────────────────────────────────────

    /// Create an MSC4108 session holding `initial_data`.
    ///
    /// Returns `(session_id, etag, created_ts, expires_at)`; the timestamps feed
    /// the `Last-Modified` / `Expires` response headers.
    ///
    /// Creation is rate-limited per client IP and globally (see
    /// [`Msc4108CreateLimiter`]); an over-limit caller gets `429 M_LIMIT_EXCEEDED`
    /// before any database work. Expired rows are reaped lazily on each create so
    /// the table cannot accumulate dead sessions.
    pub async fn create_msc4108(
        &self,
        initial_data: &str,
        client_ip: &str,
    ) -> Result<(String, String, i64, i64), ApiError> {
        let now_ms = synapse_common::current_timestamp_millis();
        self.msc4108_limiter.lock().await.try_acquire(client_ip, now_ms)?;

        // Best-effort reaping: a cleanup failure must not block a legitimate
        // create, but expired rows must not survive indefinitely either.
        if let Err(error) = self.storage.cleanup_expired_sessions().await {
            tracing::warn!(
                client_ip = %client_ip,
                error = %error,
                "Failed to clean up expired rendezvous sessions"
            );
        }

        self.storage
            .create_msc4108_session(initial_data, MSC4108_TTL_MS)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create MSC4108 session", e))
    }

    /// Read an MSC4108 payload, or `None` when the session is missing/expired.
    pub async fn msc4108_data(&self, session_id: &str) -> Result<Option<(String, String, i64, i64)>, ApiError> {
        self.storage
            .get_msc4108_data(session_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get MSC4108 data", e))
    }

    /// Conditionally overwrite an MSC4108 payload.
    pub async fn update_msc4108(
        &self,
        session_id: &str,
        data: &str,
        if_match: Option<&str>,
    ) -> Result<Msc4108UpdateOutcome, ApiError> {
        self.storage
            .update_msc4108_data(session_id, data, if_match)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update MSC4108 data", e))
    }

    /// Delete an MSC4108 session, reporting whether a live row existed.
    pub async fn delete_msc4108(&self, session_id: &str) -> Result<bool, ApiError> {
        self.storage
            .delete_msc4108_session(session_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete MSC4108 session", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synapse_common::{ApiErrorKind, MatrixErrorCode};
    use synapse_storage::test_mocks::rendezvous::InMemoryRendezvousStore;

    fn service() -> RendezvousService {
        RendezvousService::new(Arc::new(InMemoryRendezvousStore::new()), Msc4388Limits::default())
    }

    fn params() -> CreateRendezvousSessionParams {
        CreateRendezvousSessionParams {
            intent: RendezvousIntent::LoginStart,
            transport: RendezvousTransport::HttpV1,
            transport_data: None,
            expires_in_ms: None,
        }
    }

    #[tokio::test]
    async fn session_key_authorises_a_read() {
        let service = service();
        let session = service.create_session(params()).await.expect("create");
        let key = session.key.clone().expect("session carries a key");

        let authorised = service
            .authorize(&session.session_id, Some(&key), None, "req-1", "read")
            .await
            .expect("key must authorise");
        assert_eq!(authorised.session_id, session.session_id);
    }

    #[tokio::test]
    async fn wrong_key_is_rejected_even_with_a_valid_login() {
        let service = service();
        let session = service.create_session(params()).await.expect("create");

        let err = service
            .authorize(&session.session_id, Some("not-the-key"), Some("@alice:example.com"), "req-2", "read")
            .await
            .expect_err("wrong key must not fall through to the login check");
        assert_eq!(err.kind, ApiErrorKind::Unauthorized);
        assert_eq!(err.code, MatrixErrorCode::UnknownToken);
    }

    #[tokio::test]
    async fn missing_credentials_are_rejected() {
        let service = service();
        let session = service.create_session(params()).await.expect("create");

        let err = service.authorize(&session.session_id, None, None, "req-3", "update").await.unwrap_err();
        assert_eq!(err.kind, ApiErrorKind::Unauthorized);
        assert_eq!(err.code, MatrixErrorCode::MissingToken);
        assert!(err.message.contains(RENDEZVOUS_KEY_HEADER), "got: {}", err.message);
    }

    #[tokio::test]
    async fn another_user_is_forbidden_not_unauthorized() {
        let service = service();
        let session = service.create_session(params()).await.expect("create");
        service.bind_user(&session.session_id, "@alice:example.com", "DEVICE").await.expect("bind");

        let err = service
            .authorize(&session.session_id, None, Some("@mallory:example.com"), "req-4", "delete")
            .await
            .unwrap_err();
        assert_eq!(err.kind, ApiErrorKind::Forbidden);
    }

    #[tokio::test]
    async fn bound_user_is_authorised_without_the_key() {
        let service = service();
        let session = service.create_session(params()).await.expect("create");
        service.bind_user(&session.session_id, "@alice:example.com", "DEVICE").await.expect("bind");

        assert!(service
            .authorize(&session.session_id, None, Some("@alice:example.com"), "req-5", "read")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn unknown_session_is_not_found() {
        let err = service().authorize("no-such-session", None, None, "req-6", "read").await.unwrap_err();
        assert_eq!(err.kind, ApiErrorKind::NotFound);
    }

    #[tokio::test]
    async fn msc4108_lifecycle_is_not_found_after_delete() {
        let service = service();
        let (session_id, etag, _created, _expires) =
            service.create_msc4108("payload", "127.0.0.1").await.expect("create");
        assert_eq!(service.msc4108_data(&session_id).await.unwrap().map(|(d, ..)| d).as_deref(), Some("payload"));

        // A stale If-Match is a precondition failure, not a 404.
        let stale = service.update_msc4108(&session_id, "next", Some("\"1\"")).await.unwrap();
        assert!(matches!(stale, Msc4108UpdateOutcome::PreconditionFailed { .. }));

        // The correct ETag succeeds.
        let updated = service.update_msc4108(&session_id, "next", Some(&etag)).await.unwrap();
        assert!(matches!(updated, Msc4108UpdateOutcome::Updated { .. }));

        assert!(service.delete_msc4108(&session_id).await.unwrap());
        assert!(!service.delete_msc4108(&session_id).await.unwrap(), "second delete reports no row");
        assert!(service.msc4108_data(&session_id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_key_differing_only_in_the_last_byte_is_rejected() {
        let service = service();
        let session = service.create_session(params()).await.expect("create");
        let key = session.key.clone().expect("session carries a key");

        let mut tampered = key.clone().into_bytes();
        let last = tampered.len() - 1;
        tampered[last] = if tampered[last] == b'a' { b'b' } else { b'a' };
        let tampered = String::from_utf8(tampered).expect("key is ASCII");

        let err = service
            .authorize(&session.session_id, Some(&tampered), None, "req-ct", "read")
            .await
            .expect_err("a near-miss key must be rejected");
        assert_eq!(err.code, MatrixErrorCode::UnknownToken);
    }

    #[test]
    fn msc4108_limiter_caps_per_ip_and_globally() {
        let mut limiter = Msc4108CreateLimiter::default();
        for _ in 0..MSC4108_MAX_CREATES_PER_IP_PER_WINDOW {
            limiter.try_acquire("1.2.3.4", 0).expect("below the per-IP cap");
        }
        let err = limiter.try_acquire("1.2.3.4", 0).expect_err("per-IP cap must reject");
        assert_eq!(err.kind, ApiErrorKind::RateLimited);

        // Fill the global window using distinct IPs so no per-IP cap is hit.
        let mut created = MSC4108_MAX_CREATES_PER_IP_PER_WINDOW;
        let mut i = 0usize;
        while created < MSC4108_MAX_CREATES_PER_WINDOW {
            let addr = format!("10.{}.{}.1", (i / 256) % 256, i % 256);
            limiter.try_acquire(&addr, 0).expect("below the global cap");
            created += 1;
            i += 1;
        }

        let err = limiter.try_acquire("203.0.113.1", 0).expect_err("global cap must reject");
        assert_eq!(err.kind, ApiErrorKind::RateLimited);
    }

    #[test]
    fn msc4108_limiter_forgets_creates_after_the_window() {
        let mut limiter = Msc4108CreateLimiter::default();
        for _ in 0..MSC4108_MAX_CREATES_PER_IP_PER_WINDOW {
            limiter.try_acquire("1.2.3.4", 0).expect("below the per-IP cap");
        }
        assert!(limiter.try_acquire("1.2.3.4", 0).is_err(), "same window still capped");

        // One millisecond past the TTL, the old timestamps are outside the window.
        limiter.try_acquire("1.2.3.4", MSC4108_TTL_MS + 1).expect("expired window frees capacity");
    }
}
