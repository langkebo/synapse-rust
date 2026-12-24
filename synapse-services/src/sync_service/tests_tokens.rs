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
        ephemeral_stream_id: None,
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
        ephemeral_stream_id: None,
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
        ephemeral_stream_id: None,
    };
    let encoded = original.encode();
    assert_eq!(encoded, "s1777000000000_4321_9876");
    let parsed = SyncToken::parse(&encoded).unwrap();
    assert_eq!(parsed.stream_id, original.stream_id);
    assert_eq!(parsed.to_device_stream_id, original.to_device_stream_id);
    assert_eq!(parsed.device_list_stream_id, original.device_list_stream_id);
}

/// ERR-02：非法 `since` 必须 400，不能静默降级成"全量同步"。
/// `/sync` 的 handler 层已有 P-048 校验；`/rooms/{id}/sync` 此前直通服务层，
/// 只有这一个入口靠 `parse_since_token` 兜住。
#[test]
fn invalid_since_token_is_bad_pagination() {
    use crate::sync_service::SyncService;

    for raw in ["garbage", "s", "s12_34", "t123"] {
        let err = SyncService::parse_since_token(Some(raw)).unwrap_err();
        assert_eq!(err.kind, synapse_common::ApiErrorKind::BadRequest, "{raw} must be a 400");
        assert_eq!(err.code, synapse_common::MatrixErrorCode::BadPagination, "{raw} must be M_BAD_PAGINATION");
    }

    // 缺省/空串仍表示"首次同步"，不得报错。
    assert!(SyncService::parse_since_token(None).unwrap().is_none());
    assert!(SyncService::parse_since_token(Some("")).unwrap().is_none());
    assert!(SyncService::parse_since_token(Some("  s123  ")).unwrap().is_some());
}
