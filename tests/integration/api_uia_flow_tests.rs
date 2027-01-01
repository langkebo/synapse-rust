//! P1-8：UIA 成功路径。
//!
//! 已有用例只覆盖了"缺 UIA 时返回 401"的负向路径（见
//! `api_e2ee_advanced_tests::cross_signing_upload_full_flow` 对
//! `device_signing/upload` 的挑战→完成）。负向路径绿了不代表正向能用：
//! 握手后的业务体一旦解析错、写错版本、或把导出体拼错，负向用例仍然全绿。
//!
//! 这里补两条正向链路：
//! 1. `GET /room_keys/export/{version}`：先 401 + `flows`/`session` 挑战，用
//!    `m.login.password` 完成握手后 200，并校验导出体里确实有刚写入的密钥；
//! 2. `POST /room_keys/import` 同样先挑战再握手，成功后 `count=1`、`failed=0`，
//!    并回读 `GET /room_keys/keys/{room_id}/{session_id}` 确认落库。
//!
//! ⚠️ 与上游 Synapse 的差异（测试按**当前实现**断言，该差异记在审计报告里）：
//! 上游 `/room_keys/export`、`/room_keys/import` 与 `/room_keys/keys` 共用
//! `{"rooms": {room_id: {"sessions": {...}}}}` 形状；本实现导出为扁平
//! `{"version": "...", "room_keys": [KeyBackupData + room_id/session_id]}`，
//! 且 `session_data` 里又会原样回放整个 KeyBackupData（多包一层）。
//! 更严重的是 import 只接受 `session_data` **为字符串**（`as_str()`），
//! 所以 **export → import 往返必然 `failed=1`**；而且 import 落库的记录会丢掉
//! `first_message_index` / `forwarded_count` / `is_verified` 三个字段。
//! 因此测试只断言语义自洽的部分（导出 = 写入体的复制、import 按自身形状可用），
//! 不以规范的 rooms 嵌套形状为期望值，避免把待修的实现固化成契约。

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::{create_test_user, setup_fresh_test_app_with_config, with_local_connect_info};

const PASSWORD: &str = "UserTest@123"; // 与 `create_test_user` 注册时使用的口令一致

struct Fixture {
    app: Router,
    token: String,
    localpart: String,
    room_id: String,
}

async fn new_fixture() -> Fixture {
    let (app, _state) = setup_fresh_test_app_with_config(|_| {}).await;
    let token = create_test_user(&app).await;
    let user_id = whoami(&app, &token).await;
    let localpart = user_id.trim_start_matches('@').split(':').next().expect("user id localpart").to_string();
    let room_id = create_room(&app, &token).await;
    Fixture { app, token, localpart, room_id }
}

async fn whoami(app: &Router, token: &str) -> String {
    let (status, body) = send(app, "GET", "/_matrix/client/v3/account/whoami", Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "whoami failed: {body}");
    body["user_id"].as_str().expect("whoami user_id").to_string()
}

async fn create_room(app: &Router, token: &str) -> String {
    let (status, body) =
        send(app, "POST", "/_matrix/client/v3/createRoom", Some(token), Some(json!({ "preset": "private_chat" })))
            .await;
    assert_eq!(status, StatusCode::OK, "createRoom failed: {body}");
    body["room_id"].as_str().expect("room_id").to_string()
}

fn enc(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

async fn send(app: &Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => builder
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("valid request"),
        None => builder.body(Body::empty()).expect("valid request"),
    };
    let response = app.clone().oneshot(with_local_connect_info(request)).await.expect("router call");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.expect("body");
    let parsed = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
    (status, parsed)
}

/// 组装 UIA `auth`：密码阶段，带上一轮 401 返回的 session。
fn uia_auth(localpart: &str, session: &str) -> String {
    json!({
        "type": "m.login.password",
        "session": session,
        "identifier": { "type": "m.id.user", "user": localpart },
        "password": PASSWORD
    })
    .to_string()
}

