//! MSC4195 §5.2.9 —— 成员离开房间时从 SFU 摘除其连接。
//!
//! 真 router + 真库 + 真 HTTP（wiremock 冒充 LiveKit），覆盖四条行为：
//!
//! 1. 取过 token 的人离开 ⇒ SFU 收到 `RemoveParticipant`；
//! 2. 没取过 token 的离开 ⇒ SFU **零请求**（不能为每个成员事件打一次 LiveKit）；
//! 3. 一个人离开不误踢同房间其他人；
//! 4. `ban` 与 `leave` 同等对待。
//!
//! 为什么要集成测试而不是单测：登记发生在 `get_token` 里，清理发生在成员事件的
//! 汇点上，中间隔着路由、服务容器装配与后台 `spawn`。单测各自都能过，而"签发完
//! 没登记"或"挂点没接上"只有把两端串起来才会暴露。

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use synapse_common::config::RtcTransport;
use synapse_common::livekit_jwt::livekit_participant_identity;
use synapse_rust::cache::{CacheConfig, CacheManager};
use synapse_services::rtc::RtcInfraService;
use synapse_services::ServiceContainer;
use synapse_web::routes::state::AppState;
use tower::ServiceExt;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// 测试装置：整个 app 的 SFU 指向一台 wiremock。
struct Fixture {
    app: axum::Router,
    /// 冒充 LiveKit RoomService：建房与摘除都走它。
    sfu: MockServer,
    /// 配置里那个 transport 的 `url`（客户端请求 `get_token` 时必须原样带上）。
    ws_url: String,
}

async fn setup() -> Option<Fixture> {
    let pool = super::get_test_pool().await?;
    let sfu = MockServer::start().await;
    // 兜底 200：CreateRoom 与 RemoveParticipant 都成功。用例只数「摘除」的调用。
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_json(json!({}))).mount(&sfu).await;

    let mut container = ServiceContainer::new_test_with_pool(pool).await;

    let ws_url = sfu.uri().replacen("http://", "ws://", 1);
    let transport = RtcTransport {
        transport_type: "m.livekit".to_string(),
        url: ws_url.clone(),
        livekit_api_key: Some("test_key".to_string()),
        livekit_api_secret: Some("test_secret".to_string()),
        ..Default::default()
    };
    super::config_mut(&mut container).matrix_rtc.transports = vec![transport];

    // 配置在容器构造后才改：重建 RTC 运行时（与 `rtc_transports_tests` 同一手法），
    // 挂上共享缓存，再把新的运行时重新挂回成员服务的离开路径。
    let voip = super::config_mut(&mut container).voip.clone();
    let matrix_rtc = super::config_mut(&mut container).matrix_rtc.clone();
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    Arc::make_mut(&mut container.extensions.rtc_domain_service).infra =
        Arc::new(RtcInfraService::new_with_matrix_rtc(Arc::new(voip), Arc::new(matrix_rtc)).with_cache(cache.clone()));
    container.rebind_rtc_participant_tracker();

    let state = AppState::new(container, cache);
    Some(Fixture { app: synapse_web::create_router(state), sfu, ws_url })
}

/// 发一个带 Bearer token 的请求，返回 `(status, body)`。
async fn call(app: &axum::Router, method: &str, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// 注册一个随机用户，返回 `(user_id, access_token)`。
async fn register(app: &axum::Router) -> (String, String) {
    let username = format!("rtc_{}", &uuid::Uuid::new_v4().to_string().replace('-', "")[..10]);
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({ "username": username, "password": "Password123!", "auth": { "type": "m.login.dummy" } })
                .to_string(),
        ))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(status, StatusCode::OK, "注册失败：{}", String::from_utf8_lossy(&bytes));
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    (body["user_id"].as_str().unwrap().to_string(), body["access_token"].as_str().unwrap().to_string())
}

async fn create_room(app: &axum::Router, token: &str) -> String {
    let (status, body) = call(app, "POST", "/_matrix/client/v3/createRoom", token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "建房失败：{body}");
    body["room_id"].as_str().unwrap().to_string()
}

