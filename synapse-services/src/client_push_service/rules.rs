//! Push rule 的 JSON 序列化与 `rule_id`/大小上限校验。

use serde_json::{json, Value};

use synapse_common::ApiError;
use synapse_storage::push::PushRuleScopedRow;

use super::{MAX_PUSH_RULE_ID_LEN, MAX_PUSH_RULE_SIZE};

/// Combined UTF-8 byte size of a rule's serialised `conditions` + `actions`,
/// the quantity bounded by [`MAX_PUSH_RULE_SIZE`].
///
/// Mirrors upstream Synapse's `_push_rule_size_for_limits`: the length of the
/// compact JSON encoding, not a pretty-printed one. An absent (`None`)
/// `conditions` value contributes zero bytes.
pub(super) fn push_rule_size(conditions: Option<&Value>, actions: &Value) -> usize {
    let conditions_len = conditions.map_or(0, |c| c.to_string().len());
    conditions_len + actions.to_string().len()
}

/// Enforce the per-rule `rule_id` length and `conditions` + `actions` size
/// caps, returning a 413 `M_TOO_LARGE` on violation.
pub(super) fn ensure_push_rule_within_limits(
    rule_id: &str,
    conditions: Option<&Value>,
    actions: &Value,
) -> Result<(), ApiError> {
    if rule_id.len() > MAX_PUSH_RULE_ID_LEN {
        return Err(ApiError::too_large(format!(
            "Push rule ID length {} exceeds the limit of {MAX_PUSH_RULE_ID_LEN}",
            rule_id.len()
        )));
    }
    let size = push_rule_size(conditions, actions);
    if size > MAX_PUSH_RULE_SIZE {
        return Err(ApiError::too_large(format!("Push rule size {size} exceeds the limit of {MAX_PUSH_RULE_SIZE}")));
    }
    Ok(())
}

/// Map one `push_rules` row to its Matrix JSON representation.
///
/// Shared by the per-kind reader and the full-document builder so the two
/// cannot drift apart.
pub(super) fn rule_to_json(
    rule_id: &str,
    is_default: bool,
    is_enabled: bool,
    pattern: Option<&str>,
    conditions: Option<&Value>,
    actions: Option<Value>,
) -> Value {
    json!({
        "rule_id": rule_id,
        "default": is_default,
        "enabled": is_enabled,
        "pattern": pattern,
        "conditions": conditions,
        "actions": actions.unwrap_or_else(|| json!([]))
    })
}

/// Rebuild the `GET /pushrules` document from persisted rows.
///
/// Shape: `{"global": {<kind>: [rule, ...]}, "devices": {<device_id>: {<kind>: [rule, ...]}}}`.
/// The rows arrive pre-sorted (`scope, kind, priority, rule_id`), so a single pass
/// preserves the user-defined within-kind order (`before` / `after`) the spec requires.
///
/// Only `global` and `device/<device_id>` scopes are recognised — the same
/// constraint the HTTP layer enforces (`get_push_rules_scope` rejects anything
/// else). Rows with any other `scope` are skipped rather than inventing a bucket.
///
/// Shared with the sync service, which emits the same document as the synced
/// `m.push_rules` account-data event.
pub(crate) fn rules_to_content(rows: Vec<PushRuleScopedRow>) -> Value {
    let mut content = json!({"global": {}, "devices": {}});
    for row in rows {
        let bucket = if row.scope == "global" {
            content["global"].as_object_mut()
        } else if let Some(device_id) = row.scope.strip_prefix("device/") {
            content["devices"]
                .as_object_mut()
                .and_then(|devices| devices.entry(device_id.to_string()).or_insert_with(|| json!({})).as_object_mut())
        } else {
            continue;
        };
        let Some(bucket) = bucket else { continue };
        let rule = rule_to_json(
            &row.rule_id,
            row.is_default,
            row.is_enabled,
            row.pattern.as_deref(),
            row.conditions.as_ref(),
            row.actions,
        );
        if let Some(rules) = bucket.entry(row.kind).or_insert_with(|| json!([])).as_array_mut() {
            rules.push(rule);
        }
    }
    content
}
