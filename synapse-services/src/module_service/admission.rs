//! 第三方准入规则的判据执行（fail-closed 超时语义）。
//!
//! 拆分自 `module_service.rs`：`check_file_size_ratchet.py` 冻结了父文件上限（只许缩小）。

use super::{ModuleService, ThirdPartyRuleContext, ThirdPartyRuleOutput};
use async_trait::async_trait;
use synapse_common::error::ApiError;

/// The `EventAdmissionGate` trait.
///
/// The narrow seam through which the event write path enforces third-party
/// `check_event_allowed` rules. It is deliberately *narrower* than
/// [`ModuleService`]: the messaging layer must be able to **enforce** admission
/// policy without holding the admin-facing read/write surface, and unit tests
/// need a double that does not require Postgres. A trait object rather than an
/// `Option<...>` because a gate that can be absent is a gate that can be
/// skipped — this is the one seam every event write goes through.
///
/// [`has_event_rules`] is separated from [`check_event_allowed`] so the write
/// path can take a zero-cost fast path (and avoid a state read) when no rules
/// are registered — the steady state for a server with no modules installed.
#[async_trait]
pub trait EventAdmissionGate: Send + Sync {
    /// Whether any third-party rule is currently registered.
    ///
    /// See [`check_event_allowed`].
    async fn has_event_rules(&self) -> bool;

    /// Check whether the prospective event is admitted, and return the
    /// (possibly rule-modified) content.
    ///
    /// See [`ThirdPartyRuleOutput`].
    async fn check_event_allowed(&self, context: &ThirdPartyRuleContext) -> Result<ThirdPartyRuleOutput, ApiError>;

    /// The room state the rules are evaluated against.
    ///
    /// Separate from [`check_event_allowed`] so the implementation decides *how*
    /// to obtain it: [`ModuleService`] serves it from the shared
    /// `room_state:{room_id}` cache, because otherwise a single registered rule
    /// turns every event write into an uncached full-state read.
    ///
    /// `reader` is the caller's event reader and is used **only on a cache miss**,
    /// so the unconfigured hot path and the cached path both avoid the query. See
    /// [`crate::room_state_cache`] for the single implementation and the
    /// invalidation contract this depends on.
    async fn room_state_for_rules(
        &self,
        room_id: &str,
        reader: &dyn synapse_storage::event::EventReader,
    ) -> Result<Vec<synapse_storage::event::StateEvent>, ApiError>;

    /// How long [`check_event_allowed`] may take before the caller treats it as
    /// a refusal (fail-closed).
    ///
    /// Part of the trait so the timeout is configuration, not a constant buried
    /// in the caller: [`ModuleService`] returns `third_party_rules.rule_timeout_ms`,
    /// and test doubles choose their own.
    fn event_rule_timeout(&self) -> std::time::Duration;
}

#[async_trait]
impl EventAdmissionGate for ModuleService {
    async fn has_event_rules(&self) -> bool {
        !self.registry.read().await.third_party_rules().is_empty()
    }

    async fn check_event_allowed(&self, context: &ThirdPartyRuleContext) -> Result<ThirdPartyRuleOutput, ApiError> {
        self.check_third_party_rules(context).await
    }

