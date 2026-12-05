//! MSC4388 rendezvous sessions — in-memory, ephemeral, unauthenticated relay.
//!
//! MSC4388 replaces the Database-backed MSC4108 transport with a small
//! `sequence_token` CAS store: the two devices exchange opaque payloads and
//! use the token to detect concurrent writers. Sessions are short-lived (the
//! MSC caps a session at 5 minutes) and only meaningful to the pair of devices
//! currently scanning a QR code, so they are kept in memory rather than in
//! PostgreSQL. This mirrors upstream Synapse, which also keeps them
//! process-local — a worker deployment therefore needs sticky routing for the
//! `io.element.msc4388` prefix.
//!
//! The store owns the protocol semantics (payload cap, sequence-token CAS,
//! transaction-id replay, expiry); the HTTP layer keeps request parsing, the
//! `msc4388_mode` policy and browser-navigation rejection.

use std::collections::{HashMap, VecDeque};
use synapse_common::ApiError;

/// MSC4388 caps a rendezvous payload at 4 KiB.
pub const MSC4388_MAX_PAYLOAD_BYTES: usize = 4096;

/// Session lifetime. The MSC allows up to 5 minutes; two minutes matches the
/// upstream Synapse default and is ample for a QR handshake.
pub const MSC4388_SESSION_TTL_MS: i64 = 2 * 60 * 1000;

/// Hard cap on concurrent unauthenticated sessions per process. Without it an
/// anonymous client could pin unbounded memory (each session ≤4 KiB).
const MAX_UNAUTHENTICATED_SESSIONS: usize = 1000;

/// Hard cap on **all** concurrent sessions per process, authenticated included.
///
/// The per-authentication cap above only bounds anonymous traffic. An
/// authenticated caller used to be exempt from every limit, so a single token
/// could still pin the whole process's memory. This global ceiling applies to
/// both kinds; the anonymous sub-cap stays stricter.
const MAX_TOTAL_SESSIONS: usize = 2000;

/// Per-session transaction-id memory. Repeating an older transaction id then
/// means "apply again" rather than "replay", which the MSC permits (the
/// guarantee is only that a *seen* id is not re-evaluated).
const MAX_TXN_IDS_PER_SESSION: usize = 100;

/// The server-to-client fields of a created session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Msc4388Created {
    /// Opaque session identifier.
    pub id: String,
    /// Sequence token to present on the first `PUT`.
    pub sequence_token: String,
    /// Remaining lifetime in milliseconds.
    pub expires_in_ms: i64,
}

/// A `GET /rendezvous/{id}` snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Msc4388Snapshot {
    /// Current opaque payload.
    pub data: String,
    /// Token the next `PUT` must present.
    pub sequence_token: String,
    /// Remaining lifetime in milliseconds.
    pub expires_in_ms: i64,
}

/// Result of a `PUT /rendezvous/{id}/{txnId}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msc4388SendOutcome {
    /// The write landed (or was replayed); the client may present this token next.
    Updated {
        /// New sequence token.
        sequence_token: String,
    },
    /// The presented token no longer matches; nothing was written.
    ConcurrentWrite,
}

struct Msc4388Session {
    data: String,
    sequence: u64,
    expires_at_ms: i64,
    authenticated: bool,
    /// Recorded response per transaction id, for idempotent retries.
    txns: HashMap<String, String>,
    txn_order: VecDeque<String>,
}

impl Msc4388Session {
    fn new(data: String, authenticated: bool, now_ms: i64) -> Self {
        Self {
            data,
            sequence: 0,
            expires_at_ms: now_ms.saturating_add(MSC4388_SESSION_TTL_MS),
            authenticated,
            txns: HashMap::new(),
            txn_order: VecDeque::new(),
        }
    }

    fn snapshot(&self, now_ms: i64) -> Msc4388Snapshot {
        Msc4388Snapshot {
            data: self.data.clone(),
            sequence_token: self.sequence.to_string(),
            expires_in_ms: self.expires_at_ms.saturating_sub(now_ms).max(0),
        }
    }

    fn record_txn(&mut self, txn_id: &str, sequence_token: String) {
        if self.txns.len() >= MAX_TXN_IDS_PER_SESSION {
            if let Some(evicted) = self.txn_order.pop_front() {
                self.txns.remove(&evicted);
            }
        }
        self.txn_order.push_back(txn_id.to_string());
        self.txns.insert(txn_id.to_string(), sequence_token);
    }
}

/// In-memory MSC4388 session store. Cheap to construct and intentionally not
/// persistent — see the module docs.
#[derive(Default)]
pub struct Msc4388RendezvousStore {
    sessions: HashMap<String, Msc4388Session>,
}

