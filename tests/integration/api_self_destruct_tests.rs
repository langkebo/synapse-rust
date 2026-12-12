//! IMP-01（MSC2228）：阅后即焚的写入侧校验与到期抹除。
//!
//! 覆盖三件事，每条都对应计划 §5.1 的一个承诺：
//! * **写入侧**：`m.self_destruct.expiry_ts` 合法才落库，并且调度行与事件在**同一条事务**里；
//! * **到期**：sweeper 把内容抹成 `{}`（`is_redacted = TRUE`）并把调度行置 `is_done`；
//! * **清理侧联动**：#20493 —— 事件先被 retention 删掉时，那一行必须移出到期集合，
//!   否则它会让后面的自毁事件一直被拖住。
//!
//! 全部走运行时 SQL（`sqlx::query`）而不是 `query!` 宏：`cargo sqlx prepare` 只编译
//! 非 test target，测试里的宏会把 `.sqlx` 缓存变成"永远缺一条"。

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use sqlx::Row;
use synapse_common::config::SelfDestructConfig;
use synapse_services::event::self_destruct::sweep_due;
use synapse_web::routes::state::AppState;
use tower::ServiceExt;

/// 建一个使用默认配置（`self_destruct.enabled = true`）的隔离 schema 应用。
async fn app() -> (axum::Router, AppState) {
    super::setup_fresh_test_app_with_config(|_| {})
        .await
        .expect("fresh test app setup panics on infrastructure failure, so it is always Some")
}

/// 注册一个用户，返回 `(access_token, user_id)`。
async fn register(app: &axum::Router, prefix: &str) -> (String, String) {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "username": format!("{prefix}_{}", rand::random::<u32>()),
                "password": "Password123!",
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, StatusCode::OK, "registration must succeed: {json}");
    (json["access_token"].as_str().unwrap().to_string(), json["user_id"].as_str().unwrap().to_string())
}

/// 建房并返回 `room_id`。
async fn create_room(app: &axum::Router, token: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "preset": "private_chat" }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "createRoom must succeed");
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    serde_json::from_slice::<Value>(&body).unwrap()["room_id"].as_str().unwrap().to_string()
}

/// 发一条消息，返回 `(status, body)`，由调用方断言成功或拒绝。
async fn send(app: &axum::Router, token: &str, room_id: &str, content: Value) -> (StatusCode, Value) {
    let txn = format!("txn_{}", rand::random::<u32>());
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(content.to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    (status, serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null))
}

