//! VOIP-TXN-01：`m.call.*` 信令端点的 txn 幂等（端到端证据）。
//!
//! 这四个端点复刻 `PUT /rooms/{roomId}/send/{eventType}/{txnId}` 的形状，客户端在
//! 超时后会**用同一个 txn_id 重发**。若服务端忽略 `txn_id`：
//!   * 重发 invite 会先撞 `SessionAlreadyExists`（客户端永远拿不到首轮的 event_id）；
//!   * 重发 invite/answer 会再落一条 `m.call.*` 事件；
//!   * 重发 candidates 会把同一批 ICE candidate 再插一遍。
//!
//! 这里钉住「同 txn 重发 → 同一个 event_id / 候选不翻倍 / 挂断可重放」。

use axum::body::Body;
use axum::http::StatusCode;
use hyper::Request;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;

const CLIENT: &str = "/_matrix/client/v3";

struct Actor {
    token: String,
    user_id: String,
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("Content-Type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let request = super::with_local_connect_info(builder.body(body).expect("构造请求"));
    let response = app.clone().oneshot(request).await.expect("路由响应");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.expect("读取响应体");
    let value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
    (status, value)
}

async fn register(app: &axum::Router) -> Actor {
    let token = super::create_test_user(app).await;
    let (status, body) = send(app, "GET", &format!("{CLIENT}/account/whoami"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "whoami 失败: {body}");
    Actor { token, user_id: body["user_id"].as_str().expect("whoami 返回 user_id").to_string() }
}

async fn create_room(app: &axum::Router, actor: &Actor, name: &str) -> String {
    let (status, body) = send(
        app,
        "POST",
        &format!("{CLIENT}/createRoom"),
        Some(&actor.token),
        Some(json!({ "preset": "private_chat", "name": name })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "createRoom 失败: {body}");
    body["room_id"].as_str().expect("createRoom 返回 room_id").to_string()
}

async fn invite_and_join(app: &axum::Router, owner: &Actor, guest: &Actor, room_id: &str) {
    let (status, body) = send(
        app,
        "POST",
        &format!("{CLIENT}/rooms/{room_id}/invite"),
        Some(&owner.token),
        Some(json!({ "user_id": guest.user_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "邀请失败: {body}");

    let (status, body) =
        send(app, "POST", &format!("{CLIENT}/rooms/{room_id}/join"), Some(&guest.token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "加入房间失败: {body}");
}

/// 按房间 + 事件类型数已落库的事件行（重发不得让它增加）。
async fn count_events(pool: &PgPool, room_id: &str, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE room_id = $1 AND event_type = $2")
        .bind(room_id)
        .bind(event_type)
        .fetch_one(pool)
        .await
        .expect("统计事件数量")
}

fn invite_body(call_id: &str, invitee: &str) -> Value {
    json!({
        "call_id": call_id,
        "version": 1,
        "offer": { "type": "offer", "sdp": "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\n" },
        "invitee": invitee,
        "lifetime": 60_000
    })
}

/// 同一 txn 重发 invite：200 + 同一个 event_id + 只落一条事件。
#[tokio::test]
async fn voip_call_invite_replay_returns_first_event_id() {
    let Some((app, pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let bob = register(&app).await;
    let room_id = create_room(&app, &alice, "voip-invite-replay").await;

    let call_id = format!("call_{}", uuid::Uuid::new_v4().simple());
    let uri = format!("{CLIENT}/rooms/{room_id}/send/m.call.invite/txn-invite-{}", uuid::Uuid::new_v4().simple());
    let body = invite_body(&call_id, &bob.user_id);

    let (status, first) = send(&app, "PUT", &uri, Some(&alice.token), Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "首次邀请应成功: {first}");
    let event_id = first["event_id"].as_str().expect("invite 返回 event_id").to_string();

    let (status, second) = send(&app, "PUT", &uri, Some(&alice.token), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "同一 txn 重发必须 200（不是 409/500），实得 {status}: {second}");
    assert_eq!(second["event_id"], json!(event_id), "重发必须返回首轮 event_id");
    assert_eq!(count_events(&pool, &room_id, "m.call.invite").await, 1, "重发不能重复写 m.call.invite 事件");
}

/// 候选重放（同 txn，甚至换 txn 重发同一批）：候选人列表不翻倍。
#[tokio::test]
async fn voip_call_candidates_replay_does_not_duplicate() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let bob = register(&app).await;
    let room_id = create_room(&app, &alice, "voip-candidates-replay").await;
    invite_and_join(&app, &alice, &bob, &room_id).await;

    let call_id = format!("call_{}", uuid::Uuid::new_v4().simple());
    let (status, body) = send(
        &app,
        "PUT",
        &format!("{CLIENT}/rooms/{room_id}/send/m.call.invite/txn-{}", uuid::Uuid::new_v4().simple()),
        Some(&alice.token),
        Some(invite_body(&call_id, &bob.user_id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "邀请应成功: {body}");

    let candidates = json!([{
        "candidate": "candidate:1 1 UDP 2122252543 192.0.2.1 50000 typ host",
        "sdpMid": "0",
        "sdpMLineIndex": 0,
        "type": "host"
    }]);
    let body = json!({ "call_id": call_id, "version": 1, "candidates": candidates });
    let uri = format!("{CLIENT}/rooms/{room_id}/send/m.call.candidates/txn-cand-1");

    for attempt in 0..2 {
        let (status, response) = send(&app, "PUT", &uri, Some(&bob.token), Some(body.clone())).await;
        assert_eq!(status, StatusCode::OK, "第 {attempt} 次候选上报应成功: {response}");
    }
    // 换一个 txn 再发同一批：内容级去重仍然生效。
    let other_uri = format!("{CLIENT}/rooms/{room_id}/send/m.call.candidates/txn-cand-2");
    let (status, response) = send(&app, "PUT", &other_uri, Some(&bob.token), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "换 txn 重发同一批候选应成功: {response}");

    let (status, session) =
        send(&app, "GET", &format!("{CLIENT}/rooms/{room_id}/call/{call_id}"), Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK, "读取呼叫会话失败: {session}");
    let stored = session["candidates"].as_array().expect("candidates 是数组");
    assert_eq!(stored.len(), 1, "重放的 ICE candidate 不应重复入库: {session}");
}

/// 同一 txn 重发 answer：200 + 同一个 event_id + 只落一条事件，最终状态 connected。
#[tokio::test]
async fn voip_call_answer_replay_returns_first_event_id() {
    let Some((app, pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let bob = register(&app).await;
    let room_id = create_room(&app, &alice, "voip-answer-replay").await;
    invite_and_join(&app, &alice, &bob, &room_id).await;

    let call_id = format!("call_{}", uuid::Uuid::new_v4().simple());
    let (status, body) = send(
        &app,
        "PUT",
        &format!("{CLIENT}/rooms/{room_id}/send/m.call.invite/txn-{}", uuid::Uuid::new_v4().simple()),
        Some(&alice.token),
        Some(invite_body(&call_id, &bob.user_id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "邀请应成功: {body}");

    let uri = format!("{CLIENT}/rooms/{room_id}/send/m.call.answer/txn-answer-1");
    let answer = json!({
        "call_id": call_id,
        "version": 1,
        "answer": { "type": "answer", "sdp": "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\n" }
    });

    let (status, first) = send(&app, "PUT", &uri, Some(&bob.token), Some(answer.clone())).await;
    assert_eq!(status, StatusCode::OK, "首次应答应成功: {first}");
    let event_id = first["event_id"].as_str().expect("answer 返回 event_id").to_string();

    let (status, second) = send(&app, "PUT", &uri, Some(&bob.token), Some(answer)).await;
    assert_eq!(status, StatusCode::OK, "同一 txn 重发应答必须 200，实得 {status}: {second}");
    assert_eq!(second["event_id"], json!(event_id), "重发必须返回首轮 event_id");
    assert_eq!(count_events(&pool, &room_id, "m.call.answer").await, 1, "重发不能重复写 m.call.answer 事件");

    let (status, session) =
        send(&app, "GET", &format!("{CLIENT}/rooms/{room_id}/call/{call_id}"), Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK, "读取呼叫会话失败: {session}");
    assert_eq!(session["state"], "connected");
}

/// 挂断可重放：第二次仍是 200，终态保持 ended。
#[tokio::test]
async fn voip_call_hangup_replay_is_noop() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let bob = register(&app).await;
    let room_id = create_room(&app, &alice, "voip-hangup-replay").await;

    let call_id = format!("call_{}", uuid::Uuid::new_v4().simple());
    let (status, body) = send(
        &app,
        "PUT",
        &format!("{CLIENT}/rooms/{room_id}/send/m.call.invite/txn-{}", uuid::Uuid::new_v4().simple()),
        Some(&alice.token),
        Some(invite_body(&call_id, &bob.user_id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "邀请应成功: {body}");

    let uri = format!("{CLIENT}/rooms/{room_id}/send/m.call.hangup/txn-hangup-1");
    let body = json!({ "call_id": call_id, "version": 1 });
    for attempt in 0..2 {
        let (status, response) = send(&app, "PUT", &uri, Some(&alice.token), Some(body.clone())).await;
        assert_eq!(status, StatusCode::OK, "第 {attempt} 次挂断应成功（重放是空操作）: {response}");
    }

    let (status, session) =
        send(&app, "GET", &format!("{CLIENT}/rooms/{room_id}/call/{call_id}"), Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK, "读取呼叫会话失败: {session}");
    assert_eq!(session["state"], "ended");
}
