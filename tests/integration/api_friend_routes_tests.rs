#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! NEW-09 第二波 1/3 —— `friend` 端点族的**真 HTTP 往返**。
//!
//! 这是目前 21 个缺口里链路最长的一族：`tests/unit/friend_shape_only_tests.rs` 只测了
//! 本地 `is_valid_user_id` 与几个枚举，改坏生产 handler 也不会红。本文件跑完整状态机：
//!
//! `POST /friends/request` → 被请求方 `GET /friends/requests/incoming`
//! → `POST /friends/request/{user}/accept` → 双方 `GET /friends/check/{user}` 与 `GET /friends`
//!
//! 另加三条边界：给自己发请求 400、非法 user_id 400、未认证 401。
//!
//! 私有端点唯一规范位置是 `/_matrix/vendor/v1`（ISSUE-13：client 别名已删除）。

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;

fn bearer(builder: axum::http::request::Builder, token: Option<&str>) -> axum::http::request::Builder {
    match token {
        Some(token) => builder.header("Authorization", format!("Bearer {token}")),
        None => builder,
    }
}

fn get(uri: &str, token: Option<&str>) -> Request<Body> {
    bearer(Request::builder().method("GET").uri(uri), token).body(Body::empty()).unwrap()
}

fn post_json(uri: &str, token: Option<&str>, body: &Value) -> Request<Body> {
    let builder = Request::builder().method("POST").uri(uri).header("Content-Type", "application/json");
    bearer(builder, token).body(Body::from(body.to_string())).unwrap()
}

