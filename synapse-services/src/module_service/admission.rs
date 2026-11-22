//! 第三方准入规则的判据执行（fail-closed 超时语义）。
//!
//! 拆分自 `module_service.rs`：`check_file_size_ratchet.py` 冻结了父文件上限（只许缩小）。

use super::{EventAdmissionGate, ThirdPartyRuleContext};
use synapse_common::error::ApiError;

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
