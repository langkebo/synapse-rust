use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use sqlx::Row;
use synapse_common::current_timestamp_millis;
use tower::ServiceExt;

/// 测试房间管理完整生命周期：创建 → 查询 → 删除 → 验证删除
#[tokio::test]
async fn test_admin_room_lifecycle_management() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _) = // 2026-10-21：本用例覆盖 `DELETE /rooms/{room_id}`（不可逆），已收紧到 super_admin。
    super::get_super_admin_token(&app).await;

    // 1. 创建测试用户
    let username = format!("roomowner_{}", rand::random::<u32>());
    let register_request = Request::builder()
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

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), register_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let user_token = json["access_token"].as_str().unwrap().to_string();

    // 2. 用户创建房间
    let room_name = format!("Test Room {}", rand::random::<u32>());
    let create_room_request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {}", user_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "name": room_name,
                "preset": "private_chat"
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), create_room_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let room_id = json["room_id"].as_str().unwrap().to_string();

    // 3. 管理员查询房间详情
    let encoded_room_id = room_id.replace('!', "%21").replace(':', "%3A");
    let get_room_request = Request::builder()
        .uri(format!("/_synapse/admin/v1/rooms/{}", encoded_room_id))
        .header("Authorization", format!("Bearer {}", admin_token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), get_room_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["room_id"], room_id);
    assert_eq!(json["name"], room_name);

    // 4. 管理员删除房间
    let delete_room_request = Request::builder()
        .method("DELETE")
        .uri(format!("/_synapse/admin/v1/rooms/{}", encoded_room_id))
        .header("Authorization", format!("Bearer {}", admin_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "block": true,
                "purge": true
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), delete_room_request).await.unwrap();

    // 删除应该返回 200 或 202（异步删除）
    assert!(
        response.status() == StatusCode::OK || response.status() == StatusCode::ACCEPTED,
        "Room deletion should succeed with status 200 or 202"
    );

    // 5. 验证房间已被删除（查询返回 404 或显示已删除状态）
    let verify_deleted_request = Request::builder()
        .uri(format!("/_synapse/admin/v1/rooms/{}", encoded_room_id))
        .header("Authorization", format!("Bearer {}", admin_token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), verify_deleted_request).await.unwrap();

    // 应该返回 404 或显示房间已被删除
    assert!(
        response.status() == StatusCode::NOT_FOUND || response.status() == StatusCode::OK,
        "Deleted room should return 404 or show deleted status"
    );

    if response.status() == StatusCode::OK {
        let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        // 如果返回 200，应该显示房间已被删除或阻止
        assert!(
            json["blocked"].as_bool().unwrap_or(false) || json["deleted"].as_bool().unwrap_or(false),
            "Room should be marked as blocked or deleted"
        );
    }

    // 6. 验证用户无法再访问该房间
    let user_access_request = Request::builder()
        .uri(format!("/_matrix/client/v3/rooms/{}/state", room_id))
        .header("Authorization", format!("Bearer {}", user_token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), user_access_request).await.unwrap();

    // 用户应该无法访问已删除的房间
    assert!(
        response.status() == StatusCode::NOT_FOUND || response.status() == StatusCode::FORBIDDEN,
        "User should not be able to access deleted room"
    );
}

/// 测试房间历史清理功能
#[tokio::test]
async fn test_admin_room_history_purge() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _) = super::get_super_admin_token(&app).await;

    // 1. 创建测试用户
    let username = format!("historyuser_{}", rand::random::<u32>());
    let register_request = Request::builder()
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

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), register_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let user_token = json["access_token"].as_str().unwrap().to_string();

    // 2. 创建房间
    let create_room_request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {}", user_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "name": "History Test Room",
                "preset": "private_chat"
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), create_room_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let room_id = json["room_id"].as_str().unwrap().to_string();

    // 3. 发送一些消息
    for i in 0..3 {
        let send_message_request = Request::builder()
            .method("PUT")
            .uri(format!("/_matrix/client/v3/rooms/{}/send/m.room.message/txn_{}", room_id, i))
            .header("Authorization", format!("Bearer {}", user_token))
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "msgtype": "m.text",
                    "body": format!("Test message {}", i)
                })
                .to_string(),
            ))
            .unwrap();

        let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), send_message_request).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    // 4. 管理员清理房间历史（保留最近 1 条消息）
    let encoded_room_id = room_id.replace('!', "%21").replace(':', "%3A");
    let purge_history_request = Request::builder()
        .method("POST")
        .uri(format!("/_synapse/admin/v1/rooms/{}/purge_history", encoded_room_id))
        .header("Authorization", format!("Bearer {}", admin_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "purge_up_to_ts": (current_timestamp_millis() - 1000) // 1秒前
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), purge_history_request).await.unwrap();

    // 清理历史应该返回 200 或 202
    assert!(
        response.status() == StatusCode::OK || response.status() == StatusCode::ACCEPTED,
        "History purge should succeed"
    );

    // 4b. 上游兼容字段 purge_up_to_event_id 指向不存在的事件 → 404
    let purge_by_unknown_event_request = Request::builder()
        .method("POST")
        .uri(format!("/_synapse/admin/v1/rooms/{}/purge_history", encoded_room_id))
        .header("Authorization", format!("Bearer {}", admin_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "purge_up_to_event_id": "$nonexistent:localhost",
                "delete_local_events": true
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), purge_by_unknown_event_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // 5. 验证历史已被清理（可选，取决于实现）
    // 这里可以查询房间消息，验证旧消息已被删除
}

