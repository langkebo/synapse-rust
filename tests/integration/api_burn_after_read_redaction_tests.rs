//! Burn-after-read is a per-reader time registry, not a room-wide deleter.
//!
//! A room event has exactly one copy shared by every member, so redacting it
//! when *one* member's timer expires would delete the message for everyone
//! (the "one reader deletes for all" escalation). The server therefore only
//! records the burn (pending row + audit log) and never touches the event;
//! each reader's client performs the local deletion. Physical deletion stays
//! with the retention service, which is a room-wide policy.
//!
//! These tests run against the real (isolated, migrated) schema and the real
//! `BurnAfterReadStorage` implementation.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use sqlx::Row;
use std::sync::Arc;
use synapse_services::burn_after_read_service::BurnAfterReadService;
use synapse_storage::burn_after_read::{BurnAfterReadStorage, BurnAfterReadStoreApi};
use tower::ServiceExt;

/// Register a client user, returning `(access_token, user_id)`.
async fn burn_register_user(app: &axum::Router, prefix: &str) -> (String, String) {
    let username = format!("{prefix}_{}", rand::random::<u32>());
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
    assert_eq!(response.status(), StatusCode::OK, "registration must succeed");
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    (
        json["access_token"].as_str().expect("access_token").to_string(),
        json["user_id"].as_str().expect("user_id").to_string(),
    )
}

/// Create a room owned by `token` and return its id.
async fn burn_create_room(app: &axum::Router, token: &str, name: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "name": name, "preset": "private_chat" }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "createRoom must succeed");
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["room_id"].as_str().expect("room_id").to_string()
}

/// Send a plain message and return its event id.
async fn burn_send_message(app: &axum::Router, token: &str, room_id: &str) -> String {
    let txn = format!("txn_{}", rand::random::<u32>());
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "msgtype": "m.text", "body": "burn me" }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "send must succeed");
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["event_id"].as_str().expect("event_id").to_string()
}

/// Build a real `BurnAfterReadService` over the isolated test pool.
fn burn_service(pool: &Arc<sqlx::PgPool>) -> BurnAfterReadService {
    let storage: Arc<dyn BurnAfterReadStoreApi> = Arc::new(BurnAfterReadStorage::new(pool));
    BurnAfterReadService::new(storage)
}

/// `(is_redacted, redacted_by)` for one event.
async fn burn_redaction_state(pool: &sqlx::PgPool, event_id: &str) -> (bool, Option<String>) {
    let row = sqlx::query("SELECT is_redacted, redacted_by FROM events WHERE event_id = $1")
        .bind(event_id)
        .fetch_one(pool)
        .await
        .expect("the event must exist");
    (row.get::<bool, _>("is_redacted"), row.get::<Option<String>, _>("redacted_by"))
}

/// Number of audit rows recorded for one `(user, event)` pair.
async fn burn_log_count(pool: &sqlx::PgPool, user_id: &str, event_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM burn_after_read_log WHERE user_id = $1 AND event_id = $2")
        .bind(user_id)
        .bind(event_id)
        .fetch_one(pool)
        .await
        .expect("counting the burn log must succeed")
}

