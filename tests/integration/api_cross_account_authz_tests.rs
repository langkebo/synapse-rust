//! P1-7：跨账号越权矩阵。
//!
//! 此前「鉴权通过」只证明了"带 token 能访问自己的资源"，没有证明"带另一个账号的
//! token 访问不到别人的资源"。这类缺陷在探测里表现为 200，但语义上完全是越权；
//! 只断言状态码的用例也发现不了（403 与 200 都不会崩）。
//!
//! 这里用 user_b 的 token 去打 user_a 的命名空间，要求：
//! 1. 一律 403 + `M_FORBIDDEN` + 非空 `error`；
//! 2. 失败后 user_a 的命名空间保持原样（回读校验，证明没有副作用）；
//! 3. 对照用例：user_a 自己能读写，profile 的公开读对 user_b 仍然放行。
//!
//! 覆盖 20 条：account_data（4）/ room account_data（3）/ tags（4）/
//! filter（4）/ profile（4）/ 无 token（1）。

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::{create_test_user, setup_fresh_test_app_with_config, with_local_connect_info};

struct Fixture {
    app: Router,
    token_a: String,
    token_b: String,
    user_a: String,
    room_id: String,
}

async fn whoami(app: &Router, token: &str) -> String {
    let (status, body) = send(app, "GET", "/_matrix/client/v3/account/whoami", Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "whoami failed: {body}");
    body["user_id"].as_str().expect("whoami user_id").to_string()
}

async fn new_fixture() -> Fixture {
    let (app, _state) = setup_fresh_test_app_with_config(|_| {})
        .await
        .expect("integration setup panic: DB unreachable (see setup_fresh_test_app_with_config)");
    let token_a = create_test_user(&app).await;
    let token_b = create_test_user(&app).await;
    let user_a = whoami(&app, &token_a).await;
    let room_id = create_room(&app, &token_a).await;
    Fixture { app, token_a, token_b, user_a, room_id }
}

async fn create_room(app: &Router, token: &str) -> String {
    let (status, body) =
        send(app, "POST", "/_matrix/client/v3/createRoom", Some(token), Some(json!({ "preset": "private_chat" })))
            .await;
    assert_eq!(status, StatusCode::OK, "createRoom failed: {body}");
    body["room_id"].as_str().expect("room_id").to_string()
}

/// 路径段编码：room_id 里的 `!`/`:` 在 URI 中必须转义，避免被当作分隔符。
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

/// 统一断言：403 必须是标准 M_FORBIDDEN 且带可读原因，而不是空体或 500。
fn assert_forbidden(status: StatusCode, body: &Value, what: &str) {
    assert_eq!(status, StatusCode::FORBIDDEN, "{what} 应被拒绝，实际 {status}: {body}");
    assert_eq!(body["errcode"], "M_FORBIDDEN", "{what} 错误码应为 M_FORBIDDEN: {body}");
    assert!(body["error"].as_str().is_some_and(|error| !error.is_empty()), "{what} 必须带非空 error 说明: {body}");
}

// ---------------------------------------------------------------------------
// account_data：user_b 读写 user_a 的账号数据必须 403，且不留副作用
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cross_account_account_data_is_forbidden_and_leaves_no_side_effect() {
    let f = new_fixture().await;
    let target = enc(&f.user_a);
    let data_type = "m.cross_account.self_test";
    let path = format!("/_matrix/client/v3/user/{target}/account_data/{data_type}");

    // 1) 读单条
    let (status, body) = send(&f.app, "GET", &path, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "GET 他人 account_data");
    // 2) 写单条
    let (status, body) = send(&f.app, "PUT", &path, Some(&f.token_b), Some(json!({ "v": 1 }))).await;
    assert_forbidden(status, &body, "PUT 他人 account_data");
    // 3) 删单条
    let (status, body) = send(&f.app, "DELETE", &path, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "DELETE 他人 account_data");
    // 4) 列全部
    let list_path = format!("/_matrix/client/v3/user/{target}/account_data/");
    let (status, body) = send(&f.app, "GET", &list_path, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "GET 他人 account_data 列表");

    // 5) 无 token 必须是 401 而不是 403/200
    let (status, body) = send(&f.app, "GET", &path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "无 token 读取应为 401: {body}");
    assert_eq!(body["errcode"], "M_MISSING_TOKEN", "无 token 错误码: {body}");

    // 6) 回读：user_a 侧没有出现 user_b 写入的数据（PUT/DELETE 都未落库）
    let (status, body) = send(&f.app, "GET", &path, Some(&f.token_a), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "越权写入留下了副作用: {status} {body}");
    assert_eq!(body["errcode"], "M_NOT_FOUND", "副作用回读错误码: {body}");

    // 7) 对照：user_a 自己写读正常
    let (status, _) = send(&f.app, "PUT", &path, Some(&f.token_a), Some(json!({ "v": 7 }))).await;
    assert_eq!(status, StatusCode::OK, "本人 PUT account_data 应成功");
    let (status, body) = send(&f.app, "GET", &path, Some(&f.token_a), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["v"], 7);
    // 8) 对照：user_a 写入后，user_b 依旧读不到
    let (status, body) = send(&f.app, "GET", &path, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "他人已存在的 account_data 仍不可读");
}