impl Msc4388RendezvousStore {
    /// Create an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a session holding `data`.
    ///
    /// Every create is bounded by [`MAX_TOTAL_SESSIONS`]; unauthenticated creates
    /// are additionally bounded by [`MAX_UNAUTHENTICATED_SESSIONS`]. Authentication
    /// never lifts the global ceiling.
    pub fn create(&mut self, data: String, authenticated: bool, now_ms: i64) -> Result<Msc4388Created, ApiError> {
        ensure_payload_fits(&data)?;
        self.purge_expired(now_ms);

        if self.sessions.len() >= MAX_TOTAL_SESSIONS {
            return Err(ApiError::rate_limited("Too many rendezvous sessions"));
        }

        if !authenticated
            && self.sessions.values().filter(|session| !session.authenticated).count() >= MAX_UNAUTHENTICATED_SESSIONS
        {
            return Err(ApiError::rate_limited("Too many unauthenticated rendezvous sessions"));
        }

        let id = uuid::Uuid::new_v4().to_string();
        let session = Msc4388Session::new(data, authenticated, now_ms);
        let created = Msc4388Created {
            id: id.clone(),
            sequence_token: session.sequence.to_string(),
            expires_in_ms: MSC4388_SESSION_TTL_MS,
        };
        self.sessions.insert(id, session);
        Ok(created)
    }

    /// Read a live session.
    pub fn get(&mut self, id: &str, now_ms: i64) -> Result<Msc4388Snapshot, ApiError> {
        self.live_session(id, now_ms).map(|session| session.snapshot(now_ms))
    }

    /// Conditionally overwrite a session's payload.
    ///
    /// A previously seen `txn_id` returns its recorded token without touching
    /// the payload or the sequence token, so retrying a request that already
    /// landed is harmless.
    pub fn send(
        &mut self,
        id: &str,
        txn_id: &str,
        sequence_token: &str,
        data: String,
        now_ms: i64,
    ) -> Result<Msc4388SendOutcome, ApiError> {
        let session = self.live_session_mut(id, now_ms)?;

        if let Some(recorded) = session.txns.get(txn_id) {
            return Ok(Msc4388SendOutcome::Updated { sequence_token: recorded.clone() });
        }

        ensure_payload_fits(&data)?;

        if sequence_token != session.sequence.to_string() {
            return Ok(Msc4388SendOutcome::ConcurrentWrite);
        }

        session.sequence += 1;
        session.data = data;
        let token = session.sequence.to_string();
        session.record_txn(txn_id, token.clone());
        Ok(Msc4388SendOutcome::Updated { sequence_token: token })
    }

    /// Close a session. Unknown or expired ids are `M_NOT_FOUND`.
    pub fn delete(&mut self, id: &str, now_ms: i64) -> Result<(), ApiError> {
        self.purge_expired(now_ms);
        self.sessions.remove(id).map(|_| ()).ok_or_else(session_not_found)
    }

    /// Drop expired sessions so memory does not grow with dead QR codes.
    pub fn purge_expired(&mut self, now_ms: i64) {
        self.sessions.retain(|_, session| session.expires_at_ms > now_ms);
    }

    fn live_session(&mut self, id: &str, now_ms: i64) -> Result<&Msc4388Session, ApiError> {
        self.purge_expired(now_ms);
        self.sessions.get(id).ok_or_else(session_not_found)
    }

    fn live_session_mut(&mut self, id: &str, now_ms: i64) -> Result<&mut Msc4388Session, ApiError> {
        self.purge_expired(now_ms);
        self.sessions.get_mut(id).ok_or_else(session_not_found)
    }
}

fn ensure_payload_fits(data: &str) -> Result<(), ApiError> {
    if data.len() > MSC4388_MAX_PAYLOAD_BYTES {
        return Err(ApiError::too_large(format!(
            "Payload exceeds the MSC4388 limit of {MSC4388_MAX_PAYLOAD_BYTES} bytes"
        )));
    }
    Ok(())
}

