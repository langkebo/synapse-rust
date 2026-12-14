#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! NEW-09 第五波 1/3 —— `media_quota` 端点族的**真 HTTP 往返**。
//!
//! `tests/unit/media_quota_shape_only_tests.rs` 只断言自己构造的字面量，改坏
//! `routes/media/quota.rs` 或 `media_domain_service` 都不会红。本文件打真 router：
//!
//! * `GET /_matrix/media/v1/quota/check` ——
//!   `{limit, used, remaining, unlimited, limit_source, max_file_size, rule, user{…}, server{…}}`
//! * `GET /_matrix/media/v1/quota/stats` ——
//!   `{user_id, storage_bytes, media_count, limit_bytes, unlimited, limit_source,
//!   effective_limit_bytes, max_file_size, statistics, server{…}}`
//! * `GET /_matrix/media/v1/quota/alerts` —— `{alerts: [...]}`
//! * `POST /_matrix/media/v3/delete/{server}/{media_id}` —— 只能删**自己的**媒体
//!
//! ⚠️ **quota 只挂在 legacy v1 前缀**（`/_matrix/media/v1/quota/*`），**不在**现代
//! `/_matrix/client/v1/media/` 下 —— 这不是笔误：`routes/media/mod.rs` 的单测
//! `test_media_nested_router_boundaries` 用 `v1_only_paths = ["/_matrix/media/v1/quota/check"]`
//! 显式钉住了这个边界。写成本文件的 v1 路径才能打到；用现代前缀会 404 `M_UNRECOGNIZED`。
//!
//! 主干不是"三个端点各返回 200"，而是**额度账要能对上**：上传后 `used` 涨、`stats.storage_bytes`
//! 与 `check.used` **必须相等**（两个端点各算一遍，算错就会让配额显示与实际占用分叉），
//! 删除后 `used` 回落。只断言状态码的话，"`used` 永远返回 0"这种缺陷照样绿。

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;

