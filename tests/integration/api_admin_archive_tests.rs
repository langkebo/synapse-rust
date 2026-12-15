//! ARCH-04 F3：事件归档管理 HTTP 端点回归测试。
//!
//! 覆盖只读状态/清单查询、RBAC 归类、受控触发 fail-closed（enabled /
//! http_trigger_enabled 均默认关闭）以及触发后的审计写入。

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;

const STATUS_PATH: &str = "/_synapse/admin/v1/archive/status";
const MANIFESTS_PATH: &str = "/_synapse/admin/v1/archive/manifests";
const RUN_PATH: &str = "/_synapse/admin/v1/archive/run";

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    request_id: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    if let Some(request_id) = request_id {
        builder = builder.header("X-Request-Id", request_id);
    }
    let request = builder.body(Body::empty()).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
    (status, body)
}

async fn insert_manifest(pool: &PgPool, room_id: &str, status: &str, started_ts: i64) -> i64 {
    sqlx::query_scalar(
        r#"INSERT INTO event_archive_manifests (room_id, cutoff_ts, object_key, format, status, started_ts)
           VALUES ($1, 1000, $2, 'ndjson.zst', $3, $4)
           RETURNING id"#,
    )
    .bind(room_id)
    .bind(format!("archive/{room_id}.ndjson.zst"))
    .bind(status)
    .bind(started_ts)
    .fetch_one(pool)
    .await
    .expect("insert test manifest")
}

