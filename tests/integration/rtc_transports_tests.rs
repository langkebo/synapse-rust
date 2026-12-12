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
