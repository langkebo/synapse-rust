//! The two write-authorization gates for room events.
//!
//! They are a pair, in one module, because they answer the same question — "may
//! *this* caller write *this* event to *this* room?" — for the two kinds of
//! write: [`ensure_room_state_write_access`] for state events and
//! [`ensure_message_write_access`] for everything else.
//!
//! They live together, and outside `mod.rs`, because of a failure mode that has
//! now shown up twice: a **second surface** that writes the same events needs the
//! *identical* gate, and a hand-rolled near-copy is how the two doors drift
//! apart. `PUT .../rooms/{roomId}/delayed_event/{eventType}/{txnId}` (MSC4140) is
//! such a surface, and it is the sharpest case — it only *schedules* the write;
//! the background dispatcher performs it later with **no** further authorization
//! check (`src/server/mod.rs`). A gate that is even slightly weaker here is an
//! escalation that lands minutes later, on a task nobody is watching.
//!
//! Splitting them out also keeps `handlers/room/mod.rs` under the 500-line
//! file-size ratchet (`scripts/ci/check_file_size_ratchet.py`), which the previous
//! path had just crossed.

use super::state::is_beacon_info_event;
use crate::routes::context::RoomContext;
use crate::routes::{ensure_room_member_ctx, AuthenticatedUser};
use synapse_common::{ApiError, ContentSanitizer};

/// MSC3672：`beacon_info` 的 `state_key` 必须等于发送者，且允许任意房间成员写入自己的信标，
/// 不受 `state_default` 限制（否则默认 PL 50 会让普通成员无法启动信标）。
fn is_self_beacon_info_write(event_type: &str, state_key: Option<&str>, user_id: &str) -> bool {
    is_beacon_info_event(event_type) && state_key == Some(user_id)
}

/// See [`ensure_room_state_write_access`].
///
/// `state_key` is the key the event will actually be written under — the caller
/// must pass it whenever it knows it. It exists because `m.room.member`'s
/// authorization depends on **who the target is**, not just on the sender's
/// power level: `PUT .../state/m.room.member/{userId}` and the MSC4140 delay
/// endpoint (whose `state_key` comes from the body) both let a client name
/// another user, and the sender's `state_default` level says nothing about
/// whether they may ban, kick or invite *that* user. `None` is therefore
/// rejected for `m.room.member` rather than silently treated as "no target
/// check": a fail-open default here is exactly the escalation this gate exists
/// to stop.
pub(crate) async fn ensure_room_state_write_access(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
    event_type: &str,
    state_key: Option<&str>,
    content: &serde_json::Value,
) -> Result<(), ApiError> {
    ensure_room_member_ctx(ctx, auth_user, room_id, "You must be a member of this room to send state events").await?;

    if is_self_beacon_info_write(event_type, state_key, &auth_user.user_id) {
        return Ok(());
    }

    ctx.room_auth.verify_state_event_write(room_id, &auth_user.user_id, event_type).await?;

    // `m.room.member` is not authorized by `power_levels.events` /
    // `state_default` alone — those only say the sender outranks the *event
    // type*. The membership rules (`invite`/`kick`/`ban` thresholds, target
    // power, creator protection) additionally gate *the target*.
    if event_type == "m.room.member" {
        let target = state_key
            .ok_or_else(|| ApiError::bad_request("m.room.member requires an explicit state_key".to_string()))?;
        ctx.room_auth.verify_membership_state_write(room_id, &auth_user.user_id, target, content).await?;
        if content.get("membership").and_then(|v| v.as_str()) == Some("invite") {
            ctx.space_service.authorize_space_room_invite(room_id, &auth_user.user_id).await?;
        }
    }

    // A power-levels event must also satisfy the power-levels *change* rules
    // (cannot elevate above yourself, cannot touch an equal-or-higher level, and
    // — room v12+, MSC4289 rule 10.4 — must not name a creator). Those rules need
    // the new content, which is why this is not folded into
    // `verify_state_event_write`. The canonical client path for a power-levels
    // update is `PUT /state/m.room.power_levels`, so the check has to live here
    // and not only on the `/send` path.
    if event_type == "m.room.power_levels" {
        ctx.room_auth.verify_power_levels_change(room_id, &auth_user.user_id, content).await?;
    }

    Ok(())
}

