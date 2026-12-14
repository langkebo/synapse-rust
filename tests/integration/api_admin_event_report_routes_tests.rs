//! P1-1：`/_synapse/admin/v1/event_reports` 系列的管理端契约。
//!
//! 此前这 18 条路由只有"探测到非 5xx"这一层证据：列表分页参数被静默忽略、
//! 不存在的 `{id}` 返回空 `{}`、非 admin 与 auditor 的写权限差异、以及
//! resolve/dismiss/escalate 的状态流转都没有用例锁住。这里逐条补上：
//!
//! 1. 每条 4xx 都必须带 `errcode` + 非空 `error`（不接受裸 404/405/空体）；
//! 2. 状态变更一律用 GET 回读验证，而不是只看写请求的 200；
//! 3. 权限用**非 admin 用户**与 `auditor` 两种真实 token 验证，而不是只看路由表。
//!
//! 用例与方案条目的对应：
//! - 列表分页 / limit clamp：`list_pagination_uses_score_ts_id_cursor_and_clamps_limit`
//! - `{id}` 不存在 → 404 `M_NOT_FOUND`：`unknown_report_id_is_404_on_every_verb`
//! - 非数字 id → 400 `M_INVALID_PARAM`：`non_numeric_report_id_is_400_invalid_param`
//! - 非 admin 403：`non_admin_token_is_forbidden_on_read_and_write`
//! - auditor 只读 403：`auditor_can_read_but_not_write`
//! - resolve / dismiss / escalate 状态流转：后三条 `*_report_*` 用例
//! - 匿名 401：`anonymous_access_is_401_missing_token`

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::{
    create_test_user, get_admin_token, get_admin_token_with_role, setup_fresh_test_app_with_config,
    with_local_connect_info,
};

const BASE: &str = "/_synapse/admin/v1/event_reports";

/// 路径段编码：`$`/`!`/`@`/`:` 在 URI 里必须转义，否则会被当成分隔符。
fn enc(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

async fn send(app: &Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => builder
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("valid request"),
        None => builder.body(Body::empty()).expect("valid request"),
    };
    let response = app.clone().oneshot(with_local_connect_info(request)).await.expect("router call");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.expect("body");
    let parsed = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
    (status, parsed)
}

/// 统一断言错误信封：状态码 + `errcode` + 非空 `error`。
///
/// 这条断言是本文件的核心：只比较状态码的用例无法区分
/// "标准 Matrix 错误体" 与 "框架裸 404/空体"。
fn assert_error(status: StatusCode, body: &Value, expected: StatusCode, errcode: &str, what: &str) {
    assert_eq!(status, expected, "{what} 期望 {expected}，实际 {status}: {body}");
    assert_eq!(body["errcode"], errcode, "{what} 错误码应为 {errcode}: {body}");
    assert!(body["error"].as_str().is_some_and(|error| !error.is_empty()), "{what} 必须带非空 error: {body}");
}

fn assert_forbidden(status: StatusCode, body: &Value, what: &str) {
    assert_error(status, body, StatusCode::FORBIDDEN, "M_FORBIDDEN", what);
}

async fn new_app() -> Router {
    let (app, _state) = setup_fresh_test_app_with_config(|_| {})
        .await
        .expect("integration setup panic: DB unreachable (see setup_fresh_test_app_with_config)");
    app
}

/// admin token 的实际 Matrix user_id（handler 用它写 `resolved_by`）。
async fn admin_user_id(app: &Router, token: &str) -> String {
    let (status, body) = send(app, "GET", "/_synapse/admin/v1/whoami", Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "admin whoami 失败: {body}");
    body["user_id"].as_str().expect("whoami user_id").to_string()
}

/// 创建一条举报，返回完整响应体（含 `id`）。
async fn create_report(app: &Router, token: &str, event_id: &str, room_id: &str, score: Option<i32>) -> Value {
    let mut payload = json!({
        "event_id": event_id,
        "room_id": room_id,
        "reported_user_id": "@reported:matrix.test",
        "reason": "spam",
        "description": "self-test report",
    });
    if let Some(score) = score {
        payload["score"] = json!(score);
    }
    let (status, body) = send(app, "POST", BASE, Some(token), Some(payload)).await;
    assert_eq!(status, StatusCode::CREATED, "创建举报应返回 201: {status} {body}");
    body
}

