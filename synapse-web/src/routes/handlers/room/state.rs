//! Room state handlers, split by concern to stay under the file-size ratchet.

mod beacon;
mod read;
mod write;

pub(crate) use beacon::is_beacon_info_event;
#[cfg(feature = "beacons")]
pub use beacon::parse_beacon_info_content;
pub(crate) use read::*;
pub(crate) use write::*;

#[cfg(test)]
mod tests {
    use super::super::normalize_room_event_type;
    use super::filter_state_events_by_type;
    use serde_json::json;

    #[test]
    fn test_normalize_room_event_type_preserves_namespaced_types() {
        assert_eq!(normalize_room_event_type("org.matrix.msc3672.beacon_info"), "org.matrix.msc3672.beacon_info");
        assert_eq!(normalize_room_event_type("m.beacon_info"), "m.beacon_info");
        assert_eq!(normalize_room_event_type("m.room.member"), "m.room.member");
        assert_eq!(normalize_room_event_type("com.hula.custom"), "com.hula.custom");
    }

    #[test]
    fn test_normalize_room_event_type_prefixes_short_names() {
        assert_eq!(normalize_room_event_type("create"), "m.room.create");
        assert_eq!(normalize_room_event_type("power_levels"), "m.room.power_levels");
    }

    fn state_event(event_type: &str, state_key: &str) -> serde_json::Value {
        json!({
            "event_id": format!("${event_type}:{state_key}"),
            "sender": "@alice:example.com",
            "type": event_type,
            "state_key": state_key,
            "content": {}
        })
    }

    #[test]
    fn test_filter_state_events_by_type_returns_only_matching_events() {
        let events = vec![
            state_event("m.room.member", "@alice:example.com"),
            state_event("m.room.member", "@bob:example.com"),
            state_event("m.room.create", ""),
            state_event("m.room.power_levels", ""),
        ];

        let filtered = filter_state_events_by_type(&events, "m.room.member");

        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|e| e.get("type").and_then(|v| v.as_str()) == Some("m.room.member")));
    }

    #[test]
    fn test_filter_state_events_by_type_returns_empty_when_no_match() {
        let events = vec![state_event("m.room.member", "@alice:example.com"), state_event("m.room.create", "")];

        let filtered = filter_state_events_by_type(&events, "m.room.power_levels");

        assert!(filtered.is_empty());
    }

    #[test]
    fn test_filter_state_events_by_type_returns_empty_for_empty_input() {
        let events: Vec<serde_json::Value> = vec![];
        let filtered = filter_state_events_by_type(&events, "m.room.member");
        assert!(filtered.is_empty());
    }

    #[test]
    fn test_filter_state_events_by_type_is_exact_match() {
        let events = vec![state_event("m.room.member", "@alice:example.com")];

        // Prefix substring should not match.
        assert!(filter_state_events_by_type(&events, "m.room").is_empty());
        // Case-sensitive exact match.
        assert_eq!(filter_state_events_by_type(&events, "m.room.member").len(), 1);
    }

    #[test]
    fn test_filter_state_events_by_type_handles_events_missing_type_field() {
        let events = vec![
            json!({"event_id": "$1", "state_key": "", "content": {}}),
            state_event("m.room.member", "@alice:example.com"),
        ];

        let filtered = filter_state_events_by_type(&events, "m.room.member");
        assert_eq!(filtered.len(), 1);
    }
}