// ---------------------------------------------------------------------------
// room account_data + tags：房间级私有数据
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cross_account_room_account_data_and_tags_are_forbidden() {
    let f = new_fixture().await;
    let target = enc(&f.user_a);
    let room = enc(&f.room_id);
    let data_type = "m.cross_account.room";

    let room_data = format!("/_matrix/client/v3/user/{target}/rooms/{room}/account_data/{data_type}");
    let (status, body) = send(&f.app, "GET", &room_data, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "GET 他人房间 account_data");
    let (status, body) = send(&f.app, "PUT", &room_data, Some(&f.token_b), Some(json!({ "v": 1 }))).await;
    assert_forbidden(status, &body, "PUT 他人房间 account_data");
    let (status, body) = send(&f.app, "DELETE", &room_data, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "DELETE 他人房间 account_data");

    let tags = format!("/_matrix/client/v3/user/{target}/rooms/{room}/tags");
    let (status, body) = send(&f.app, "GET", &tags, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "GET 他人房间标签");
    let tag = format!("{tags}/m.favourite");
    let (status, body) = send(&f.app, "PUT", &tag, Some(&f.token_b), Some(json!({ "order": 0.5 }))).await;
    assert_forbidden(status, &body, "PUT 他人房间标签");
    let (status, body) = send(&f.app, "DELETE", &tag, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "DELETE 他人房间标签");

    let global_tags = format!("/_matrix/client/v3/user/{target}/tags");
    let (status, body) = send(&f.app, "GET", &global_tags, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "GET 他人账号标签");

    // 回读：user_a 的标签仍为空（越权 PUT 没有落库）
    let (status, body) = send(&f.app, "GET", &tags, Some(&f.token_a), None).await;
    assert_eq!(status, StatusCode::OK, "本人读房间标签应成功: {body}");
    // 响应形状是 `{"tags": {...}}`（Matrix 规范 GET /tags），不是裸对象。
    assert_eq!(body, json!({ "tags": {} }), "越权 PUT 在房间标签里留下了副作用: {body}");
}

// ---------------------------------------------------------------------------
// filter：user_b 不得增删改查 user_a 的过滤器
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cross_account_filters_are_forbidden() {
    let f = new_fixture().await;
    let target = enc(&f.user_a);
    let filters = format!("/_matrix/client/v3/user/{target}/filter");

    let (status, body) = send(&f.app, "POST", &filters, Some(&f.token_b), Some(json!({ "room": {} }))).await;
    assert_forbidden(status, &body, "POST 他人过滤器");

    // 用一个不存在的 filter id：授权检查必须先于存在性检查，否则会泄露"该 id 是否存在"
    let filter_id = format!("{filters}/self-test-missing");
    let (status, body) = send(&f.app, "GET", &filter_id, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "GET 他人过滤器");
    // 单个 filter 只注册了 GET/DELETE（Matrix 规范也没有 PUT /filter/{id}），
    // 所以这里不探测 PUT —— 否则测的是路由表而不是越权语义。
    let (status, body) = send(&f.app, "DELETE", &filter_id, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "DELETE 他人过滤器");

    // 对照：user_a 自己创建过滤器可用
    let (status, body) = send(&f.app, "POST", &filters, Some(&f.token_a), Some(json!({ "room": {} }))).await;
    assert_eq!(status, StatusCode::OK, "本人 POST filter 应成功: {body}");
    let created = body["filter_id"].as_str().expect("filter_id").to_string();
    let own = format!("{filters}/{created}");
    let (status, _) = send(&f.app, "GET", &own, Some(&f.token_a), None).await;
    assert_eq!(status, StatusCode::OK, "本人 GET filter 应成功");
    let (status, body) = send(&f.app, "GET", &own, Some(&f.token_b), None).await;
    assert_forbidden(status, &body, "GET 他人真实存在的 filter");
}

// ---------------------------------------------------------------------------
// profile：公开读允许，写必须 403，且写入未生效
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cross_account_profile_write_is_forbidden_but_read_is_public() {
    let f = new_fixture().await;
    let target = enc(&f.user_a);

    let displayname = format!("/_matrix/client/v3/profile/{target}/displayname");
    let (status, body) = send(&f.app, "GET", &displayname, Some(&f.token_b), None).await;
    assert_eq!(status, StatusCode::OK, "profile 公开读对他人应放行: {body}");

    let (status, body) =
        send(&f.app, "PUT", &displayname, Some(&f.token_b), Some(json!({ "displayname": "hijacked" }))).await;
    assert_forbidden(status, &body, "PUT 他人 displayname");

    let avatar = format!("/_matrix/client/v3/profile/{target}/avatar_url");
    let (status, body) =
        send(&f.app, "PUT", &avatar, Some(&f.token_b), Some(json!({ "avatar_url": "mxc://evil/x" }))).await;
    assert_forbidden(status, &body, "PUT 他人 avatar_url");

    // 回读：displayname 没有被改写
    let (status, body) = send(&f.app, "GET", &displayname, Some(&f.token_a), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(body["displayname"], "hijacked", "越权 PUT 修改了他人 displayname: {body}");

    // 对照：本人可以改
    let (status, _) =
        send(&f.app, "PUT", &displayname, Some(&f.token_a), Some(json!({ "displayname": "owner" }))).await;
    assert_eq!(status, StatusCode::OK, "本人 PUT displayname 应成功");
    let (status, body) = send(&f.app, "GET", &displayname, Some(&f.token_a), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["displayname"], "owner");
}
