//! `types.rs` 的单元测试（从原文件拆出，满足文件行数棘轮）。

use super::*;

#[test]
fn test_user_id_creation() {
    let user_id = UserId("@alice:example.com".to_string());
    assert_eq!(user_id.as_str(), "@alice:example.com");
    assert_eq!(format!("{user_id}"), "@alice:example.com");
}

#[test]
fn test_user_id_serialization() {
    let user_id = UserId("@bob:matrix.org".to_string());
    let json = serde_json::to_string(&user_id).unwrap();
    assert_eq!(json, "\"@bob:matrix.org\"");
}

#[test]
fn test_room_alias_creation() {
    let alias = RoomAlias("#general:example.com".to_string());
    assert_eq!(alias.as_str(), "#general:example.com");
    assert_eq!(format!("{alias}"), "#general:example.com");
}

#[test]
fn test_event_id_creation() {
    let event_id = EventId("$abc123:example.com".to_string());
    assert_eq!(event_id.as_str(), "$abc123:example.com");
    assert_eq!(format!("{event_id}"), "$abc123:example.com");
}

// ─────────────────────────────────────────────────────────────────────────────
// P3-9: Matrix ID newtype tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_matrix_id_constructors() {
    // ServerName
    let server: ServerName = "matrix.org".parse().unwrap();
    assert_eq!(server.as_str(), "matrix.org");

    // RoomId
    let room = RoomId::new_unchecked("!abc:matrix.org");
    assert_eq!(room.as_str(), "!abc:matrix.org");
    assert_eq!(format!("{room}"), "!abc:matrix.org");

    // DeviceId
    let dev = DeviceId::new_unchecked("JLAIKJWLEI");
    assert_eq!(dev.as_str(), "JLAIKJWLEI");

    // TransactionId
    let txn = TransactionId::new_unchecked("tn123");
    assert_eq!(txn.as_str(), "tn123");

    // MxcUri
    let mxc = MxcUri::new_unchecked("mxc://matrix.org/AQDaVFlbkQoErdOgqWRgiGSV");
    assert_eq!(mxc.as_str(), "mxc://matrix.org/AQDaVFlbkQoErdOgqWRgiGSV");

    // MediaId
    let mid = MediaId::new_unchecked("AQDaVFlbkQoErdOgqWRgiGSV");
    assert_eq!(mid.as_str(), "AQDaVFlbkQoErdOgqWRgiGSV");
}

#[test]
fn test_matrix_id_hash_eq() {
    use std::collections::HashSet;
    let mut set: HashSet<RoomId> = HashSet::new();
    set.insert(RoomId::new_unchecked("!a:m.org"));
    set.insert(RoomId::new_unchecked("!a:m.org"));
    set.insert(RoomId::new_unchecked("!b:m.org"));
    assert_eq!(set.len(), 2);

    // Equality
    assert_eq!(RoomId::new_unchecked("!a:m.org"), RoomId::new_unchecked("!a:m.org"));
    assert_ne!(RoomId::new_unchecked("!a:m.org"), RoomId::new_unchecked("!b:m.org"));
}

#[test]
fn test_matrix_id_partial_eq_str() {
    let room = RoomId::new_unchecked("!a:m.org");
    assert!(room == "!a:m.org");
    assert!(room != "!b:m.org");
}

#[test]
fn test_matrix_id_from_str_validates_nonempty() {
    assert!("".parse::<UserId>().is_err());
    assert!("non-empty".parse::<RoomId>().is_ok());
}

#[test]
fn test_matrix_id_serde_transparent() {
    // `#[serde(transparent)]` means the wire form is just the inner string.
    let user: UserId = "@a:b.org".to_string().into();
    let json = serde_json::to_string(&user).unwrap();
    assert_eq!(json, "\"@a:b.org\"");

    let parsed: UserId = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, user);
}

#[test]
fn test_matrix_id_deref_and_as_ref() {
    let room = RoomId::new_unchecked("!r:s");
    // Deref<Target = str>
    let s: &str = &room;
    assert_eq!(s, "!r:s");
    // AsRef<str>
    let s: &str = room.as_ref();
    assert_eq!(s, "!r:s");
    // .as_str()
    assert_eq!(room.as_str(), "!r:s");
}

#[test]
fn test_id_parse_error_display() {
    let err: IdParseError = "".parse::<UserId>().unwrap_err();
    assert_eq!(format!("{err}"), "invalid user_id id: empty");
}