/// The message-path gate, i.e. everything `/send` checks **before** it writes.
///
/// Membership is enforced implicitly by
/// [`RoomAuth::verify_message_event_write`]: a non-member resolves to power
/// level `-1`, which is below every `events_default` the room can hold.
///
/// This is the **only** authorization a delayed event ever gets (see the module
/// docs), so it is deliberately the *whole* of `/send`'s preflight — power level,
/// room encryption, the power-levels change rules and the MSC3806 content scan —
/// rather than the subset that looks load-bearing today.
///
/// `content` is `&mut` because a `m.room.message` body is rewritten in place:
/// the HTML sanitizer replaces `formatted_body`, and the content scanner may
/// veto the text. Both run *before* the delayed-event branch, so a scheduled
/// message is sanitized and scanned exactly like an immediate one.
pub(crate) async fn ensure_message_write_access(
    ctx: &RoomContext,
    auth_user: &AuthenticatedUser,
    room_id: &str,
    event_type: &str,
    content: &mut serde_json::Value,
) -> Result<(), ApiError> {
    ctx.room_auth.verify_message_event_write(room_id, &auth_user.user_id, event_type).await?;

    if event_type == "m.room.encrypted" {
        let is_encrypted = ctx.room_service.state().check_room_has_encryption(room_id).await?;

        if !is_encrypted {
            return Err(ApiError::bad_request(
                "Cannot send encrypted message to a room where encryption is not enabled. Enable encryption first by sending an m.room.encryption state event.".to_string(),
            ));
        }
    }

    if event_type == "m.room.power_levels" {
        ctx.room_auth.verify_power_levels_change(room_id, &auth_user.user_id, content).await?;
    }

    if event_type == "m.room.message" {
        let format = content.get("format").and_then(|v| v.as_str()).unwrap_or("");
        if format == "org.matrix.custom.html" {
            if let Some(html) = content.get("formatted_body").and_then(|v| v.as_str()) {
                let sanitizer = ContentSanitizer::default();
                let cleaned = sanitizer.sanitize(html);
                content["formatted_body"] = serde_json::Value::String(cleaned);
            }
        }
        // MSC3806: scan the message body **when scanning is configured**.
        //
        // The policy (disabled ⇒ pass-through, scanner unreachable ⇒ fail-closed,
        // `safe: false` ⇒ 403) lives in exactly one place,
        // `content_scanner::scan_text_when_enabled`, the same way the media
        // upload path uses `scan_when_enabled`.  Calling
        // `ctx.content_scanner.scan_text(..).await?` directly here propagated
        // `M_CONTENT_SCAN_DISABLED` (501) whenever scanning was off — and since
        // `content_scanner.enabled: false` is the shipped default
        // (`docker/config/homeserver.yaml`), that made **every** `m.room.message`
        // send fail with 501 in the default configuration.
        let text = content.get("body").and_then(|v| v.as_str()).unwrap_or("");
        synapse_services::content_scanner::scan_text_when_enabled(
            ctx.content_scanner.as_ref(),
            ctx.metrics.as_ref(),
            &format!("msg:{}:{}", room_id, auth_user.user_id),
            text,
        )
        .await?;
    }

    // 阅后即焚准入（B2）：带 `m.burn_after_read` 的消息必须来自 1:1 私密好友
    // DM。作为写入门禁的最后一步拒掉非合格房间，避免焚毁承诺写进事件图。
    #[cfg(feature = "burn-after-read")]
    if content.get("m.burn_after_read").is_some() {
        ctx.burn_after_read.ensure_burn_eligible(room_id, &auth_user.user_id).await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_self_beacon_info_write;

    #[test]
    fn self_beacon_info_write_is_allowed() {
        let alice = "@alice:example.com";
        assert!(is_self_beacon_info_write("m.beacon_info", Some(alice), alice));
        assert!(is_self_beacon_info_write("org.matrix.msc3672.beacon_info", Some(alice), alice));
    }

    #[test]
    fn non_self_beacon_info_write_is_not_whitelisted() {
        let alice = "@alice:example.com";
        let bob = "@bob:example.com";
        assert!(!is_self_beacon_info_write("m.beacon_info", Some(bob), alice));
        assert!(!is_self_beacon_info_write("m.beacon_info", None, alice));
        assert!(!is_self_beacon_info_write("m.room.name", Some(alice), alice));
        assert!(!is_self_beacon_info_write("org.matrix.msc3672.beacon_info", Some(""), alice));
    }
}
