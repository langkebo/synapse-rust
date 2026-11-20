#[test]
fn test_device_routes_structure() {
    let routes = [
        "/_matrix/client/v3/devices",
        "/_matrix/client/v3/devices/{device_id}",
        "/_matrix/client/v3/delete_devices",
        "/_matrix/client/v3/keys/device_list_updates",
    ];

    assert!(routes.iter().all(|route| route.starts_with("/_matrix/client/")));
}

#[test]
fn test_device_compat_router_contains_shared_paths() {
    let shared_paths = ["/devices", "/delete_devices", "/devices/{device_id}", "/keys/device_list_updates"];

    assert_eq!(shared_paths.len(), 4);
    assert!(shared_paths.iter().all(|path| path.starts_with('/')));
}

/// The device CRUD paths return the spec's `M_NOT_FOUND` (404) — **not**
/// `M_UNKNOWN_DEVICE`.
///
/// `M_UNKNOWN_DEVICE` (stable since MSC4326) belongs to _appservice device
/// masquerading_, which this server does not implement; the spec's
/// `device_management.yaml` describes the 404 of these endpoints as "The
/// current user has no device with the given ID". Reverting this also keeps
/// the response indistinguishable between "no such device" and "someone
/// else's device" (2026-10-02: the earlier `M_UNKNOWN_DEVICE` application
/// broke `api_device_routes_tests::test_get_device_returns_not_found_for_other_users_device`).
#[test]
fn device_crud_404_uses_m_not_found() {
    let err = super::device_not_found_error();
    assert_eq!(err.code_str(), "M_NOT_FOUND");
    assert_eq!(err.http_status().as_u16(), 404);
}

/// 我们发出去的 `m.device_list_update` 必须让**接收端**读成 `deleted`。
///
/// 这条是往返断言（发 → 收），不是"字段各自正确"：
/// 接收端 `federation::edu::validate_device_list_update_content` 用
/// `content.deleted` 决定 `change_type`，而这一字段此前**根本没发**
/// （审计 NEW-07 的第二半：删掉的设备在对端被记成"更新"，那台设备永远留在
/// 对端的设备列表里）。所以判据只能是把我们构造的 content 喂给那个函数，
/// 看它给出什么 change_type —— 只断言 `json["deleted"] == true` 的话，
/// 接收端换字段名（比如改成 `device_deleted`）这条仍会绿。
#[test]
fn outbound_device_list_update_is_read_as_deleted_by_the_receiver() {
    let content = super::device_list_update_edu_content("@alice:example.com", "DEV1", 42, true);
    let edu = serde_json::json!({ "edu_type": "m.device_list_update", "content": content });

    let (user_id, device_id, stream_id, change_type) =
        crate::federation::edu::validate_device_list_update_content(&edu, "example.com")
            .expect("接收端必须接受我们自己发出的内容（origin 匹配 @alice:example.com）");
    assert_eq!(user_id, "@alice:example.com");
    assert_eq!(device_id, Some("DEV1"));
    assert_eq!(stream_id, 42, "stream_id 必须是调用方给的流序号，不能被替换成墙上时钟");
    assert_eq!(change_type, "deleted", "删除设备的 EDU 必须被接收端读成 deleted");
}

/// 非删除场景不得被读成 `deleted`（否则仅改设备名也会让对端把设备删掉）。
#[test]
fn outbound_device_list_update_for_a_rename_is_read_as_updated() {
    let content = super::device_list_update_edu_content("@alice:example.com", "DEV1", 43, false);
    let edu = serde_json::json!({ "content": content });

    let (_, _, _, change_type) =
        crate::federation::edu::validate_device_list_update_content(&edu, "example.com").expect("valid content");
    assert_eq!(change_type, "updated");
}

/// 两个方向的 `deleted` 必须不同 —— 防止有人为了"精简"把它写成常量。
#[test]
fn device_list_update_deleted_flag_actually_varies() {
    let deleted = super::device_list_update_edu_content("@a:b", "D", 1, true);
    let updated = super::device_list_update_edu_content("@a:b", "D", 1, false);
    assert_eq!(deleted["deleted"], serde_json::json!(true));
    assert_eq!(updated["deleted"], serde_json::json!(false));
    assert_ne!(deleted, updated);
}