/// The sweep must mark the row processed and write the audit entry, but leave
/// the shared room event untouched.
#[tokio::test]
async fn burn_expired_sweep_logs_and_marks_without_redacting_the_event() {
    let Some((app, pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let (token, user_id) = burn_register_user(&app, "burnsweep").await;
    let room_id = burn_create_room(&app, &token, "burn sweep").await;
    let event_id = burn_send_message(&app, &token, &room_id).await;

    let service = burn_service(&pool);
    // Negative delay ⇒ `delete_ts` is already in the past, so the row is expired
    // on the first sweep.
    service.schedule_burn(&user_id, &room_id, &event_id, -60_000).await.expect("schedule_burn must succeed");

    let expired = service.process_expired_burns().await.expect("the sweep must not fail");
    assert_eq!(expired.len(), 1, "the expired burn must be reported to the caller");
    assert_eq!(expired[0].user_id, user_id);
    assert_eq!(expired[0].event_id, event_id);

    let (is_redacted, redacted_by) = burn_redaction_state(&pool, &event_id).await;
    assert!(!is_redacted, "one reader's burn must not redact the event for the whole room");
    assert_eq!(redacted_by, None, "nothing may point at a redaction event");

    assert_eq!(burn_log_count(&pool, &user_id, &event_id).await, 1, "the burn must be audited");
}

/// The single-message path has the same contract: audit only, no redaction.
#[tokio::test]
async fn burn_delete_burned_message_logs_without_redacting_the_event() {
    let Some((app, pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let (token, user_id) = burn_register_user(&app, "burnsingle").await;
    let room_id = burn_create_room(&app, &token, "burn single").await;
    let event_id = burn_send_message(&app, &token, &room_id).await;

    let service = burn_service(&pool);
    service
        .delete_burned_message(&user_id, &room_id, &event_id)
        .await
        .expect("delete_burned_message only writes the audit row, so it must succeed");

    let (is_redacted, redacted_by) = burn_redaction_state(&pool, &event_id).await;
    assert!(!is_redacted, "a per-user burn must not redact the shared room event");
    assert_eq!(redacted_by, None, "nothing may point at a redaction event");

    assert_eq!(burn_log_count(&pool, &user_id, &event_id).await, 1, "the burn must be audited");
}

// ---------------------------------------------------------------------------
// B2: 四入口（enable / send / track / mark）必须对不满足阅后即焚准入的房间返回 403。
//
// 准入的五条件是「1:1 私聊 + 恰好两名 joined 成员 + 私密标记 + 互为好友 + 已加密」。
// 生产接线只在 `friends` feature 下注入准入端口，故这些用例一并门控在 `friends`。
// ---------------------------------------------------------------------------

/// 发送任意方法与请求体，返回 `(status, json body)`。
#[cfg(feature = "friends")]
async fn burn_call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder().method(method).uri(uri).header("Authorization", format!("Bearer {token}"));
    let request = match body {
        Some(payload) => {
            builder.header("Content-Type", "application/json").body(Body::from(payload.to_string())).unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// 建立一对互为好友的私密加密 DM，并让双方都处于 joined。
///
/// 返回 `(room_id, requester_token, requester_id, accepter_token, accepter_id)`。
#[cfg(feature = "friends")]
async fn burn_private_friends_room(app: &axum::Router) -> (String, String, String, String, String) {
    let (requester_token, requester_id) = burn_register_user(app, "burnreq").await;
    let (accepter_token, accepter_id) = burn_register_user(app, "burnacc").await;

    let (status, _) = burn_call(
        app,
        "POST",
        "/_matrix/vendor/v1/friends/request",
        &requester_token,
        Some(json!({ "user_id": accepter_id.clone() })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "friend request must succeed");

    let (status, body) = burn_call(
        app,
        "POST",
        &format!("/_matrix/vendor/v1/friends/request/{requester_id}/accept"),
        &accepter_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "accepting the friend request must succeed");
    let room_id = body["room_id"].as_str().expect("accept must return room_id").to_string();

    // 私密标记由房主（accepter，创建者）写入，普通成员没有 state 写权限。
    let (status, _) = burn_call(
        app,
        "PUT",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/private"),
        &accepter_token,
        Some(json!({ "is_private": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "marking the DM private must succeed");

    // 被邀请方（requester）原本只是 invite，必须 join 后才算第二名成员。
    let (status, _) =
        burn_call(app, "POST", &format!("/_matrix/client/v3/rooms/{room_id}/join"), &requester_token, None).await;
    assert_eq!(status, StatusCode::OK, "the invited friend must be able to join");

    (room_id, requester_token, requester_id, accepter_token, accepter_id)
}

/// 五条件全部满足时，开启阅后即焚必须成功。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_enable_accepts_private_encrypted_mutual_friend_dm() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let (room_id, requester_token, _, _, _) = burn_private_friends_room(&app).await;

    let (status, body) = burn_call(
        &app,
        "PUT",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn"),
        &requester_token,
        Some(json!({ "enabled": true, "burn_after_ms": 60_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "an eligible DM must accept burn enable: {body}");
    assert_eq!(body["enabled"], json!(true));
}

/// 普通房间（非 1:1 私聊）不得开启阅后即焚。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_enable_rejects_room_that_is_not_a_direct_chat() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let (token, _user_id) = burn_register_user(&app, "burnplain").await;
    let room_id = burn_create_room(&app, &token, "plain").await;

    let (status, body) = burn_call(
        &app,
        "PUT",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn"),
        &token,
        Some(json!({ "enabled": true, "burn_after_ms": 60_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "non-DM rooms must be rejected: {body}");
    assert_eq!(body["error"], json!("burn_after_read_requires_direct_room"));
}

/// 在正文里带 `m.burn_after_read` 发送消息时，不满足准入的房间必须 403。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_send_with_burn_flag_rejects_ineligible_room() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let (token, _user_id) = burn_register_user(&app, "burnsendgate").await;
    let room_id = burn_create_room(&app, &token, "send gate").await;
    let txn = format!("txn_{}", rand::random::<u32>());

    let (status, body) = burn_call(
        &app,
        "PUT",
        &format!("/_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn}"),
        &token,
        Some(json!({
            "msgtype": "m.text",
            "body": "burn me",
            "m.burn_after_read": { "ttl_ms": 60_000 }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "burn-tagged send in a non-DM must be rejected: {body}");
    assert_eq!(body["error"], json!("burn_after_read_requires_direct_room"));
}

/// 在不满足准入的房间登记 E2EE 燃烧事件必须 403。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_track_rejects_ineligible_room() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let (token, _user_id) = burn_register_user(&app, "burntrack").await;
    let room_id = burn_create_room(&app, &token, "track gate").await;
    let event_id = burn_send_message(&app, &token, &room_id).await;

    let (status, body) = burn_call(
        &app,
        "POST",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn/track"),
        &token,
        Some(json!({ "event_id": event_id, "ttl_ms": 60_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "track in a non-DM must be rejected: {body}");
    assert_eq!(body["error"], json!("burn_after_read_requires_direct_room"));
}

/// 房间在开启后加入第三名成员，就不再满足「恰好两名成员」，标记必须 403。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_mark_rejects_after_a_third_member_joins() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let (room_id, requester_token, _requester_id, accepter_token, _accepter_id) = burn_private_friends_room(&app).await;

    // 开启时三人尚未加入，准入通过。
    let (status, body) = burn_call(
        &app,
        "PUT",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn"),
        &requester_token,
        Some(json!({ "enabled": true, "burn_after_ms": 60_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enabling before the third join must succeed: {body}");

    let (third_token, third_id) = burn_register_user(&app, "burnthird").await;
    let (status, _) = burn_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{room_id}/invite"),
        &accepter_token,
        Some(json!({ "user_id": third_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the owner must be able to invite a third member");

    let (status, _) =
        burn_call(&app, "POST", &format!("/_matrix/client/v3/rooms/{room_id}/join"), &third_token, None).await;
    assert_eq!(status, StatusCode::OK, "the third member must be able to join");

    let event_id = burn_send_message(&app, &requester_token, &room_id).await;

    let (status, body) =
        burn_call(&app, "POST", &format!("/_matrix/vendor/v1/rooms/{room_id}/burn/{event_id}"), &accepter_token, None)
            .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a three-member room must reject marking: {body}");
    assert_eq!(body["error"], json!("burn_after_read_requires_two_members"));
}

/// 加密消息没有明文 TTL：读者发 `m.read` 回执时，调度必须使用发送方
/// `track` 登记的消息级 TTL，而不是房间级设置。
#[cfg(feature = "friends")]
#[tokio::test]
async fn receipt_uses_registry_ttl_for_encrypted_event() {
    let Some((app, pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let (room_id, requester_token, _requester_id, accepter_token, accepter_id) = burn_private_friends_room(&app).await;

    // 普通消息（服务端看不到焚毁标记），由发送方单独登记 30 秒 TTL。
    let event_id = burn_send_message(&app, &requester_token, &room_id).await;
    let (status, body) = burn_call(
        &app,
        "POST",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn/track"),
        &requester_token,
        Some(json!({ "event_id": event_id, "ttl_ms": 30_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "track must succeed: {body}");
    assert_eq!(body["tracked"], json!(true));

    // 读者收到消息后发已读回执，服务端据此为该读者调度焚毁。
    let before = synapse_common::current_timestamp_millis();
    let (status, _) = burn_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{room_id}/receipt/m.read/{event_id}"),
        &accepter_token,
        None,
    )
    .await;
    let after = synapse_common::current_timestamp_millis();
    assert_eq!(status, StatusCode::OK, "the reader must be able to send a read receipt");

    let delete_ts: i64 =
        sqlx::query_scalar("SELECT delete_ts FROM burn_after_read_pending WHERE user_id = $1 AND event_id = $2")
            .bind(&accepter_id)
            .bind(&event_id)
            .fetch_one(&*pool)
            .await
            .expect("the read receipt must create a pending burn row");

    assert!(
        delete_ts >= before + 29_000 && delete_ts <= after + 31_000,
        "the registry TTL (30s) must drive the deadline: delete_ts={delete_ts}, before={before}, after={after}"
    );
}
