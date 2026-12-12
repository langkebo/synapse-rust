//! MSC4536 — 批量 profile 查询端点（`POST .../org.matrix.msc4536/profile/query`）。
//!
//! 覆盖顺序与需求一一对应：
//! 1. 默认关闭 → 404 `M_UNRECOGNIZED`；开启后未认证 → 401；
//! 2. 本地可见用户返回裁剪后的资料，未知/远端用户省略；
//! 3. `fields` 白名单；
//! 4. 请求体校验（`users` / `fields` / 64 KiB 上限 / Content-Type）；
//! 5. 隐私不可见的用户在批查中被省略（与单查 `GET /profile/{user_id}` 的口径一致）；
//! 6. guest token 允许调用。

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use tower::ServiceExt;

const PROFILE_QUERY: &str = "/_matrix/client/unstable/org.matrix.msc4536/profile/query";

/// 开启 `experimental.msc4536_enabled` 的 app（每个测试独立 schema）。
///
/// 同时放大 `rc_profile` 桶：本文件多个用例会连发多条请求，默认桶容量会让
/// 校验类断言偶发 429，掩盖真正要测的 4xx 语义（限流本身不属于本端点的新逻辑）。
async fn enabled_app() -> (axum::Router, synapse_web::routes::state::AppState) {
    super::setup_fresh_test_app_with_config(|container| {
        let config = super::config_mut(container);
        config.experimental.msc4536_enabled = true;
        config.rate_limit.rc_profile.per_second = 1000;
        config.rate_limit.rc_profile.burst_size = 1000;
    })
    .await
    .expect("fresh test app setup panics on infrastructure failure, so it is always Some")
}

async fn register_user(app: &axum::Router, username: &str) -> (String, String) {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "username": username,
                "password": "Password123!",
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    (json["access_token"].as_str().unwrap().to_string(), json["user_id"].as_str().unwrap().to_string())
}

async fn register_guest(app: &axum::Router) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register?kind=guest")
        .header("Content-Type", "application/json")
        .body(Body::from(json!({}).to_string()))
        .unwrap();
    let response =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), super::with_local_connect_info(request)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    serde_json::from_slice::<Value>(&body).unwrap()["access_token"].as_str().unwrap().to_string()
}

