use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use std::sync::Arc;
use synapse_rust::cache::{CacheConfig, CacheManager};
use synapse_services::ServiceContainer;
use synapse_web::routes::state::AppState;
use tower::ServiceExt;

async fn setup_test_app_with_voip(msc4143_enabled: bool) -> Option<(axum::Router, Arc<sqlx::PgPool>)> {
    let pool = super::get_test_pool().await?;
    let mut container = ServiceContainer::new_test_with_pool(pool.clone()).await;

    // unstable MSC4143 端点由 `experimental.msc4143_enabled` 门控（上游默认 false）。
    super::config_mut(&mut container).experimental.msc4143_enabled = msc4143_enabled;

    // Rebuild the RTC infra service after mutating config because the service
    // captures `config.voip` during ServiceContainer construction.
    super::config_mut(&mut container).voip.turn_uris = vec!["turn:turn.example.org?transport=udp".to_string()];
    super::config_mut(&mut container).voip.stun_uris = vec!["stun:stun.example.org".to_string()];
    super::config_mut(&mut container).voip.turn_shared_secret = Some("test_secret".to_string());
    let voip_config = super::config_mut(&mut container).voip.clone();
    let rtc_domain_service = Arc::make_mut(&mut container.extensions.rtc_domain_service);
    rtc_domain_service.infra = Arc::new(synapse_services::rtc::RtcInfraService::new(Arc::new(voip_config)));

    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let state = AppState::new(container, cache);
    Some((synapse_web::create_router(state), pool))
}

/// 注册一个随机用户名并返回 access_token。
async fn register_and_get_token(app: &axum::Router) -> String {
    let username = format!("alice_{}", &uuid::Uuid::new_v4().to_string().replace("-", "")[..8]);
    let password = "Password123!";

    let reg_req = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "username": username,
                "password": password,
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();

    let reg_res = app.clone().oneshot(reg_req).await.unwrap();
    let status = reg_res.status();
    let body = axum::body::to_bytes(reg_res.into_body(), 10240).await.unwrap();
    if status != StatusCode::OK {
        panic!("Registration failed with status {}: {}", status, String::from_utf8_lossy(&body));
    }
    let reg_json: Value = serde_json::from_slice(&body).unwrap();
    reg_json["access_token"].as_str().unwrap().to_string()
}

/// 带 Bearer token GET 一个端点，返回 (status, body)。
async fn get_json(app: &axum::Router, token: &str, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), 10240).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn test_get_rtc_transports_authenticated() {
    let Some((app, _pool)) = setup_test_app_with_voip(false).await else {
        super::skip_or_fail_without_db();
        return;
    };

    let token = register_and_get_token(&app).await;

    // 1. stable 路径：`transports` 键，且**不受** `msc4143_enabled` 影响。
    let (status, json) = get_json(&app, &token, "/_matrix/client/v1/rtc/transports").await;
    assert_eq!(status, StatusCode::OK, "stable 路径必须无条件提供服务");

    let transports = json["transports"].as_array().expect("stable body 应有 transports 数组");
    assert!(!transports.is_empty());

    let transport = &transports[0];
    assert_eq!(transport["type"], "org.matrix.msc4403.ice-server-transport");

    let ice_servers = transport["ice_servers"].as_array().expect("ice_servers should be an array");
    assert_eq!(ice_servers.len(), 2); // 1 STUN, 1 TURN

    // Check STUN
    let stun = ice_servers.iter().find(|s| s["urls"].as_array().unwrap()[0] == "stun:stun.example.org").unwrap();
    assert!(stun["username"].is_null());

    // Check TURN
    let turn =
        ice_servers.iter().find(|s| s["urls"].as_array().unwrap()[0] == "turn:turn.example.org?transport=udp").unwrap();
    assert!(turn["username"].is_string());
    assert!(turn["credential"].is_string());

    // 2. unstable 路径在开关关闭时返回 404 `M_UNRECOGNIZED`
    //    （上游是「不注册该 servlet」，客户端可观测结果一致）。
    let (status, json) = get_json(&app, &token, "/_matrix/client/unstable/org.matrix.msc4143/rtc/transports").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "开关关闭时 unstable 端点必须 404");
    assert_eq!(json["errcode"], "M_UNRECOGNIZED");
}