async fn invite(app: &axum::Router, token: &str, room_id: &str, user_id: &str) {
    let uri = format!("/_matrix/client/v3/rooms/{}/invite", urlencode(room_id));
    let (status, body) = call(app, "POST", &uri, token, json!({ "user_id": user_id })).await;
    assert_eq!(status, StatusCode::OK, "邀请失败：{body}");
}

async fn join(app: &axum::Router, token: &str, room_id: &str) {
    let uri = format!("/_matrix/client/v3/rooms/{}/join", urlencode(room_id));
    let (status, body) = call(app, "POST", &uri, token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "加入失败：{body}");
}

/// 建房并让 `joiners` 依次加入。
///
/// **建房者与离开者分开**是有意的：`createRoom` 的创建者若随即离开，会撞上房间
/// 汇总投影里 `member_count` 的既有计数时序问题（与 RTC 无关，本用例集不负责），
/// 于是离开请求直接 500。用「第三方建房 + 被邀请者进出」就绕开了它，而 §5.2.9
/// 关心的正是普通成员离开。
async fn room_with_members(app: &axum::Router, creator_token: &str, joiners: &[(&str, &str)]) -> String {
    let room_id = create_room(app, creator_token).await;
    for (user_id, token) in joiners {
        invite(app, creator_token, &room_id, user_id).await;
        join(app, token, &room_id).await;
    }
    room_id
}

async fn leave(app: &axum::Router, token: &str, room_id: &str) {
    let uri = format!("/_matrix/client/v3/rooms/{}/leave", urlencode(room_id));
    let (status, body) = call(app, "POST", &uri, token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "离开失败：{body}");
}

async fn get_token(
    app: &axum::Router,
    token: &str,
    ws_url: &str,
    room_id: &str,
    member_id: &str,
) -> (StatusCode, Value) {
    let uri = format!("/_matrix/client/v1/rtc/livekit/get_token");
    call(
        app,
        "POST",
        &uri,
        token,
        json!({ "url": ws_url, "room_id": room_id, "slot_id": "slot-1", "member_id": member_id }),
    )
    .await
}

/// 房间 ID 里的 `!` / `:` 必须编码，否则 axum 的路径匹配会错位。
fn urlencode(value: &str) -> String {
    value.replace('!', "%21").replace(':', "%3A")
}

/// SFU 收到的 `RemoveParticipant` 请求体（每条一个 JSON）。
async fn removals(sfu: &MockServer) -> Vec<Value> {
    let Some(requests) = sfu.received_requests().await else {
        return Vec::new();
    };
    requests
        .iter()
        .filter(|request| request.url.path().ends_with("RemoveParticipant"))
        .map(|request| serde_json::from_slice::<Value>(&request.body).unwrap_or(Value::Null))
        .collect()
}

/// 等 SFU 收到针对 `identity` 的摘除请求（清理是后台任务，只能轮询）。
async fn wait_for_removal(sfu: &MockServer, identity: &str) {
    let identity = identity.to_string();
    super::common::wait_until("SFU 收到 RemoveParticipant", Duration::from_secs(2), || {
        let identity = identity.clone();
        async move { removals(sfu).await.iter().any(|body| body["identity"] == json!(identity)) }
    })
    .await
    .unwrap_or_else(|error| panic!("{error}"));
}

/// ① 取过 token 的人离开 ⇒ SFU 收到 `RemoveParticipant`（identity 必须是那个哈希）。
#[tokio::test]
async fn leave_removes_the_departing_member_from_the_sfu() {
    let Some(fixture) = setup().await else {
        super::skip_or_fail_without_db();
        return;
    };
    let (_carol, carol_token) = register(&fixture.app).await;
    let (alice, alice_token) = register(&fixture.app).await;
    let room_id = room_with_members(&fixture.app, &carol_token, &[(&alice, &alice_token)]).await;

    let (status, body) = get_token(&fixture.app, &alice_token, &fixture.ws_url, &room_id, "member-1").await;
    assert_eq!(status, StatusCode::OK, "取 token 失败：{body}");
    assert!(body["jwt"].is_string(), "应当拿到 jwt：{body}");

    leave(&fixture.app, &alice_token, &room_id).await;

    let identity = livekit_participant_identity(&alice, "member-1").unwrap();
    wait_for_removal(&fixture.sfu, &identity).await;
}

