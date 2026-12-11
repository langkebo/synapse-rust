use serde_json::Value;
use std::sync::Arc;
use synapse_common::ApiError;
use synapse_storage::push::PushStoreApi;

/// Maximum UTF-8 byte length of a push rule ID. Mirrors upstream Synapse's
/// `push_rules.rule_id_length` (ELEMENTSEC-2026-1071).
const MAX_PUSH_RULE_ID_LEN: usize = 300;

/// Maximum combined UTF-8 byte size of a rule's serialised `conditions` +
/// `actions`. Mirrors upstream Synapse's `push_rules.rule_size`.
const MAX_PUSH_RULE_SIZE: usize = 1024;

/// Maximum number of push rules a single user may store. Mirrors upstream
/// Synapse's `push_rules.rule_count`.
const MAX_PUSH_RULES_PER_USER: i64 = 10_000;

/// Page size used by `GET /_matrix/client/v3/notifications` when the caller
/// omits `limit` (Matrix Client-Server API default).
pub const DEFAULT_NOTIFICATIONS_LIMIT: i64 = 50;

/// Upper bound on one notifications page. Requests above it are clamped rather
/// than rejected, matching upstream Synapse's behaviour for oversized limits.
pub const MAX_NOTIFICATIONS_LIMIT: i64 = 500;

/// One page of a user's notification inbox.
#[derive(Debug, Clone)]
pub struct NotificationsPage {
    /// The `notifications` array of the response body.
    pub notifications: Vec<Value>,
    /// Cursor for the next page: the `next_token` of the response. `None` means
    /// this is the last page — callers must not loop on an absent token.
    pub next_token: Option<String>,
}

/// One page of a single room's notification list
/// (`GET /_matrix/vendor/v1/rooms/{room_id}/notifications`).
///
/// Shape-identical to [`NotificationsPage`] (`notifications` + `next_token`), so
/// it is an alias rather than a second declaration (RD-3).
pub type RoomNotificationsPage = NotificationsPage;

/// The `only` filters of `GET /_matrix/client/v3/notifications`.
///
/// Only the three enumerable filters are supported. The remaining Matrix
/// filters (`highlight`, `is_encrypted`, `is_one_to_one`,
/// `contains_user_name:`) are rejected with 400 instead of being silently
/// ignored: answering with an unfiltered page would make a caller believe the
/// filter matched.
#[derive(Debug, Clone, Default)]
pub struct NotificationFilters {
    /// `only=room_id:<room id>` — repeated values are OR-ed.
    pub room_ids: Vec<String>,
    /// `only=type:<event type>` — repeated values are OR-ed.
    pub event_types: Vec<String>,
    /// `only=sender:<user id>` — repeated values are OR-ed.
    pub senders: Vec<String>,
}

impl NotificationFilters {
    /// Parses the repeatable `only` query parameter.
    ///
    /// # Errors
    ///
    /// Returns 400 `M_INVALID_PARAM` for a value without `:`, an empty value,
    /// or an unsupported filter key.
    pub fn from_only_params(only: &[String]) -> Result<Self, ApiError> {
        let mut filters = Self::default();
        for raw in only {
            let (key, value) = raw
                .split_once(':')
                .ok_or_else(|| ApiError::invalid_param(format!("`only` filter `{raw}` must be `<key>:<value>`")))?;
            if value.is_empty() {
                return Err(ApiError::invalid_param(format!("`only` filter `{key}` has an empty value")));
            }
            match key {
                "room_id" => filters.room_ids.push(value.to_owned()),
                "type" => filters.event_types.push(value.to_owned()),
                "sender" => filters.senders.push(value.to_owned()),
                other => {
                    return Err(ApiError::invalid_param(format!(
                        "unsupported `only` filter `{other}`; this server supports \
                         `room_id:`, `type:` and `sender:`"
                    )));
                }
            }
        }
        Ok(filters)
    }
}

#[derive(Debug, Clone)]
/// The `UpsertPusherRequest` struct.
pub struct UpsertPusherRequest {
    /// The `user_id` field.
    pub user_id: String,
    /// The `device_id` field.
    pub device_id: String,
    /// The `pushkey` field.
    pub pushkey: String,
    /// The `kind` field.
    pub kind: String,
    /// The `app_id` field.
    pub app_id: String,
    /// The `app_display_name` field.
    pub app_display_name: String,
    /// The `device_display_name` field.
    pub device_display_name: String,
    /// The `profile_tag` field.
    pub profile_tag: Option<String>,
    /// The `lang` field.
    pub lang: String,
    /// The `data` field.
    pub data: Option<Value>,
}

/// The `UpsertPushRuleRequest` struct.
#[derive(Debug, Clone)]
pub struct UpsertPushRuleRequest {
    /// The `user_id` field.
    pub user_id: String,
    /// The `scope` field.
    pub scope: String,
    /// The `kind` field.
    pub kind: String,
    /// The `rule_id` field.
    pub rule_id: String,
    /// The `pattern` field.
    pub pattern: Option<String>,
    /// The `conditions` field.
    pub conditions: Option<Value>,
    /// The `actions` field.
    pub actions: Value,
    /// `?before=<rule_id>` — make this rule the next-most important of its kind
    /// (place it immediately before the anchor). Mutually exclusive with [`Self::after`].
    pub before: Option<String>,
    /// `?after=<rule_id>` — make this rule the next-less important of its kind
    /// (place it immediately after the anchor). Mutually exclusive with [`Self::before`].
    pub after: Option<String>,
}

/// The `ClientPushService` struct.
pub struct ClientPushService {
    push_storage: Arc<dyn PushStoreApi>,
}

mod notifications;
mod push_rules;
mod pushers;
mod rules;

#[cfg(test)]
mod tests;

pub(crate) use rules::rules_to_content;