    async fn room_state_for_rules(
        &self,
        room_id: &str,
        reader: &dyn synapse_storage::event::EventReader,
    ) -> Result<Vec<synapse_storage::event::StateEvent>, ApiError> {
        crate::room_state_cache::cached_room_state(&self.state_cache, reader, room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read room state for third-party rules", e))
    }

    fn event_rule_timeout(&self) -> std::time::Duration {
        self.rule_timeout
    }
}

/// Consult the third-party event admission gate for a prospective event.
///
/// This is the **single** implementation of "ask the rules whether this event
/// may be persisted, and apply any content rewrite they returned". Every local
/// write entry point routes through it — the messaging chokepoints
/// ([`crate::room::messaging`]) and the membership flows
/// ([`crate::room::membership`]) — so the ordering rule (consult before the
/// state change, refuse with `403`) and the rewrite rule live in exactly one
/// place.
///
/// `allow_modification` is `true` only when the persisted bytes are the ones
/// *we* authored and are about to write, so a rule may rewrite `params.content`.
/// It is `false` for a PDU another server already signed and hashed (inbound
/// federation state) or whose signed/returned form is what we persist — a
/// rewrite there could not be honoured and would desync the event from its
/// signature.
///
/// A server with no rules registered takes the [`EventAdmissionGate::has_event_rules`]
/// fast path and never reads room state, so the steady state costs one
/// in-memory lock acquisition.
pub async fn consult_event_admission(
    gate: &dyn EventAdmissionGate,
    event_reader: &dyn synapse_storage::EventReader,
    params: &mut synapse_storage::CreateEventParams,
    allow_modification: bool,
) -> Result<(), ApiError> {
    if !gate.has_event_rules().await {
        return Ok(());
    }

    // Served from the shared `room_state:{room_id}` cache by the gate, so a
    // configured rule does not turn every event write into an uncached
    // full-state read (see `crate::room_state_cache`).
    let state_events = gate
        .room_state_for_rules(&params.room_id, event_reader)
        .await?
        .iter()
        .map(|e| {
            serde_json::json!({
                "event_id": e.event_id,
                "sender": e.user_id,
                "type": e.event_type,
                "content": e.content,
                "state_key": e.state_key,
            })
        })
        .collect();

    apply_admission_verdict(gate, params, state_events, allow_modification).await
}

/// Same contract as [`consult_event_admission`], for an event whose room has no
/// committed state yet — i.e. the creation transaction.
///
/// Room creation writes its whole initial state inside one transaction, and the
/// room's state record is only seeded once that transaction commits
/// (`seed_new_room`). A current-state read during creation is therefore
/// fail-closed (`missing_state_group`, A4/A1), which used to turn every
/// `createRoom` into `500` as soon as an admission rule was configured. The
/// caller passes the state the transaction has emitted so far, which is exactly
/// the state "before" the event being written.
pub async fn consult_event_admission_with_state(
    gate: &dyn EventAdmissionGate,
    state_events: Vec<serde_json::Value>,
    params: &mut synapse_storage::CreateEventParams,
    allow_modification: bool,
) -> Result<(), ApiError> {
    if !gate.has_event_rules().await {
        return Ok(());
    }

    apply_admission_verdict(gate, params, state_events, allow_modification).await
}

/// 把规则判据落到 `params` 上：超时 / 拒绝一律 fail-closed，允许时按需改写 content。
pub(super) async fn apply_admission_verdict(
    gate: &dyn EventAdmissionGate,
    params: &mut synapse_storage::CreateEventParams,
    state_events: Vec<serde_json::Value>,
    allow_modification: bool,
) -> Result<(), ApiError> {
    let context = ThirdPartyRuleContext {
        event_id: params.event_id.clone(),
        room_id: params.room_id.clone(),
        sender: params.user_id.clone(),
        event_type: params.event_type.clone(),
        content: params.content.clone(),
        state_events,
    };

    // P-19: a rule gets its own deadline, and running out of it is a **refusal**
    // (fail-closed), not a server error. Before this the only bound was the whole
    // request budget (`request_timeout_middleware`): a hung rule consumed it and
    // the client saw an unrelated `408 M_REQUEST_TIMEOUT`, while an inbound
    // federation transaction held a request slot until then.
    let rule_timeout = gate.event_rule_timeout();
    let outcome = match tokio::time::timeout(rule_timeout, gate.check_event_allowed(&context)).await {
        Ok(result) => result?,
        Err(_) => {
            ::tracing::warn!(
                room_id = %params.room_id,
                event_type = %params.event_type,
                sender = %params.user_id,
                timeout_ms = rule_timeout.as_millis() as u64,
                "Third-party admission rule timed out; refusing the event (fail-closed)"
            );
            return Err(ApiError::forbidden(format!(
                "Event refused by a third-party rule: no verdict within {}ms",
                rule_timeout.as_millis()
            )));
        }
    };

    if !outcome.is_allowed {
        return Err(ApiError::forbidden(
            outcome.reason.unwrap_or_else(|| "Event refused by a third-party rule".to_string()),
        ));
    }

    if allow_modification {
        if let Some(modified) = outcome.modified_content {
            params.content = modified;
        }
    }

    Ok(())
}
