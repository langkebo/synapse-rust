//! ROOM-SEM-01：「未在房间时」的房间读取语义（端到端证据）。
//!
//! 上游依据（`element-hq/synapse` release-v1.167）：
//! - #20500：用户拒绝邀请 / 撤回 knock 后，`/state`、`/members` 必须 403，
//!   `/context` 对「本人 membership 事件」返回 404 而不是 500。
//! - #20501：服务器不在房间、但本地仍有 pending invite 时，`/forget` 必须被拒绝。
//!
//! 这里只钉**路由层最终返回的错误码**。`tests/unit/room_access_route_tests.rs`
//! 覆盖的是 `is_member_via` 纯函数，无法证明 handler 在上游期望的错误码之前
//! 不会先冒泡出别的分支（例如 404 房间不存在、500 取状态失败）。
//!
//! 唯一的例外是 `room_access_semantics_context_*`：本地没有 outlier 概念（见该用例
//! 注释），实际返回 403 而非上游的 404，用例断言的是本地实测值。

use axum::body::Body;
use axum::http::StatusCode;
use hyper::Request;
use serde_json::json;
use sqlx::PgPool;
use tower::ServiceExt;

const CLIENT: &str = "/_matrix/client/v3";
/// 房间级 `/capabilities` 是本仓的私有扩展，唯一规范位置是 `/_matrix/vendor/v1`
/// （`ROUTE_CONTRACT.md:653`）；`/_matrix/client/v3` 下只有服务端级 `/capabilities`。
const VENDOR: &str = "/_matrix/vendor/v1";

struct Actor {
    token: String,
    user_id: String,
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("Content-Type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let request = super::with_local_connect_info(builder.body(body).expect("构造请求"));
    let response = app.clone().oneshot(request).await.expect("路由响应");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.expect("读取响应体");
    let value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    };
    (status, value)
}

