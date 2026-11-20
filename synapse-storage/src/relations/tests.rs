use super::*;

fn create_test_relation() -> EventRelation {
    EventRelation {
        id: 1,
        room_id: "!test:example.com".to_string(),
        event_id: "$reaction1".to_string(),
        relates_to_event_id: "$original:example.com".to_string(),
        relation_type: "m.annotation".to_string(),
        sender: "@user:example.com".to_string(),
        origin_server_ts: 1234567890,
        content: serde_json::json!({"body": "👍"}),
        is_redacted: false,
        created_ts: 1234567890,
    }
}

#[test]
fn test_relation_creation() {
    let relation = create_test_relation();
    assert_eq!(relation.id, 1);
    assert_eq!(relation.room_id, "!test:example.com");
    assert_eq!(relation.relation_type, "m.annotation");
    assert!(!relation.is_redacted);
}

#[test]
fn test_relation_query_params() {
    let params = RelationQueryParams {
        room_id: "!test:example.com".to_string(),
        relates_to_event_id: "$original:example.com".to_string(),
        relation_type: Some("m.annotation".to_string()),
        event_type: None,
        limit: Some(50),
        from: None,
        direction: Some("f".to_string()),
        recurse: false,
    };
    assert_eq!(params.room_id, "!test:example.com");
    assert!(params.limit.is_some());
}

#[test]
fn test_aggregation_result() {
    let agg = AggregationResult {
        relation_type: "m.annotation".to_string(),
        key: Some("👍".to_string()),
        count: 5,
        sender: None,
    };
    assert_eq!(agg.count, 5);
    assert_eq!(agg.key.as_deref(), Some("👍"));
}