/// 发一条带自毁声明的消息，断言 200 并返回 `event_id`。
async fn send_self_destruct(app: &axum::Router, token: &str, room_id: &str, expiry_ts: i64) -> String {
    let (status, body) = send(
        app,
        token,
        room_id,
        json!({
            "msgtype": "m.text",
            "body": "this message destroys itself",
            "m.self_destruct": { "expiry_ts": expiry_ts },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "send must succeed: {body}");
    body["event_id"].as_str().expect("event_id").to_string()
}

fn now_ms() -> i64 {
    synapse_common::current_timestamp_millis()
}

/// 把调度行推到已到期。手动改 `expiry_ts` 而不是 `sleep`：sweeper 的到期判断读表，
/// 睡等真实时间会让用例在负载下变成"偶发不红"。
async fn force_due(pool: &sqlx::PgPool, event_id: &str) {
    sqlx::query("UPDATE event_self_destruct SET expiry_ts = $2 WHERE event_id = $1")
        .bind(event_id)
        .bind(now_ms() - 1)
        .execute(pool)
        .await
        .expect("force due");
}

#[tokio::test]
async fn send_schedules_and_sweeper_redacts_at_expiry() {
    let (app, state) = app().await;
    let (token, _user) = register(&app, "selfdestruct").await;
    let room_id = create_room(&app, &token).await;
    let event_id = send_self_destruct(&app, &token, &room_id, now_ms() + 60_000).await;

    let pool = state.services.database_pool();
    let row = sqlx::query("SELECT is_done, vanished_ts, retry_count FROM event_self_destruct WHERE event_id = $1")
        .bind(&event_id)
        .fetch_one(&*pool)
        .await
        .expect("发送成功后必须已有调度行（同一条事务）");
    assert!(!row.get::<bool, _>("is_done"), "刚发送的事件不该是已抹除");
    assert!(row.get::<Option<i64>, _>("vanished_ts").is_none(), "事件还在，不该标 vanished");
    assert_eq!(row.get::<i32, _>("retry_count"), 0);

    force_due(&pool, &event_id).await;
    let messaging = state.services.rooms.room_service.messaging().clone();
    let report = sweep_due(&messaging, &SelfDestructConfig::default()).await;
    assert_eq!((report.scanned, report.redacted, report.vanished), (1, 1, 0), "{report:?}");

    let redacted = sqlx::query("SELECT content, is_redacted FROM events WHERE event_id = $1")
        .bind(&event_id)
        .fetch_one(&*pool)
        .await
        .expect("event row must still exist (redaction, not deletion)");
    assert_eq!(redacted.get::<Value, _>("content"), json!({}), "到期后内容必须抹成空对象");
    assert_eq!(redacted.get::<Option<bool>, _>("is_redacted"), Some(true));

    let done = sqlx::query_scalar::<_, bool>("SELECT is_done FROM event_self_destruct WHERE event_id = $1")
        .bind(&event_id)
        .fetch_one(&*pool)
        .await
        .unwrap();
    assert!(done, "抹除成功后必须置 is_done");

    // 客户端视角：事件仍在，但内容为空 —— 与 Synapse 的 redaction 呈现一致。
    let request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/event/{event_id}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["content"], json!({}));
}

/// #20493 回归：到期前就被删掉的事件**不能**拖住同批其它事件。
#[tokio::test]
async fn vanished_event_does_not_block_the_rest() {
    let (app, state) = app().await;
    let (token, _user) = register(&app, "selfdestruct_vanished").await;
    let room_id = create_room(&app, &token).await;
    let pool = state.services.database_pool();

    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(send_self_destruct(&app, &token, &room_id, now_ms() + 60_000).await);
    }
    for id in &ids {
        force_due(&pool, id).await;
    }

    // 模拟"另一条删除路径"（不经 mark_vanished_for_events）先删掉了中间那条事件。
    sqlx::query("DELETE FROM events WHERE event_id = $1").bind(&ids[1]).execute(&*pool).await.unwrap();

    let messaging = state.services.rooms.room_service.messaging().clone();
    let report = sweep_due(&messaging, &SelfDestructConfig::default()).await;
    assert_eq!((report.scanned, report.redacted, report.vanished), (3, 2, 1), "{report:?}");

    let vanished = sqlx::query("SELECT is_done, vanished_ts FROM event_self_destruct WHERE event_id = $1")
        .bind(&ids[1])
        .fetch_one(&*pool)
        .await
        .unwrap();
    assert!(vanished.get::<Option<i64>, _>("vanished_ts").is_some(), "事件不存在时必须记 vanished_ts");
    assert!(!vanished.get::<bool, _>("is_done"), "vanished 不等于已抹除，两者要能分开统计");

    for id in [&ids[0], &ids[2]] {
        let redacted = sqlx::query_scalar::<_, Option<bool>>("SELECT is_redacted FROM events WHERE event_id = $1")
            .bind(id)
            .fetch_one(&*pool)
            .await
            .unwrap();
        assert_eq!(redacted, Some(true), "{id} 必须仍被正常抹除");
    }
}

/// 清理侧联动（计划 §5.1.6 方案 A）：retention 删除事件时同批把调度行标 vanished。
#[tokio::test]
async fn retention_cleanup_marks_schedule_vanished() {
    let (app, state) = app().await;
    let (token, _user) = register(&app, "selfdestruct_retention").await;
    let room_id = create_room(&app, &token).await;
    let event_id = send_self_destruct(&app, &token, &room_id, now_ms() + 3_600_000).await;
    let pool = state.services.database_pool();

    let retention = synapse_storage::retention::RetentionStorage::new(&pool);
    let deleted = retention.delete_local_messages_before(&room_id, now_ms() + 1).await.unwrap();
    assert!(deleted >= 1, "刚发的消息应当被保留期清理删掉");

    let row = sqlx::query("SELECT is_done, vanished_ts FROM event_self_destruct WHERE event_id = $1")
        .bind(&event_id)
        .fetch_one(&*pool)
        .await
        .unwrap();
    assert!(row.get::<Option<i64>, _>("vanished_ts").is_some(), "retention 删事件后必须把调度行标 vanished");
    assert!(!row.get::<bool, _>("is_done"));

    // 再跑一轮 sweep：这一行不能再被当成"待抹除"，也不能计入失败。
    let messaging = state.services.rooms.room_service.messaging().clone();
    let report = sweep_due(&messaging, &SelfDestructConfig::default()).await;
    assert_eq!(report.scanned, 0, "vanished 行必须已经离开到期集合：{report:?}");
    assert_eq!(report.retried, 0);
}