async fn call(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn register(app: &axum::Router, username: &str) -> (String, String) {
    let (status, value) = call(
        app,
        post_json(
            "/_matrix/client/v3/register",
            None,
            &json!({
                "username": username,
                "password": "Password123!",
                "auth": { "type": "m.login.dummy" }
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "注册必须是 200：{value}");
    let token = value["access_token"].as_str().expect("注册必须返回 access_token").to_string();
    let user_id = value["user_id"].as_str().expect("注册必须返回 user_id").to_string();
    (token, user_id)
}

fn incoming_has_user(incoming: &Value, user_id: &str) -> bool {
    incoming["requests"]
        .as_array()
        .unwrap_or_else(|| panic!("incoming 必须形如 {{requests: [...]}}：{incoming}"))
        .iter()
        .any(|request| {
            request["user_id"] == user_id
                || request["from_user_id"] == user_id
                || request["sender"] == user_id
                || request["requester_id"] == user_id
        })
}

/// 主干：请求 → 收到 → 接受 → 双向成为好友。
#[tokio::test]
async fn friend_request_flow_creates_friendship() {
    let app = super::setup_fresh_test_app().await;
    let (alice_token, alice_id) = register(&app, "friend_alice").await;
    let (bob_token, bob_id) = register(&app, "friend_bob").await;

    // ① 发出请求
    let (status, sent) =
        call(&app, post_json("/_matrix/vendor/v1/friends/request", Some(&alice_token), &json!({ "user_id": bob_id })))
            .await;
    assert_eq!(status, StatusCode::OK, "发好友请求必须是 200：{sent}");
    assert_eq!(sent["status"], "pending", "刚发出的请求状态必须是 pending：{sent}");
    assert!(sent["request_id"].is_string(), "必须返回 request_id：{sent}");

    // ② 被请求方能看到它
    let (status, incoming) = call(&app, get("/_matrix/vendor/v1/friends/requests/incoming", Some(&bob_token))).await;
    assert_eq!(status, StatusCode::OK, "{incoming}");
    assert!(incoming_has_user(&incoming, &alice_id), "Bob 的 incoming 里必须出现 Alice：{incoming}");

    // ③ 接受（后端会建一条 DM 房间，返回 room_id）
    let accept_uri = format!("/_matrix/vendor/v1/friends/request/{alice_id}/accept");
    let (status, accepted) = call(&app, post_json(&accept_uri, Some(&bob_token), &json!({}))).await;
    assert_eq!(status, StatusCode::OK, "接受好友请求必须是 200：{accepted}");
    assert_eq!(accepted["status"], "accepted", "{accepted}");
    assert!(
        accepted["room_id"].as_str().is_some_and(|room| room.starts_with('!')),
        "接受后必须返回 DM 的 room_id：{accepted}"
    );

    // ④ 双向都是好友
    for (token, target, who) in
        [(&alice_token, bob_id.as_str(), "Alice→Bob"), (&bob_token, alice_id.as_str(), "Bob→Alice")]
    {
        let uri = format!("/_matrix/vendor/v1/friends/check/{target}");
        let (status, check) = call(&app, get(&uri, Some(token))).await;
        assert_eq!(status, StatusCode::OK, "{who} check 必须 200：{check}");
        assert_eq!(check["is_friend"], true, "{who} 接受后必须互为好友：{check}");
        assert_eq!(check["are_friends"], true, "两个字段必须一致（客户端两种都在读）：{check}");
    }

    // ⑤ 列表里能看到对方
    let (status, list) = call(&app, get("/_matrix/vendor/v1/friends", Some(&alice_token))).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let friends = list["friends"].as_array().unwrap_or_else(|| panic!("必须是 {{friends: [...]}}：{list}"));
    assert_eq!(friends.len(), 1, "接受后 Alice 应当恰有 1 个好友：{list}");
    assert_eq!(list["total"], 1, "total 必须与实际条数一致：{list}");
}

/// K-72：删除好友必须双向解除，对端 `/friends` 与 `/friends/check` 同步失效。
#[tokio::test]
async fn remove_friend_is_bidirectional() {
    let app = super::setup_fresh_test_app().await;
    let (alice_token, alice_id) = register(&app, "friend_remove_alice").await;
    let (bob_token, bob_id) = register(&app, "friend_remove_bob").await;

    // 建立互为好友关系
    let (status, sent) =
        call(&app, post_json("/_matrix/vendor/v1/friends/request", Some(&alice_token), &json!({ "user_id": bob_id })))
            .await;
    assert_eq!(status, StatusCode::OK, "发好友请求必须 200：{sent}");
    let accept_uri = format!("/_matrix/vendor/v1/friends/request/{alice_id}/accept");
    let (status, accepted) = call(&app, post_json(&accept_uri, Some(&bob_token), &json!({}))).await;
    assert_eq!(status, StatusCode::OK, "接受好友请求必须 200：{accepted}");

    // Alice 删除 Bob
    let delete_uri = format!("/_matrix/vendor/v1/friends/{bob_id}");
    let request =
        bearer(Request::builder().method("DELETE").uri(&delete_uri), Some(&alice_token)).body(Body::empty()).unwrap();
    let (status, removed) = call(&app, request).await;
    assert_eq!(status, StatusCode::OK, "删除好友必须 200：{removed}");
    assert_eq!(removed["removed"], true, "{removed}");

    // 双向 check 与列表都不再包含对方
    for (token, target, who) in
        [(&alice_token, bob_id.as_str(), "Alice→Bob"), (&bob_token, alice_id.as_str(), "Bob→Alice")]
    {
        let check_uri = format!("/_matrix/vendor/v1/friends/check/{target}");
        let (status, check) = call(&app, get(&check_uri, Some(token))).await;
        assert_eq!(status, StatusCode::OK, "{who} check 必须 200：{check}");
        assert_eq!(check["is_friend"], false, "{who} 删除后必须非好友：{check}");
        assert_eq!(check["are_friends"], false, "{who} 删除后必须非互为好友：{check}");

        let (status, list) = call(&app, get("/_matrix/vendor/v1/friends", Some(token))).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let friends = list["friends"].as_array().unwrap_or_else(|| panic!("必须是 {{friends: [...]}}：{list}"));
        assert!(friends.is_empty(), "{who} 删除后好友列表必须为空：{list}");
    }
}

/// 给自己发请求 ⇒ 400（否则会自建 DM 房间）。
#[tokio::test]
async fn friend_request_to_self_is_rejected() {
    let app = super::setup_fresh_test_app().await;
    let (token, user_id) = register(&app, "friend_self").await;

    let (status, value) =
        call(&app, post_json("/_matrix/vendor/v1/friends/request", Some(&token), &json!({ "user_id": user_id }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "给自己发请求必须 400：{value}");
    assert_eq!(value["errcode"], "M_INVALID_PARAM", "errcode：{value}");
}

/// 非法 user_id ⇒ 400（`validate_user_id` 拦在服务层之前）。
#[tokio::test]
async fn friend_request_with_invalid_user_id_is_rejected() {
    let app = super::setup_fresh_test_app().await;
    let (token, _) = register(&app, "friend_badid").await;

    let (status, value) =
        call(&app, post_json("/_matrix/vendor/v1/friends/request", Some(&token), &json!({ "user_id": "notauser" })))
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "非法 user_id 必须 400：{value}");
    assert!(value["errcode"].as_str().is_some_and(|code| code.starts_with("M_")), "必须带 Matrix errcode：{value}");
}

/// 契约：`GET /friends` 的未知查询参数一律忽略，不得让整个请求 400。
///
/// 前端曾因多带 `userId=`（以及其它缓存穿透参数）收到 400；根因是
/// `FriendListQueryParams` 上的 `deny_unknown_fields` 与仓内其它 query 提取器的
/// "忽略未知参数" 惯例相悖。
#[tokio::test]
async fn friend_list_ignores_unknown_query_parameters() {
    let app = super::setup_fresh_test_app().await;
    let (token, _) = register(&app, "friend_unknown_q").await;

    let (status, value) =
        call(&app, get("/_matrix/vendor/v1/friends?userId=%40someone%3Alocalhost&foo=bar&limit=10", Some(&token)))
            .await;

    assert_eq!(status, StatusCode::OK, "未知查询参数必须被忽略而不是 400：{value}");
    assert_eq!(value["friends"], json!([]), "新账号的好友列表为空：{value}");
    assert_eq!(value["limit"], 10, "已知参数仍要生效：{value}");
}

/// 未认证访问 ⇒ 401（不能返回空好友列表假装成功）。
#[tokio::test]
async fn friend_endpoints_require_authentication() {
    let app = super::setup_fresh_test_app().await;

    let (status, value) = call(&app, get("/_matrix/vendor/v1/friends", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "未认证必须 401：{value}");
    assert_eq!(value["errcode"], "M_MISSING_TOKEN", "未带令牌必须是 M_MISSING_TOKEN：{value}");
}

/// I-14：目标用户不存在 ⇒ 404 `M_NOT_FOUND`（曾因 `ApiError` 经 `?` 被降级成
/// `FriendRoomError::Internal` 而返回 500 `M_UNKNOWN`）。
#[tokio::test]
async fn friend_request_to_unknown_user_is_not_found() {
    let app = super::setup_fresh_test_app().await;
    let (token, _) = register(&app, "friend_ghost_sender").await;

    let (status, value) = call(
        &app,
        post_json(
            "/_matrix/vendor/v1/friends/request",
            Some(&token),
            &json!({ "user_id": "@friend_no_such_user:example.com", "message": "probe" }),
        ),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "目标用户不存在必须是 404：{value}");
    assert_eq!(value["errcode"], "M_NOT_FOUND", "errcode 必须是 M_NOT_FOUND：{value}");
}

/// BE-3：`Idempotency-Key` 必须真正去重 —— 同一 (user, key) 重放返回首次
/// `request_id` 并标记 `idempotent_replay: true`，而不是新建第二条请求。
#[tokio::test]
async fn friend_request_idempotency_key_deduplicates() {
    let app = super::setup_fresh_test_app().await;
    let (alice_token, _alice_id) = register(&app, "friend_idem_alice").await;
    let (_bob_token, bob_id) = register(&app, "friend_idem_bob").await;

    let send = |key: &str| {
        let builder = Request::builder()
            .method("POST")
            .uri("/_matrix/vendor/v1/friends/request")
            .header("Content-Type", "application/json")
            .header("Idempotency-Key", key);
        bearer(builder, Some(&alice_token))
            .body(Body::from(json!({ "user_id": bob_id, "message": "idem" }).to_string()))
            .unwrap()
    };

    let (status, first) = call(&app, send("friend-idem-key-1")).await;
    assert_eq!(status, StatusCode::OK, "首次请求必须 200：{first}");
    let first_id = first["request_id"].as_str().expect("首次响应必须带字符串 request_id").to_string();
    assert!(first.get("idempotent_replay").is_none(), "首次请求不是重放：{first}");

    let (status, second) = call(&app, send("friend-idem-key-1")).await;
    assert_eq!(status, StatusCode::OK, "同 key 重放必须 200：{second}");
    assert_eq!(second["request_id"], json!(first_id), "同 key 必须返回同一个 request_id：{second}");
    assert_eq!(second["idempotent_replay"], true, "重放必须标记 idempotent_replay：{second}");
}

/// B34 回归：撤销好友证明失败时，删好友必须**整体失败且保留好友关系**。
///
/// 修复前撤销只是 best-effort：先删好友再告警，失败后客户端重试只会得到
/// NotFound，好友证明永久有效 —— 跨服阅后即焚会继续把两人当好友（隐私泄漏）。
/// 这里用一条排他约束让 `com.hula.friendship` 证明的写入必然失败（模拟 DB
/// 写失败），断言删除返回 5xx 且好友仍在列表里（可以重试）。
#[tokio::test]
async fn remove_friend_keeps_friendship_when_proof_revocation_fails() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (alice_token, alice_id) = register(&app, "friend_revoke_alice").await;
    let (bob_token, bob_id) = register(&app, "friend_revoke_bob").await;

    // ① 建立好友关系（会创建 DM 房间并写入好友证明）。
    let (status, sent) =
        call(&app, post_json("/_matrix/vendor/v1/friends/request", Some(&alice_token), &json!({ "user_id": bob_id })))
            .await;
    assert_eq!(status, StatusCode::OK, "发好友请求必须 200：{sent}");
    let accept_uri = format!("/_matrix/vendor/v1/friends/request/{alice_id}/accept");
    let (status, accepted) = call(&app, post_json(&accept_uri, Some(&bob_token), &json!({}))).await;
    assert_eq!(status, StatusCode::OK, "接受好友请求必须 200：{accepted}");

    // ② 让后续任何 `com.hula.friendship` 写入都失败（表级约束，与业务无关）。
    //    用 `NOT VALID` 只校验新写入，不回头校验建立好友时已写入的证明。
    sqlx::query(
        "ALTER TABLE events ADD CONSTRAINT friend_revoke_proof_fails \
         CHECK (event_type <> 'com.hula.friendship') NOT VALID",
    )
    .execute(pool.as_ref())
    .await
    .expect("test fixture: the failure-injection constraint must be installed");

    // ③ 删除好友：撤销证明失败 ⇒ 5xx。
    let request = bearer(
        Request::builder().method("DELETE").uri(format!("/_matrix/vendor/v1/friends/{bob_id}")),
        Some(&alice_token),
    )
    .body(Body::empty())
    .unwrap();
    let (status, value) = call(&app, request).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "撤销好友证明失败必须整体失败：{value}");

    // ④ 好友关系必须原样保留，客户端可以重试删除。
    let check_uri = format!("/_matrix/vendor/v1/friends/check/{bob_id}");
    let (status, check) = call(&app, get(&check_uri, Some(&alice_token))).await;
    assert_eq!(status, StatusCode::OK, "{check}");
    assert_eq!(check["is_friend"], true, "删除失败后好友关系必须保留（否则重试只会 NotFound）：{check}");

    let (status, list) = call(&app, get("/_matrix/vendor/v1/friends", Some(&alice_token))).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let friends = list["friends"].as_array().unwrap_or_else(|| panic!("必须是 {{friends: [...]}}：{list}"));
    assert!(
        friends.iter().any(|friend| friend["user_id"] == json!(bob_id)),
        "删除失败后好友列表必须仍然包含 Bob：{list}"
    );
}
