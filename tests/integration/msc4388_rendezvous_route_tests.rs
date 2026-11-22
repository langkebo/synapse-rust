//! MSC4388 rendezvous route tests — real router, real request layer.
//!
//! Pins the externally observable protocol: `create_available` discovery, the
//! `sequence_token` CAS, transaction-id replay, the 4 KiB payload cap, the
//! `off` / `authenticated` policies and browser-navigation rejection.

use super::*;
use axum::body::Body;
use hyper::{Request, StatusCode};
use serde_json::{json, Value};
use synapse_common::config::Msc4388Mode;
use tower::ServiceExt;

const RENDEZVOUS: &str = "/_matrix/client/unstable/io.element.msc4388/rendezvous";

async fn open_mode_app() -> axum::Router {
    let (app, _state) = setup_fresh_test_app_with_config(|container| {
        config_mut(container).experimental.msc4388_mode = Msc4388Mode::Open;
    })
    .await
    .expect("the open-mode rendezvous fixture must build");
    app
}

async fn request(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("Content-Type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };

    let response = app.clone().oneshot(with_local_connect_info(builder.body(body).unwrap())).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let json = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
    (status, json)
}

#[tokio::test]
async fn msc4388_endpoints_are_not_served_by_default() {
    let Some(app) = setup_fresh_test_app().await else { return };

    for (method, uri) in [
        ("GET", RENDEZVOUS.to_string()),
        ("POST", RENDEZVOUS.to_string()),
        ("GET", format!("{RENDEZVOUS}/anything")),
        ("DELETE", format!("{RENDEZVOUS}/anything")),
    ] {
        let (status, body) = request(&app, method, &uri, None, None, &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri} must be unrecognised when msc4388_mode is off");
        assert_eq!(body["errcode"], "M_UNRECOGNIZED", "{method} {uri}");
    }
}

#[tokio::test]
async fn msc4388_open_mode_completes_a_handshake() {
    let app = open_mode_app().await;

    let (status, body) = request(&app, "GET", RENDEZVOUS, None, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["create_available"], true);

    let (status, created) = request(&app, "POST", RENDEZVOUS, None, Some(json!({"data": "offer"})), &[]).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().expect("id").to_string();
    let first_token = created["sequence_token"].as_str().expect("sequence_token").to_string();
    assert!(created["expires_in_ms"].as_i64().unwrap_or_default() > 0);

    let session_uri = format!("{RENDEZVOUS}/{id}");
    let (status, snapshot) = request(&app, "GET", &session_uri, None, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snapshot["data"], "offer");
    assert_eq!(snapshot["sequence_token"], first_token);

    // The reading device answers, advancing the sequence token.
    let (status, updated) = request(
        &app,
        "PUT",
        &format!("{session_uri}/txn-answer"),
        None,
        Some(json!({"sequence_token": first_token, "data": "answer"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let second_token = updated["sequence_token"].as_str().expect("new token").to_string();
    assert_ne!(second_token, first_token, "a successful write must advance the token");

    let (status, snapshot) = request(&app, "GET", &session_uri, None, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snapshot["data"], "answer");
    assert_eq!(snapshot["sequence_token"], second_token);

    // A stale token loses the CAS.
    let (status, conflict) = request(
        &app,
        "PUT",
        &format!("{session_uri}/txn-stale"),
        None,
        Some(json!({"sequence_token": first_token, "data": "lost"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["errcode"], "IO_ELEMENT_MSC4388_CONCURRENT_WRITE");

    // Replaying a seen transaction id returns the recorded token, even with a
    // stale sequence token and a different payload.
    let (status, replay) = request(
        &app,
        "PUT",
        &format!("{session_uri}/txn-answer"),
        None,
        Some(json!({"sequence_token": first_token, "data": "poison"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["sequence_token"], second_token.as_str());
    let (_, snapshot) = request(&app, "GET", &session_uri, None, None, &[]).await;
    assert_eq!(snapshot["data"], "answer", "a replayed transaction must not rewrite the payload");

    let (status, body) = request(&app, "DELETE", &session_uri, None, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({}));
    assert_eq!(request(&app, "GET", &session_uri, None, None, &[]).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn msc4388_authenticated_mode_gates_creation_behind_a_token() {
    let (app, _state) = setup_fresh_test_app_with_config(|container| {
        config_mut(container).experimental.msc4388_mode = Msc4388Mode::Authenticated;
    })
    .await
    .expect("the authenticated-mode rendezvous fixture must build");

    let (status, body) = request(&app, "GET", RENDEZVOUS, None, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["create_available"], false);

    let (status, body) = request(&app, "POST", RENDEZVOUS, None, Some(json!({"data": "offer"})), &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["errcode"], "M_FORBIDDEN");

    let token = create_test_user(&app).await;
    let (status, body) = request(&app, "POST", RENDEZVOUS, Some(&token), Some(json!({"data": "offer"})), &[]).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = request(&app, "GET", RENDEZVOUS, Some(&token), None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["create_available"], true);
}

#[tokio::test]
async fn msc4388_rejects_top_level_browser_navigation() {
    let app = open_mode_app().await;
    let (_, created) = request(&app, "POST", RENDEZVOUS, None, Some(json!({"data": "offer"})), &[]).await;
    let id = created["id"].as_str().expect("id");

    let (status, body) =
        request(&app, "GET", &format!("{RENDEZVOUS}/{id}"), None, None, &[("Sec-Fetch-Mode", "navigate")]).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a navigation would leak the session id via Referer");
    assert_eq!(body["errcode"], "M_FORBIDDEN");
}

#[tokio::test]
async fn msc4388_enforces_the_payload_cap() {
    let app = open_mode_app().await;

    let oversized = "x".repeat(4097);
    let (status, body) = request(&app, "POST", RENDEZVOUS, None, Some(json!({"data": oversized})), &[]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["errcode"], "M_TOO_LARGE");

    let (_, created) = request(&app, "POST", RENDEZVOUS, None, Some(json!({"data": "offer"})), &[]).await;
    let id = created["id"].as_str().expect("id");
    let token = created["sequence_token"].as_str().expect("token");
    let (status, body) = request(
        &app,
        "PUT",
        &format!("{RENDEZVOUS}/{id}/txn-big"),
        None,
        Some(json!({"sequence_token": token, "data": "x".repeat(4097)})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["errcode"], "M_TOO_LARGE");
}

#[tokio::test]
async fn msc4388_unknown_sessions_are_not_found() {
    let app = open_mode_app().await;
    let unknown = format!("{RENDEZVOUS}/00000000-0000-4000-8000-000000000000");

    for method in ["GET", "DELETE"] {
        let (status, body) = request(&app, method, &unknown, None, None, &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} on an unknown session");
        assert_eq!(body["errcode"], "M_NOT_FOUND", "{method} on an unknown session");
    }

    let (status, _) =
        request(&app, "PUT", &format!("{unknown}/txn-1"), None, Some(json!({"sequence_token": "0", "data": "x"})), &[])
            .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