#[tokio::test]
async fn invalid_expiry_is_rejected_before_anything_is_written() {
    let (app, state) = app().await;
    let (token, _user) = register(&app, "selfdestruct_invalid").await;
    let room_id = create_room(&app, &token).await;
    let cap = SelfDestructConfig::default().max_self_destruct_ms;

    // 上限用例要留出请求往返的余量：服务端算的是 `expiry_ts - now_server`，而这里的
    // `now` 是客户端时钟，差 1ms 就会被当成"刚好没超"而放行。
    for (label, expiry_ts) in [("past", now_ms() - 60_000), ("beyond-cap", now_ms() + cap + 60_000)] {
        let (status, body) =
            send(&app, &token, &room_id, json!({"body": "x", "m.self_destruct": {"expiry_ts": expiry_ts}})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");
        assert_eq!(body["errcode"], json!("M_BAD_JSON"), "{label}");
    }

    // 非整数形态与"空声明"都必须 400，而不是被静默忽略。
    for (label, value) in
        [("string", json!("tomorrow")), ("float", json!(1.5)), ("missing-expiry", json!({})), ("null", json!(null))]
    {
        let content = json!({ "body": "x", "m.self_destruct": value });
        let (status, body) = send(&app, &token, &room_id, content).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");
    }

    let scheduled = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM event_self_destruct")
        .fetch_one(&*state.services.database_pool())
        .await
        .unwrap();
    assert_eq!(scheduled, 0, "被拒的请求不能留下调度行");
}

#[tokio::test]
async fn state_events_cannot_declare_self_destruct() {
    let (app, _state) = app().await;
    let (token, _user) = register(&app, "selfdestruct_state").await;
    let room_id = create_room(&app, &token).await;

    // 三条写入入口各自独立实现（`send_state_event` / `put_state_event` /
    // `put_state_event_no_key`，后者同时承载 `put_power_levels`），必须逐条守住 ——
    // 只堵一条，客户端换个动词就能把房间状态写成"到期自毁"。
    let body = json!({ "topic": "t", "m.self_destruct": { "expiry_ts": now_ms() + 60_000 } }).to_string();
    for (label, method, uri) in [
        ("PUT no-key", "PUT", format!("/_matrix/client/v3/rooms/{room_id}/state/m.room.topic/")),
        ("PUT with-key", "PUT", format!("/_matrix/client/v3/rooms/{room_id}/state/m.room.topic/some-key")),
        ("POST", "POST", format!("/_matrix/client/v3/rooms/{room_id}/state/m.room.topic")),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(body.clone()))
            .unwrap();
        let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{label}: 状态事件带自毁必须 403");
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["errcode"], json!("M_FORBIDDEN"), "{label}");
    }
}

#[tokio::test]
async fn disabled_server_rejects_self_destruct_instead_of_ignoring_it() {
    let (app, _state) = super::setup_fresh_test_app_with_config(|container| {
        super::config_mut(container).self_destruct.enabled = false;
    })
    .await
    .expect("fresh test app setup panics on infrastructure failure, so it is always Some");
    let (token, _user) = register(&app, "selfdestruct_disabled").await;
    let room_id = create_room(&app, &token).await;

    let (status, body) =
        send(&app, &token, &room_id, json!({"body": "x", "m.self_destruct": {"expiry_ts": now_ms() + 60_000}})).await;
    // 拒绝而不是"存下来永不过期"：后者会让客户端以为消息会自毁。
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["errcode"], json!("M_FORBIDDEN"));
}