#[tokio::test]
async fn test_admin_purge_history_requires_existing_room() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _) = super::get_super_admin_token(&app).await;

    let missing_room_id = format!("!missingpurge{}:localhost", rand::random::<u32>());
    let encoded_room_id = missing_room_id.replace('!', "%21").replace(':', "%3A");

    let purge_history_request = Request::builder()
        .method("POST")
        .uri(format!("/_synapse/admin/v1/rooms/{}/purge_history", encoded_room_id))
        .header("Authorization", format!("Bearer {}", admin_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "purge_up_to_ts": current_timestamp_millis()
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, purge_history_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// 截断点既未给 `purge_up_to_ts` 也未给 `purge_up_to_event_id` → 400（上游口径：必须给其一）
#[tokio::test]
async fn test_admin_purge_history_requires_boundary() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _) = super::get_super_admin_token(&app).await;

    let room_id = format!("!noboundary{}:localhost", rand::random::<u32>());
    let encoded_room_id = room_id.replace('!', "%21").replace(':', "%3A");

    let purge_history_request = Request::builder()
        .method("POST")
        .uri(format!("/_synapse/admin/v1/rooms/{}/purge_history", encoded_room_id))
        .header("Authorization", format!("Bearer {}", admin_token))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "dry_run": true }).to_string()))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, purge_history_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// 同时给两种截断点 → 400
#[tokio::test]
async fn test_admin_purge_history_rejects_duplicate_boundaries() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _) = super::get_super_admin_token(&app).await;

    let room_id = format!("!twoboundary{}:localhost", rand::random::<u32>());
    let encoded_room_id = room_id.replace('!', "%21").replace(':', "%3A");

    let purge_history_request = Request::builder()
        .method("POST")
        .uri(format!("/_synapse/admin/v1/rooms/{}/purge_history", encoded_room_id))
        .header("Authorization", format!("Bearer {}", admin_token))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "purge_up_to_ts": current_timestamp_millis(),
                "purge_up_to_event_id": "$event:localhost"
            })
            .to_string(),
        ))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, purge_history_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// 测试批量房间查询和搜索
#[tokio::test]
async fn test_admin_room_list_and_search() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _) = super::get_admin_token(&app).await;

    // 1. 创建测试用户
    let username = format!("roomlistuser_{}", rand::random::<u32>());
    let register_request = Request::builder()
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

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), register_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let user_token = json["access_token"].as_str().unwrap().to_string();

    // 2. 创建多个房间
    let mut room_ids = Vec::new();
    for i in 0..3 {
        let create_room_request = Request::builder()
            .method("POST")
            .uri("/_matrix/client/v3/createRoom")
            .header("Authorization", format!("Bearer {}", user_token))
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({
                    "name": format!("Bulk Test Room {}", i),
                    "preset": "private_chat"
                })
                .to_string(),
            ))
            .unwrap();

        let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), create_room_request).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        room_ids.push(json["room_id"].as_str().unwrap().to_string());
    }

    // 3. 管理员查询房间列表
    let list_rooms_request = Request::builder()
        .uri("/_synapse/admin/v1/rooms")
        .header("Authorization", format!("Bearer {}", admin_token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), list_rooms_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 10240).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    let rooms = json["rooms"].as_array().unwrap();
    assert!(rooms.len() >= 3, "Should return at least 3 rooms");

    // 4. 测试房间搜索（按名称）
    let search_request = Request::builder()
        .uri("/_synapse/admin/v1/rooms/search?search_term=Bulk")
        .header("Authorization", format!("Bearer {}", admin_token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), search_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 10240).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    let results = json["results"].as_array().unwrap();
    assert!(results.len() >= 3, "Search should find at least 3 rooms with 'Bulk' in name");

    // 5. 测试分页查询
    let paginated_request = Request::builder()
        .uri("/_synapse/admin/v1/rooms?limit=2")
        .header("Authorization", format!("Bearer {}", admin_token))
        .body(Body::empty())
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), paginated_request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 10240).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    let rooms = json["rooms"].as_array().unwrap();
    assert_eq!(rooms.len(), 2, "Should return exactly 2 rooms with limit=2");
}