async fn register(app: &axum::Router) -> Actor {
    let token = super::create_test_user(app).await;
    let (status, body) = send(app, "GET", &format!("{CLIENT}/account/whoami"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "whoami 失败: {body}");
    Actor { token, user_id: body["user_id"].as_str().expect("whoami 返回 user_id").to_string() }
}

/// 建一个 `preset=private_chat` 的房间：`rooms.is_public` 为 false，
/// 因此非成员读 `/members` 不会被「公开房间」分支放行。
async fn create_private_room(app: &axum::Router, actor: &Actor, name: &str) -> String {
    let (status, body) = send(
        app,
        "POST",
        &format!("{CLIENT}/createRoom"),
        Some(&actor.token),
        Some(json!({ "preset": "private_chat", "name": name })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "createRoom 失败: {body}");
    body["room_id"].as_str().expect("createRoom 返回 room_id").to_string()
}

/// 本人写一条 `membership=leave` 的 membership 事件。
///
/// 这是「拒绝邀请」与「撤回 knock」在客户端侧的同一动作：membership 服务允许
/// 从 `invite` / `knock` 自我 `leave`（见 `synapse-services/src/room/membership/mod.rs`
/// 关于 pending membership 的说明）。不能走 `PUT .../state/m.room.member/{user}`：
/// 那条路径要求调用者已是房间成员（`room_access` 的 state 写入门禁），会把
/// pending membership 的拒绝挡在 403。
async fn reject_membership(app: &axum::Router, actor: &Actor, room_id: &str) {
    let (status, body) =
        send(app, "POST", &format!("{CLIENT}/rooms/{room_id}/leave"), Some(&actor.token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "拒绝邀请/撤回 knock 失败: {body}");
}

/// 造一个「服务器不在房间、但本地留着 pending invite」的房间。
///
/// 落库形状对齐联邦入站邀请（`synapse-web/src/routes/federation/membership/invite.rs`
/// 的 `ensure_room_record_for_remote_invite` + `add_member(..., "invite", ...)`）：
/// `rooms` 只有一条占位记录，`events` 里只有一条悬浮的 `m.room.member`(invite)，
/// `room_memberships` 只有 invite 投影，没有任何本机 joined 成员。
async fn seed_remote_pending_invite(pool: &PgPool, invitee: &str) -> (String, String) {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!room_sem_{suffix}:remote.example");
    super::ensure_test_room(pool, &room_id).await;

    let event_id = format!("$room_sem_{suffix}:remote.example");
    sqlx::query(
        "INSERT INTO events (event_id, room_id, sender, event_type, content, \
         origin_server_ts, state_key, is_redacted) \
         VALUES ($1, $2, $3, 'm.room.member', $4, $5, $6, FALSE)",
    )
    .bind(&event_id)
    .bind(&room_id)
    .bind("@remote_inviter:remote.example")
    .bind(json!({ "membership": "invite" }))
    .bind(chrono::Utc::now().timestamp_millis())
    .bind(invitee)
    .execute(pool)
    .await
    .expect("写入悬浮邀请事件");

    sqlx::query("INSERT INTO room_memberships (room_id, user_id, membership) VALUES ($1, $2, 'invite')")
        .bind(&room_id)
        .bind(invitee)
        .execute(pool)
        .await
        .expect("写入 pending invite 投影");

    (room_id, event_id)
}

/// #20500 场景 1：拒绝邀请后读房间状态 → 403。
#[tokio::test]
async fn room_access_semantics_rejected_invite_cannot_read_state() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let bob = register(&app).await;
    let room_id = create_private_room(&app, &alice, "room-sem-state").await;

    let (status, body) = send(
        &app,
        "POST",
        &format!("{CLIENT}/rooms/{room_id}/invite"),
        Some(&alice.token),
        Some(json!({ "user_id": bob.user_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "邀请应成功: {body}");

    reject_membership(&app, &bob, &room_id).await;

    let (status, body) = send(&app, "GET", &format!("{CLIENT}/rooms/{room_id}/state"), Some(&bob.token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "#20500：已拒绝邀请的用户不得读房间状态，实得 {status}: {body}");
    assert_eq!(body["errcode"], "M_FORBIDDEN");
}

/// #20500 场景 2：撤回 knock 后读成员列表 → 403。
#[tokio::test]
async fn room_access_semantics_retracted_knock_cannot_read_members() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let bob = register(&app).await;
    let room_id = create_private_room(&app, &alice, "room-sem-members").await;

    let (status, body) = send(
        &app,
        "PUT",
        &format!("{CLIENT}/rooms/{room_id}/state/m.room.join_rules"),
        Some(&alice.token),
        Some(json!({ "join_rule": "knock" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "设置 join_rule=knock 失败: {body}");

    let (status, body) =
        send(&app, "POST", &format!("{CLIENT}/knock/{room_id}"), Some(&bob.token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "knock 应成功: {body}");

    reject_membership(&app, &bob, &room_id).await;

    let (status, body) = send(&app, "GET", &format!("{CLIENT}/rooms/{room_id}/members"), Some(&bob.token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "#20500：已撤回 knock 的用户不得读成员列表，实得 {status}: {body}");
    assert_eq!(body["errcode"], "M_FORBIDDEN");

    // 对照：仍是房间成员的 alice 读同一端点必须成功，证明 403 来自「未在房间」
    // 而不是端点本身坏掉。
    let (status, body) =
        send(&app, "GET", &format!("{CLIENT}/rooms/{room_id}/members"), Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK, "房间成员读成员列表应成功: {body}");
}

/// #20500 场景 3：服务器不在房间时，`/context/{本人 membership 事件}` 的错误码。
///
/// **与上游的已知差异**：上游对 *outlier* 的本人 membership 事件返回 404
/// （`synapse/handlers/room.py` 的 `No context is available for this event`），
/// 本地没有 outlier 标记，`get_event_context` 先过 `ensure_room_member_strict_ctx`，
/// 因此统一 403。两种结果都不返回任何上下文内容，区别只在状态码；要复现 404
/// 需要给本地补 outlier 语义（schema 级改动），不属于本 P2 测试项。
///
/// 用例钉住 403，防止将来有人为了「对齐 404」把 500 或 200 漏出来。
#[tokio::test]
async fn room_access_semantics_context_of_own_membership_event_is_denied() {
    let Some((app, pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let bob = register(&app).await;
    let (room_id, event_id) = seed_remote_pending_invite(&pool, &bob.user_id).await;

    let (status, body) =
        send(&app, "GET", &format!("{CLIENT}/rooms/{room_id}/context/{event_id}"), Some(&bob.token), None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "本地无 outlier 语义，本人 membership 事件的 /context 应为 403，实得 {status}: {body}"
    );
    assert_eq!(body["errcode"], "M_FORBIDDEN");
}

/// `/capabilities` 的「房间不存在 vs 无权限」边界：不存在必须 404，即使调用者不是成员。
///
/// 这是 `require_room_view` 三步顺序（validate → 404 → 403）的唯一可失败证据：
/// 若把成员检查提到存在检查之前，本用例会拿到 403 —— 客户端于是无法区分
/// 「房间不存在」与「存在但没权限」。上一版 36 处逐字复制时，这个顺序没有任何
/// 单点约束，`get_event_keys` 等 9 处已经退化成 403。
#[tokio::test]
async fn room_access_semantics_capabilities_missing_room_is_404_before_403() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let room_id = format!("!room_sem_missing_{}:remote.example", uuid::Uuid::new_v4().simple());

    let (status, body) =
        send(&app, "GET", &format!("{VENDOR}/rooms/{room_id}/capabilities"), Some(&alice.token), None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "房间不存在时必须先于成员检查返回 404（顺序反了会得到 403），实得 {status}: {body}"
    );
    assert_eq!(body["errcode"], "M_NOT_FOUND");
}

/// 存在的私房 + 非成员 → 403（而不是 404）：证明 404 只用于「不存在」。
#[tokio::test]
async fn room_access_semantics_capabilities_denied_for_non_member() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let bob = register(&app).await;
    let room_id = create_private_room(&app, &alice, "room-sem-capabilities").await;

    let (status, body) =
        send(&app, "GET", &format!("{VENDOR}/rooms/{room_id}/capabilities"), Some(&bob.token), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "私房非成员读 capabilities 应 403，实得 {status}: {body}");
    assert_eq!(body["errcode"], "M_FORBIDDEN");
}

/// 成员 → 200，且响应带出房间记录里的字段（证明门禁放行后 handler 仍拿到完整记录）。
#[tokio::test]
async fn room_access_semantics_capabilities_allowed_for_member() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let room_id = create_private_room(&app, &alice, "room-sem-capabilities-ok").await;

    let (status, body) =
        send(&app, "GET", &format!("{VENDOR}/rooms/{room_id}/capabilities"), Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK, "房间成员读 capabilities 应成功，实得 {status}: {body}");
    assert_eq!(body["room_id"], room_id);
    assert!(body["room_version"].is_string(), "响应必须带出房间记录里的 room_version: {body}");
}

/// 非法 room_id → 400：`validate_room_id` 必须留在 helper 内部。
///
/// `MatrixPath<RoomId>` 只保证「非空字符串」，格式校验不在提取器里；
/// 若把校验从 helper 挪回调用点，新迁移的端点就会漏掉这一层。
#[tokio::test]
async fn room_access_semantics_capabilities_rejects_malformed_room_id() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;

    let (status, body) =
        send(&app, "GET", &format!("{VENDOR}/rooms/!room_sem_no_server/capabilities"), Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "缺 server name 的 room_id 应为 400，实得 {status}: {body}");
    assert_eq!(body["errcode"], "M_INVALID_PARAM");
}

/// 「只有 view_access」的 9 处端点补齐存在检查后：房间不存在一律 404，不再是 403。
///
/// 批 4 的行为变更登记项。这些端点此前只跑 `ensure_room_view_access`，房间不存在时
/// 与「存在但没权限」同为 403，客户端无法区分；改走 `require_room_view` 后统一为
/// 404 M_NOT_FOUND。存在但非成员仍是 403（见上方 capabilities 用例）。
#[tokio::test]
async fn room_access_semantics_missing_room_is_404_on_former_view_only_endpoints() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let room_id = format!("!room_sem_gap_{}:remote.example", uuid::Uuid::new_v4().simple());
    let event_id = "$room_sem_gap_event:remote.example";

    let cases: [(&str, String, Option<serde_json::Value>); 7] = [
        ("GET", format!("{VENDOR}/rooms/{room_id}/permissions"), None),
        ("GET", format!("{VENDOR}/rooms/{room_id}/resolve"), None),
        ("POST", format!("{VENDOR}/rooms/{room_id}/get_membership_events"), Some(json!({}))),
        ("GET", format!("{VENDOR}/rooms/{room_id}/receipts/m.read/{event_id}"), None),
        ("GET", format!("{VENDOR}/rooms/{room_id}/keys/{event_id}"), None),
        ("POST", format!("{VENDOR}/rooms/{room_id}/translate/{event_id}"), Some(json!({}))),
        ("POST", format!("{VENDOR}/rooms/{room_id}/convert/{event_id}"), Some(json!({}))),
    ];

    for (method, uri, body) in cases {
        let (status, response) = send(&app, method, &uri, Some(&alice.token), body).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{method} {uri} 在房间不存在时必须先于权限检查返回 404，实得 {status}: {response}"
        );
        assert_eq!(response["errcode"], "M_NOT_FOUND", "{method} {uri} 的错误码应为 M_NOT_FOUND: {response}");
    }
}

/// #20501：服务器不在房间、仍有 pending invite 时 forget 必须被拒绝。
#[tokio::test]
async fn room_access_semantics_forget_rejected_with_pending_invite_off_room() {
    let Some((app, pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let bob = register(&app).await;
    let (room_id, _event_id) = seed_remote_pending_invite(&pool, &bob.user_id).await;

    let (status, body) =
        send(&app, "POST", &format!("{CLIENT}/rooms/{room_id}/forget"), Some(&bob.token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "#20501：pending invite 未处理完不得 forget，实得 {status}: {body}");

    // 拒绝之后 pending invite 必须原样保留，不能被 forget 顺手抹掉。
    let membership: Option<String> =
        sqlx::query_scalar("SELECT membership FROM room_memberships WHERE room_id = $1 AND user_id = $2")
            .bind(&room_id)
            .bind(&bob.user_id)
            .fetch_optional(pool.as_ref())
            .await
            .expect("读取 membership 投影");
    assert_eq!(membership.as_deref(), Some("invite"), "forget 被拒绝后 pending invite 必须保留");
}

/// 别名删除的定位粒度：`DELETE /directory/room/{room_id}/alias/{alias}` 只删点名的那个。
///
/// 修复前 handler 解构了 `(room_id, _room_alias)`，随后按 `room_id` 批量删除，
/// 同一房间的其它别名会被连带删掉；跨房间传入别人的别名也会命中。
#[tokio::test]
async fn room_alias_delete_only_removes_the_named_alias() {
    let Some((app, _pool, _cache)) = super::setup_fresh_test_app_with_pool().await else {
        return;
    };
    let alice = register(&app).await;
    let room_id = create_private_room(&app, &alice, "alias-delete-scope").await;
    let other_room_id = create_private_room(&app, &alice, "alias-delete-other").await;

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let keep = format!("#keep-{suffix}:localhost");
    let drop_me = format!("#drop-{suffix}:localhost");
    let foreign = format!("#foreign-{suffix}:localhost");

    async fn put_alias(app: &axum::Router, token: &str, room_id: &str, alias: &str) {
        let (status, body) = send(
            app,
            "PUT",
            &format!("{CLIENT}/directory/room/{room_id}/alias/{}", urlencoding::encode(alias)),
            Some(token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "创建别名 {alias} 失败: {body}");
    }

    put_alias(&app, &alice.token, &room_id, &keep).await;
    put_alias(&app, &alice.token, &room_id, &drop_me).await;
    put_alias(&app, &alice.token, &other_room_id, &foreign).await;

    // 用 room_id 的权限删另一个房间的别名：必须 404，且 foreign 仍然指向原房间。
    let (status, body) = send(
        &app,
        "DELETE",
        &format!("{CLIENT}/directory/room/{room_id}/alias/{}", urlencoding::encode(&foreign)),
        Some(&alice.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "跨房间删除别名必须 404: {body}");

    let (status, body) = send(
        &app,
        "DELETE",
        &format!("{CLIENT}/directory/room/{room_id}/alias/{}", urlencoding::encode(&drop_me)),
        Some(&alice.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "删除别名失败: {body}");

    let (status, _) =
        send(&app, "GET", &format!("{CLIENT}/directory/room/{}", urlencoding::encode(&drop_me)), None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "被删除的别名应 404");

    // 关键断言：没被点名的 keep 不能被连带删除。
    let (status, body) =
        send(&app, "GET", &format!("{CLIENT}/directory/room/{}", urlencoding::encode(&keep)), None, None).await;
    assert_eq!(status, StatusCode::OK, "未点名的同房别名被连带删除: {body}");
    assert_eq!(body["room_id"], room_id.as_str());

    let (status, body) =
        send(&app, "GET", &format!("{CLIENT}/directory/room/{}", urlencoding::encode(&foreign)), None, None).await;
    assert_eq!(status, StatusCode::OK, "跨房间删除不应生效: {body}");
    assert_eq!(body["room_id"], other_room_id.as_str());
}
