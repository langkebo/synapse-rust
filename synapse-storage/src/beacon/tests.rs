//! `BeaconStorage` 的纯构造单元测试。

use super::*;

#[test]
fn test_beacon_info_struct() {
    let beacon = BeaconInfo {
        id: 1,
        room_id: "!room:example.com".to_string(),
        event_id: "$beacon_info_1".to_string(),
        state_key: "@alice:example.com".to_string(),
        sender: "@alice:example.com".to_string(),
        description: Some("Alice's location".to_string()),
        timeout: 3_600_000,
        is_live: true,
        asset_type: "m.self".to_string(),
        created_ts: 1234567890000,
        updated_ts: Some(1234567890000),
        expires_at: Some(1234571490000),
    };

    assert_eq!(beacon.room_id, "!room:example.com");
    assert_eq!(beacon.timeout, 3_600_000);
    assert!(beacon.is_live);
}

#[test]
fn test_beacon_location_struct() {
    let location = BeaconLocation {
        id: 1,
        room_id: "!room:example.com".to_string(),
        event_id: "$beacon_1".to_string(),
        beacon_info_id: "$beacon_info_1".to_string(),
        sender: "@alice:example.com".to_string(),
        uri: "geo:51.5008,0.1247;u=35".to_string(),
        description: Some("London".to_string()),
        timestamp: 1234567890000,
        accuracy: Some(35),
        created_ts: 1234567890000,
    };

    assert_eq!(location.uri, "geo:51.5008,0.1247;u=35");
    assert_eq!(location.accuracy, Some(35));
}

#[test]
fn test_create_beacon_info_params() {
    let params = CreateBeaconInfoParams {
        room_id: "!room:example.com".to_string(),
        event_id: "$beacon_info_1".to_string(),
        state_key: "@alice:example.com".to_string(),
        sender: "@alice:example.com".to_string(),
        description: Some("Alice's location".to_string()),
        timeout: 3_600_000,
        is_live: true,
        asset_type: "m.self".to_string(),
        created_ts: 1234567890000,
    };

    assert_eq!(params.timeout, 3_600_000);
    assert_eq!(params.asset_type, "m.self");
}

#[test]
fn test_create_beacon_location_params() {
    let params = CreateBeaconLocationParams {
        room_id: "!room:example.com".to_string(),
        event_id: "$beacon_1".to_string(),
        beacon_info_id: "$beacon_info_1".to_string(),
        sender: "@alice:example.com".to_string(),
        uri: "geo:51.5008,0.1247;u=35".to_string(),
        description: Some("London".to_string()),
        timestamp: 1234567890000,
        accuracy: Some(35),
        created_ts: 1234567890000,
    };

    assert!(params.uri.starts_with("geo:"));
    assert!(params.accuracy.is_some());
}