fn session_not_found() -> ApiError {
    ApiError::not_found("Rendezvous session not found or expired".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use synapse_common::{ApiErrorKind, MatrixErrorCode};

    const T0: i64 = 1_700_000_000_000;

    fn create(store: &mut Msc4388RendezvousStore, data: &str) -> Msc4388Created {
        store.create(data.to_string(), false, T0).expect("create")
    }

    #[test]
    fn create_then_get_round_trips_data_and_token() {
        let mut store = Msc4388RendezvousStore::new();
        let created = create(&mut store, "hello");

        assert_eq!(created.sequence_token, "0");
        assert_eq!(created.expires_in_ms, MSC4388_SESSION_TTL_MS);

        let snapshot = store.get(&created.id, T0 + 1000).expect("get");
        assert_eq!(snapshot.data, "hello");
        assert_eq!(snapshot.sequence_token, "0");
        assert_eq!(snapshot.expires_in_ms, MSC4388_SESSION_TTL_MS - 1000);
    }

    #[test]
    fn send_advances_the_sequence_token_and_rejects_stale_tokens() {
        let mut store = Msc4388RendezvousStore::new();
        let created = create(&mut store, "first");

        let outcome = store.send(&created.id, "txn-1", "0", "second".to_string(), T0 + 1).expect("send");
        assert_eq!(outcome, Msc4388SendOutcome::Updated { sequence_token: "1".to_string() });

        // The token from before the write no longer matches.
        let stale = store.send(&created.id, "txn-2", "0", "third".to_string(), T0 + 2).expect("send");
        assert_eq!(stale, Msc4388SendOutcome::ConcurrentWrite);
        assert_eq!(store.get(&created.id, T0 + 3).expect("get").data, "second");
    }

    #[test]
    fn replaying_a_txn_id_returns_the_recorded_token_without_rewriting() {
        let mut store = Msc4388RendezvousStore::new();
        let created = create(&mut store, "first");
        store.send(&created.id, "txn-1", "0", "second".to_string(), T0 + 1).expect("send");

        // Same transaction id, stale token, different payload: the recorded
        // response wins and the payload stays untouched.
        let replay = store.send(&created.id, "txn-1", "0", "poison".to_string(), T0 + 2).expect("replay");
        assert_eq!(replay, Msc4388SendOutcome::Updated { sequence_token: "1".to_string() });
        assert_eq!(store.get(&created.id, T0 + 3).expect("get").data, "second");
    }

    #[test]
    fn oversized_payloads_are_rejected_on_create_and_send() {
        let mut store = Msc4388RendezvousStore::new();
        let too_big = "x".repeat(MSC4388_MAX_PAYLOAD_BYTES + 1);

        let err = store.create(too_big.clone(), false, T0).expect_err("create must reject");
        assert_eq!(err.kind, ApiErrorKind::PayloadTooLarge);
        assert_eq!(err.code, MatrixErrorCode::TooLarge);

        let created = create(&mut store, "ok");
        let err = store.send(&created.id, "txn-1", "0", too_big, T0 + 1).expect_err("send must reject");
        assert_eq!(err.kind, ApiErrorKind::PayloadTooLarge);
    }

    #[test]
    fn expired_sessions_are_not_found() {
        let mut store = Msc4388RendezvousStore::new();
        let created = create(&mut store, "hello");

        let err = store.get(&created.id, T0 + MSC4388_SESSION_TTL_MS).expect_err("expired");
        assert_eq!(err.kind, ApiErrorKind::NotFound);
        assert_eq!(err.code, MatrixErrorCode::NotFound);
    }

    #[test]
    fn delete_reports_unknown_sessions_and_removes_live_ones() {
        let mut store = Msc4388RendezvousStore::new();
        let created = create(&mut store, "hello");

        store.delete(&created.id, T0 + 1).expect("delete");
        assert!(store.delete(&created.id, T0 + 2).is_err());
        assert!(store.get(&created.id, T0 + 3).is_err());
    }

    #[test]
    fn unauthenticated_sessions_are_capped() {
        let mut store = Msc4388RendezvousStore::new();
        for _ in 0..MAX_UNAUTHENTICATED_SESSIONS {
            store.create("x".to_string(), false, T0).expect("create within cap");
        }

        let err = store.create("x".to_string(), false, T0).expect_err("cap must reject");
        assert_eq!(err.kind, ApiErrorKind::RateLimited);
        // A login still gets through while the *global* ceiling has room — the
        // anonymous cap only bounds anonymous traffic, not the user.
        store.create("x".to_string(), true, T0).expect("authenticated create allowed below the global cap");
    }

    #[test]
    fn authenticated_sessions_are_capped_by_the_global_limit() {
        let mut store = Msc4388RendezvousStore::new();
        for _ in 0..MAX_TOTAL_SESSIONS {
            store.create("x".to_string(), true, T0).expect("create within the global cap");
        }

        // Authentication must not lift the global ceiling.
        let err = store.create("x".to_string(), true, T0).expect_err("global cap must reject authenticated creates");
        assert_eq!(err.kind, ApiErrorKind::RateLimited);

        // The ceiling is shared, so anonymous creates are rejected too.
        let err = store.create("x".to_string(), false, T0).expect_err("global cap must reject anonymous creates");
        assert_eq!(err.kind, ApiErrorKind::RateLimited);
    }
}
