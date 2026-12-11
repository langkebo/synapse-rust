//! Post-persist side effects for an inbound federation PDU.
//!
//! Kept out of `transaction.rs` so the transaction handler stays within the
//! file-size ratchet (see audit `ERR-01` / `ARC-01`): the handler owns the
//! per-PDU validation pipeline and the persist outcome, this module owns what
//! happens *after* the event row is committed.

use crate::routes::context::FederationContext;
use serde_json::Value;

/// Everything the post-persist side effects need about the PDU that was just
/// committed. Borrowed so the caller keeps ownership of its locals.
pub(super) struct PersistedPdu<'a> {
    /// Request correlation id (logs only).
    pub request_id: &'a str,
    /// Transaction id from the path (logs only).
    pub txn_id: &'a str,
    /// Sending server name (logs only).
    pub origin: &'a str,
    /// Reference hash / event id that was persisted.
    pub event_id: &'a str,
    /// Room the event belongs to.
    pub room_id: &'a str,
    /// Event type.
    pub event_type: &'a str,
    /// Sending user.
    pub user_id: &'a str,
    /// State key, when the PDU is a state event.
    pub state_key: Option<&'a str>,
    /// Content handed to application services (pre-admission copy).
    pub content_for_as: &'a Value,
    /// The raw PDU, source of the origin server's signature material.
    pub pdu: &'a Value,
    /// Redaction target, when the PDU is an `m.room.redaction`.
    pub redacts_target: Option<&'a str>,
}

/// Apply the side effects that follow a successfully persisted inbound PDU.
///
/// Every step here is best-effort and logged on failure: the event row is
/// already committed and the sender will be told `success`, so returning an
/// error would either duplicate the event on retry or make the sender believe a
/// stored event was rejected.
pub(super) async fn apply_side_effects(ctx: &FederationContext, pdu: PersistedPdu<'_>) {
    let PersistedPdu {
        request_id,
        txn_id,
        origin,
        event_id,
        room_id,
        event_type,
        user_id,
        state_key,
        content_for_as,
        pdu,
        redacts_target,
    } = pdu;

    ctx.room_service.dispatch_appservice_event(event_id, room_id, event_type, user_id, content_for_as, state_key).await;

    // Persist the **origin server's** signature/hash pair. Without it a
    // re-emitted PDU would carry only our signature, and the peer that requires
    // the sender's signature would reject it. The same post-insert mechanism the
    // local signing path and the inbound membership path use — one mechanism,
    // one predicate (`synapse_common::event_utils::signature_material`).
    if let Some((hashes, signatures)) =
        synapse_common::event_utils::signature_material(pdu.get("hashes"), pdu.get("signatures"))
    {
        if let Err(e) =
            ctx.room_service.messaging().update_event_signatures_and_hashes(event_id, &signatures, &hashes).await
        {
            ::tracing::warn!(
                request_id = %request_id,
                txn_id = %txn_id,
                origin = %origin,
                event_id = %event_id,
                error = %e,
                "failed to persist the origin server's signature material"
            );
        }
    }

    // P0-08: if this was a redaction PDU, apply the content stripping to the
    // target event. This is what makes redactions from remote servers actually
    // take effect on events stored locally. Done after the redaction event
    // itself is persisted so the redaction is recorded even if the target is
    // missing.
    //
    // `events.redacted_by` is a self-referential FK to `events.event_id`
    // (`fk_events_redacted_by`), so it records the redaction EVENT's id — the
    // PDU we just persisted, whose id is `event_id` — not the sending user's id.
    if let Some(target_event_id) = redacts_target {
        if let Err(e) =
            ctx.room_service.messaging().redact_event_content(target_event_id, room_id, Some(event_id)).await
        {
            ::tracing::warn!(
                target: "security_audit",
                request_id = %request_id,
                txn_id = %txn_id,
                origin = %origin,
                redaction_event_id = %event_id,
                target_event_id = %target_event_id,
                error = %e,
                "Federation redaction PDU persisted but target content redaction failed"
            );
        }
    }
}
