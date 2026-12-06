use super::SyncToken;

#[test]
fn test_sync_token_parse() {
    let token = SyncToken::parse("s1234567890");
    assert!(token.is_some());
    let token = token.unwrap();
    assert_eq!(token.stream_id, 1234567890);
}

#[test]
fn test_sync_token_encode() {
    let token = SyncToken {
        stream_id: 1234567890,
        room_id: None,
        event_type: None,
        to_device_stream_id: None,
        device_list_stream_id: None,
    };
    assert_eq!(token.encode(), "s1234567890");
}

#[test]
fn test_sync_token_roundtrip() {
    let original = SyncToken {
        stream_id: 9876543210,
        room_id: None,
        event_type: None,
        to_device_stream_id: None,
        device_list_stream_id: None,
    };
    let encoded = original.encode();
    let parsed = SyncToken::parse(&encoded).unwrap();
    assert_eq!(original.stream_id, parsed.stream_id);
}

#[test]
fn test_sync_token_multistream_roundtrip() {
    let original = SyncToken {
        stream_id: 1_777_000_000_000,
        room_id: None,
        event_type: None,
        to_device_stream_id: Some(4321),
        device_list_stream_id: Some(9876),
    };
    let encoded = original.encode();
    assert_eq!(encoded, "s1777000000000_4321_9876");
    let parsed = SyncToken::parse(&encoded).unwrap();
    assert_eq!(parsed.stream_id, original.stream_id);
    assert_eq!(parsed.to_device_stream_id, original.to_device_stream_id);
    assert_eq!(parsed.device_list_stream_id, original.device_list_stream_id);
}