#[test]
fn test_mxid_server_name() {
    assert_eq!(mxid_server_name("@user:example.com"), Some("example.com"));
    assert_eq!(mxid_server_name("@a:b:c"), Some("c"));
    assert_eq!(mxid_server_name("not_an_mxid"), None);
    assert_eq!(mxid_server_name("@no_colon"), None);
    assert_eq!(mxid_server_name("@user:"), None);
    assert_eq!(mxid_server_name(""), None);
}

#[test]
fn test_mxid_server_segment() {
    assert_eq!(mxid_server_segment("!opaque:example.com"), "example.com");
    assert_eq!(mxid_server_segment("!a:b:c"), "c");
    assert_eq!(mxid_server_segment("!domainless"), "!domainless");
}

#[test]
fn test_room_version_v1() {
    let v1 = RoomVersion::v1();
    assert_eq!(v1.identifier, "1");
    assert!(!v1.needs_authentication);
    assert!(v1.unstable_features.is_none());
}

#[test]
fn test_room_version_v2() {
    let v2 = RoomVersion::v2();
    assert_eq!(v2.identifier, "2");
    assert!(v2.needs_authentication);
    assert!(v2.unstable_features.is_some());
}

#[test]
fn test_membership_display() {
    assert_eq!(format!("{}", Membership::Join), "join");
    assert_eq!(format!("{}", Membership::Leave), "leave");
    assert_eq!(format!("{}", Membership::Invite), "invite");
    assert_eq!(format!("{}", Membership::Ban), "ban");
    assert_eq!(format!("{}", Membership::Knock), "knock");
}

#[test]
fn test_presence_display() {
    assert_eq!(format!("{}", PresenceState::Online), "online");
    assert_eq!(format!("{}", PresenceState::Offline), "offline");
    assert_eq!(format!("{}", PresenceState::Unavailable), "unavailable");
    assert_eq!(format!("{}", PresenceState::Busy), "busy");
}

#[test]
fn test_presence_from_str() {
    assert_eq!("online".parse::<PresenceState>(), Ok(PresenceState::Online));
    assert_eq!("offline".parse::<PresenceState>(), Ok(PresenceState::Offline));
    assert_eq!("unavailable".parse::<PresenceState>(), Ok(PresenceState::Unavailable));
    assert_eq!("away".parse::<PresenceState>(), Ok(PresenceState::Unavailable));
    assert_eq!("busy".parse::<PresenceState>(), Ok(PresenceState::Busy));
    assert!("unknown".parse::<PresenceState>().is_err());
}

#[test]
fn test_presence_from_str_opt() {
    assert_eq!(PresenceState::from_str_opt("online"), Some(PresenceState::Online));
    assert_eq!(PresenceState::from_str_opt("away"), Some(PresenceState::Unavailable));
    assert_eq!(PresenceState::from_str_opt("unknown"), None);
}

#[test]
fn test_presence_derive_activity() {
    let now = 1_000_000_000_000i64;

    let (ago, active) = PresenceState::Offline.derive_activity(Some(now - 1000), now);
    assert_eq!(ago, None);
    assert_eq!(active, None);

    let (ago, active) = PresenceState::Online.derive_activity(Some(now - 1000), now);
    assert_eq!(ago, Some(1000));
    assert_eq!(active, Some(true));

    let (_ago, active) = PresenceState::Online.derive_activity(Some(now - 400_000), now);
    assert_eq!(active, Some(false));

    let (ago, active) = PresenceState::Unavailable.derive_activity(Some(now - 1000), now);
    assert_eq!(ago, Some(1000));
    assert_eq!(active, Some(false));
}

#[test]
fn test_presence_is_active() {
    assert!(PresenceState::Online.is_active());
    assert!(PresenceState::Unavailable.is_active());
    assert!(PresenceState::Busy.is_active());
    assert!(!PresenceState::Offline.is_active());
}

#[test]
fn test_secret_string_creation() {
    let secret = SecretString::new("my_secret".to_string());
    assert_eq!(secret.expose(), "my_secret");
}

#[test]
fn test_secret_string_redacted() {
    let secret = SecretString::new("my_secret".to_string());
    assert_eq!(format!("{secret:?}"), "SecretString([REDACTED])");
    assert_eq!(format!("{secret}"), "[REDACTED]");
}

#[test]
fn test_secret_string_from_str() {
    let secret: SecretString = "test_value".into();
    assert_eq!(secret.expose(), "test_value");
}

#[test]
fn test_secret_string_serialization() {
    let secret = SecretString::new("hidden".to_string());
    let json = serde_json::to_string(&secret).unwrap();
    assert_eq!(json, "\"[REDACTED]\"");
}