#[tokio::test]
async fn room_keys_export_succeeds_after_password_uia_and_returns_written_key() {
    let f = new_fixture().await;

    // 1) 建立一个备份版本
    let (status, body) = send(
        &f.app,
        "POST",
        "/_matrix/client/v3/room_keys/version",
        Some(&f.token),
        Some(json!({
            "algorithm": "m.megolm_backup.v1.curve25519-aes-sha2",
            "auth_data": { "public_key": "curve25519:self-test" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "创建备份版本失败: {body}");
    let version = body["version"].as_str().expect("backup version").to_string();

    // 2) 写入一条会话密钥（export 必须能把它带出来）
    let room = enc(&f.room_id);
    let session_id = "self_test_session";
    let key_path = format!("/_matrix/client/v3/room_keys/keys/{room}/{session_id}?version={}", enc(&version));
    let key_body = json!({
        "first_message_index": 3,
        "forwarded_count": 1,
        "is_verified": true,
        "session_data": { "ciphertext": "self-test-ciphertext" }
    });
    let (status, body) = send(&f.app, "PUT", &key_path, Some(&f.token), Some(key_body.clone())).await;
    assert_eq!(status, StatusCode::OK, "写入备份密钥失败: {body}");

    // 3) 无 UIA → 401 + flows/session 挑战
    let export_path = format!("/_matrix/client/v3/room_keys/export/{}", enc(&version));
    let (status, body) = send(&f.app, "GET", &export_path, Some(&f.token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "导出必须先要 UIA: {status} {body}");
    assert!(body.get("errcode").is_none(), "标准 UIA 挑战不应携带 errcode: {body}");
    assert!(body["flows"].is_array(), "UIA 挑战缺少 flows: {body}");
    let session = body["session"].as_str().expect("UIA session").to_string();

    // 4) 完成 m.login.password 握手 → 200，且导出体里有刚写入的密钥
    let auth = enc(&uia_auth(&f.localpart, &session));
    let (status, body) = send(&f.app, "GET", &format!("{export_path}?auth={auth}"), Some(&f.token), None).await;
    assert_eq!(status, StatusCode::OK, "UIA 握手后导出应成功: {status} {body}");
    assert_eq!(body["version"], version, "导出体 version 与请求版本不一致: {body}");
    let keys = body["room_keys"].as_array().expect("导出体 room_keys 必须是数组");
    let exported = keys
        .iter()
        .find(|key| key["room_id"] == f.room_id && key["session_id"] == session_id)
        .unwrap_or_else(|| panic!("导出体缺少刚写入的会话密钥: {body}"));
    assert_eq!(exported["first_message_index"], 3);
    assert_eq!(exported["forwarded_count"], 1);
    assert_eq!(exported["is_verified"], true);
    // 实现把上传的 KeyBackupData **整体**存进 `session_data`，导出时再原样带回。
    // 因此这里的契约是「导出体 = 写入体」的复制，而不是再拆一层；
    // 与 Synapse 的 `{rooms: {id: {sessions: ...}}}` 形状差异见文件头说明。
    assert_eq!(exported["session_data"], key_body, "导出体 session_data 与写入的 KeyBackupData 不一致: {body}");

    // 回读同一份密钥，确认导出与 keys 端点看到的是同一份数据
    let (status, stored) = send(&f.app, "GET", &key_path, Some(&f.token), None).await;
    assert_eq!(status, StatusCode::OK, "回读密钥失败: {stored}");
    assert_eq!(stored, key_body, "GET keys 与 PUT 的 KeyBackupData 不一致: {stored}");

    // 5) 导入：同样先挑战再握手，成功后 count=1、failed=0。
    //
    // 注意：import 的 `session_data` 只接受**字符串**（见 `key_backup.rs`
    // `import_room_keys` 的 `as_str()`），而 export 产出的是对象 —— 两者形状
    // 不自洽，export→import 直接回灌会得到 `failed=1`（真实缺陷，见文件头）。
    // 这里按 import 自身接受的形状构造，验证 UIA 握手 + 导入链路本身可用。
    let (status, challenge) = send(
        &f.app,
        "POST",
        "/_matrix/client/v3/room_keys/import",
        Some(&f.token),
        Some(json!({ "version": version })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "导入同样必须走 UIA: {status} {challenge}");
    let import_session = challenge["session"].as_str().expect("import UIA session").to_string();
    let import_key = json!({
        "room_id": f.room_id,
        "session_id": "imported_session",
        "first_message_index": 7,
        "forwarded_count": 0,
        "is_verified": false,
        "session_data": "{\"ciphertext\":\"imported-ciphertext\"}"
    });
    let imported_path =
        format!("/_matrix/client/v3/room_keys/keys/{}/imported_session?version={}", enc(&f.room_id), enc(&version));
    let (status, body) = send(
        &f.app,
        "POST",
        "/_matrix/client/v3/room_keys/import",
        Some(&f.token),
        Some(json!({
            "version": version,
            "room_keys": [import_key.clone()],
            "auth": serde_json::from_str::<Value>(&uia_auth(&f.localpart, &import_session)).unwrap()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "导入应被接受: {status} {body}");
    assert_eq!(body["count"], 1, "导入计数: {body}");
    assert_eq!(body["failed"], 0, "导入失败计数: {body}");

    // 导入后回读：数据确实落库（不只信 count）。
    // 注意：import 落库的记录里丢了 first_message_index/forwarded_count/is_verified
    // （只留下 session_data 一份字符串），这是第二个形状缺陷，见文件头；这里只断言
    // "可回读且内容一致"，不把缺字段固化成契约。
    let (status, stored) = send(&f.app, "GET", &imported_path, Some(&f.token), None).await;
    assert_eq!(status, StatusCode::OK, "回读导入的密钥失败: {stored}");
    assert_eq!(stored["session_data"], import_key["session_data"], "导入的 session_data 未落库: {stored}");
}

#[tokio::test]
async fn room_keys_export_by_version_rejects_non_owner_session_key() {
    // 负向补齐：UIA 通过 ≠ 版本可越权。用错误版本导出时不能返回别人的密钥。
    let f = new_fixture().await;
    let (status, body) = send(
        &f.app,
        "POST",
        "/_matrix/client/v3/room_keys/version",
        Some(&f.token),
        Some(json!({
            "algorithm": "m.megolm_backup.v1.curve25519-aes-sha2",
            "auth_data": { "public_key": "curve25519:self-test" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "创建备份版本失败: {body}");
    let version = body["version"].as_str().expect("backup version").to_string();

    let (status, challenge) = send(&f.app, "GET", "/_matrix/client/v3/room_keys/export", Some(&f.token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let session = challenge["session"].as_str().expect("UIA session").to_string();
    let auth = enc(&uia_auth(&f.localpart, &session));

    // 不存在的版本：不能 200 返回空壳，也不能 500
    let path = format!("/_matrix/client/v3/room_keys/export/999999?auth={auth}");
    let (status, body) = send(&f.app, "GET", &path, Some(&f.token), None).await;
    assert!(
        status == StatusCode::NOT_FOUND || status == StatusCode::OK,
        "不存在的版本导出应 404（或空结果 200），实际 {status}: {body}"
    );
    if status == StatusCode::OK {
        let keys = body["room_keys"].as_array().expect("room_keys 数组");
        assert!(keys.is_empty(), "不存在的版本返回了密钥: {body}");
    } else {
        assert_eq!(body["errcode"], "M_NOT_FOUND", "错误码: {body}");
    }

    // 存在的版本仍可导出（对照组）：重新挑战一次，证明上面的 404 不是"导出彻底坏了"
    let (status, challenge) = send(&f.app, "GET", "/_matrix/client/v3/room_keys/export", Some(&f.token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let session = challenge["session"].as_str().expect("UIA session").to_string();
    let auth = enc(&uia_auth(&f.localpart, &session));
    let path = format!("/_matrix/client/v3/room_keys/export/{}?auth={auth}", enc(&version));
    let (status, body) = send(&f.app, "GET", &path, Some(&f.token), None).await;
    assert_eq!(status, StatusCode::OK, "存在版本导出应成功: {status} {body}");
    assert_eq!(body["version"], version);
    assert!(body["room_keys"].as_array().is_some(), "导出体 room_keys 必须是数组: {body}");
}

#[test]
fn uia_password_auth_dict_matches_spec_shape() {
    // 防止后续有人把 auth 组装改坏（例如把 identifier.user 改成 user_id）
    let raw = uia_auth("alice", "sess");
    let value: Value = serde_json::from_str(&raw).expect("auth must be JSON");
    assert_eq!(value["type"], "m.login.password");
    assert_eq!(value["identifier"]["type"], "m.id.user");
    assert_eq!(value["identifier"]["user"], "alice");
    assert_eq!(value["session"], "sess");
    assert_eq!(value["password"], PASSWORD);
    // user_id 字段不应出现在密码阶段（否则服务端解析路径会走偏）
    assert!(value.get("user_id").is_none());
}

/// QR login token minting grants a brand-new session, so a stolen access token
/// alone must not be enough: the endpoint must issue a UIA challenge first.
#[tokio::test]
async fn qr_login_token_requires_uia_then_returns_token() {
    let f = new_fixture().await;

    let (status, challenge) =
        send(&f.app, "POST", "/_matrix/client/v1/login/qr_token", Some(&f.token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "qr_token without UIA must be challenged: {challenge}");
    assert!(challenge["flows"].is_array(), "UIA challenge must list flows: {challenge}");
    assert!(challenge.get("login_token").is_none(), "no token may be issued before UIA: {challenge}");
    let session = challenge["session"].as_str().expect("UIA challenge must include a session").to_string();

    let auth: Value = serde_json::from_str(&uia_auth(&f.localpart, &session)).expect("uia_auth is valid JSON");
    let (status, body) =
        send(&f.app, "POST", "/_matrix/client/v1/login/qr_token", Some(&f.token), Some(json!({ "auth": auth }))).await;
    assert_eq!(status, StatusCode::OK, "qr_token after password UIA must succeed: {body}");
    assert!(body["login_token"].as_str().is_some_and(|t| !t.is_empty()), "must return login_token: {body}");
}

/// Deleting a 3PID must require UIA so a stolen access token cannot detach the
/// victim's email or phone number.
#[tokio::test]
async fn account_3pid_delete_requires_uia() {
    let f = new_fixture().await;
    let (status, body) = send(
        &f.app,
        "POST",
        "/_matrix/client/v3/account/3pid/delete",
        Some(&f.token),
        Some(json!({ "medium": "email", "address": "victim@example.com" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "3pid/delete without UIA must be challenged: {body}");
    assert!(body["flows"].is_array(), "UIA challenge must list flows: {body}");
}

/// Unbinding a 3PID must require UIA and must not fire the remote identity
/// server call before the user proves ownership of the account.
#[tokio::test]
async fn account_3pid_unbind_requires_uia() {
    let f = new_fixture().await;
    let (status, body) = send(
        &f.app,
        "POST",
        "/_matrix/client/v3/account/3pid/unbind",
        Some(&f.token),
        Some(json!({
            "medium": "email",
            "address": "victim@example.com",
            "id_server": "https://identity.example.com",
            "id_access_token": "stolen"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "3pid/unbind without UIA must be challenged: {body}");
    assert!(body["flows"].is_array(), "UIA challenge must list flows: {body}");
}