#[tokio::test]
async fn test_unstable_transports_uses_rtc_key_when_enabled() {
    let Some((app, _pool)) = setup_test_app_with_voip(true).await else {
        super::skip_or_fail_without_db();
        return;
    };

    let token = register_and_get_token(&app).await;

    let (status, json) = get_json(&app, &token, "/_matrix/client/unstable/org.matrix.msc4143/rtc/transports").await;
    assert_eq!(status, StatusCode::OK, "开关打开后 unstable 端点必须可用");
    assert!(json["rtc_transports"].is_array(), "unstable body 的键必须是 rtc_transports: {json}");
    assert!(json.get("transports").is_none(), "unstable body 不得同时下发 stable 的 transports 键");
}

#[tokio::test]
async fn test_get_rtc_transports_unauthenticated() {
    // 开关关闭时：上游是「路由不存在」⇒ 未认证也先得 404；本仓常注册，
    // 鉴权 extractor 先于 handler 执行 ⇒ 未认证得到 401。这是计划 §1.5
    // 「风险注意事项」记录的可观测差异，此处断言本仓行为稳定为 401。
    let Some((app, _pool)) = setup_test_app_with_voip(false).await else {
        super::skip_or_fail_without_db();
        return;
    };

    for uri in ["/_matrix/client/unstable/org.matrix.msc4143/rtc/transports", "/_matrix/client/v1/rtc/transports"] {
        let req = Request::builder().method("GET").uri(uri).body(Body::empty()).unwrap();

        let res = app.clone().oneshot(req).await.unwrap();
        // Should be unauthorized because AuthenticatedUser extractor fails
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "path {uri} must stay authenticated");
    }
}

// ── MSC4195：恒 400 的两类端点（P3）────────────────────────────────────

/// 上游 `no_local_sfu_error()` 的**逐字**文案
/// （`synapse/handlers/matrixrtc_livekit.py:51-57`）。三个 handler 共用。
const NO_LOCAL_SFU_MESSAGE: &str = "The request `url` does not match a LiveKit SFU of this server";

/// 带 Bearer token POST，`body` 为 `None` 时发**空 body**（不是 `{}`）。
async fn post_json(app: &axum::Router, token: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method("POST").uri(uri).header("Authorization", format!("Bearer {token}"));
    if body.is_some() {
        builder = builder.header("Content-Type", "application/json");
    }
    let req = builder.body(Body::from(body.map(|v| v.to_string()).unwrap_or_default())).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 10240).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// MSC4195 `delegate_delayed_leave`（stable + unstable）：恒 400 `M_INVALID_PARAM`。