fn get(uri: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

fn post_json(uri: &str, token: &str, body: &Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn upload(uri: &str, token: &str, bytes: Vec<u8>) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/octet-stream")
        .body(Body::from(bytes))
        .unwrap()
}

async fn call(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn register(app: &axum::Router, username: &str) -> String {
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
    let (status, value) = call(app, request).await;
    assert_eq!(status, StatusCode::OK, "注册必须是 200：{value}");
    value["access_token"].as_str().expect("注册必须返回 access_token").to_string()
}

const CHECK: &str = "/_matrix/media/v1/quota/check";
const STATS: &str = "/_matrix/media/v1/quota/stats";

async fn used_bytes(app: &axum::Router, token: &str) -> i64 {
    let (status, value) = call(app, get(CHECK, token)).await;
    assert_eq!(status, StatusCode::OK, "quota/check 必须 200：{value}");
    value["used"].as_i64().unwrap_or_else(|| panic!("check 必须带数值 used：{value}"))
}

/// `check` 的算术必须自洽：`remaining == limit - used`（`used >= limit` 时 `remaining` 是 0）；
/// `limit == 0`（不限额）时 `remaining` 必须是 `null`，且 `unlimited == true`。
#[tokio::test]
async fn quota_check_reports_consistent_math() {
    let app = super::setup_fresh_test_app().await;
    let token = register(&app, "quota_math_user").await;

    let (status, check) = call(&app, get(CHECK, &token)).await;
    assert_eq!(status, StatusCode::OK, "quota/check 必须 200：{check}");

    let limit = check["limit"].as_i64().unwrap_or_else(|| panic!("必须带数值 limit：{check}"));
    let used = check["used"].as_i64().unwrap_or_else(|| panic!("必须带数值 used：{check}"));

    assert!(limit >= 0, "limit 不能是负数（0 表示**不限额**，校验处靠 `if max_storage > 0` 才拦）：{check}");
    assert!(used >= 0, "已用字节不能是负数：{check}");

    // 契约核心：`unlimited` 是**显式**布尔，客户端据此判断"不限"，不再靠 `limit <= 0`。
    let unlimited = check["unlimited"].as_bool().unwrap_or_else(|| panic!("必须带布尔 unlimited：{check}"));
    assert_eq!(unlimited, limit == 0, "unlimited 必须与 limit == 0 一致：{check}");

    // `limit_source` 说明生效的是哪一侧上限（合成后的有效值来自 user/server/none）。
    let source = check["limit_source"].as_str().unwrap_or_else(|| panic!("必须带 limit_source：{check}"));
    assert!(
        matches!(source, "user" | "server" | "none"),
        "limit_source 只能是 user/server/none，实际 {source}：{check}"
    );
    assert_eq!(source == "none", unlimited, "只有两侧都不限时 limit_source 才是 none：{check}");

    // `max_file_size` 是单文件上限（0 表示不限），与存储上限分开。
    let max_file_size = check["max_file_size"].as_i64().unwrap_or_else(|| panic!("必须带 max_file_size：{check}"));
    assert!(max_file_size >= 0, "max_file_size 不能是负数：{check}");

    // 两侧明细必须都在，否则前端无法区分"谁在限制我"。
    assert!(check["user"]["limit"].is_i64(), "必须带 user.limit 明细：{check}");
    assert!(check["server"]["limit"].is_i64(), "必须带 server.limit 明细：{check}");
    assert!(check["server"]["used"].is_i64(), "必须带 server.used 明细：{check}");
    assert!(check["server"]["max_file_size"].is_i64(), "必须带 server.max_file_size：{check}");
    assert!(check["server"]["unlimited"].is_boolean(), "必须带 server.unlimited：{check}");

    if limit == 0 {
        // `limit == 0` 是"不限额"（上传实际能成功，见主干用例）。此时 remaining 报 `null`
        // 而不是 0，否则客户端会把 0 显示成"空间已满"（审计 NEW-16 裁决）。
        assert!(check["remaining"].is_null(), "不限额时 remaining 必须为 null（不是 0）：{check}");
    } else {
        let remaining = check["remaining"].as_i64().unwrap_or_else(|| panic!("必须带数值 remaining：{check}"));
        let expected = if used >= limit { 0 } else { limit - used };
        assert_eq!(remaining, expected, "remaining 必须等于 limit-used（算错会让客户端误判剩余空间）：{check}");
    }
    assert!(
        check["rule"].as_str().is_some_and(|rule| !rule.is_empty()),
        "必须说明命中的配额规则（客户端拿它提示用户）：{check}"
    );
}

/// 主干：上传 → `used` 涨 → `stats.storage_bytes` 与 `check.used` **一致** → 删除 → `used` 回落。
#[tokio::test]
async fn upload_then_delete_keeps_quota_accounting_consistent() {
    let app = super::setup_fresh_test_app().await;
    let token = register(&app, "quota_chain_user").await;
    let baseline = used_bytes(&app, &token).await;

    // 上传 1024 字节（额度账按字节算，别用 1 字节 —— 否则"少算一个字节"的缺陷测不出来）
    let payload = vec![0x41u8; 1024];
    let (status, uploaded) =
        call(&app, upload("/_matrix/media/v3/upload?filename=quota-probe.bin", &token, payload)).await;
    assert_eq!(status, StatusCode::OK, "上传必须 200：{uploaded}");
    let content_uri =
        uploaded["content_uri"].as_str().unwrap_or_else(|| panic!("上传必须返回 content_uri：{uploaded}"));
    let (server, media_id) = content_uri
        .strip_prefix("mxc://")
        .and_then(|rest| rest.split_once('/'))
        .unwrap_or_else(|| panic!("content_uri 必须是 mxc://server/id：{content_uri}"));

    // used 必须涨至少 1024
    let after_upload = used_bytes(&app, &token).await;
    assert!(
        after_upload >= baseline + 1024,
        "上传 1024 字节后 used 必须至少涨 1024（baseline={baseline}, after={after_upload}）"
    );

    // 两个端点各算一遍：`stats.storage_bytes` 与 `check.user.used` 同为"用户自身用量"，必须相等。
    // （`check.used` 是**与生效上限同维度**的值：服务端上限生效时它是全站用量，故不与之直接比较。）
    let (status, check) = call(&app, get(CHECK, &token)).await;
    assert_eq!(status, StatusCode::OK, "quota/check 必须 200：{check}");
    let user_used = check["user"]["used"].as_i64().unwrap_or_else(|| panic!("check 必须带 user.used：{check}"));

    let (status, stats) = call(&app, get(STATS, &token)).await;
    assert_eq!(status, StatusCode::OK, "quota/stats 必须 200：{stats}");
    assert_eq!(
        stats["storage_bytes"].as_i64(),
        Some(user_used),
        "stats.storage_bytes 必须与 check.user.used 相等（用户自身用量不能各算一套）：{stats}"
    );
    assert!(stats["media_count"].as_i64().unwrap_or(0) >= 1, "上传后 media_count 至少是 1：{stats}");

    // stats 也要给出"实际会卡住上传"的合成上限与显式 `unlimited`，不能只报用户级 limit。
    let effective = stats["effective_limit_bytes"]
        .as_i64()
        .unwrap_or_else(|| panic!("stats 必须带 effective_limit_bytes：{stats}"));
    let stats_unlimited = stats["unlimited"].as_bool().unwrap_or_else(|| panic!("stats 必须带布尔 unlimited：{stats}"));
    assert_eq!(stats_unlimited, effective == 0, "stats.unlimited 必须与 effective_limit_bytes == 0 一致：{stats}");
    assert!(stats["server"]["limit"].is_i64(), "stats 必须带 server.limit 明细：{stats}");

    // 删除自己的媒体 → used 必须回落
    let delete_uri = format!("/_matrix/media/v3/delete/{server}/{media_id}");
    let (status, deleted) = call(&app, post_json(&delete_uri, &token, &json!({}))).await;
    assert_eq!(status, StatusCode::OK, "删除自己的媒体必须 200：{deleted}");
    assert_eq!(deleted["deleted"], true, "{deleted}");

    let after_delete = used_bytes(&app, &token).await;
    assert_eq!(
        after_delete, baseline,
        "删除后 used 必须回到 baseline（{baseline}），实际 {after_delete} —— 不回落说明额度账只加不减"
    );
}

/// `alerts` 的空态必须是 `[]`（不是 `null`：客户端按数组解，null 会让告警列表崩）。
#[tokio::test]
async fn quota_alerts_empty_state_is_an_array() {
    let app = super::setup_fresh_test_app().await;
    let token = register(&app, "quota_alert_user").await;

    let (status, value) = call(&app, get("/_matrix/media/v1/quota/alerts", &token)).await;
    assert_eq!(status, StatusCode::OK, "quota/alerts 必须 200：{value}");
    let alerts = value["alerts"].as_array().unwrap_or_else(|| panic!("alerts 必须是数组：{value}"));
    assert!(alerts.is_empty(), "全新用户的告警列表应为空：{value}");
}

/// 别人上传的媒体不能删 —— 403（访问控制不是参数校验）。
#[tokio::test]
async fn delete_other_users_media_is_forbidden() {
    let app = super::setup_fresh_test_app().await;
    let owner = register(&app, "quota_owner_user").await;
    let intruder = register(&app, "quota_intruder_user").await;

    let (status, uploaded) =
        call(&app, upload("/_matrix/media/v3/upload?filename=owned.bin", &owner, vec![0x42u8; 64])).await;
    assert_eq!(status, StatusCode::OK, "上传必须 200：{uploaded}");
    let content_uri = uploaded["content_uri"].as_str().expect("必须返回 content_uri");
    let (server, media_id) = content_uri
        .strip_prefix("mxc://")
        .and_then(|rest| rest.split_once('/'))
        .unwrap_or_else(|| panic!("content_uri 必须是 mxc://server/id：{content_uri}"));

    let delete_uri = format!("/_matrix/media/v3/delete/{server}/{media_id}");
    let (status, denied) = call(&app, post_json(&delete_uri, &intruder, &json!({}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "删别人的媒体必须 403：{denied}");
    assert_eq!(denied["errcode"], "M_FORBIDDEN", "errcode：{denied}");
}

/// 未认证访问 `quota/check` ⇒ 401（额度是按用户算的，不能匿名查）。
#[tokio::test]
async fn quota_requires_authentication() {
    let app = super::setup_fresh_test_app().await;

    let request = Request::builder().method("GET").uri(CHECK).body(Body::empty()).unwrap();
    let (status, value) = call(&app, request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "未认证必须 401：{value}");
    let errcode = value["errcode"].as_str().unwrap_or_default();
    assert!(errcode.starts_with("M_"), "必须带 Matrix errcode：{value}");
}

// ---------------------------------------------------------------------------
// P1-2：`/_synapse/admin/v1/media*` —— quarantine / protect / quota / 越权
// ---------------------------------------------------------------------------

const ADMIN_MEDIA: &str = "/_synapse/admin/v1/media";

/// 上传一段媒体并返回 `(server_name, media_id)`。
async fn upload_media(app: &axum::Router, token: &str, name: &str, bytes: usize) -> (String, String) {
    let uri = format!("/_matrix/media/v3/upload?filename={name}");
    let (status, uploaded) = call(app, upload(&uri, token, vec![0x43u8; bytes])).await;
    assert_eq!(status, StatusCode::OK, "上传必须 200：{uploaded}");
    let content_uri = uploaded["content_uri"].as_str().unwrap_or_else(|| panic!("必须返回 content_uri：{uploaded}"));
    let (server, media_id) = content_uri
        .strip_prefix("mxc://")
        .and_then(|rest| rest.split_once('/'))
        .unwrap_or_else(|| panic!("content_uri 必须是 mxc://server/id：{content_uri}"));
    (server.to_string(), media_id.to_string())
}

fn admin_post(uri: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

fn admin_delete(uri: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method("DELETE")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

async fn media_info(app: &axum::Router, admin: &str, server: &str, media_id: &str) -> Value {
    let (status, info) = call(app, get(&format!("{ADMIN_MEDIA}/{server}/{media_id}"), admin)).await;
    assert_eq!(status, StatusCode::OK, "读取媒体信息必须 200：{info}");
    info
}

/// quarantine 幂等：重复隔离仍 200，且 `media_metadata.quarantine_status` 保持
/// `quarantined`（用 GET 回读，而不是只看写请求的状态码）。
#[tokio::test]
async fn admin_quarantine_is_idempotent_and_visible_in_media_info() {
    let app = super::setup_fresh_test_app().await;
    let user = register(&app, "admin_quarantine_user").await;
    let (admin, _admin_name) = super::get_admin_token(&app).await;
    let (server, media_id) = upload_media(&app, &user, "quarantine-probe.bin", 128).await;

    let before = media_info(&app, &admin, &server, &media_id).await;
    assert_eq!(before["quarantined"], false, "新上传的媒体不应被隔离：{before}");

    let quarantine = format!("{ADMIN_MEDIA}/quarantine/{server}/{media_id}");
    let (status, first) = call(&app, admin_post(&quarantine, &admin)).await;
    assert_eq!(status, StatusCode::OK, "首次隔离必须 200：{first}");
    assert!(first["stream_id"].as_i64().is_some_and(|id| id > 0), "必须返回审计流 id：{first}");

    let after_first = media_info(&app, &admin, &server, &media_id).await;
    assert_eq!(after_first["quarantined"], true, "隔离后回读必须是 quarantined：{after_first}");

    // 重复隔离：200 且状态不变（不是 409，也不是把状态翻回去）。
    let (status, second) = call(&app, admin_post(&quarantine, &admin)).await;
    assert_eq!(status, StatusCode::OK, "重复隔离必须仍 200（幂等）：{second}");
    let after_second = media_info(&app, &admin, &server, &media_id).await;
    assert_eq!(after_second["quarantined"], true, "重复隔离把状态改坏了：{after_second}");

    // 审计流必须忠实记录两次操作（幂等不等于"吞掉第二次审计"）。
    let (status, changes) =
        call(&app, get(&format!("/_synapse/admin/v1/quarantine_media/{media_id}/changes"), &admin)).await;
    assert_eq!(status, StatusCode::OK, "隔离变更流必须 200：{changes}");
    let actions: Vec<&str> = changes["changes"]
        .as_array()
        .expect("changes 必须是数组")
        .iter()
        .filter_map(|c| c["change_type"].as_str())
        .collect();
    assert_eq!(
        actions.iter().filter(|action| **action == "quarantine").count(),
        2,
        "两次隔离必须各留一条审计：{changes}"
    );

    // unquarantine 回到空状态，并且同样可见。
    let (status, _unquarantined) =
        call(&app, admin_post(&format!("{ADMIN_MEDIA}/unquarantine/{server}/{media_id}"), &admin)).await;
    assert_eq!(status, StatusCode::OK, "解隔离必须 200");
    let after_release = media_info(&app, &admin, &server, &media_id).await;
    assert_eq!(after_release["quarantined"], false, "解隔离后必须恢复可取用：{after_release}");
}

/// protect 幂等：重复保护仍 200，媒体保持可取用（`protected` 不是 `quarantined`）。
#[tokio::test]
async fn admin_protect_is_idempotent_and_keeps_media_available() {
    let app = super::setup_fresh_test_app().await;
    let user = register(&app, "admin_protect_user").await;
    let (admin, _admin_name) = super::get_admin_token(&app).await;
    let (server, media_id) = upload_media(&app, &user, "protect-probe.bin", 96).await;

    let protect = format!("{ADMIN_MEDIA}/protect/{server}/{media_id}");
    for attempt in 1..=3 {
        let (status, body) = call(&app, admin_post(&protect, &admin)).await;
        assert_eq!(status, StatusCode::OK, "第 {attempt} 次保护必须 200：{body}");
        assert!(body["stream_id"].as_i64().is_some_and(|id| id > 0), "必须返回审计流 id：{body}");
    }

    let info = media_info(&app, &admin, &server, &media_id).await;
    assert_eq!(info["quarantined"], false, "protected 不能被当成 quarantined：{info}");

    // 保护中的媒体仍然可以下载（保护只是禁止删除/清理）。
    let (status, _bytes) = call(&app, get(&format!("/_matrix/media/v3/download/{server}/{media_id}"), &user)).await;
    assert_eq!(status, StatusCode::OK, "protected 媒体必须仍可下载");

    // 审计流里三次 protect 都要在。
    let (status, changes) =
        call(&app, get(&format!("/_synapse/admin/v1/quarantine_media/{media_id}/changes"), &admin)).await;
    assert_eq!(status, StatusCode::OK);
    let protects =
        changes["changes"].as_array().expect("数组").iter().filter(|change| change["change_type"] == "protect").count();
    assert_eq!(protects, 3, "三次 protect 必须各留一条审计：{changes}");
}

/// 不存在的媒体：quarantine / unquarantine / protect 一律 404 `M_NOT_FOUND`，
/// 且不得留下指向不存在媒体的审计行（旧实现返回 200 + 孤儿审计）。
#[tokio::test]
async fn admin_quarantine_unknown_media_is_404_without_orphan_audit_rows() {
    let app = super::setup_fresh_test_app().await;
    let (admin, _admin_name) = super::get_admin_token(&app).await;
    let server = "matrix.test";
    let media_id = "p12-does-not-exist";

    for (path, what) in [
        (format!("{ADMIN_MEDIA}/quarantine/{server}/{media_id}"), "quarantine"),
        (format!("{ADMIN_MEDIA}/unquarantine/{server}/{media_id}"), "unquarantine"),
        (format!("{ADMIN_MEDIA}/protect/{server}/{media_id}"), "protect"),
    ] {
        let (status, body) = call(&app, admin_post(&path, &admin)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{what} 不存在的媒体必须 404：{body}");
        assert_eq!(body["errcode"], "M_NOT_FOUND", "{what} errcode：{body}");
        assert!(body["error"].as_str().is_some_and(|error| !error.is_empty()), "{what} 必须带非空 error：{body}");
    }

    let (status, changes) =
        call(&app, get(&format!("/_synapse/admin/v1/quarantine_media/{media_id}/changes"), &admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(changes["changes"], json!([]), "失败的隔离不能留下孤儿审计行：{changes}");
}

/// `/media/{server_name}/{media_id}` 必须按 server 收敛：外站 server_name + 本地
/// media_id 不能解析成本地媒体（否则 `DELETE /media/attacker.example/<local>` 会删本地文件）。
#[tokio::test]
async fn admin_media_paths_are_scoped_to_the_local_server() {
    let app = super::setup_fresh_test_app().await;
    let user = register(&app, "admin_media_scope_user").await;
    let (admin, _admin_name) = super::get_admin_token(&app).await;
    let (server, media_id) = upload_media(&app, &user, "scope-probe.bin", 64).await;
    let foreign = "attacker.example";

    let (status, body) = call(&app, get(&format!("{ADMIN_MEDIA}/{foreign}/{media_id}"), &admin)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "外站路径不能读到本地媒体：{body}");
    assert_eq!(body["errcode"], "M_NOT_FOUND");

    let (status, body) = call(&app, admin_delete(&format!("{ADMIN_MEDIA}/{foreign}/{media_id}"), &admin)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "外站路径不能删本地媒体：{body}");

    let (status, body) =
        call(&app, admin_post(&format!("{ADMIN_MEDIA}/quarantine/{foreign}/{media_id}"), &admin)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "外站路径不能隔离本地媒体：{body}");

    // 副作用回读：本地媒体还在、也没被隔离。
    let (status, _bytes) = call(&app, get(&format!("/_matrix/media/v3/download/{server}/{media_id}"), &user)).await;
    assert_eq!(status, StatusCode::OK, "越权的 DELETE 把本地媒体删掉了");
    let info = media_info(&app, &admin, &server, &media_id).await;
    assert_eq!(info["quarantined"], false, "越权的 quarantine 改到了本地媒体：{info}");
}

/// `GET /_synapse/admin/v1/media/quota` 的字段必须是数值，且随上传增长。
#[tokio::test]
async fn admin_media_quota_reports_typed_totals_and_tracks_uploads() {
    let app = super::setup_fresh_test_app().await;
    let user = register(&app, "admin_media_quota_user").await;
    let (admin, _admin_name) = super::get_admin_token(&app).await;

    let (status, before) = call(&app, get(&format!("{ADMIN_MEDIA}/quota"), &admin)).await;
    assert_eq!(status, StatusCode::OK, "media/quota 必须 200：{before}");
    let total_size = before["total_size"].as_i64().unwrap_or_else(|| panic!("total_size 必须是整数：{before}"));
    let total_count = before["total_count"].as_i64().unwrap_or_else(|| panic!("total_count 必须是整数：{before}"));
    assert!(total_size >= 0 && total_count >= 0, "配额统计不能为负：{before}");

    upload_media(&app, &user, "quota-tracking.bin", 2048).await;

    let (status, after) = call(&app, get(&format!("{ADMIN_MEDIA}/quota"), &admin)).await;
    assert_eq!(status, StatusCode::OK);
    let after_size = after["total_size"].as_i64().expect("total_size");
    let after_count = after["total_count"].as_i64().expect("total_count");
    assert!(after_size >= total_size + 2048, "上传 2048 字节后 total_size 必须至少涨 2048：{before} -> {after}");
    assert_eq!(after_count, total_count + 1, "上传一条媒体 total_count 必须 +1：{before} -> {after}");
}

/// 非 admin 用户对 media 管理端点必须 403（`M_FORBIDDEN` + 非空 error），且无副作用。
#[tokio::test]
async fn non_admin_cannot_quarantine_or_protect() {
    let app = super::setup_fresh_test_app().await;
    let user = register(&app, "admin_media_intruder").await;
    let (admin, _admin_name) = super::get_admin_token(&app).await;
    let (server, media_id) = upload_media(&app, &user, "intruder-probe.bin", 32).await;

    for (request, what) in [
        (admin_post(&format!("{ADMIN_MEDIA}/quarantine/{server}/{media_id}"), &user), "quarantine"),
        (admin_post(&format!("{ADMIN_MEDIA}/protect/{server}/{media_id}"), &user), "protect"),
        (admin_delete(&format!("{ADMIN_MEDIA}/{server}/{media_id}"), &user), "delete"),
        (get(&format!("{ADMIN_MEDIA}/quota"), &user), "quota"),
    ] {
        let (status, body) = call(&app, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "普通用户 {what} 必须 403：{body}");
        assert_eq!(body["errcode"], "M_FORBIDDEN", "{what} errcode：{body}");
        assert!(body["error"].as_str().is_some_and(|error| !error.is_empty()), "{what} 必须带非空 error：{body}");
    }

    let info = media_info(&app, &admin, &server, &media_id).await;
    assert_eq!(info["quarantined"], false, "越权 quarantine 生效了：{info}");
    assert_eq!(info["media_id"], media_id, "越权 delete 生效了：{info}");
}

/// 媒体列表分页：`next_batch` 必须是可续传游标，翻页不重复不丢行。
#[tokio::test]
async fn admin_media_list_pagination_is_cursor_stable() {
    let app = super::setup_fresh_test_app().await;
    let user = register(&app, "admin_media_page_user").await;
    let (admin, _admin_name) = super::get_admin_token(&app).await;

    for index in 0..3 {
        upload_media(&app, &user, &format!("page-{index}.bin"), 16).await;
    }

    let (status, page1) = call(&app, get(&format!("{ADMIN_MEDIA}?limit=1"), &admin)).await;
    assert_eq!(status, StatusCode::OK, "媒体列表必须 200：{page1}");
    let first_page = page1["media"].as_array().expect("media 必须是数组");
    assert_eq!(first_page.len(), 1, "limit=1 必须只回 1 条：{page1}");
    let next_batch = page1["next_batch"].as_str().unwrap_or_else(|| panic!("必须返回 next_batch 游标：{page1}"));

    let (status, page2) = call(&app, get(&format!("{ADMIN_MEDIA}?limit=1&from={next_batch}"), &admin)).await;
    assert_eq!(status, StatusCode::OK, "游标翻页必须 200：{page2}");
    let second_page = page2["media"].as_array().expect("media 必须是数组");
    assert_eq!(second_page.len(), 1, "游标应翻到第二页：{page2}");
    assert_ne!(first_page[0]["media_id"], second_page[0]["media_id"], "游标翻页返回了重复行：{page1} vs {page2}");

    // `total` 必须是**全量**条数，与 limit / 游标无关。旧实现用 `media.len()` 当
    // total，于是 limit=1 时 total 恒为 1，管理端算总页数永远是 1 页。
    let total1 = page1["total"].as_i64().unwrap_or_else(|| panic!("total 必须是整数：{page1}"));
    let total2 = page2["total"].as_i64().unwrap_or_else(|| panic!("total 必须是整数：{page2}"));
    assert!(total1 >= 3, "本次已上传 3 条媒体，total 必须 >= 3（当前 {total1}）：{page1}");
    assert_eq!(total1, total2, "total 不能随游标变化：{page1} vs {page2}");
    assert_ne!(total1, first_page.len() as i64, "total 不能退化成当前页长度（limit=1 → total=1）：{page1}");
}
