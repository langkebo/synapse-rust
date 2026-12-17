//! Burn-after-read is a per-reader time registry, not a room-wide deleter.
//!
//! Burn-after-read is only admitted for private, encrypted 1:1 rooms between
//! two mutual friends, where the author and the reader are the only parties
//! that can see the message. There, expiry triggers a real redaction performed
//! **as the original author** — never as a system or admin user.
//!
//! The redaction loop is off by default (`BurnRolloutConfig::default()`), so
//! the tests below split into two contracts:
//! * default-off: the sweep only records the burn (pending row + audit log)
//!   and leaves the shared event intact;
//! * explicitly enabled: the expired event is redacted with `redacted_by`
//!   pointing at its author, and `dry_run` leaves it intact.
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
use synapse_services::burn_after_read_service::{
    BurnAfterReadService, BurnEligibilitySource, BurnRolloutConfig, BurnRoomFacts, RoomEventReader, RoomRedactor,
};
use synapse_storage::burn_after_read::{BurnAfterReadStorage, BurnAfterReadStoreApi};
use tower::ServiceExt;

/// Register a client user, returning `(access_token, user_id)`.
pub(super) async fn burn_register_user(app: &axum::Router, prefix: &str) -> (String, String) {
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
pub(super) async fn burn_send_message(app: &axum::Router, token: &str, room_id: &str) -> String {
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

/// 测试用准入端口：始终返回「合格」事实。
///
/// B11 之后 `ensure_burn_eligible` 在端口缺失时 fail-closed，因此直接调用
/// `schedule_burn` / `delete_burned_message` 的用例必须显式注入准入来源。
/// 准入拒绝路径由本文件后半段的 HTTP 用例（生产装配）覆盖。
struct AllowAllEligibility {
    /// 房间里的「另一方」。`None` 表示 sweep 的读者就是作者，此时让 `peer`
    /// 跟随调用者；读者与作者不同时（读回执路径），必须显式给出作者，
    /// 否则 `burn_redaction_still_allowed` 无法把 `peer` 与作者对上。
    peer: Option<String>,
}

impl AllowAllEligibility {
    fn caller_is_peer() -> Self {
        Self { peer: None }
    }

    fn peer_is(peer: &str) -> Self {
        Self { peer: Some(peer.to_string()) }
    }
}

#[async_trait::async_trait]
impl BurnEligibilitySource for AllowAllEligibility {
    async fn gather(&self, _room_id: &str, user_id: &str) -> synapse_common::ApiResult<BurnRoomFacts> {
        Ok(BurnRoomFacts {
            is_direct: true,
            joined_member_count: 2,
            is_private: true,
            peer: Some(self.peer.clone().unwrap_or_else(|| user_id.to_string())),
            is_mutual_friend: true,
            is_encrypted: true,
        })
    }

    async fn is_joined(&self, _room_id: &str, _user_id: &str) -> synapse_common::ApiResult<bool> {
        Ok(true)
    }
}

/// Build a real `BurnAfterReadService` over the isolated test pool.
pub(super) fn burn_service(pool: &Arc<sqlx::PgPool>) -> BurnAfterReadService {
    let storage: Arc<dyn BurnAfterReadStoreApi> = Arc::new(BurnAfterReadStorage::new(pool));
    BurnAfterReadService::new(storage).with_eligibility(Arc::new(AllowAllEligibility::caller_is_peer()))
}

/// `(is_redacted, redacted_by)` for one event.
pub(super) async fn burn_redaction_state(pool: &sqlx::PgPool, event_id: &str) -> (bool, Option<String>) {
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

/// Default-off redaction: the sweep marks the row processed and writes the
/// audit entry, but leaves the shared room event untouched.
#[tokio::test]
async fn burn_expired_sweep_logs_and_marks_when_redaction_disabled() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (token, user_id) = burn_register_user(&app, "burnsweep").await;
    let room_id = burn_create_room(&app, &token, "burn sweep").await;
    let event_id = burn_send_message(&app, &token, &room_id).await;

    let service = burn_service(&pool);
    // Negative delay ⇒ `delete_ts` is already in the past, so the row is expired
    // on the first sweep.
    service.schedule_burn(&user_id, &room_id, &event_id, -60_000).await.expect("schedule_burn must succeed");
    // `schedule_burn` 不写登记表；没有 registry 行时 sweep 需要通过 event_reader
    // 回退解析作者，而 `burn_service` 未接 reader。这里补登记行，与生产
    // `track` 路径保持一致，让 sweep 能确定作者并写审计日志。
    BurnAfterReadStorage::new(&pool)
        .register_burn_event(&event_id, &room_id, &user_id, 60_000)
        .await
        .expect("register_burn_event must succeed");

    let expired = service.process_expired_burns().await.expect("the sweep must not fail");
    assert_eq!(expired.len(), 1, "the expired burn must be reported to the caller");
    assert_eq!(expired[0].user_id, user_id);
    assert_eq!(expired[0].event_id, event_id);

    let (is_redacted, redacted_by) = burn_redaction_state(&pool, &event_id).await;
    assert!(!is_redacted, "redaction is off by default, so the event must stay intact");
    assert_eq!(redacted_by, None, "nothing may point at a redaction event");

    assert_eq!(burn_log_count(&pool, &user_id, &event_id).await, 1, "the burn must be audited");
}

/// The single-message path only writes the audit row; it never schedules or
/// performs a redaction.
#[tokio::test]
async fn burn_delete_burned_message_audits_without_redacting() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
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
// 准入的五条件是「恰好两名 joined 成员 + 唯一 peer + 私密标记 + 互为好友 + 已加密」。
// 方案 A：`is_direct` 不再参与判定，私密 1:1 房间无需 `m.direct` 标记
// （见 `burn_enable_accepts_private_room_without_direct_flag`）。
// 生产接线只在 `friends` feature 下注入准入端口，故这些用例一并门控在 `friends`。
// ---------------------------------------------------------------------------

/// 发送任意方法与请求体，返回 `(status, json body)`。
#[cfg(feature = "friends")]
pub(super) async fn burn_call(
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
pub(super) async fn burn_private_friends_room(app: &axum::Router) -> (String, String, String, String, String) {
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
    let (app, _pool, _cache) = super::setup_fresh_test_app_with_pool().await;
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

/// 方案 A：私密 1:1 加密好友房即使没有 `m.direct` 标记，也必须允许开启阅后即焚。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_enable_accepts_private_room_without_direct_flag() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    // 先用好友流程建立互为好友关系（同时产出带 m.direct 的 DM，本用例另建房间）。
    let (_dm_room, requester_token, _requester_id, accepter_token, accepter_id) = burn_private_friends_room(&app).await;

    let room_id = burn_create_room(&app, &requester_token, "private non-direct").await;
    let (status, _) = burn_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{room_id}/invite"),
        &requester_token,
        Some(json!({ "user_id": accepter_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "inviting the friend must succeed");

    let (status, _) =
        burn_call(&app, "POST", &format!("/_matrix/client/v3/rooms/{room_id}/join"), &accepter_token, None).await;
    assert_eq!(status, StatusCode::OK, "the friend must be able to join");

    let (status, _) = burn_call(
        &app,
        "PUT",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/private"),
        &requester_token,
        Some(json!({ "is_private": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "marking the room private must succeed");

    let (status, _) = burn_call(
        &app,
        "PUT",
        &format!("/_matrix/client/v3/rooms/{room_id}/state/m.room.encryption"),
        &requester_token,
        Some(json!({ "algorithm": "m.megolm.v1.aes-sha2" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enabling encryption must succeed");

    let summary_is_direct: bool = sqlx::query_scalar("SELECT is_direct FROM room_summaries WHERE room_id = $1")
        .bind(&room_id)
        .fetch_one(&*pool)
        .await
        .expect("room summary must exist");
    assert!(!summary_is_direct, "premise: this room must not carry the m.direct flag");

    let (status, body) = burn_call(
        &app,
        "PUT",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn"),
        &requester_token,
        Some(json!({ "enabled": true, "burn_after_ms": 60_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a private 1:1 room without m.direct must accept burn enable: {body}");
    assert_eq!(body["enabled"], json!(true));
}

/// 单人普通房间（不满足「恰好两名成员」）不得开启阅后即焚。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_enable_rejects_single_member_room() {
    let (app, _pool, _cache) = super::setup_fresh_test_app_with_pool().await;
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
    assert_eq!(status, StatusCode::FORBIDDEN, "single-member rooms must be rejected: {body}");
    assert_eq!(body["error"], json!("burn_after_read_requires_two_members"));
}

/// 两人但未标记私密的房间不得开启阅后即焚（按新判定顺序返回私密房错误码）。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_enable_rejects_two_member_room_that_is_not_private() {
    let (app, _pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (owner_token, _owner_id) = burn_register_user(&app, "burnnopriv").await;
    let (member_token, member_id) = burn_register_user(&app, "burnnoprivb").await;
    let room_id = burn_create_room(&app, &owner_token, "not private").await;

    let (status, _) = burn_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{room_id}/invite"),
        &owner_token,
        Some(json!({ "user_id": member_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "inviting the second member must succeed");
    let (status, _) =
        burn_call(&app, "POST", &format!("/_matrix/client/v3/rooms/{room_id}/join"), &member_token, None).await;
    assert_eq!(status, StatusCode::OK, "the second member must be able to join");

    let (status, body) = burn_call(
        &app,
        "PUT",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn"),
        &owner_token,
        Some(json!({ "enabled": true, "burn_after_ms": 60_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "non-private rooms must be rejected: {body}");
    assert_eq!(body["error"], json!("burn_after_read_requires_private_room"));
}

/// 在正文里带 `m.burn_after_read` 发送消息时，不满足准入的房间必须 403。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_send_with_burn_flag_rejects_ineligible_room() {
    let (app, _pool, _cache) = super::setup_fresh_test_app_with_pool().await;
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
    assert_eq!(status, StatusCode::FORBIDDEN, "burn-tagged send in a single-member room must be rejected: {body}");
    assert_eq!(body["error"], json!("burn_after_read_requires_two_members"));
}

/// 在不满足准入的房间登记 E2EE 燃烧事件必须 403。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_track_rejects_ineligible_room() {
    let (app, _pool, _cache) = super::setup_fresh_test_app_with_pool().await;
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
    assert_eq!(status, StatusCode::FORBIDDEN, "track in a single-member room must be rejected: {body}");
    assert_eq!(body["error"], json!("burn_after_read_requires_two_members"));
}

/// 房间在开启后加入第三名成员，就不再满足「恰好两名成员」，标记必须 403。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_mark_rejects_after_a_third_member_joins() {
    let (app, _pool, _cache) = super::setup_fresh_test_app_with_pool().await;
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
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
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

/// B4：`m.read.private` 回执与 `m.read` 一样代表「读到该消息」，必须触发焚毁计时。
#[cfg(feature = "friends")]
#[tokio::test]
async fn private_receipt_also_schedules_burn() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (room_id, sender_token, _sender_id, reader_token, reader_id) = burn_private_friends_room(&app).await;

    let event_id = burn_send_message(&app, &sender_token, &room_id).await;
    let (status, body) = burn_call(
        &app,
        "POST",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn/track"),
        &sender_token,
        Some(json!({ "event_id": event_id, "ttl_ms": 30_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "track must succeed: {body}");

    let (status, _) = burn_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{room_id}/receipt/m.read.private/{event_id}"),
        &reader_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "private read receipts must be accepted");

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM burn_after_read_pending WHERE user_id = $1 AND event_id = $2")
            .bind(&reader_id)
            .bind(&event_id)
            .fetch_one(&*pool)
            .await
            .expect("counting pending burn rows must succeed");
    assert_eq!(count, 1, "m.read.private must start the burn countdown");
}

/// B4：`/read_markers` 上报的 `m.read.private` 也必须触发焚毁计时。
#[cfg(feature = "friends")]
#[tokio::test]
async fn read_markers_private_marker_schedules_burn() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (room_id, sender_token, _sender_id, reader_token, reader_id) = burn_private_friends_room(&app).await;

    let event_id = burn_send_message(&app, &sender_token, &room_id).await;
    let (status, body) = burn_call(
        &app,
        "POST",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn/track"),
        &sender_token,
        Some(json!({ "event_id": event_id, "ttl_ms": 30_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "track must succeed: {body}");

    let (status, body) = burn_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{room_id}/read_markers"),
        &reader_token,
        Some(json!({ "m.read.private": event_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "read_markers must succeed: {body}");

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM burn_after_read_pending WHERE user_id = $1 AND event_id = $2")
            .bind(&reader_id)
            .bind(&event_id)
            .fetch_one(&*pool)
            .await
            .expect("counting pending burn rows must succeed");
    assert_eq!(count, 1, "m.read.private in /read_markers must start the burn countdown");
}

/// 生产形态服务：真实 `RoomService` 适配器 + 显式 redaction 配置。
///
/// `author` 是房间里的另一方（消息原作者）：sweep 以读者为主体回收准入时，
/// 替身需要用它与 `peer` 对齐。
#[cfg(feature = "friends")]
pub(super) fn burn_redacting_service(
    ctx: &super::TestContext,
    config: BurnRolloutConfig,
    author: &str,
) -> BurnAfterReadService {
    let storage: Arc<dyn BurnAfterReadStoreApi> = Arc::new(BurnAfterReadStorage::new(&ctx.pool));
    let room_service = ctx.state.services.rooms.room_service.clone();
    BurnAfterReadService::new(storage)
        .with_eligibility(Arc::new(AllowAllEligibility::peer_is(author)))
        .with_event_reader(Arc::new(RoomEventReader::new(room_service.clone())))
        .with_redactor(Arc::new(RoomRedactor::new(room_service)))
        .with_rollout_config(config)
}

/// 发送方登记消息级 TTL，读者发已读回执触发调度，等待到期后 sweep。
#[cfg(feature = "friends")]
async fn burn_schedule_expired_event(
    app: &axum::Router,
    room_id: &str,
    event_id: &str,
    sender_token: &str,
    reader_token: &str,
) {
    let (status, body) = burn_call(
        app,
        "POST",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn/track"),
        sender_token,
        Some(json!({ "event_id": event_id, "ttl_ms": 1_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "track must succeed: {body}");

    let (status, _) = burn_call(
        app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{room_id}/receipt/m.read/{event_id}"),
        reader_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the reader must be able to send a read receipt");
}

/// 直接把 pending 行的到期时间改到过去：回执处理是同步落库的，无需 sleep 等待。
#[cfg(feature = "friends")]
pub(super) async fn burn_force_expire(pool: &sqlx::PgPool, event_id: &str) {
    let affected = sqlx::query("UPDATE burn_after_read_pending SET delete_ts = $1 WHERE event_id = $2")
        .bind(synapse_common::current_timestamp_millis() - 1)
        .bind(event_id)
        .execute(pool)
        .await
        .expect("forcing the pending row to expire must succeed")
        .rows_affected();
    assert_eq!(affected, 1, "the read receipt must have scheduled exactly one pending row");
}

/// redaction 开启时，到期事件必须以原作者身份真正撤回。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_expired_sweep_redacts_event_as_original_author() {
    let ctx = super::TestContext::new().await;
    let app = ctx.app.clone();
    let (room_id, sender_token, sender_id, reader_token, _reader_id) = burn_private_friends_room(&app).await;
    let event_id = burn_send_message(&app, &sender_token, &room_id).await;
    burn_schedule_expired_event(&app, &room_id, &event_id, &sender_token, &reader_token).await;
    burn_force_expire(&ctx.pool, &event_id).await;

    let service = burn_redacting_service(
        &ctx,
        BurnRolloutConfig { enabled: true, dry_run: false, media_grace_ms: 86_400_000, ..Default::default() },
        &sender_id,
    );

    // 后台 5s 调度器与本次手工 sweep 共用同一库；行可能已被后台抢先处理，
    // 因此这里不锁定「本轮必须处理 1 行」，改为断言最终状态，避免并发 flake。
    let expired = service.process_expired_burns().await.expect("the sweep must succeed");
    assert!(expired.len() <= 1, "the reader's pending row can only be swept once");

    let redacted = service.process_burn_redactions().await.expect("the redaction pass must succeed");
    assert!(redacted.len() <= 1, "the expired event must be redacted at most once");

    let (is_redacted, redacted_by) = burn_redaction_state(&ctx.pool, &event_id).await;
    assert!(is_redacted, "an expired burn in an eligible DM must be redacted");

    // `redacted_by` 存的是 redaction 事件的 event_id；该事件的 sender 才是撤回者。
    let redaction_event_id = redacted_by.expect("a redacted event must reference its redaction event");
    let redaction_sender: Option<String> = sqlx::query_scalar("SELECT sender FROM events WHERE event_id = $1")
        .bind(&redaction_event_id)
        .fetch_optional(&*ctx.pool)
        .await
        .expect("reading the redaction event must succeed");
    assert_eq!(
        redaction_sender.as_deref(),
        Some(sender_id.as_str()),
        "the redaction must be authored by the original sender, never by the reader or a system user"
    );

    let registry_state: Option<String> = sqlx::query_scalar("SELECT state FROM burn_events WHERE event_id = $1")
        .bind(&event_id)
        .fetch_optional(&*ctx.pool)
        .await
        .expect("reading the burn registry must succeed");
    assert_eq!(registry_state.as_deref(), Some("redacted"), "the registry must reflect the physical redaction");

    // plan 要求 job 生命周期是 pending/queued → done：真撤回成功后必须收敛，否则
    // 下一轮 sweep 会重复认领，指标 `burn_redaction_total{result="success"}` 也会虚高。
    let job_state: Option<String> = sqlx::query_scalar("SELECT state FROM burn_redaction_jobs WHERE event_id = $1")
        .bind(&event_id)
        .fetch_optional(&*ctx.pool)
        .await
        .expect("reading the redaction job must succeed");
    assert_eq!(job_state.as_deref(), Some("done"), "the claimed redaction job must be finished, not left queued");
}

/// `dry_run` 只观察不删：到期事件保持完整，登记表也不得谎报已撤回。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_expired_sweep_dry_run_leaves_event_intact() {
    let ctx = super::TestContext::new().await;
    let app = ctx.app.clone();
    let (room_id, sender_token, sender_id, reader_token, _reader_id) = burn_private_friends_room(&app).await;
    let event_id = burn_send_message(&app, &sender_token, &room_id).await;
    burn_schedule_expired_event(&app, &room_id, &event_id, &sender_token, &reader_token).await;
    burn_force_expire(&ctx.pool, &event_id).await;

    let service = burn_redacting_service(
        &ctx,
        BurnRolloutConfig { enabled: true, dry_run: true, media_grace_ms: 86_400_000, ..Default::default() },
        &sender_id,
    );

    let expired = service.process_expired_burns().await.expect("the sweep must succeed");
    assert_eq!(expired.len(), 1, "the reader's pending row must expire");

    let redacted = service.process_burn_redactions().await.expect("the dry-run pass must succeed");
    assert!(redacted.is_empty(), "dry-run must not report any redaction");

    let (is_redacted, redacted_by) = burn_redaction_state(&ctx.pool, &event_id).await;
    assert!(!is_redacted, "dry-run must leave the event intact");
    assert_eq!(redacted_by, None, "dry-run must not point at a redaction event");

    let registry_state: Option<String> = sqlx::query_scalar("SELECT state FROM burn_events WHERE event_id = $1")
        .bind(&event_id)
        .fetch_optional(&*ctx.pool)
        .await
        .expect("reading the burn registry must succeed");
    assert_ne!(registry_state.as_deref(), Some("redacted"), "dry-run must not mark the registry as redacted");
}

/// B2：房间开启后再加入第三人，GET 设置必须返回掩码（`enabled:false`），
/// 不能把「曾经开启」的真实开关泄露给已不满足准入的成员。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_get_settings_masks_after_third_member_joins() {
    let (app, _pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (room_id, requester_token, _requester_id, accepter_token, _accepter_id) = burn_private_friends_room(&app).await;

    let (status, body) = burn_call(
        &app,
        "PUT",
        &format!("/_matrix/vendor/v1/rooms/{room_id}/burn"),
        &requester_token,
        Some(json!({ "enabled": true, "burn_after_ms": 60_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enabling before the third join must succeed: {body}");

    let (third_token, third_id) = burn_register_user(&app, "burnthirdget").await;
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

    let (status, body) =
        burn_call(&app, "GET", &format!("/_matrix/vendor/v1/rooms/{room_id}/burn"), &requester_token, None).await;
    assert_eq!(status, StatusCode::OK, "GET must stay available to clients: {body}");
    assert_eq!(body["enabled"], json!(false), "an ineligible room must not leak its stored switch state: {body}");
}

/// B8：灰度关闭期（redaction `enabled=false`）到期的事件也必须入队；
/// 否则 pending 行被标成 processed 后就永久漏删。
#[cfg(feature = "friends")]
#[tokio::test]
async fn burn_sweep_enqueues_redaction_job_even_when_disabled() {
    let ctx = super::TestContext::new().await;
    let app = ctx.app.clone();
    let (room_id, sender_token, sender_id, reader_token, _reader_id) = burn_private_friends_room(&app).await;
    let event_id = burn_send_message(&app, &sender_token, &room_id).await;
    burn_schedule_expired_event(&app, &room_id, &event_id, &sender_token, &reader_token).await;
    burn_force_expire(&ctx.pool, &event_id).await;

    let service = burn_redacting_service(
        &ctx,
        BurnRolloutConfig { enabled: false, dry_run: false, media_grace_ms: 86_400_000, ..Default::default() },
        &sender_id,
    );

    let expired = service.process_expired_burns().await.expect("the sweep must succeed");
    assert_eq!(expired.len(), 1, "the reader's pending row must expire");

    let job_state: Option<String> = sqlx::query_scalar("SELECT state FROM burn_redaction_jobs WHERE event_id = $1")
        .bind(&event_id)
        .fetch_optional(&*ctx.pool)
        .await
        .expect("reading the redaction job must succeed");
    assert_eq!(
        job_state.as_deref(),
        Some("queued"),
        "an expired event must be enqueued even while redaction is disabled"
    );

    let redacted = service.process_burn_redactions().await.expect("the disabled pass must not fail");
    assert!(redacted.is_empty(), "a disabled redaction pass must not claim any job");

    let (is_redacted, _) = burn_redaction_state(&ctx.pool, &event_id).await;
    assert!(!is_redacted, "a disabled redaction pass must leave the event intact");
}

/// B7：worker 崩溃遗留的 `redacting` job 必须被回收并重新执行，不能永远卡住。
#[cfg(feature = "friends")]
#[tokio::test]
async fn stale_redacting_job_is_reclaimed_and_redacted() {
    let ctx = super::TestContext::new().await;
    let app = ctx.app.clone();
    let (room_id, sender_token, sender_id, reader_token, _reader_id) = burn_private_friends_room(&app).await;
    let event_id = burn_send_message(&app, &sender_token, &room_id).await;
    burn_schedule_expired_event(&app, &room_id, &event_id, &sender_token, &reader_token).await;
    burn_force_expire(&ctx.pool, &event_id).await;

    // 关闭态 sweep 只负责入队，不执行 redaction。
    let enqueue_only = burn_redacting_service(
        &ctx,
        BurnRolloutConfig { enabled: false, dry_run: false, media_grace_ms: 86_400_000, ..Default::default() },
        &sender_id,
    );
    enqueue_only.process_expired_burns().await.expect("the enqueue sweep must succeed");

    // 模拟一个 worker 认领后崩溃：停在 `redacting`，且认领时间已超过回收阈值。
    let stale_ts = synapse_common::current_timestamp_millis() - 11 * 60 * 1000;
    let affected = sqlx::query("UPDATE burn_redaction_jobs SET state = 'redacting', due_ts = $1 WHERE event_id = $2")
        .bind(stale_ts)
        .bind(&event_id)
        .execute(&*ctx.pool)
        .await
        .expect("forcing the job into a stale redacting state must succeed")
        .rows_affected();
    assert_eq!(affected, 1, "the sweep must have enqueued exactly one job");

    let service = burn_redacting_service(
        &ctx,
        BurnRolloutConfig { enabled: true, dry_run: false, media_grace_ms: 86_400_000, ..Default::default() },
        &sender_id,
    );
    let redacted = service.process_burn_redactions().await.expect("the redaction pass must succeed");
    assert_eq!(redacted, vec![event_id.clone()], "a stale redacting job must be reclaimed and redacted");

    let (is_redacted, _) = burn_redaction_state(&ctx.pool, &event_id).await;
    assert!(is_redacted, "the reclaimed job must be executed");

    let job_state: Option<String> = sqlx::query_scalar("SELECT state FROM burn_redaction_jobs WHERE event_id = $1")
        .bind(&event_id)
        .fetch_optional(&*ctx.pool)
        .await
        .expect("reading the redaction job must succeed");
    assert_eq!(job_state.as_deref(), Some("done"), "the reclaimed job must converge to done");
}