async fn put_displayname(app: &axum::Router, token: &str, user_id: &str, displayname: &str) {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/profile/{user_id}/displayname"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "displayname": displayname }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

async fn put_avatar_url(app: &axum::Router, token: &str, user_id: &str, avatar_url: &str) {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/profile/{user_id}/avatar_url"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "avatar_url": avatar_url }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

fn query_request(token: Option<&str>, body: &str) -> Request<Body> {
    let mut builder = Request::builder().method("POST").uri(PROFILE_QUERY).header("Content-Type", "application/json");
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

async fn body_json(response: axum::response::Response) -> Value {
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

async fn set_profile_visibility_private(state: &synapse_web::routes::state::AppState, user_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query(
        r#"
        INSERT INTO user_privacy_settings (
            user_id, profile_visibility, avatar_visibility, displayname_visibility,
            presence_visibility, room_membership_visibility, created_ts, updated_ts
        )
        VALUES ($1, 'private', 'private', 'private', 'private', 'private', $2, $2)
        ON CONFLICT (user_id) DO UPDATE SET
            profile_visibility = 'private',
            avatar_visibility = 'private',
            displayname_visibility = 'private',
            presence_visibility = 'private',
            room_membership_visibility = 'private',
            updated_ts = $2
        "#,
    )
    .bind(user_id)
    .bind(now)
    .execute(state.services.database_pool().as_ref())
    .await
    .expect("privacy settings insert must succeed");
}

/// 默认配置关闭 ⇒ 即使已认证也返回 404 `M_UNRECOGNIZED`（等价于上游未注册 servlet）。
#[tokio::test]
async fn profile_query_is_404_when_disabled_by_default() {
    let Some(app) = super::setup_test_app().await else {
        return;
    };
    let (token, _) = register_user(&app, &format!("pq_off_{}", rand::random::<u32>())).await;

    let response = ServiceExt::<Request<Body>>::oneshot(
        app,
        query_request(Some(&token), &json!({ "users": ["@someone:example.org"] }).to_string()),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(response).await["errcode"], "M_UNRECOGNIZED");
}

#[tokio::test]
async fn profile_query_requires_authentication() {
    let (app, _state) = enabled_app().await;

    let response = ServiceExt::<Request<Body>>::oneshot(
        app,
        query_request(None, &json!({ "users": ["@someone:example.org"] }).to_string()),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// 本地可见用户按白名单返回；未知用户与远端用户一律省略（不发联邦请求）。
#[tokio::test]
async fn profile_query_returns_visible_local_profiles_and_omits_others() {
    let (app, _state) = enabled_app().await;
    let (alice_token, alice_id) = register_user(&app, &format!("pq_alice_{}", rand::random::<u32>())).await;
    let (bob_token, _bob_id) = register_user(&app, &format!("pq_bob_{}", rand::random::<u32>())).await;
    let local_domain = alice_id.split_once(':').expect("user id has a domain").1.to_string();

    put_displayname(&app, &alice_token, &alice_id, "Alice").await;
    put_avatar_url(&app, &alice_token, &alice_id, "mxc://localhost/alice").await;

    let ghost = format!("@pq_ghost_{}:{local_domain}", rand::random::<u32>());
    let remote = format!("@pq_remote_{}:remote.invalid", rand::random::<u32>());

    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        query_request(Some(&bob_token), &json!({ "users": [alice_id, ghost, remote] }).to_string()),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    let profiles = body["profiles"].as_object().expect("profiles object");
    assert_eq!(profiles.len(), 1, "只有本地存在且可见的用户才出现在结果中: {body}");
    assert_eq!(profiles[&alice_id], json!({ "displayname": "Alice", "avatar_url": "mxc://localhost/alice" }));
    assert!(profiles.get(&ghost).is_none());
    assert!(profiles.get(&remote).is_none());

    // fields 白名单：只返回请求的字段；未知字段名不产生输出。
    let response = ServiceExt::<Request<Body>>::oneshot(
        app,
        query_request(
            Some(&bob_token),
            &json!({ "users": [alice_id], "fields": ["displayname", "user_id"] }).to_string(),
        ),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body["profiles"][&alice_id], json!({ "displayname": "Alice" }));
}

/// 结构/取值错误 → `M_MISSING_PARAM` / `M_BAD_JSON`；非 JSON → `M_NOT_JSON`；
/// 超过 64 KiB → `413 M_TOO_LARGE`。
#[tokio::test]
async fn profile_query_rejects_invalid_bodies_and_oversized_payloads() {
    let (app, _state) = enabled_app().await;
    let (token, _) = register_user(&app, &format!("pq_bad_{}", rand::random::<u32>())).await;

    let missing = ServiceExt::<Request<Body>>::oneshot(app.clone(), query_request(Some(&token), "{}")).await.unwrap();
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(missing).await["errcode"], "M_MISSING_PARAM");

    let too_many_users: Vec<String> = (0..101).map(|index| format!("@pq{index}:example.org")).collect();
    for body in [
        json!({ "users": [] }),
        json!({ "users": [1] }),
        json!({ "users": ["not-a-user-id"] }),
        json!({ "users": ["@pq:example.org"], "fields": [] }),
        json!({ "users": ["@pq:example.org"], "fields": [1] }),
        json!({ "users": too_many_users }),
    ] {
        let response =
            ServiceExt::<Request<Body>>::oneshot(app.clone(), query_request(Some(&token), &body.to_string()))
                .await
                .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "body={body}");
        assert_eq!(body_json(response).await["errcode"], "M_BAD_JSON", "body={body}");
    }

    let not_json =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), query_request(Some(&token), "not json")).await.unwrap();
    assert_eq!(not_json.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(not_json).await["errcode"], "M_NOT_JSON");

    let oversized = json!({ "users": ["@pq:example.org"], "padding": "x".repeat(64 * 1024) }).to_string();
    let response =
        ServiceExt::<Request<Body>>::oneshot(app.clone(), query_request(Some(&token), &oversized)).await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body_json(response).await["errcode"], "M_TOO_LARGE");

    // 非 JSON Content-Type：与 Matrix 其他端点一致返回 M_NOT_JSON。
    let wrong_type = Request::builder()
        .method("POST")
        .uri(PROFILE_QUERY)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "text/plain")
        .body(Body::from(json!({ "users": ["@pq:example.org"] }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app, wrong_type).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(response).await["errcode"], "M_NOT_JSON");
}

/// 隐私不可见的用户在批查中被省略，但本人查询自己仍可见 —— 与单查端点同口径。
#[tokio::test]
async fn profile_query_omits_profiles_hidden_by_privacy_settings() {
    let (app, state) = enabled_app().await;
    let (alice_token, alice_id) = register_user(&app, &format!("pq_priv_alice_{}", rand::random::<u32>())).await;
    let (bob_token, _bob_id) = register_user(&app, &format!("pq_priv_bob_{}", rand::random::<u32>())).await;

    put_displayname(&app, &alice_token, &alice_id, "Alice Private").await;
    set_profile_visibility_private(&state, &alice_id).await;

    let response = ServiceExt::<Request<Body>>::oneshot(
        app.clone(),
        query_request(Some(&bob_token), &json!({ "users": [alice_id] }).to_string()),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await, json!({ "profiles": {} }), "私密资料不得出现在他人批查结果中");

    let own = ServiceExt::<Request<Body>>::oneshot(
        app,
        query_request(Some(&alice_token), &json!({ "users": [alice_id] }).to_string()),
    )
    .await
    .unwrap();
    assert_eq!(own.status(), StatusCode::OK);
    assert_eq!(body_json(own).await["profiles"][&alice_id]["displayname"], "Alice Private");
}

/// MSC4536 明确 guest 可调用：只要求 token，不要求非 guest。
#[tokio::test]
async fn profile_query_allows_guest_tokens() {
    let (app, _state) = enabled_app().await;
    let guest_token = register_guest(&app).await;

    let response = ServiceExt::<Request<Body>>::oneshot(
        app,
        query_request(Some(&guest_token), &json!({ "users": ["@pq_absent:example.org"] }).to_string()),
    )
    .await
    .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await, json!({ "profiles": {} }));
}