/// ② 从没取过 token 的房间，成员离开**不能**产生任何 SFU 请求。
#[tokio::test]
async fn leave_without_token_does_not_touch_the_sfu() {
    let Some(fixture) = setup().await else {
        super::skip_or_fail_without_db();
        return;
    };
    let (_carol, carol_token) = register(&fixture.app).await;
    let (bob, bob_token) = register(&fixture.app).await;
    // 建房者与离开者分开：见 `room_with_members` 的说明。
    let room_id = room_with_members(&fixture.app, &carol_token, &[(&bob, &bob_token)]).await;

    leave(&fixture.app, &bob_token, &room_id).await;

    // 反向断言没有可等待的事件，只能给一个足够长的窗口让它有机会"犯错"：
    // 用现成的条件轮询（deadline 300ms）而不是裸 sleep，避免新增固定窗口站点。
    let saw_removal = super::common::wait_until("SFU 收到任何摘除请求", Duration::from_millis(300), || {
        let sfu = &fixture.sfu;
        async move { !removals(sfu).await.is_empty() }
    })
    .await;
    assert!(saw_removal.is_err(), "没有登记就不该有任何摘除请求：{:?}", removals(&fixture.sfu).await);
}

/// ③ 一个人离开不误踢同房间其他人：bob 走了，alice 的连接必须还在。
#[tokio::test]
async fn leaving_one_member_keeps_the_other_participants() {
    let Some(fixture) = setup().await else {
        super::skip_or_fail_without_db();
        return;
    };
    let (alice, alice_token) = register(&fixture.app).await;
    let (bob, bob_token) = register(&fixture.app).await;
    let (_carol, carol_token) = register(&fixture.app).await;
    let room_id = room_with_members(&fixture.app, &carol_token, &[(&alice, &alice_token), (&bob, &bob_token)]).await;

    let (status, body) = get_token(&fixture.app, &alice_token, &fixture.ws_url, &room_id, "alice-device").await;
    assert_eq!(status, StatusCode::OK, "alice 取 token 失败：{body}");
    let (status, body) = get_token(&fixture.app, &bob_token, &fixture.ws_url, &room_id, "bob-device").await;
    assert_eq!(status, StatusCode::OK, "bob 取 token 失败：{body}");

    leave(&fixture.app, &bob_token, &room_id).await;
    let bob_identity = livekit_participant_identity(&bob, "bob-device").unwrap();
    wait_for_removal(&fixture.sfu, &bob_identity).await;

    let alice_identity = livekit_participant_identity(&alice, "alice-device").unwrap();
    let seen = removals(&fixture.sfu).await;
    assert!(!seen.iter().any(|body| body["identity"] == json!(alice_identity)), "alice 还在房间里，不能被踢：{seen:?}");

    // 反向确认登记仍然有效：alice 自己离开时，她的连接才被摘除。
    leave(&fixture.app, &alice_token, &room_id).await;
    wait_for_removal(&fixture.sfu, &alice_identity).await;
}

/// ④ `ban` 与 `leave` 同等对待：被移出房间的人不该继续留在 SFU 里。
#[tokio::test]
async fn ban_removes_the_banned_member_from_the_sfu() {
    let Some(fixture) = setup().await else {
        super::skip_or_fail_without_db();
        return;
    };
    let (_alice, alice_token) = register(&fixture.app).await;
    let (bob, bob_token) = register(&fixture.app).await;
    let room_id = create_room(&fixture.app, &alice_token).await;
    invite(&fixture.app, &alice_token, &room_id, &bob).await;
    join(&fixture.app, &bob_token, &room_id).await;

    let (status, body) = get_token(&fixture.app, &bob_token, &fixture.ws_url, &room_id, "bob-device").await;
    assert_eq!(status, StatusCode::OK, "bob 取 token 失败：{body}");

    let uri = format!("/_matrix/client/v3/rooms/{}/ban", urlencode(&room_id));
    let (status, body) =
        call(&fixture.app, "POST", &uri, &alice_token, json!({ "user_id": bob, "reason": "test" })).await;
    assert_eq!(status, StatusCode::OK, "禁言失败：{body}");

    let identity = livekit_participant_identity(&bob, "bob-device").unwrap();
    wait_for_removal(&fixture.sfu, &identity).await;
}
