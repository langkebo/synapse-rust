use super::*;

// ── SyncToken::parse / SyncToken::encode ──────────────────────────

#[test]
fn sync_token_roundtrip_simple() {
    let token_str = "s42";
    let token = SyncToken::parse(token_str).unwrap();
    assert_eq!(token.stream_id, 42);
    assert_eq!(token.to_device_stream_id, None);
    assert_eq!(token.device_list_stream_id, None);
    assert_eq!(token.encode(), "s42");
}

#[test]
fn sync_token_roundtrip_with_to_device_and_device_list() {
    let token_str = "s100_200_300";
    let token = SyncToken::parse(token_str).unwrap();
    assert_eq!(token.stream_id, 100);
    assert_eq!(token.to_device_stream_id, Some(200));
    assert_eq!(token.device_list_stream_id, Some(300));
    assert_eq!(token.encode(), "s100_200_300");
}

#[test]
fn sync_token_encode_simple() {
    let token = SyncToken {
        stream_id: 7,
        room_id: None,
        event_type: None,
        to_device_stream_id: None,
        device_list_stream_id: None,
        ephemeral_stream_id: None,
    };
    assert_eq!(token.encode(), "s7");
}

#[test]
fn sync_token_encode_with_to_device() {
    let token = SyncToken {
        stream_id: 10,
        room_id: None,
        event_type: None,
        to_device_stream_id: Some(20),
        device_list_stream_id: Some(30),
        ephemeral_stream_id: None,
    };
    assert_eq!(token.encode(), "s10_20_30");
}

#[test]
fn sync_token_parse_invalid_no_s_prefix() {
    assert!(SyncToken::parse("42").is_none());
}

#[test]
fn sync_token_parse_invalid_empty() {
    assert!(SyncToken::parse("").is_none());
}

#[test]
fn sync_token_parse_invalid_non_numeric() {
    assert!(SyncToken::parse("sabc").is_none());
}

#[test]
fn sync_token_parse_partial_triplet_returns_none() {
    // Only one underscore: triplet parsing requires two underscores
    assert!(SyncToken::parse("s1_2").is_none());
}

#[test]
fn sync_token_parse_negative_stream_id() {
    let token = SyncToken::parse("s-1_-2_-3").unwrap();
    assert_eq!(token.stream_id, -1);
    assert_eq!(token.to_device_stream_id, Some(-2));
    assert_eq!(token.device_list_stream_id, Some(-3));
    assert_eq!(token.ephemeral_stream_id, None);
}

#[test]
fn sync_token_roundtrip_with_ephemeral_watermark() {
    let token = SyncToken::parse("s100_200_300_400").unwrap();
    assert_eq!(token.stream_id, 100);
    assert_eq!(token.to_device_stream_id, Some(200));
    assert_eq!(token.device_list_stream_id, Some(300));
    assert_eq!(token.ephemeral_stream_id, Some(400));
    assert_eq!(token.encode(), "s100_200_300_400");
}

#[test]
fn sync_token_parse_extra_segment_returns_none() {
    assert!(SyncToken::parse("s1_2_3_4_5").is_none());
}