/// `POST /_synapse/admin/v1/rooms/{room_id}/backfill` returns 404 for a
/// room that does not exist locally.  This locks the contract that the
/// endpoint validates room existence before attempting any federation
/// traffic.
#[tokio::test]
async fn test_admin_backfill_requires_existing_room() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _) = super::get_super_admin_token(&app).await;

    let missing_room_id = format!("!missingbackfill{}:localhost", rand::random::<u32>());
    let encoded_room_id = missing_room_id.replace('!', "%21").replace(':', "%3A");

    let backfill_request = Request::builder()
        .method("POST")
        .uri(format!("/_synapse/admin/v1/rooms/{}/backfill", encoded_room_id))
        .header("Authorization", format!("Bearer {}", admin_token))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "limit": 50 }).to_string()))
        .unwrap();

    let response = ServiceExt::<Request<Body>>::oneshot(app, backfill_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ============================================================================
// Admin redaction: `events.redacted_by` is a self-referential FK to
// `events.event_id` (`fk_events_redacted_by`), NOT a user id.
//
// Admin cascade/batch redaction are operator actions: no `m.room.redaction`
// event is ever persisted (the admin need not even be a room member, so
// synthesising one would fail room auth). The attribution record is the
// structured `admin.cascade_redact` / `admin.redact_room_events` audit log
// entry, which carries `admin_user_id`. `redacted_by` must therefore be SQL
// NULL — passing `admin.user_id` violated the FK and made the endpoints 500.
// ============================================================================

/// Register a client user, returning `(access_token, user_id)`.
async fn admin_room_register_user(app: &axum::Router, prefix: &str) -> (String, String) {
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
async fn admin_room_create_room(app: &axum::Router, token: &str, name: &str) -> String {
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
async fn admin_room_send_message(app: &axum::Router, token: &str, room_id: &str) -> String {
    let txn = format!("txn_{}", rand::random::<u32>());
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "msgtype": "m.text", "body": "hello" }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "send must succeed");
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["event_id"].as_str().expect("event_id").to_string()
}

/// Add an `m.annotation` child (the cascade target) via the generic send route,
/// so the row lands in `events` where `find_related_events` can see it.
async fn admin_room_send_annotation(app: &axum::Router, token: &str, room_id: &str, target: &str) -> String {
    let txn = format!("txn_annot_{}", rand::random::<u32>());
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "msgtype": "m.text",
                "body": "reaction",
                "m.relates_to": { "rel_type": "m.annotation", "event_id": target, "key": "👍" }
            })
            .to_string(),
        ))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "annotation send must succeed");
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["event_id"].as_str().expect("event_id").to_string()
}

/// `(is_redacted, redacted_by)` for one event.
async fn admin_room_redaction_state(pool: &sqlx::PgPool, event_id: &str) -> (bool, Option<String>) {
    let row = sqlx::query("SELECT is_redacted, redacted_by FROM events WHERE event_id = $1")
        .bind(event_id)
        .fetch_one(pool)
        .await
        .expect("the event must exist");
    (row.get::<bool, _>("is_redacted"), row.get::<Option<String>, _>("redacted_by"))
}

/// `POST /_synapse/admin/v1/rooms/{room_id}/cascade_redact` is an operator
/// action with no `m.room.redaction` event, so `redacted_by` must stay NULL.
///
/// Pre-fix this endpoint passed `admin.user_id` into the self-referential FK and
/// failed with a foreign-key violation (HTTP 500) before redacting anything.
#[tokio::test]
async fn test_admin_cascade_redact_succeeds_and_records_no_redaction_event() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (admin_token, _) = // 2026-10-21：级联撤回不可逆，已收紧到 super_admin（ADMIN_RBAC_SURFACE §3）。
    super::get_super_admin_token(&app).await;
    let (user_token, _user_id) = admin_room_register_user(&app, "admincascade").await;
    let room_id = admin_room_create_room(&app, &user_token, "Admin cascade redact").await;

    let target = admin_room_send_message(&app, &user_token, &room_id).await;
    let child = admin_room_send_annotation(&app, &user_token, &room_id, &target).await;

    let encoded_room_id = room_id.replace('!', "%21").replace(':', "%3A");
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_synapse/admin/v1/rooms/{encoded_room_id}/cascade_redact"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "event_id": target, "max_depth": 5 }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "admin cascade redact must not fail on the events.redacted_by foreign key"
    );
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["redacted_count"], json!(2), "target + annotation must both be redacted: {json}");

    let (target_redacted, target_redacted_by) = admin_room_redaction_state(&pool, &target).await;
    let (child_redacted, child_redacted_by) = admin_room_redaction_state(&pool, &child).await;
    assert!(target_redacted, "the cascade root must be redacted");
    assert!(child_redacted, "the cascade target must be redacted");
    assert_eq!(
        target_redacted_by, None,
        "an operator cascade has no m.room.redaction event, so redacted_by must be NULL"
    );
    assert_eq!(
        child_redacted_by, None,
        "an operator cascade has no m.room.redaction event, so redacted_by must be NULL"
    );
}

/// Percent-encode a Matrix id (`!room:server` / `@user:server`) so it stays a
/// single path segment.
fn admin_room_encode_segment(value: &str) -> String {
    value.replace('%', "%25").replace('!', "%21").replace(':', "%3A").replace('@', "%40")
}

async fn admin_room_call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri).header("Authorization", format!("Bearer {token}"));
    // Only advertise a JSON body when there is one: `Option<MatrixJson<_>>`
    // handlers would otherwise try (and fail) to parse an empty body.
    if body.is_some() {
        builder = builder.header("Content-Type", "application/json");
    }
    let request = builder.body(body.map_or_else(Body::empty, |body| Body::from(body.to_string()))).unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Read one friend-list entry (`GET /_matrix/vendor/v1/friends`).
async fn admin_room_friend_entry(app: &axum::Router, token: &str, peer_id: &str) -> Value {
    let (status, body) = admin_room_call(app, "GET", "/_matrix/vendor/v1/friends?limit=100", token, None).await;
    assert_eq!(status, StatusCode::OK, "friend list must be readable: {body}");
    body["friends"]
        .as_array()
        .unwrap_or_else(|| panic!("friend list has no `friends` array: {body}"))
        .iter()
        .find(|friend| friend["user_id"].as_str() == Some(peer_id))
        .cloned()
        .unwrap_or_else(|| panic!("friend {peer_id} missing from friend list: {body}"))
}