///
/// 断言三件事，缺一不可：
/// 1. 状态码 400（不是 404 —— 404 会被客户端读成「端点不存在」）；
/// 2. `errcode` 是 `M_INVALID_PARAM`（不是 `M_BAD_JSON` —— 请求体可能完全合法）；
/// 3. 文案与上游逐字一致。
///
/// 另外验证「上游不解析请求体」：空 body 与任意 body 得到**相同**结果。
#[tokio::test]
async fn test_livekit_delegate_delayed_leave_always_returns_invalid_param() {
    let Some((app, _pool)) = setup_test_app_with_voip(false).await else {
        super::skip_or_fail_without_db();
        return;
    };

    let token = register_and_get_token(&app).await;

    for uri in [
        "/_matrix/client/v1/rtc/livekit/delegate_delayed_leave",
        "/_matrix/client/unstable/io.element.msc4195/rtc/livekit/delegate_delayed_leave",
    ] {
        // 空 body：上游在 raise 之前不读 body，因此这也必须得到同一个 400。
        let (status, json) = post_json(&app, &token, uri, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "path {uri} 必须 400");
        assert_eq!(json["errcode"], "M_INVALID_PARAM", "path {uri} 的 errcode 必须是 M_INVALID_PARAM");
        assert_eq!(json["error"], NO_LOCAL_SFU_MESSAGE, "path {uri} 的文案必须与上游逐字一致");

        // 带 body（且字段故意不完整）：仍然同一个 400，证明未走请求体校验。
        let (status, json) = post_json(&app, &token, uri, Some(json!({ "url": "wss://sfu.example.org" }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "path {uri} 带 body 也必须 400");
        assert_eq!(json["errcode"], "M_INVALID_PARAM");
        assert_eq!(json["error"], NO_LOCAL_SFU_MESSAGE);
    }
}

/// 未认证时先被鉴权拦下（401），而不是先返回「无 SFU」的 400。
/// 上游同样先 `get_user_by_req` 再 raise，顺序必须一致。
#[tokio::test]
async fn test_livekit_delegate_delayed_leave_requires_auth() {
    let Some((app, _pool)) = setup_test_app_with_voip(false).await else {
        super::skip_or_fail_without_db();
        return;
    };

    for uri in [
        "/_matrix/client/v1/rtc/livekit/delegate_delayed_leave",
        "/_matrix/client/unstable/io.element.msc4195/rtc/livekit/delegate_delayed_leave",
    ] {
        let req = Request::builder().method("POST").uri(uri).body(Body::empty()).unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "path {uri} 必须先要求鉴权");
    }
}

/// 联邦 `get_token`（stable + unstable）：恒 400 `M_INVALID_PARAM`。
///
/// 这条路径的上游实现**没有任何** ACL / 成员 / `user_id` 归属 / `url` 已配置校验，
/// 所以这里故意用一个未在本机配置的 `url`，断言仍是 400 `M_INVALID_PARAM`
/// 而不是 403 或 404 —— 多出来的校验就是与上游的可观测差异。
#[tokio::test]
async fn test_federation_livekit_get_token_always_returns_invalid_param() {
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    use base64::Engine as _;
    use ed25519_dalek::Signer;
    use synapse_web::federation::signing::canonical_federation_request_bytes;

    let pool = super::require_test_pool().await;
    let mut container = ServiceContainer::new_test_with_pool(pool.clone()).await;
    let key_id = "ed25519:test";
    let signing_key_seed = [19u8; 32];
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);
    super::config_mut(&mut container).server.name = "localhost".to_string();
    container.core.server_name = "localhost".to_string();
    super::config_mut(&mut container).federation.enabled = true;
    super::config_mut(&mut container).federation.allow_ingress = true;
    super::config_mut(&mut container).federation.server_name = "localhost".to_string();
    super::config_mut(&mut container).federation.key_id = Some(key_id.to_string());
    super::config_mut(&mut container).federation.signing_key = Some(STANDARD_NO_PAD.encode(signing_key_seed));
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let app = synapse_web::create_router(AppState::new(container, cache));

    let body = json!({
        "url": "wss://not-configured.example.org",
        "room_id": "!r:localhost",
        "slot_id": "slot",
        "member_id": "member",
        "user_id": "@someone:remote.example"
    });

    for uri in [
        "/_matrix/federation/v1/rtc/livekit/get_token",
        "/_matrix/federation/unstable/io.element.msc4195/rtc/livekit/get_token",
    ] {
        let signed = canonical_federation_request_bytes("POST", uri, "localhost", "localhost", Some(&body)).unwrap();
        let sig = STANDARD_NO_PAD.encode(signing_key.sign(&signed).to_bytes());
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("Authorization", format!("X-Matrix origin=\"localhost\",key=\"{key_id}\",sig=\"{sig}\""))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 10240).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        assert_eq!(status, StatusCode::BAD_REQUEST, "path {uri} 必须 400（不是 403/404）: {json}");
        assert_eq!(json["errcode"], "M_INVALID_PARAM", "path {uri} 的 errcode 必须是 M_INVALID_PARAM");
        assert_eq!(json["error"], NO_LOCAL_SFU_MESSAGE, "path {uri} 的文案必须与上游逐字一致");
    }
}

// ── MSC4195：客户端跨服务器转发（P4 / 5.2.7.4b）─────────────────────────