fn report_id(body: &Value) -> i64 {
    body["id"].as_i64().expect("report id")
}

// ---------------------------------------------------------------------------
// 1) 创建 + 列表 + 单条读取
// ---------------------------------------------------------------------------

#[tokio::test]
async fn create_report_returns_201_and_is_listed_with_expected_fields() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;
    let actor = admin_user_id(&app, &token).await;

    let event_id = "$p11-create:matrix.test";
    let room_id = "!p11-create:matrix.test";
    let created = create_report(&app, &token, event_id, room_id, Some(5)).await;

    assert!(report_id(&created) > 0, "id 必须是正整数: {created}");
    assert_eq!(created["event_id"], event_id);
    assert_eq!(created["room_id"], room_id);
    assert_eq!(created["reporter_user_id"], actor, "reporter 必须来自 access token，而不是请求体");
    assert_eq!(created["status"], "open", "新建举报的初始状态必须是 open: {created}");
    assert_eq!(created["score"], 5);
    assert!(created["received_ts"].as_i64().is_some_and(|ts| ts > 0), "received_ts 必须落库: {created}");
    assert!(created["resolved_by"].is_null(), "未处理前 resolved_by 必须为 null: {created}");

    let id = report_id(&created);

    // 列表里必须出现刚才这条，且元素形状与单条读取一致。
    let (status, list) = send(&app, "GET", &format!("{BASE}?limit=1000"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "列表应 200: {list}");
    let items = list.as_array().expect("列表响应必须是数组（不是 {reports: []}）");
    let found = items.iter().find(|item| item["id"] == id).unwrap_or_else(|| panic!("列表缺少新建的举报 {id}: {list}"));
    assert_eq!(found["status"], "open");
    assert_eq!(found["score"], 5);

    // 单条读取与创建响应逐字段一致。
    let (status, one) = send(&app, "GET", &format!("{BASE}/{id}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one, created, "GET /{{id}} 与创建响应必须一致");
}

// ---------------------------------------------------------------------------
// 2) 分页：limit clamp + keyset 游标
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_pagination_uses_score_ts_id_cursor_and_clamps_limit() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;

    for index in 0..3 {
        create_report(
            &app,
            &token,
            &format!("$p11-page-{index}:matrix.test"),
            &format!("!p11-page-{index}:matrix.test"),
            Some(0),
        )
        .await;
    }

    // limit=1 只回一条，并且顺序是 score DESC / received_ts DESC / id DESC。
    let (status, page1) = send(&app, "GET", &format!("{BASE}?limit=1"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let page1 = page1.as_array().expect("数组");
    assert_eq!(page1.len(), 1, "limit=1 必须只回 1 条: {page1:?}");
    let first = &page1[0];

    // limit=0 必须被 clamp 到 1，而不是 400 或空数组。
    let (status, zero) = send(&app, "GET", &format!("{BASE}?limit=0"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "limit=0 应被 clamp 而不是报错: {zero}");
    assert_eq!(zero.as_array().map(Vec::len), Some(1), "limit=0 应 clamp 到 1: {zero}");

    // 超大 limit 必须被 clamp 到 1000（BUS-21：不允许一次读整表）。
    let (status, huge) = send(&app, "GET", &format!("{BASE}?limit=100000"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(huge.as_array().is_some_and(|items| items.len() <= 1000), "limit 必须被 clamp: {huge}");

    // keyset 游标：服务端要求 (since_score, since_ts, since_id) 三元组同时给出。
    let cursor = format!(
        "{BASE}?limit=1&since_score={}&since_ts={}&since_id={}",
        first["score"].as_i64().expect("score"),
        first["received_ts"].as_i64().expect("received_ts"),
        first["id"].as_i64().expect("id"),
    );
    let (status, page2) = send(&app, "GET", &cursor, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "游标翻页应 200: {page2}");
    let page2 = page2.as_array().expect("数组");
    assert_eq!(page2.len(), 1, "游标应翻到下一页: {page2:?}");
    assert_ne!(page2[0]["id"], first["id"], "游标翻页返回了重复行: {page2:?}");
    assert!(
        page2[0]["id"].as_i64() < first["id"].as_i64(),
        "游标必须单调向前（id DESC）: page1={:?} page2={:?}",
        first["id"],
        page2[0]["id"]
    );
}

// ---------------------------------------------------------------------------
// 3) 匿名：读和写都必须 401（写方法匿名 2xx = FAIL，P0-1 口径）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn anonymous_access_is_401_missing_token() {
    let app = new_app().await;

    let (status, body) = send(&app, "GET", BASE, None, None).await;
    assert_error(status, &body, StatusCode::UNAUTHORIZED, "M_MISSING_TOKEN", "匿名读列表");

    let (status, body) = send(
        &app,
        "POST",
        BASE,
        None,
        Some(json!({ "event_id": "$anon:matrix.test", "room_id": "!anon:matrix.test" })),
    )
    .await;
    assert_error(status, &body, StatusCode::UNAUTHORIZED, "M_MISSING_TOKEN", "匿名写举报");
}

// ---------------------------------------------------------------------------
// 4) 非 admin：读写一律 403
// ---------------------------------------------------------------------------

#[tokio::test]
async fn non_admin_token_is_forbidden_on_read_and_write() {
    let app = new_app().await;
    let (admin_token, _username) = get_admin_token(&app).await;
    let created = create_report(&app, &admin_token, "$p11-authz:matrix.test", "!p11-authz:matrix.test", None).await;
    let id = report_id(&created);

    let user_token = create_test_user(&app).await;

    let (status, body) = send(&app, "GET", BASE, Some(&user_token), None).await;
    assert_forbidden(status, &body, "普通用户读举报列表");
    let (status, body) = send(&app, "GET", &format!("{BASE}/{id}"), Some(&user_token), None).await;
    assert_forbidden(status, &body, "普通用户读单条举报");
    let (status, body) =
        send(&app, "PUT", &format!("{BASE}/{id}"), Some(&user_token), Some(json!({ "status": "resolved" }))).await;
    assert_forbidden(status, &body, "普通用户 PUT 举报");
    let (status, body) = send(&app, "DELETE", &format!("{BASE}/{id}"), Some(&user_token), None).await;
    assert_forbidden(status, &body, "普通用户 DELETE 举报");
    let (status, body) =
        send(&app, "POST", &format!("{BASE}/{id}/resolve"), Some(&user_token), Some(json!({ "reason": "x" }))).await;
    assert_forbidden(status, &body, "普通用户 resolve 举报");

    // 回读：越权 PUT 没有把状态改掉。
    let (status, body) = send(&app, "GET", &format!("{BASE}/{id}"), Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "open", "越权 PUT 产生了副作用: {body}");
}

// ---------------------------------------------------------------------------
// 5) auditor：只读放行，写一律 403
// ---------------------------------------------------------------------------

#[tokio::test]
async fn auditor_can_read_but_not_write() {
    let app = new_app().await;
    let (admin_token, _username) = get_admin_token(&app).await;
    let created = create_report(&app, &admin_token, "$p11-auditor:matrix.test", "!p11-auditor:matrix.test", None).await;
    let id = report_id(&created);

    let (auditor_token, _username) = get_admin_token_with_role(&app, "auditor").await;

    // 读：列表 / 单条 / 状态过滤 / 计数 / 统计全部放行。
    for path in [
        BASE.to_string(),
        format!("{BASE}/{id}"),
        format!("{BASE}?limit=10"),
        format!("{BASE}/status/open"),
        format!("{BASE}/count"),
        format!("{BASE}/stats"),
    ] {
        let (status, body) = send(&app, "GET", &path, Some(&auditor_token), None).await;
        assert_eq!(status, StatusCode::OK, "auditor 应能读 {path}: {status} {body}");
    }

    // 写：PUT / DELETE / resolve / create 全部 403。
    let (status, body) =
        send(&app, "PUT", &format!("{BASE}/{id}"), Some(&auditor_token), Some(json!({ "status": "resolved" }))).await;
    assert_forbidden(status, &body, "auditor PUT 举报");
    let (status, body) = send(&app, "DELETE", &format!("{BASE}/{id}"), Some(&auditor_token), None).await;
    assert_forbidden(status, &body, "auditor DELETE 举报");
    let (status, body) =
        send(&app, "POST", &format!("{BASE}/{id}/resolve"), Some(&auditor_token), Some(json!({ "reason": "x" }))).await;
    assert_forbidden(status, &body, "auditor resolve 举报");
    let (status, body) = send(
        &app,
        "POST",
        BASE,
        Some(&auditor_token),
        Some(json!({ "event_id": "$a:matrix.test", "room_id": "!a:matrix.test" })),
    )
    .await;
    assert_forbidden(status, &body, "auditor 创建举报");

    // 回读：auditor 的写全部未落库。
    let (status, body) = send(&app, "GET", &format!("{BASE}/{id}"), Some(&admin_token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "open", "auditor 的写请求产生了副作用: {body}");
}

// ---------------------------------------------------------------------------
// 6) 不存在的 {id}：每种动作都必须 404 M_NOT_FOUND
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unknown_report_id_is_404_on_every_verb() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;
    let missing = 9_000_000 + i64::from(rand::random::<u16>());
    let one = format!("{BASE}/{missing}");

    let cases: [(&str, String, Option<Value>); 6] = [
        ("GET", one.clone(), None),
        ("PUT", one.clone(), Some(json!({ "status": "resolved" }))),
        ("DELETE", one.clone(), None),
        ("POST", format!("{one}/resolve"), Some(json!({ "reason": "x" }))),
        ("POST", format!("{one}/dismiss"), Some(json!({ "reason": "x" }))),
        ("POST", format!("{one}/escalate"), None),
    ];

    for (method, uri, body) in cases {
        let (status, response) = send(&app, method, &uri, Some(&token), body).await;
        assert_error(status, &response, StatusCode::NOT_FOUND, "M_NOT_FOUND", &format!("{method} {uri}"));
    }
}

#[tokio::test]
async fn non_numeric_report_id_is_400_invalid_param() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;

    let (status, body) = send(&app, "GET", &format!("{BASE}/not-a-number"), Some(&token), None).await;
    assert_error(status, &body, StatusCode::BAD_REQUEST, "M_INVALID_PARAM", "非数字 id");
}

// ---------------------------------------------------------------------------
// 7) resolve / dismiss / escalate 状态流转（写后用 GET 回读）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn resolve_report_records_actor_reason_and_timestamp() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;
    let actor = admin_user_id(&app, &token).await;
    let id =
        report_id(&create_report(&app, &token, "$p11-resolve:matrix.test", "!p11-resolve:matrix.test", None).await);

    let (status, resolved) =
        send(&app, "POST", &format!("{BASE}/{id}/resolve"), Some(&token), Some(json!({ "reason": "handled" }))).await;
    assert_eq!(status, StatusCode::OK, "resolve 应 200: {status} {resolved}");
    assert_eq!(resolved["status"], "resolved");

    let (status, readback) = send(&app, "GET", &format!("{BASE}/{id}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(readback["status"], "resolved", "回读状态未生效: {readback}");
    assert_eq!(readback["resolved_by"], actor, "resolved_by 必须记录操作者: {readback}");
    assert_eq!(readback["resolution_reason"], "handled", "resolution_reason 必须落库: {readback}");
    assert!(readback["resolved_ts"].as_i64().is_some(), "resolve 必须写 resolved_ts: {readback}");
}

#[tokio::test]
async fn dismiss_report_marks_dismissed() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;
    let id =
        report_id(&create_report(&app, &token, "$p11-dismiss:matrix.test", "!p11-dismiss:matrix.test", None).await);

    let (status, dismissed) =
        send(&app, "POST", &format!("{BASE}/{id}/dismiss"), Some(&token), Some(json!({ "reason": "noise" }))).await;
    assert_eq!(status, StatusCode::OK, "dismiss 应 200: {status} {dismissed}");

    let (status, readback) = send(&app, "GET", &format!("{BASE}/{id}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(readback["status"], "dismissed");
    assert_eq!(readback["resolution_reason"], "noise");
    assert!(readback["resolved_ts"].as_i64().is_some());
}

#[tokio::test]
async fn escalate_report_raises_score_and_accepts_missing_reason() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;
    let id = report_id(
        &create_report(&app, &token, "$p11-escalate:matrix.test", "!p11-escalate:matrix.test", Some(7)).await,
    );

    // escalate 的 reason 可选：空体也必须成功（否则"升级"会被 400 挡掉）。
    let (status, escalated) = send(&app, "POST", &format!("{BASE}/{id}/escalate"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "无 body 的 escalate 应 200: {status} {escalated}");
    assert_eq!(escalated["status"], "investigating", "escalate 的状态必须是 investigating: {escalated}");
    assert_eq!(escalated["score"], 17, "escalate 必须把 score +10: {escalated}");

    // 再升级一次：score 继续累加，reason 落库。
    let (status, again) =
        send(&app, "POST", &format!("{BASE}/{id}/escalate"), Some(&token), Some(json!({ "reason": "urgent" }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["score"], 27);

    let (status, readback) = send(&app, "GET", &format!("{BASE}/{id}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(readback["status"], "investigating");
    assert_eq!(readback["score"], 27);
    assert_eq!(readback["resolution_reason"], "urgent");
}

#[tokio::test]
async fn resolve_and_dismiss_require_reason_field() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;
    let id = report_id(&create_report(&app, &token, "$p11-reason:matrix.test", "!p11-reason:matrix.test", None).await);

    for action in ["resolve", "dismiss"] {
        let (status, body) = send(&app, "POST", &format!("{BASE}/{id}/{action}"), Some(&token), Some(json!({}))).await;
        assert_error(status, &body, StatusCode::BAD_REQUEST, "M_BAD_JSON", &format!("{action} 缺 reason"));
    }

    // 回读：两次 400 都没有改状态。
    let (status, body) = send(&app, "GET", &format!("{BASE}/{id}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "open");
}

// ---------------------------------------------------------------------------
// 8) PUT 更新 / DELETE 删除
// ---------------------------------------------------------------------------

#[tokio::test]
async fn put_report_updates_status_and_score() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;
    let id =
        report_id(&create_report(&app, &token, "$p11-update:matrix.test", "!p11-update:matrix.test", Some(1)).await);

    let (status, updated) =
        send(&app, "PUT", &format!("{BASE}/{id}"), Some(&token), Some(json!({ "status": "resolved", "score": 42 })))
            .await;
    assert_eq!(status, StatusCode::OK, "PUT 应 200: {status} {updated}");
    assert_eq!(updated["status"], "resolved");
    assert_eq!(updated["score"], 42);

    let (status, readback) = send(&app, "GET", &format!("{BASE}/{id}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(readback["status"], "resolved");
    assert_eq!(readback["score"], 42);
}

#[tokio::test]
async fn delete_report_is_204_and_removes_the_report() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;
    let id = report_id(&create_report(&app, &token, "$p11-delete:matrix.test", "!p11-delete:matrix.test", None).await);

    let (status, body) = send(&app, "DELETE", &format!("{BASE}/{id}"), Some(&token), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "DELETE 应 204: {status} {body}");
    assert_eq!(body, Value::Null, "204 不应带响应体: {body}");

    let (status, body) = send(&app, "GET", &format!("{BASE}/{id}"), Some(&token), None).await;
    assert_error(status, &body, StatusCode::NOT_FOUND, "M_NOT_FOUND", "删除后回读");

    // 再删一次：必须是 404 M_NOT_FOUND，而不是幂等 204（否则无法区分"删到了"和"没这条"）。
    let (status, body) = send(&app, "DELETE", &format!("{BASE}/{id}"), Some(&token), None).await;
    assert_error(status, &body, StatusCode::NOT_FOUND, "M_NOT_FOUND", "重复删除");
}

// ---------------------------------------------------------------------------
// 9) 过滤端点：room / event / reporter / status / count / stats
// ---------------------------------------------------------------------------

#[tokio::test]
async fn filters_only_match_their_reports_and_counts_agree() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;
    let actor = admin_user_id(&app, &token).await;

    let room_a = "!p11-filter-a:matrix.test";
    let room_b = "!p11-filter-b:matrix.test";
    let event_a = "$p11-filter-a:matrix.test";
    let event_b = "$p11-filter-b:matrix.test";
    let a = report_id(&create_report(&app, &token, event_a, room_a, None).await);
    let b = report_id(&create_report(&app, &token, event_b, room_b, None).await);

    let by_room = format!("{BASE}/room/{}?limit=1000", enc(room_a));
    let (status, body) = send(&app, "GET", &by_room, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "room 过滤应 200: {status} {body}");
    let ids: Vec<i64> = body.as_array().expect("数组").iter().map(report_id).collect();
    assert!(ids.contains(&a), "room 过滤丢了目标举报: {body}");
    assert!(!ids.contains(&b), "room 过滤串到了别的房间: {body}");

    let by_event = format!("{BASE}/event/{}", enc(event_a));
    let (status, body) = send(&app, "GET", &by_event, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "event 过滤应 200: {status} {body}");
    let ids: Vec<i64> = body.as_array().expect("数组").iter().map(report_id).collect();
    assert_eq!(ids, vec![a], "event 过滤必须只命中毒立事件: {body}");

    let by_reporter = format!("{BASE}/reporter/{}?limit=1000", enc(&actor));
    let (status, body) = send(&app, "GET", &by_reporter, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "reporter 过滤应 200: {status} {body}");
    let ids: Vec<i64> = body.as_array().expect("数组").iter().map(report_id).collect();
    assert!(ids.contains(&a) && ids.contains(&b), "reporter 过滤缺少本人创建的举报: {body}");

    let (status, body) = send(&app, "GET", &format!("{BASE}/status/open?limit=1000"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "status 过滤应 200: {status} {body}");
    let ids: Vec<i64> = body.as_array().expect("数组").iter().map(report_id).collect();
    assert!(ids.contains(&a) && ids.contains(&b), "open 过滤缺少未处理举报: {body}");

    // 计数与状态过滤一致（同一事实源，不允许两份百分比/计数口径）。
    let (status, counted) = send(&app, "GET", &format!("{BASE}/status/open/count"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(counted["status"], "open");
    let open_count = counted["count"].as_i64().expect("count 必须是整数");
    assert_eq!(open_count, i64::try_from(ids.len()).expect("len"), "count 与列表长度不一致: {counted} vs {ids:?}");

    let (status, total) = send(&app, "GET", &format!("{BASE}/count"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let total_reports = total["total_reports"].as_i64().expect("total_reports");
    assert!(total_reports >= 2, "总数至少包含刚创建的两条: {total}");

    // stats 的四个分桶之和必须等于 total（否则面板会把举报"吃掉"）。
    let (status, stats) = send(&app, "GET", &format!("{BASE}/stats"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "stats 应 200: {status} {stats}");
    let stats_total = stats["total"].as_i64().expect("stats.total");
    let bucket_sum: i64 = ["open", "resolved", "dismissed", "escalated"]
        .iter()
        .map(|key| stats[*key].as_i64().unwrap_or_else(|| panic!("stats.{key} 必须是整数: {stats}")))
        .sum();
    assert_eq!(stats_total, bucket_sum, "stats 分桶之和与 total 不一致: {stats}");
    assert_eq!(stats_total, total_reports, "stats.total 与 /count 的 total_reports 不一致: {stats} vs {total}");
    assert!(stats["open"].as_i64().unwrap_or_default() >= 2, "open 桶至少包含刚创建的两条: {stats}");
}

// ---------------------------------------------------------------------------
// 10) 举报频率限制：查询 / 封禁 / 解封
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rate_limit_block_and_unblock_round_trip() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;

    // 必须用**真实存在**的用户：`report_rate_limits.user_id` 有外键指向 users。
    let user_token = create_test_user(&app).await;
    let (status, whoami) = send(&app, "GET", "/_matrix/client/v3/account/whoami", Some(&user_token), None).await;
    assert_eq!(status, StatusCode::OK, "whoami 应 200: {whoami}");
    let target = whoami["user_id"].as_str().expect("whoami user_id").to_string();
    let path = format!("{BASE}/rate_limit/{}", enc(&target));

    let (status, body) = send(&app, "GET", &path, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "rate_limit 查询应 200: {status} {body}");
    assert_eq!(body["is_allowed"], true, "从未举报过的用户应允许: {body}");
    assert!(body["remaining_reports"].as_i64().is_some_and(|n| n > 0), "remaining_reports 必须是正数: {body}");

    let blocked_until = (chrono::Utc::now().timestamp_millis()) + 3_600_000;
    let (status, body) = send(
        &app,
        "POST",
        &format!("{path}/block"),
        Some(&token),
        Some(json!({ "blocked_until": blocked_until, "reason": "spam" })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "封禁应 204: {status} {body}");

    let (status, body) = send(&app, "GET", &path, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["is_allowed"], false, "封禁后必须拒绝: {body}");
    assert_eq!(body["block_reason"], "spam", "封禁原因必须回读: {body}");

    let (status, body) = send(&app, "POST", &format!("{path}/unblock"), Some(&token), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "解封应 204: {status} {body}");

    let (status, body) = send(&app, "GET", &path, Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["is_allowed"], true, "解封后必须恢复: {body}");

    // 不存在的用户：必须 404 M_NOT_FOUND。`report_rate_limits.user_id` 的外键
    // 曾让这里直接冒 500 M_UNKNOWN（block）/ 204（unblock），口径不一致且不可诊断。
    let unknown = format!("{BASE}/rate_limit/{}", enc("@p11-nobody:matrix.test"));
    let (status, body) = send(
        &app,
        "POST",
        &format!("{unknown}/block"),
        Some(&token),
        Some(json!({ "blocked_until": blocked_until, "reason": "spam" })),
    )
    .await;
    assert_error(status, &body, StatusCode::NOT_FOUND, "M_NOT_FOUND", "封禁不存在的用户");
    let (status, body) = send(&app, "POST", &format!("{unknown}/unblock"), Some(&token), None).await;
    assert_error(status, &body, StatusCode::NOT_FOUND, "M_NOT_FOUND", "解封不存在的用户");

    // 封禁请求体严格：未知字段必须是 400 M_BAD_JSON，而不是被静默忽略。
    let (status, body) = send(
        &app,
        "POST",
        &format!("{path}/block"),
        Some(&token),
        Some(json!({ "blocked_until": blocked_until, "reason": "spam", "unexpected": 1 })),
    )
    .await;
    assert_error(status, &body, StatusCode::BAD_REQUEST, "M_BAD_JSON", "block 未知字段");
}

// ---------------------------------------------------------------------------
// 11) 创建请求体：未知字段 / 缺必填字段
// ---------------------------------------------------------------------------

#[tokio::test]
async fn create_report_rejects_unknown_and_missing_fields() {
    let app = new_app().await;
    let (token, _username) = get_admin_token(&app).await;

    let (status, body) = send(
        &app,
        "POST",
        BASE,
        Some(&token),
        Some(json!({ "event_id": "$p11-shape:matrix.test", "room_id": "!p11-shape:matrix.test", "unexpected": 1 })),
    )
    .await;
    assert_error(status, &body, StatusCode::BAD_REQUEST, "M_BAD_JSON", "create 未知字段");

    let (status, body) =
        send(&app, "POST", BASE, Some(&token), Some(json!({ "event_id": "$p11-shape:matrix.test" }))).await;
    assert_error(status, &body, StatusCode::BAD_REQUEST, "M_BAD_JSON", "create 缺 room_id");
}