/// P3 ruling: admin-side `ban` / `unban` / `kick` all sync the affected
/// friend's `dm_room_state` in the DM owner's friend list. `unban` previously
/// left the entry at `"active"` even though the target could no longer be in
/// the room (`membership = leave`).
#[tokio::test]
async fn test_admin_moderation_syncs_friend_dm_membership_state() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _) = super::get_admin_token(&app).await;
    let (alice_token, alice_id) = admin_room_register_user(&app, "dm_sync_a").await;
    let (bob_token, bob_id) = admin_room_register_user(&app, "dm_sync_b").await;

    // alice -> bob 好友请求，bob 接受。
    let (status, body) =
        admin_room_call(&app, "POST", "/_matrix/vendor/v1/friends", &alice_token, Some(json!({ "user_id": bob_id })))
            .await;
    assert_eq!(status, StatusCode::OK, "send friend request failed: {body}");
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_matrix/vendor/v1/friends/request/{}/accept", admin_room_encode_segment(&alice_id)),
        &bob_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "accept friend request failed: {body}");

    // alice 建 DM，好友列表两侧应写回 `dm_room_state = "active"`。
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_matrix/vendor/v1/friends/dm/{}", admin_room_encode_segment(&bob_id)),
        &alice_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "friend DM creation failed: {body}");
    let room_id = body["room_id"].as_str().expect("room_id").to_string();

    let entry = admin_room_friend_entry(&app, &alice_token, &bob_id).await;
    assert_eq!(entry["dm_room_state"], "active", "new DM must be active: {entry}");
    assert_eq!(entry["dm_room_active"], true, "new DM must be active: {entry}");

    let room_segment = admin_room_encode_segment(&room_id);
    let bob_segment = admin_room_encode_segment(&bob_id);

    // ban -> "banned"
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_synapse/admin/v1/rooms/{room_segment}/ban/{bob_segment}"),
        &admin_token,
        Some(json!({ "reason": "policy" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin ban failed: {body}");
    let entry = admin_room_friend_entry(&app, &alice_token, &bob_id).await;
    assert_eq!(entry["dm_room_state"], "banned", "admin ban must sync the DM state: {entry}");
    assert_eq!(entry["dm_room_active"], false, "a banned DM is not active: {entry}");
    assert_eq!(entry["dm_room_affected_user_id"], bob_id, "affected user must be recorded: {entry}");

    // unban -> "unbanned" (this was the gap: unban used to skip the sync)
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_synapse/admin/v1/rooms/{room_segment}/unban/{bob_segment}"),
        &admin_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin unban failed: {body}");
    let entry = admin_room_friend_entry(&app, &alice_token, &bob_id).await;
    assert_eq!(entry["dm_room_state"], "unbanned", "admin unban must sync the DM state: {entry}");
    assert_eq!(entry["dm_room_active"], false, "an unbanned DM stays inactive: {entry}");

    // kick -> "kicked"
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_synapse/admin/v1/rooms/{room_segment}/kick/{bob_segment}"),
        &admin_token,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin kick failed: {body}");
    let entry = admin_room_friend_entry(&app, &alice_token, &bob_id).await;
    assert_eq!(entry["dm_room_state"], "kicked", "admin kick must sync the DM state: {entry}");
    assert_eq!(entry["dm_room_active"], false, "a kicked DM is not active: {entry}");
}

/// The C-S `unban` handler must mirror the admin path: an unban leaves the
/// target at membership `leave`, so the friend's `dm_room_state` must become
/// `"unbanned"`. Before the fix the handler never called the friend-DM
/// notifier, so the friend list stayed at `"banned"` after a C-S unban.
#[tokio::test]
async fn test_client_unban_syncs_friend_dm_membership_state() {
    let app = super::setup_fresh_test_app().await;
    let (alice_token, alice_id) = admin_room_register_user(&app, "dm_unban_a").await;
    let (bob_token, bob_id) = admin_room_register_user(&app, "dm_unban_b").await;

    // alice -> bob 好友请求，bob 接受。
    let (status, body) =
        admin_room_call(&app, "POST", "/_matrix/vendor/v1/friends", &alice_token, Some(json!({ "user_id": bob_id })))
            .await;
    assert_eq!(status, StatusCode::OK, "send friend request failed: {body}");
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_matrix/vendor/v1/friends/request/{}/accept", admin_room_encode_segment(&alice_id)),
        &bob_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "accept friend request failed: {body}");

    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_matrix/vendor/v1/friends/dm/{}", admin_room_encode_segment(&bob_id)),
        &alice_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "friend DM creation failed: {body}");
    let room_id = body["room_id"].as_str().expect("room_id").to_string();
    let room_segment = admin_room_encode_segment(&room_id);

    // The DM room is created by the accepter (bob) in `execute_accept_flow`, so
    // bob is the room creator (power 100) and alice is a plain member (power 0).
    // A C-S ban therefore has to be issued by bob — alice's attempt is correctly
    // rejected with 403 by `can_ban_user`.
    //
    // C-S ban -> "banned"
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{room_segment}/ban"),
        &bob_token,
        Some(json!({ "user_id": alice_id, "reason": "policy" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "client ban failed: {body}");
    let entry = admin_room_friend_entry(&app, &alice_token, &bob_id).await;
    assert_eq!(entry["dm_room_state"], "banned", "client ban must sync the DM state: {entry}");
    assert_eq!(entry["dm_room_affected_user_id"], alice_id, "affected user must be recorded: {entry}");

    // C-S unban -> "unbanned" (this was the gap)
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{room_segment}/unban"),
        &bob_token,
        Some(json!({ "user_id": alice_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "client unban failed: {body}");
    let entry = admin_room_friend_entry(&app, &alice_token, &bob_id).await;
    assert_eq!(entry["dm_room_state"], "unbanned", "client unban must sync the DM state: {entry}");
    assert_eq!(entry["dm_room_active"], false, "an unbanned DM stays inactive: {entry}");
}

/// `POST /_matrix/client/v3/admin/room/{room_id}/redact` (batch redact) has the
/// same FK contract as the cascade endpoint: NULL `redacted_by`.
///
/// This Synapse-compat path is RBAC-restricted to `super_admin` (the `admin`
/// role is only allow-listed for `/_synapse/admin/v1/rooms…`), hence the
/// super-admin token.
#[tokio::test]
async fn test_admin_batch_redact_succeeds_and_records_no_redaction_event() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (admin_token, _) = super::get_super_admin_token(&app).await;
    let (user_token, _user_id) = admin_room_register_user(&app, "adminbatch").await;
    let room_id = admin_room_create_room(&app, &user_token, "Admin batch redact").await;

    let first = admin_room_send_message(&app, &user_token, &room_id).await;
    let second = admin_room_send_message(&app, &user_token, &room_id).await;

    // `before_ts` in the future selects both messages (and only them: the room
    // create/member events are excluded by the query).
    let encoded_room_id = room_id.replace('!', "%21").replace(':', "%3A");
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/client/v3/admin/room/{encoded_room_id}/redact"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "before_ts": current_timestamp_millis() + 60_000 }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "admin batch redact must not fail on the events.redacted_by foreign key: {}",
        String::from_utf8_lossy(&body)
    );
    let json: Value = serde_json::from_slice(&body).unwrap();
    // The endpoint redacts every non-`m.room.create` event in the window, so the
    // exact count varies (room state/member events are included); what matters is
    // that both messages are among them.
    let redacted = json["redacted"].as_u64().expect("`redacted` must be a count");
    assert!(redacted >= 2, "both messages must be redacted, got: {json}");

    for event_id in [&first, &second] {
        let (redacted, redacted_by) = admin_room_redaction_state(&pool, event_id).await;
        assert!(redacted, "the batch target {event_id} must be redacted");
        assert_eq!(
            redacted_by, None,
            "an operator batch redaction has no m.room.redaction event, so redacted_by must be NULL"
        );
    }
}

/// `(membership, sender)` for one user's `m.room.member` events in a room,
/// oldest first.
async fn admin_room_membership_events(pool: &sqlx::PgPool, room_id: &str, user_id: &str) -> Vec<(String, String)> {
    let rows = sqlx::query(
        "SELECT content->>'membership' AS membership, sender FROM events \
         WHERE room_id = $1 AND event_type = 'm.room.member' AND state_key = $2 \
         ORDER BY origin_server_ts, event_id",
    )
    .bind(room_id)
    .bind(user_id)
    .fetch_all(pool)
    .await
    .expect("membership events must be queryable");
    rows.into_iter()
        .map(|row| (row.get::<Option<String>, _>("membership").unwrap_or_default(), row.get::<String, _>("sender")))
        .collect()
}

/// Get an admin, a room owner and a target who is actually **joined** — the
/// precondition for the ban/kick paths.
async fn admin_room_with_joined_target(app: &axum::Router, prefix: &str) -> (String, String, String, String) {
    let (admin_token, admin_id) = super::get_admin_token(app).await;
    let (owner_token, _owner_id) = admin_room_register_user(app, &format!("{prefix}_own")).await;
    let (target_token, target_id) = admin_room_register_user(app, &format!("{prefix}_tgt")).await;
    let room_id = admin_room_create_room(app, &owner_token, prefix).await;

    let (status, body) = admin_room_call(
        app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{}/invite", admin_room_encode_segment(&room_id)),
        &owner_token,
        Some(json!({ "user_id": target_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "invite failed: {body}");

    let (status, body) = admin_room_call(
        app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{}/join", admin_room_encode_segment(&room_id)),
        &target_token,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "join failed: {body}");

    (admin_token, admin_id, room_id, target_id)
}

/// An admin ban must land an `m.room.member` event, not just a
/// `room_memberships` row.
///
/// The client path (`ban_user`) creates the event, lets the event writer
/// persist it and best-effort broadcasts it to federation peers. The admin path
/// (`admin_ban_user_membership`) only wrote the membership row plus the friend
/// DM — so the ban never existed from another server's or client's point of
/// view, and a restart re-derives room state without it.
#[tokio::test]
async fn test_admin_ban_emits_membership_event() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (admin_token, admin_id, room_id, target_id) = admin_room_with_joined_target(&app, "evt_ban").await;

    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!(
            "/_synapse/admin/v1/rooms/{}/ban/{}",
            admin_room_encode_segment(&room_id),
            admin_room_encode_segment(&target_id)
        ),
        &admin_token,
        Some(json!({ "reason": "policy" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin ban failed: {body}");

    let events = admin_room_membership_events(&pool, &room_id, &target_id).await;
    let memberships: Vec<&str> = events.iter().map(|(membership, _)| membership.as_str()).collect();
    assert_eq!(
        memberships.last().copied(),
        Some("ban"),
        "admin ban must persist m.room.member(ban); actual sequence: {memberships:?}"
    );
    assert!(
        events.last().expect("ban event").1.starts_with(&format!("@{admin_id}:")),
        "the ban event must be sent by the admin who performed it, got {}",
        events.last().expect("ban event").1
    );
}

/// An admin unban must land `m.room.member(leave)` for the same reason: without
/// the event, peers keep the user banned.
#[tokio::test]
async fn test_admin_unban_emits_membership_event() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (admin_token, admin_id, room_id, target_id) = admin_room_with_joined_target(&app, "evt_unban").await;
    let room_segment = admin_room_encode_segment(&room_id);
    let target_segment = admin_room_encode_segment(&target_id);

    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_synapse/admin/v1/rooms/{room_segment}/ban/{target_segment}"),
        &admin_token,
        Some(json!({ "reason": "policy" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin ban failed: {body}");

    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_synapse/admin/v1/rooms/{room_segment}/unban/{target_segment}"),
        &admin_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin unban failed: {body}");

    let events = admin_room_membership_events(&pool, &room_id, &target_id).await;
    let memberships: Vec<&str> = events.iter().map(|(membership, _)| membership.as_str()).collect();
    assert_eq!(
        memberships.last().copied(),
        Some("leave"),
        "admin unban must persist m.room.member(leave); actual sequence: {memberships:?}"
    );
    assert!(
        events.last().expect("unban event").1.starts_with(&format!("@{admin_id}:")),
        "the unban event must be sent by the admin, got {}",
        events.last().expect("unban event").1
    );
}

/// An admin kick must land `m.room.member(leave)` as well.
#[tokio::test]
async fn test_admin_kick_emits_membership_event() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (admin_token, admin_id, room_id, target_id) = admin_room_with_joined_target(&app, "evt_kick").await;

    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!(
            "/_synapse/admin/v1/rooms/{}/kick/{}",
            admin_room_encode_segment(&room_id),
            admin_room_encode_segment(&target_id)
        ),
        &admin_token,
        Some(json!({ "reason": "spam" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "admin kick failed: {body}");

    let events = admin_room_membership_events(&pool, &room_id, &target_id).await;
    let memberships: Vec<&str> = events.iter().map(|(membership, _)| membership.as_str()).collect();
    assert_eq!(
        memberships.last().copied(),
        Some("leave"),
        "admin kick must persist m.room.member(leave); actual sequence: {memberships:?}"
    );
    assert!(
        events.last().expect("kick event").1.starts_with(&format!("@{admin_id}:")),
        "the kick event must be sent by the admin, got {}",
        events.last().expect("kick event").1
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// P1-4：purge_room / forward_extremities / make_admin 的**状态回读**
//
// 这三条都曾被"只断言 200"漏过：purge_room 对不存在的房间也返回 `success: true`、
// forward_extremities 曾返回 `{room_id, forward_extremities: <int>}` 而非上游
// `{count, results}`、make_admin 整份覆盖 power_levels
// 把房间创建者和其它管理员静默降级。每一条都必须用 GET 回读验证副作用。
// ─────────────────────────────────────────────────────────────────────────────

/// `POST /_synapse/admin/v1/purge_room`：缺 `room_id` → 400，未知房间 → 404（而不是
/// "删了个寂寞还报 success"），已存在房间 → 200 且**回读** `GET /rooms/{id}` 变 404。
#[tokio::test]
async fn test_admin_purge_room_is_404_for_unknown_and_actually_deletes() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _admin_id) = super::get_admin_token(&app).await;
    // `purge_room` 属于超管专属权限（普通 admin 403，见 `ensure_super_admin_for_privilege_change`）。
    let (super_admin, _super_admin_id) = super::get_admin_token_with_role(&app, "super_admin").await;
    let (creator_token, _creator_id) = admin_room_register_user(&app, "purge_room_owner").await;
    let room_id = admin_room_create_room(&app, &creator_token, "purge-me").await;

    // 非超管：403（不能被"普通 admin 也能清库"混过去）。
    let (status, body) = admin_room_call(
        &app,
        "POST",
        "/_synapse/admin/v1/purge_room",
        &admin_token,
        Some(json!({ "room_id": room_id })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "普通 admin 不得 purge 房间：{body}");
    assert_eq!(body["errcode"], json!("M_FORBIDDEN"), "{body}");

    // 缺 room_id：必须在查库之前就 400。
    let (status, body) =
        admin_room_call(&app, "POST", "/_synapse/admin/v1/purge_room", &super_admin, Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "缺 room_id 必须 400：{body}");
    assert_eq!(body["errcode"], json!("M_BAD_JSON"), "缺字段必须带 errcode：{body}");
    assert!(body["error"].as_str().is_some_and(|error| !error.is_empty()), "error 不能为空：{body}");

    // 未知房间：404 + M_NOT_FOUND（旧实现直接 success:true）。
    let (status, body) = admin_room_call(
        &app,
        "POST",
        "/_synapse/admin/v1/purge_room",
        &super_admin,
        Some(json!({ "room_id": "!doesnotexist:matrix.test" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "未知房间必须 404：{body}");
    assert_eq!(body["errcode"], json!("M_NOT_FOUND"), "未知房间必须 M_NOT_FOUND：{body}");
    assert!(body["error"].as_str().is_some_and(|error| !error.is_empty()), "error 不能为空：{body}");

    // 已存在房间：200 并真的删掉。
    let (status, body) = admin_room_call(
        &app,
        "POST",
        "/_synapse/admin/v1/purge_room",
        &super_admin,
        Some(json!({ "room_id": room_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "purge_room 必须 200：{body}");
    assert_eq!(body["success"], json!(true), "{body}");
    assert!(body["purge_id"].as_str().is_some_and(|id| !id.is_empty()), "必须返回 purge_id：{body}");

    let (status, body) = admin_room_call(
        &app,
        "GET",
        &format!("/_synapse/admin/v1/rooms/{}", admin_room_encode_segment(&room_id)),
        &admin_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "purge 之后房间详情必须 404（状态回读）：{body}");
}

/// `GET /_synapse/admin/v1/rooms/{room_id}/forward_extremities`：
/// 未知房间 404；真实房间返回**上游形状** `{count, results: [event_id…]}`。
///
/// P1-4：旧实现返回 `{room_id, forward_extremities: <int>}`，调用方拿不到极点
/// 列表，只能知道"有几个"、无法做 DAG 排障。这里同时钉住三条不变式：
/// `count == results.len()`、`results` 全是事件 ID、新建房间至少有一个极点。
#[tokio::test]
async fn test_admin_forward_extremities_shape_matches_upstream() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _admin_id) = super::get_admin_token(&app).await;
    let (creator_token, _creator_id) = admin_room_register_user(&app, "extremities_owner").await;
    let room_id = admin_room_create_room(&app, &creator_token, "extremities").await;

    let (status, body) = admin_room_call(
        &app,
        "GET",
        &format!("/_synapse/admin/v1/rooms/{}/forward_extremities", admin_room_encode_segment(&room_id)),
        &admin_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "forward_extremities 必须 200：{body}");
    assert!(body.get("forward_extremities").is_none(), "不得再返回旧形状 `forward_extremities: <整数>`：{body}");
    let count =
        body["count"].as_i64().unwrap_or_else(|| panic!("`count` 必须是整数（上游形状 {{count, results}}）：{body}"));
    let results = body["results"].as_array().unwrap_or_else(|| panic!("`results` 必须是事件 ID 数组：{body}"));
    assert_eq!(count as usize, results.len(), "count 必须等于 results 长度：{body}");
    assert!(!results.is_empty(), "新建房间至少应有 m.room.create 这一个极点：{body}");
    for event_id in results {
        let event_id = event_id.as_str().unwrap_or_else(|| panic!("results 元素必须是字符串：{body}"));
        assert!(event_id.starts_with('$'), "results 元素必须是事件 ID：{body}");
    }

    // 未知房间必须是 404，而不是 200 + 0（"0 个极点"和"房间不存在"是两件事）。
    let (status, body) = admin_room_call(
        &app,
        "GET",
        "/_synapse/admin/v1/rooms/%21missing%3Amatrix.test/forward_extremities",
        &admin_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "未知房间必须 404：{body}");
    assert_eq!(body["errcode"], json!("M_NOT_FOUND"), "{body}");
}

/// `POST /_synapse/admin/v1/join/{room_id_or_alias}` 必须是**真正的 force join**：
/// 无视房间的 join_rules 把用户加进去。
///
/// 旧实现直接调用普通 `join_room`，invite-only 房间照走状态机 → 403，
/// 端点文档承诺（"无视 join_rules"）与实际行为不符。这里用三段断言钉住：
/// 普通 join 必须 403（否则用例证明不了"绕过"）、管理端必须 200、
/// 并且用**被加入者自己的 token** 回读 `joined_rooms`（admin 不是成员，读不到房间状态）。
#[tokio::test]
async fn test_admin_force_join_bypasses_invite_only_join_rules() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, _admin_id) = super::get_admin_token(&app).await;
    let (creator_token, _creator_id) = admin_room_register_user(&app, "forcejoin_owner").await;
    let (outsider_token, outsider_id) = admin_room_register_user(&app, "forcejoin_outsider").await;
    // `admin_room_create_room` 用 `preset=private_chat` ⇒ invite-only。
    let room_id = admin_room_create_room(&app, &creator_token, "force-join").await;
    let encoded_room = admin_room_encode_segment(&room_id);

    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{encoded_room}/join"),
        &outsider_token,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "invite-only 房间的普通 join 必须 403（前置不成立）：{body}");

    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_synapse/admin/v1/join/{encoded_room}"),
        &admin_token,
        Some(json!({ "user_id": outsider_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "force join 必须无视 join_rules 返回 200：{body}");
    assert_eq!(body["membership"], json!("join"), "force join 必须回 membership=join：{body}");

    let (status, body) = admin_room_call(&app, "GET", "/_matrix/client/v3/joined_rooms", &outsider_token, None).await;
    assert_eq!(status, StatusCode::OK, "joined_rooms 必须 200：{body}");
    let joined: Vec<&str> = body["joined_rooms"]
        .as_array()
        .map(|rooms| rooms.iter().filter_map(|id| id.as_str()).collect())
        .unwrap_or_default();
    assert!(joined.contains(&room_id.as_str()), "force join 返回 200 但用户并不在房间里：{body}");
}

/// `POST /_synapse/admin/v1/rooms/{room_id}/make_admin`：
///
/// * 非超管 403（提权操作的白名单只放超管）；
/// * 未知房间 404、未知用户 404；
/// * 成功后被提升者的 `m.room.power_levels.users[user]` 必须**回读**为 100；
/// * **并且** `users` 里其它既有授权（这里是 50）与 `state_default` 等阈值不能被抹掉
///   （旧实现整份覆盖 payload：一次"授予管理员"把其它所有人降级）。
#[tokio::test]
async fn test_admin_make_admin_promotes_without_demoting_existing_admins() {
    let app = super::setup_fresh_test_app().await;
    let (super_admin, _super_admin_id) = super::get_admin_token_with_role(&app, "super_admin").await;
    let (plain_admin, _plain_admin_id) = super::get_admin_token(&app).await;
    let (creator_token, _creator_id) = admin_room_register_user(&app, "make_admin_owner").await;
    let (target_token, target_id) = admin_room_register_user(&app, "make_admin_target").await;
    // 第三个用户：作为"既有的一次较低授权"，用来证明 make_admin 是**合并**而不是覆盖。
    let (_other_token, other_id) = admin_room_register_user(&app, "make_admin_other").await;
    let room_id = admin_room_create_room(&app, &creator_token, "make-admin").await;
    let encoded_room = admin_room_encode_segment(&room_id);

    // 目标用户先加入，才能读房间状态。
    // `POST /_synapse/admin/v1/join/{room_id}` 现在是真正的 force join（无视
    // join_rules，见 `force_join_room`），但本用例仍走正常的 invite → join：
    // 这里要验证的是 make_admin 的合并语义，不该依赖管理端越权语义。
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{encoded_room}/invite"),
        &creator_token,
        Some(json!({ "user_id": target_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "邀请失败：{body}");
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_matrix/client/v3/rooms/{encoded_room}/join"),
        &target_token,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "加入失败：{body}");

    // 提升前的基线：`createRoom` 写下的 power_levels `users` 是**空对象**
    // （创建者的权限靠房间创建者身份隐式获得，且 MSC4289 rule 10.4 明确禁止
    // `power_levels.users` 里出现创建者 —— 写了会 403）。所以这里由创建者显式写一份
    // `users`，把"合并 vs 覆盖"变成可观测断言：其它用户 50（既有较低授权）、目标用户 50。
    let state_uri = format!("/_matrix/client/v3/rooms/{encoded_room}/state/m.room.power_levels/");
    let explicit_baseline = json!({
        "users": { &other_id: 50, &target_id: 50 },
        "users_default": 0,
        "events_default": 0,
        "state_default": 50,
        "ban": 50,
        "kick": 50,
        "redact": 50,
        "invite": 0
    });
    let (status, body) =
        admin_room_call(&app, "PUT", &state_uri, &creator_token, Some(explicit_baseline.clone())).await;
    assert_eq!(status, StatusCode::OK, "写入基线 power_levels 失败：{body}");

    let (status, before) = admin_room_call(&app, "GET", &state_uri, &creator_token, None).await;
    assert_eq!(status, StatusCode::OK, "提升前必须能读 power_levels：{before}");
    assert_eq!(before["users"][&target_id], json!(50), "目标用户基线必须是 50：{before}");
    assert_eq!(before["users"][&other_id], json!(50), "其它用户基线必须是 50：{before}");
    let state_default_before = before["state_default"].as_i64().unwrap_or(50);

    // 写路径：普通 admin 403。
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_synapse/admin/v1/rooms/{encoded_room}/make_admin"),
        &plain_admin,
        Some(json!({ "user_id": target_id })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "非超管不得提权：{body}");
    assert_eq!(body["errcode"], json!("M_FORBIDDEN"), "{body}");

    // 未知房间 / 未知用户：404。
    let (status, body) = admin_room_call(
        &app,
        "POST",
        "/_synapse/admin/v1/rooms/%21missing%3Amatrix.test/make_admin",
        &super_admin,
        Some(json!({ "user_id": target_id })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "未知房间必须 404：{body}");

    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_synapse/admin/v1/rooms/{encoded_room}/make_admin"),
        &super_admin,
        Some(json!({ "user_id": "@ghost:matrix.test" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "未知用户必须 404：{body}");

    // 成功路径。
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_synapse/admin/v1/rooms/{encoded_room}/make_admin"),
        &super_admin,
        Some(json!({ "user_id": target_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "make_admin 必须 200：{body}");

    // 状态回读：目标用户必须是 100。
    let (status, after) = admin_room_call(&app, "GET", &state_uri, &creator_token, None).await;
    assert_eq!(status, StatusCode::OK, "提升后必须能读 power_levels：{after}");
    assert_eq!(after["users"][&target_id], json!(100), "目标用户必须被提升到 100：{after}");

    // 关键回归保护：既有授权与阈值不能被覆盖掉。
    assert_eq!(
        after["users"][&other_id],
        json!(50),
        "既有用户的 50 不能被抹掉（旧实现整份覆盖 users，等于静默降级）：{after}"
    );
    assert_eq!(
        after["state_default"].as_i64().unwrap_or(50),
        state_default_before,
        "state_default 阈值必须保持原值，不能被重置：before={before} after={after}"
    );

    // 幂等：再调一次不应改变任何东西。
    let (status, body) = admin_room_call(
        &app,
        "POST",
        &format!("/_synapse/admin/v1/rooms/{encoded_room}/make_admin"),
        &super_admin,
        Some(json!({ "user_id": target_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "重复 make_admin 必须 200：{body}");
    let (status, again) = admin_room_call(&app, "GET", &state_uri, &creator_token, None).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["users"][&other_id], json!(50), "重复调用不得降级其它用户：{again}");
    assert_eq!(again["users"][&target_id], json!(100), "重复调用不得改变目标用户：{again}");
}
