//! Friends opt-in EDU handlers (`m.friend_request` / `m.friend_request.accepted`).
//!
//! Split out of `edu.rs` so the dispatcher module stays within its file-size
//! ratchet ceiling; behaviour and counters are unchanged.

use super::*;

// ---------------------------------------------------------------------------
// Friends opt-in EDUs (`m.friend_request` / `m.friend_request.accepted`)
// ---------------------------------------------------------------------------

/// Handle `m.friend_request` EDU from federation (friends opt-in).
///
/// Delegates to `FriendFederation::on_receive_friend_request`, which validates
/// the origin/requester binding and hands the payload to `FriendRoomService`.
#[cfg(feature = "friends")]
pub(super) async fn handle_friend_request_edu(
    ctx: &FederationContext,
    origin: &str,
    edu: &Value,
    _remaining: usize,
) -> EduProcessResult {
    let content = match edu.get("content") {
        Some(c) => c.clone(),
        None => {
            increment_counter(ctx, "federation_inbound_friend_request_dropped_total");
            return EduProcessResult { dropped: 1, ..Default::default() };
        }
    };

    let provider: std::sync::Arc<dyn synapse_common::traits::FriendRoomProvider> = ctx.friend_room_service.clone();
    let federation = synapse_federation::friend::FriendFederation::new(provider);

    match federation.on_receive_friend_request(origin, content).await {
        Ok(()) => {
            increment_counter(ctx, "federation_inbound_friend_request_processed_total");
            EduProcessResult { processed: 1, dropped: 0, errored: 0 }
        }
        Err(e) => {
            ::tracing::warn!(error = %e, origin = %origin, "Failed to handle m.friend_request EDU");
            increment_counter(ctx, "federation_inbound_friend_request_error_total");
            EduProcessResult { processed: 0, dropped: 0, errored: 1 }
        }
    }
}

/// `friends` feature disabled: drop `m.friend_request` EDUs without processing.
#[cfg(not(feature = "friends"))]
#[allow(clippy::unused_async)] // async to match the dispatcher's `.await` call site
pub(super) async fn handle_friend_request_edu(
    ctx: &FederationContext,
    origin: &str,
    _edu: &Value,
    _remaining: usize,
) -> EduProcessResult {
    ::tracing::debug!(origin = %origin, "Dropping m.friend_request EDU (friends feature disabled)");
    increment_counter(ctx, "federation_inbound_friend_request_dropped_total");
    EduProcessResult { dropped: 1, ..Default::default() }
}

/// Handle `m.friend_request.accepted` EDU from federation (friends opt-in).
///
/// Sent by the accepter's homeserver. Delegates to
/// `FriendFederation::on_receive_friend_accept`, which validates that the
/// accepter belongs to `origin` and then joins the shared DM room / records the
/// friendship locally via `FriendRoomService`.
#[cfg(feature = "friends")]
pub(super) async fn handle_friend_accept_edu(
    ctx: &FederationContext,
    origin: &str,
    edu: &Value,
    _remaining: usize,
) -> EduProcessResult {
    let content = match edu.get("content") {
        Some(c) => c.clone(),
        None => {
            increment_counter(ctx, "federation_inbound_friend_accept_dropped_total");
            return EduProcessResult { dropped: 1, ..Default::default() };
        }
    };

    let provider: std::sync::Arc<dyn synapse_common::traits::FriendRoomProvider> = ctx.friend_room_service.clone();
    let federation = synapse_federation::friend::FriendFederation::new(provider);

    match federation.on_receive_friend_accept(origin, content).await {
        Ok(()) => {
            increment_counter(ctx, "federation_inbound_friend_accept_processed_total");
            EduProcessResult { processed: 1, dropped: 0, errored: 0 }
        }
        Err(e) => {
            ::tracing::warn!(error = %e, origin = %origin, "Failed to handle m.friend_request.accepted EDU");
            increment_counter(ctx, "federation_inbound_friend_accept_error_total");
            EduProcessResult { processed: 0, dropped: 0, errored: 1 }
        }
    }
}

/// `friends` feature disabled: drop `m.friend_request.accepted` EDUs.
#[cfg(not(feature = "friends"))]
#[allow(clippy::unused_async)] // async to match the dispatcher's `.await` call site
pub(super) async fn handle_friend_accept_edu(
    ctx: &FederationContext,
    origin: &str,
    _edu: &Value,
    _remaining: usize,
) -> EduProcessResult {
    ::tracing::debug!(origin = %origin, "Dropping m.friend_request.accepted EDU (friends feature disabled)");
    increment_counter(ctx, "federation_inbound_friend_accept_dropped_total");
    EduProcessResult { dropped: 1, ..Default::default() }
}