/// 上游 `_forbidden_error()` 的逐字文案（`matrixrtc_livekit.py:60-68`）。
const ACCESS_DENIED_MESSAGE: &str = "Access to this room is not permitted";

/// `server_name` 语法非法 ⇒ 400 `M_INVALID_PARAM`，且**先于**成员校验。
///
/// 用户此时不是任何房间的成员；若本仓把成员校验放在前面，这条会拿到 403。
/// 顺序错位是本项最容易回归的点（上游第一步就是语法校验）。
#[tokio::test]
async fn test_livekit_get_token_rejects_malformed_server_name() {
    let Some((app, _pool)) = setup_test_app_with_voip(false).await else {
        super::skip_or_fail_without_db();
        return;
    };

    let token = register_and_get_token(&app).await;
    let body = json!({
        "url": "wss://sfu.remote.example",
        "room_id": "!r:localhost",
        "slot_id": "m.call#room",
        "member_id": "member",
        "server_name": "bad server name"
    });

    for uri in [
        "/_matrix/client/v1/rtc/livekit/get_token",
        "/_matrix/client/unstable/io.element.msc4195/rtc/livekit/get_token",
    ] {
        let (status, json) = post_json(&app, &token, uri, Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "path {uri} 必须 400: {json}");
        assert_eq!(json["errcode"], "M_INVALID_PARAM", "path {uri} 的 errcode 必须是 M_INVALID_PARAM");
        assert_eq!(json["error"], "Invalid `server_name`", "path {uri} 的文案必须与上游逐字一致");
    }
}

/// 缺字段 ⇒ 400 `M_BAD_JSON`（**不是** axum 默认的 422）。
///
/// 这是 2026-12-14 在线探测发现的偏差：handler 原来用 `Json` extractor，空 body
/// 会回 `422 ... missing field url`；本仓其它写端点统一走 `MatrixJson`，上游
/// Synapse 也是 400。
#[tokio::test]
async fn test_livekit_get_token_missing_fields_returns_bad_json_400() {
    let Some((app, _pool)) = setup_test_app_with_voip(false).await else {
        super::skip_or_fail_without_db();
        return;
    };
    let token = register_and_get_token(&app).await;

    for uri in [
        "/_matrix/client/v1/rtc/livekit/get_token",
        "/_matrix/client/unstable/io.element.msc4195/rtc/livekit/get_token",
    ] {
        let (status, json) = post_json(&app, &token, uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "path {uri} 缺字段必须 400: {json}");
        assert_eq!(json["errcode"], "M_BAD_JSON", "path {uri} 的 errcode 必须是 M_BAD_JSON");
    }
}

/// 用户不是房间成员 ⇒ 403 + 上游通用文案（**不是**旧的「未实现」400）。
///
/// 这条同时证明两件事：跨服务器分支已经真的走「成员校验」路径（不再是恒 400
/// 的占位实现），并且 403 用的是不透露哪一侧失败的通用文案。
#[tokio::test]
async fn test_livekit_get_token_remote_requires_room_membership() {
    let Some((app, _pool)) = setup_test_app_with_voip(false).await else {
        super::skip_or_fail_without_db();
        return;
    };

    let token = register_and_get_token(&app).await;
    let body = json!({
        "url": "wss://sfu.remote.example",
        "room_id": "!nonexistent:localhost",
        "slot_id": "m.call#room",
        "member_id": "member",
        "server_name": "remote.example"
    });

    for uri in [
        "/_matrix/client/v1/rtc/livekit/get_token",
        "/_matrix/client/unstable/io.element.msc4195/rtc/livekit/get_token",
    ] {
        let (status, json) = post_json(&app, &token, uri, Some(body.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "path {uri} 必须 403: {json}");
        assert_eq!(json["errcode"], "M_FORBIDDEN", "path {uri} 的 errcode 必须是 M_FORBIDDEN");
        assert_eq!(json["error"], ACCESS_DENIED_MESSAGE, "path {uri} 的文案必须与上游逐字一致");
    }
}