#[tokio::test]
async fn archive_read_endpoints_report_status_and_manifests() {
    let (app, pool, _cache) = super::setup_fresh_test_app_with_pool().await;
    let (admin_token, _admin_username) = super::get_admin_token(&app).await;

    // 默认配置：归档关闭、dry-run 开启、HTTP 触发关闭，空表计数全 0。
    let (status, body) = send(&app, "GET", STATUS_PATH, Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "status body: {body}");
    assert_eq!(body["enabled"], json!(false));
    assert_eq!(body["dry_run"], json!(true));
    assert_eq!(body["backend"], json!("local"));
    assert_eq!(body["http_trigger_enabled"], json!(false));
    assert_eq!(body["pending_manifests"], json!(0));
    assert_eq!(body["failed_manifests"], json!(0));
    assert_eq!(body["lag_seconds"], json!(0.0));
    assert_eq!(body["manifest_counts"]["exporting"], json!(0));
    assert_eq!(body["manifest_counts"]["deleted"], json!(0));

    let (status, body) = send(&app, "GET", MANIFESTS_PATH, Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "manifests body: {body}");
    assert!(body["manifests"].as_array().expect("manifests array").is_empty());
    assert_eq!(body["total"], json!(0));
    assert!(body["next_batch"].is_null());

    // 种子：一个活跃 exporting、一个 failed 终态。
    let now = synapse_common::current_timestamp_millis();
    let room_id = format!("!arch_http_{}:test.com", uuid::Uuid::new_v4().simple());
    let failed_room = format!("!arch_http_failed_{}:test.com", uuid::Uuid::new_v4().simple());
    let manifest_id = insert_manifest(&pool, &room_id, "exporting", now - 10_000).await;
    let failed_id = insert_manifest(&pool, &failed_room, "failed", now - 30_000).await;

    let (status, body) = send(&app, "GET", STATUS_PATH, Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "status body: {body}");
    assert_eq!(body["pending_manifests"], json!(1));
    assert_eq!(body["failed_manifests"], json!(1));
    assert_eq!(body["manifest_counts"]["exporting"], json!(1));
    assert_eq!(body["manifest_counts"]["failed"], json!(1));
    let lag = body["lag_seconds"].as_f64().expect("lag number");
    assert!(lag >= 9.0, "oldest active manifest should be ~10s old, got {lag}");
    assert!(lag < 120.0, "terminal failed manifest must not drive lag, got {lag}");

    // 过滤查询：按房间、按状态、空串视作未指定。
    let (status, body) =
        send(&app, "GET", &format!("{MANIFESTS_PATH}?room_id={room_id}"), Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "filter body: {body}");
    let manifests = body["manifests"].as_array().expect("manifests array");
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0]["id"], json!(manifest_id));
    assert_eq!(manifests[0]["room_id"], json!(room_id));
    assert_eq!(manifests[0]["status"], json!("exporting"));
    assert_eq!(body["total"], json!(1));
    assert!(body["next_batch"].is_null());

    let (status, body) =
        send(&app, "GET", &format!("{MANIFESTS_PATH}?status=failed&limit=10"), Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "status filter body: {body}");
    assert_eq!(body["total"], json!(1));
    let manifests = body["manifests"].as_array().expect("manifests array");
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0]["id"], json!(failed_id));

    let (status, body) =
        send(&app, "GET", &format!("{MANIFESTS_PATH}?room_id=&status=&limit=10"), Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "blank filter body: {body}");
    assert_eq!(body["total"], json!(2));

    // 单条查询：存在返回 manifest，不存在 404。
    let (status, body) = send(&app, "GET", &format!("{MANIFESTS_PATH}/{manifest_id}"), Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "manifest body: {body}");
    assert_eq!(body["id"], json!(manifest_id));
    assert_eq!(body["room_id"], json!(room_id));

    let (status, _body) =
        send(&app, "GET", &format!("{MANIFESTS_PATH}/9223372036854775807"), Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 参数校验：非法 status / 非法 limit / 未知参数均 400。
    let (status, body) = send(&app, "GET", &format!("{MANIFESTS_PATH}?status=bogus"), Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bogus status body: {body}");
    let (status, body) = send(&app, "GET", &format!("{MANIFESTS_PATH}?limit=abc"), Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bad limit body: {body}");
    let (status, body) = send(&app, "GET", &format!("{MANIFESTS_PATH}?unexpected=1"), Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown param body: {body}");
}

#[tokio::test]
async fn archive_rbac_separates_read_and_trigger_permissions() {
    let (app, _pool, _cache) = super::setup_fresh_test_app_with_pool().await;

    // 未认证一律 401。
    let (status, _body) = send(&app, "GET", STATUS_PATH, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _body) = send(&app, "POST", RUN_PATH, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // auditor 没有归档读取授权。
    let (auditor_token, _auditor) = super::get_admin_token_with_role(&app, "auditor").await;
    let (status, _body) = send(&app, "GET", STATUS_PATH, Some(&auditor_token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 普通 admin 可读，但受控触发仅 super_admin（写路径特权守卫）。
    let (admin_token, _admin) = super::get_admin_token(&app).await;
    let (status, _body) = send(&app, "GET", STATUS_PATH, Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = send(&app, "POST", RUN_PATH, Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "admin trigger body: {body}");

    // super_admin 可读，但默认 enabled=false 时触发 fail-closed 返回 409。
    let (super_token, _super_admin) = super::get_super_admin_token(&app).await;
    let (status, _body) = send(&app, "GET", STATUS_PATH, Some(&super_token), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = send(&app, "POST", RUN_PATH, Some(&super_token), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "disabled trigger body: {body}");
    assert_eq!(body["errcode"], json!("M_UNKNOWN"));
}

#[tokio::test]
async fn archive_run_requires_http_trigger_flag_even_when_enabled() {
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.retention.archive.enabled = true;
        config.retention.archive.dry_run = true;
        config.retention.archive.http_trigger_enabled = false;
    })
    .await;
    let (super_token, _super_admin) = super::get_super_admin_token(&app).await;

    let (status, body) = send(&app, "GET", STATUS_PATH, Some(&super_token), None).await;
    assert_eq!(status, StatusCode::OK, "status body: {body}");
    assert_eq!(body["enabled"], json!(true));
    assert_eq!(body["http_trigger_enabled"], json!(false));

    let (status, body) = send(&app, "POST", RUN_PATH, Some(&super_token), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "trigger disabled body: {body}");
    assert_eq!(body["errcode"], json!("M_UNKNOWN"));
    assert!(
        body["error"].as_str().unwrap_or_default().contains("http_trigger_enabled"),
        "conflict must name the disabled flag: {body}"
    );
}

#[tokio::test]
async fn archive_run_executes_dry_run_cycle_and_writes_audit_event() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let archive_dir = temp_dir.path().join("archive");
    let (app, state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.retention.archive.enabled = true;
        config.retention.archive.dry_run = true;
        config.retention.archive.http_trigger_enabled = true;
        config.retention.archive.local_dir = archive_dir.to_string_lossy().into_owned();
        config.retention.archive.batch_size = 10;
        config.retention.archive.max_rooms_per_cycle = 10;
    })
    .await;
    let (super_token, super_username) = super::get_super_admin_token(&app).await;

    let (status, body) = send(&app, "POST", RUN_PATH, Some(&super_token), Some("arch04-run-test")).await;
    assert_eq!(status, StatusCode::OK, "run body: {body}");
    assert_eq!(body["started"], json!(true));
    assert_eq!(body["dry_run"], json!(true));
    assert_eq!(body["processed_rooms"], json!(0));
    assert_eq!(body["exported_rows"], json!(0));
    assert_eq!(body["exported_bytes"], json!(0));
    assert_eq!(body["deleted_rows"], json!(0));
    assert_eq!(body["failed_rooms"], json!(0));
    assert!(!archive_dir.exists(), "dry-run must not write archive objects");

    // 审计事件：action/资源/操作者/请求 ID 与 dry_run 明细。
    let pool = state.services.database_pool();
    let (actor_id, resource_type, resource_id, request_id, details): (String, String, String, Option<String>, Value) =
        sqlx::query_as(
            r#"SELECT actor_id, resource_type, resource_id, request_id, details
           FROM audit_events
           WHERE action = 'admin.archive.run'"#,
        )
        .fetch_one(&*pool)
        .await
        .expect("archive run audit event");
    assert!(actor_id.starts_with(&format!("@{super_username}:")), "unexpected actor_id: {actor_id}");
    assert_eq!(resource_type, "archive");
    assert_eq!(resource_id, "events");
    assert_eq!(request_id.as_deref(), Some("arch04-run-test"));
    assert_eq!(details["dry_run"], json!(true));
    assert_eq!(details["processed_rooms"], json!(0));
    assert_eq!(details["deleted_rows"], json!(0));
}
