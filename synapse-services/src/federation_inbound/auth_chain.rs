//! Room-version authorisation for inbound PDUs.

use serde_json::{json, Value};

use synapse_federation::event_auth;

use crate::room::RoomService;

/// Why an inbound PDU failed the room-version authorisation rules.
///
/// Carries both the structured log fields and the user-facing error string so the
/// caller can reproduce the original `security_audit` log events and the
/// `results[]` entry without re-deriving them.
pub(crate) struct AuthChainRejection {
    /// `security_audit` event name.
    pub log_event: &'static str,
    /// Log message.
    pub log_message: &'static str,
    /// Underlying error detail for the log line.
    pub detail: String,
    /// Error text returned to the sending server.
    pub user_error: String,
}

/// Run the room-version authorisation rules for one inbound PDU.
///
/// The seam runs even when `auth_events` is empty: rules 2 (MSC4291), 3.5
/// (MSC4307) and 10.4 (MSC4289) are version-gated, so a v12 event without
/// `auth_events` would otherwise skip all of them. An entry that cannot be
/// resolved is a rejection, not a skip: a rule that compares the referenced event
/// cannot be decided for an event we do not have (see `event_auth::rules`
/// §Fail closed).
pub(crate) async fn check_room_version_auth(
    room_service: &RoomService,
    room_version: &str,
    room_id: &str,
    event_type: &str,
    content: &Value,
    auth_events: &[String],
) -> Result<(), AuthChainRejection> {
    let resolved_records = if auth_events.is_empty() {
        std::collections::HashMap::new()
    } else {
        match room_service.messaging().get_event_records(auth_events).await {
            Ok(records) => records,
            Err(error) => {
                return Err(AuthChainRejection {
                    log_event: "federation_auth_events_unresolvable",
                    log_message: "Could not resolve inbound auth_events — rejecting (fail closed)",
                    detail: error.to_string(),
                    user_error: format!("Could not resolve auth_events: {error}"),
                });
            }
        }
    };

    let resolved_auth_events: Vec<event_auth::ResolvedAuthEvent<'_>> = auth_events
        .iter()
        .map(|auth_event_id| event_auth::ResolvedAuthEvent {
            event_id: auth_event_id.as_str(),
            event: resolved_records.get(auth_event_id),
        })
        .collect();

    // Rule 2 needs the room's create event id and rule 10.4 the room's creator
    // set. Both are room state rather than properties of this PDU, so they are
    // resolved here for the versions that consult them — and failing to read
    // them is a rejection, because neither rule can then be decided.
    let is_v12_plus = synapse_common::room_versions::room_version_at_least(room_version, 12);

    let create_event_id: Option<String> = if is_v12_plus {
        match room_service.messaging().get_room_create_event_id(room_id).await {
            Ok(id) => id,
            Err(error) => {
                return Err(AuthChainRejection {
                    log_event: "federation_create_event_lookup_failed",
                    log_message: "Cannot read the room's create event to apply MSC4291 rule 2 — rejecting",
                    detail: error.to_string(),
                    user_error: "cannot resolve the room's create event to authorise this event".to_string(),
                });
            }
        }
    } else {
        None
    };

    let creators: Vec<String> = if is_v12_plus && event_type == "m.room.power_levels" {
        match room_service.messaging().get_state_events_by_type(room_id, "m.room.create").await {
            Ok(events) => events
                .first()
                .map(|create| {
                    let sender = create.get("sender").and_then(Value::as_str).unwrap_or("");
                    let create_content = create.get("content").cloned().unwrap_or_else(|| json!({}));
                    synapse_common::room_creator::creators_from_create_event(sender, &create_content)
                        .into_iter()
                        .collect::<Vec<String>>()
                })
                .unwrap_or_default(),
            Err(error) => {
                // Fail closed: rule 10.4 cannot be decided without the creator
                // set, and skipping it would accept a power-levels event that may
                // name a creator.
                return Err(AuthChainRejection {
                    log_event: "federation_power_levels_creator_check_failed",
                    log_message: "Cannot read the room's create event to check MSC4289 rule 10.4 — rejecting",
                    detail: error.to_string(),
                    user_error: "cannot resolve the room's creators to authorise this power_levels event".to_string(),
                });
            }
        }
    } else {
        Vec::new()
    };

    let auth_input = event_auth::InboundEventAuth {
        room_version,
        room_id,
        event_type,
        content,
        create_event_id: create_event_id.as_deref(),
        creators: &creators,
        auth_events: &resolved_auth_events,
    };
    event_auth::check_inbound_event_auth(&auth_input).map_err(|error| AuthChainRejection {
        log_event: "federation_auth_rules_rejected",
        log_message: "Inbound PDU failed the room-version authorisation rules",
        detail: error.to_string(),
        user_error: error.to_string(),
    })
}
