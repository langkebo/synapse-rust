#![cfg(feature = "saml-sso")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! P1-3 —— SAML 端点族（`routes/saml.rs` + `routes/saml_admin.rs`）的**真 HTTP 往返**。
//!
//! 覆盖三块此前没有线路级证据的行为：
//!
//! 1. **开关语义**：`is_enabled()` 是 `enabled && (metadata_url || metadata_xml)`，
//!    未启用时**每一个**客户端入口都必须是 403，而不是"某几个漏关"。
//! 2. **回调输入校验**：缺 `SAMLResponse` → 400；base64 坏 → 400；**无签名**的断言 →
//!    401 `M_UNAUTHORIZED` 且响应体里绝不能出现 `access_token`（fail-closed）。
//! 3. **SP / IdP 元数据形状**：`sp_metadata` 是 `application/xml` 且顶层是
//!    `md:EntityDescriptor`；`saml/metadata` 返回解析后的 `entity_id`/`sso_url`/`slo_url`/证书。
//! 4. **admin 映射与配置**：非 admin 403、未知 `name_id` 404、PUT 空体 400、
//!    配置读回**脱敏**（不得泄露私钥/证书原文）、不可热更字段 400。
//!
//! 这些用例只能经 `setup_fresh_test_app_with_raw_config` 构造：`SamlService` 在容器接线阶段
//! 就把 `config.saml` clone 进自己，构造完成后再改 `container.core.config` 不会生效
//! （`content_scanner` 之所以能那样改，是因为它每次请求读容器配置）。

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;

const IDP_ENTITY_ID: &str = "https://idp.test/metadata";
const IDP_SSO_URL: &str = "https://idp.test/sso";
const IDP_SLO_URL: &str = "https://idp.test/slo";
const IDP_CERT: &str = "MIIBszCCAVmgAwIBAgIUQ2VydGlmaWNhdGU=";
const SP_ENTITY_ID: &str = "https://matrix.test/_matrix/client/v3/saml/sp_metadata";

/// 最小可解析的 IdP 元数据：`parse_saml_metadata` 只要求 `entityID` 与 `SingleSignOnService`
/// 的 `Location` 非空，`SingleLogoutService`/`X509Certificate` 可选 —— 这里都给上，
/// 才能同时验证 `slo_url` 与 `certificate` 被解析出来。
fn idp_metadata_xml() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<md:EntityDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata" entityID="{IDP_ENTITY_ID}">
  <md:IDPSSODescriptor protocolSupportEnumeration="urn:oasis:names:tc:SAML:2.0:protocol">
    <md:KeyDescriptor use="signing">
      <ds:KeyInfo xmlns:ds="http://www.w3.org/2000/09/xmldsig#">
        <ds:X509Data><ds:X509Certificate>{IDP_CERT}</ds:X509Certificate></ds:X509Data>
      </ds:KeyInfo>
    </md:KeyDescriptor>
    <md:SingleSignOnService Binding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect" Location="{IDP_SSO_URL}"/>
    <md:SingleLogoutService Binding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect" Location="{IDP_SLO_URL}"/>
  </md:IDPSSODescriptor>
</md:EntityDescriptor>"#
    )
}

/// 打开 SAML 的测试 app。`metadata_url` 必须清空：`fetch_idp_metadata` 优先走 URL
/// （会真发 HTTP 请求），只有 URL 为空时才用 `metadata_xml`。
async fn saml_app() -> (axum::Router, synapse_web::routes::state::AppState) {
    super::setup_fresh_test_app_with_raw_config(|config| {
        config.saml.enabled = true;
        config.saml.metadata_url = None;
        config.saml.metadata_xml = Some(idp_metadata_xml());
        config.saml.sp_entity_id = SP_ENTITY_ID.to_string();
    })
    .await
}

/// 未启用 SAML 的对照 app（`SamlConfig::default()` 就是关闭态）。
async fn disabled_saml_app() -> (axum::Router, synapse_web::routes::state::AppState) {
    super::setup_fresh_test_app_with_raw_config(|config| {
        config.saml.enabled = false;
        config.saml.metadata_url = None;
        config.saml.metadata_xml = None;
    })
    .await
}

fn request(method: &str, uri: &str, token: Option<&str>, body: Option<&Value>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    match body {
        Some(body) => builder.header("Content-Type", "application/json").body(Body::from(body.to_string())).unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let response =
        app.clone().oneshot(super::with_local_connect_info(request(method, uri, token, body))).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    let value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
    (status, value)
}

/// 拿原始响应体：`sp_metadata` 是 XML，不能走 JSON 解析。
async fn send_raw(app: &axum::Router, uri: &str) -> (StatusCode, String, String) {
    let response = app.clone().oneshot(super::with_local_connect_info(request("GET", uri, None, None))).await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    (status, content_type, String::from_utf8_lossy(&bytes).to_string())
}

/// 每个 4xx 都必须带 `errcode` 与非空 `error` —— 只断言状态码的用例挡不住
/// "错误码被改成 M_UNKNOWN / error 空串" 这类回归。
fn assert_error(status: StatusCode, body: &Value, expected: StatusCode, errcode: &str, what: &str) {
    assert_eq!(status, expected, "{what}：期望 {expected}，实际 {status}，响应体 {body}");
    assert_eq!(body["errcode"].as_str(), Some(errcode), "{what}：errcode 必须是 {errcode}，实际 {body}");
    assert!(
        body["error"].as_str().is_some_and(|error| !error.trim().is_empty()),
        "{what}：error 必须是非空字符串，实际 {body}"
    );
}

/// 标准 base64 编码（测试只在小段 XML 上用，避免为一个断言引入依赖）。
fn b64(input: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n as usize & 63] as char } else { '=' });
    }
    out
}

/// 无签名断言：`Issuer` 存在（能过 envelope 解析），但没有任何 `Signature` 元素。
fn unsigned_response_xml() -> String {
    format!(
        r#"<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_resp_unsigned" Version="2.0" IssueInstant="2026-01-01T00:00:00Z">
  <saml:Issuer>{IDP_ENTITY_ID}</saml:Issuer>
  <saml:Assertion ID="_assertion_unsigned" Version="2.0" IssueInstant="2026-01-01T00:00:00Z">
    <saml:Issuer>{IDP_ENTITY_ID}</saml:Issuer>
    <saml:Subject><saml:NameID>alice@idp.test</saml:NameID></saml:Subject>
  </saml:Assertion>
</samlp:Response>"#
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. 开关语义
// ─────────────────────────────────────────────────────────────────────────────

/// SAML 关闭时**每个**客户端入口都必须 403。历史缺陷是"漏关某一个入口"——
/// 例如只关了 redirect 而忘了 callback/logout_callback，攻击面就还在。
#[tokio::test]
async fn disabled_saml_rejects_every_client_entry_point() {
    let (app, _state) = disabled_saml_app().await;
    let user = super::create_test_user(&app).await;

    let cases: [(&str, &str, Option<Value>); 7] = [
        ("GET", "/_matrix/client/v3/login/sso/redirect/saml", None),
        ("POST", "/_matrix/client/v3/login/sso/redirect/saml", Some(json!({}))),
        ("GET", "/_matrix/client/v3/login/saml/callback?SAMLResponse=abc", None),
        ("POST", "/_matrix/client/v3/login/saml/callback", Some(json!({"SAMLResponse": "abc"}))),
        ("GET", "/_matrix/client/v3/logout/saml/callback?SAMLResponse=abc", None),
        ("GET", "/_matrix/client/v3/saml/metadata", None),
        ("GET", "/_matrix/client/v3/saml/sp_metadata", None),
    ];
    for (method, uri, body) in cases {
        let (status, value) = send(&app, method, uri, None, body.as_ref()).await;
        assert_error(status, &value, StatusCode::FORBIDDEN, "M_FORBIDDEN", &format!("未启用 SAML 时 {method} {uri}"));
    }

    // 需要登录的两个入口：先过认证（401），再撞到"未启用"（403）。
    // 自助登出**必须是 POST**（`saml.rs:457`）：它是 SLO 的发起端，会生成并登记
    // 一个 IdP LogoutRequest，挂在 GET 上就能被第三方页面用 `<img src>` /
    // 顶层导航触发（登出 CSRF）。GET 必须连"未启用"分支都碰不到 —— 直接 405。
    let (status, _value) = send(&app, "GET", "/_matrix/client/v3/logout/saml", None, None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "GET /logout/saml 必须是 405，不能有任何副作用");
    let (status, _value) = send(&app, "GET", "/_matrix/client/v3/logout/saml", Some(&user), None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "带认证的 GET /logout/saml 同样必须 405");

    let (status, value) = send(&app, "POST", "/_matrix/client/v3/logout/saml", None, Some(&json!({}))).await;
    assert_error(status, &value, StatusCode::UNAUTHORIZED, "M_MISSING_TOKEN", "logout/saml 匿名访问");
    let (status, value) = send(&app, "POST", "/_matrix/client/v3/logout/saml", Some(&user), Some(&json!({}))).await;
    assert_error(status, &value, StatusCode::FORBIDDEN, "M_FORBIDDEN", "未启用 SAML 时 logout/saml");

    // bind 是 JSON 入口，未启用时也必须是 403（而不是 400 参数错）。
    let body = json!({
        "token": "t",
        "auth": {"type": "m.login.password", "identifier": {"type": "m.id.user", "user": "u"}, "password": "p"}
    });
    let (status, value) = send(&app, "POST", "/_matrix/client/v3/login/saml/bind", None, Some(&body)).await;
    assert_error(status, &value, StatusCode::FORBIDDEN, "M_FORBIDDEN", "未启用 SAML 时 bind");
}

/// admin 侧：匿名 401 `M_MISSING_TOKEN`，普通用户 403 `M_FORBIDDEN`。
/// 这里逐个走读/写路径，避免"只给 GET 挂了中间件"。
#[tokio::test]
async fn admin_saml_routes_require_admin() {
    let (app, _state) = saml_app().await;
    let user = super::create_test_user(&app).await;

    let reads = [
        "/_synapse/admin/v1/saml/config",
        "/_synapse/admin/v1/saml/mappings",
        "/_synapse/admin/v1/saml/mapping/alice%40idp.test",
    ];
    for uri in reads {
        let (status, value) = send(&app, "GET", uri, None, None).await;
        assert_error(status, &value, StatusCode::UNAUTHORIZED, "M_MISSING_TOKEN", &format!("匿名 GET {uri}"));
        let (status, value) = send(&app, "GET", uri, Some(&user), None).await;
        assert_error(status, &value, StatusCode::FORBIDDEN, "M_FORBIDDEN", &format!("非 admin GET {uri}"));
    }

    let writes: [(&str, &str, Value); 5] = [
        ("PUT", "/_synapse/admin/v1/saml/config", json!({"allow_existing_users": true})),
        ("PUT", "/_synapse/admin/v1/saml/mapping/alice%40idp.test", json!({"user_id": "@alice:test"})),
        ("DELETE", "/_synapse/admin/v1/saml/mapping/alice%40idp.test", Value::Null),
        ("POST", "/_synapse/admin/v1/saml/logout", json!({"user_id": "@alice:test"})),
        ("POST", "/_synapse/admin/v1/saml/metadata/refresh", Value::Null),
    ];
    for (method, uri, body) in writes {
        let (status, value) = send(&app, method, uri, Some(&user), Some(&body)).await;
        assert_error(status, &value, StatusCode::FORBIDDEN, "M_FORBIDDEN", &format!("非 admin {method} {uri}"));
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. 回调输入校验 / fail-closed
// ─────────────────────────────────────────────────────────────────────────────

/// 缺 `SAMLResponse`：GET 与 POST 两种绑定都必须是 400 `M_BAD_JSON`，且不能吐 token。
#[tokio::test]
async fn missing_saml_response_is_400_on_both_bindings() {
    let (app, _state) = saml_app().await;

    let (status, value) = send(&app, "GET", "/_matrix/client/v3/login/saml/callback", None, None).await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "GET 回调缺 SAMLResponse");
    assert!(value.get("access_token").is_none(), "失败响应不得带 access_token：{value}");

    let (status, value) = send(&app, "POST", "/_matrix/client/v3/login/saml/callback", None, Some(&json!({}))).await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "POST 回调空体");
    assert!(value.get("access_token").is_none(), "失败响应不得带 access_token：{value}");

    // 未知字段必须 400（`deny_unknown_fields`）：否则 `SAMLRsponse` 这类拼写错误会被
    // 当成"没带 SAMLResponse"静默忽略，前端拿不到原因。
    let (status, value) =
        send(&app, "POST", "/_matrix/client/v3/login/saml/callback", None, Some(&json!({"SAMLRsponse": "abc"}))).await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "POST 回调未知字段");

    // logout 回调同样必须校验缺参（GET=Redirect 绑定，POST=POST 绑定）。
    let (status, value) = send(&app, "GET", "/_matrix/client/v3/logout/saml/callback", None, None).await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "GET 登出回调缺 SAMLResponse");

    let (status, value) = send(&app, "POST", "/_matrix/client/v3/logout/saml/callback", None, Some(&json!({}))).await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "POST 登出回调缺 SAMLResponse");
}

/// base64 解不开 → 400；解开了但不是 XML → 400。两者都不能走到用户映射。
#[tokio::test]
async fn malformed_saml_response_is_400() {
    let (app, _state) = saml_app().await;

    let (status, value) = send(
        &app,
        "POST",
        "/_matrix/client/v3/login/saml/callback",
        None,
        Some(&json!({"SAMLResponse": "not base64!!"})),
    )
    .await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "非 base64 的 SAMLResponse");

    // 能 base64 解码、但不是 XML：`parse_response_envelope` 必须 400（C11：不再用正则刮字段）。
    let (status, value) = send(
        &app,
        "POST",
        "/_matrix/client/v3/login/saml/callback",
        None,
        Some(&json!({"SAMLResponse": b64("this is definitely not xml")})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "非 XML 的 SAMLResponse 必须 400，实际 {status}：{value}");
    assert!(
        value["error"].as_str().is_some_and(|error| !error.is_empty()),
        "错误必须说明原因（XML 非法 vs 编码非法要可区分）：{value}"
    );
}

/// 核心安全断言：**没有签名**的断言必须 401，且绝不能签发 token。
///
/// 这条用例挡的是"签名校验被短路"——历史上 XSW 缺陷正是先解析后验签。
#[tokio::test]
async fn unsigned_assertion_is_rejected_without_issuing_a_token() {
    let (app, _state) = saml_app().await;

    let (status, value) = send(
        &app,
        "POST",
        "/_matrix/client/v3/login/saml/callback",
        None,
        Some(&json!({"SAMLResponse": b64(&unsigned_response_xml())})),
    )
    .await;
    assert_error(status, &value, StatusCode::UNAUTHORIZED, "M_UNAUTHORIZED", "未签名断言");
    assert!(value.get("access_token").is_none(), "验签失败绝不能签发 token：{value}");
    assert!(value.get("device_id").is_none(), "验签失败绝不能签发 device_id：{value}");
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. 元数据
// ─────────────────────────────────────────────────────────────────────────────

/// SP 元数据：`application/xml` + 顶层 `md:EntityDescriptor` + ACS/SLS 两个服务声明。
#[tokio::test]
async fn sp_metadata_is_xml_entity_descriptor() {
    let (app, _state) = saml_app().await;

    let (status, content_type, body) = send_raw(&app, "/_matrix/client/v3/saml/sp_metadata").await;
    assert_eq!(status, StatusCode::OK, "sp_metadata 必须 200：{body}");
    assert!(
        content_type.starts_with("application/xml"),
        "sp_metadata 的 Content-Type 必须是 application/xml（IdP 侧按 MIME 解析），实际 {content_type}"
    );
    assert!(body.starts_with("<?xml"), "必须是 XML 声明开头的文档：{body}");
    assert!(body.contains(r#"<md:EntityDescriptor"#), "顶层必须是 md:EntityDescriptor：{body}");
    assert!(body.contains(r#"xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata""#), "缺 SAML metadata 命名空间：{body}");
    assert!(body.contains(&format!(r#"entityID="{SP_ENTITY_ID}""#)), "entityID 必须来自 sp_entity_id 配置：{body}");
    assert!(body.contains("<md:AssertionConsumerService"), "必须声明 ACS（否则 IdP 不知道往哪 POST）：{body}");
    assert!(body.contains("<md:SingleLogoutService"), "配置了 sls 就必须声明 SLS：{body}");
    assert!(
        !body.contains("bindings:HTTP-Redirect"),
        "SP 侧 SLO 端点是 POST-only（防登出 CSRF），元数据不能声明 Redirect 绑定：{body}"
    );
    assert!(
        body.contains("/_matrix/client/v3/login/saml/callback"),
        "ACS 默认 Location 必须指向真正消费 SAMLResponse 的 /login/saml/callback：{body}"
    );
    assert!(
        body.contains("/_matrix/client/v3/logout/saml/callback"),
        "SLS 默认 Location 必须指向真正消费登出消息的 /logout/saml/callback（不是需认证的发起端点）：{body}"
    );
    assert!(
        !body.contains("login/sso/redirect/saml"),
        "SP 元数据里不应出现登录重定向端点（它不接受 SAMLResponse）：{body}"
    );
    assert!(
        body.contains(r#"Binding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST""#),
        "ACS 必须是 HTTP-POST 绑定：{body}"
    );
    assert!(body.trim_end().ends_with("</md:EntityDescriptor>"), "XML 必须闭合：{body}");
}

/// IdP 元数据：返回解析后的四个字段（不是把 XML 原样吐出）。
#[tokio::test]
async fn idp_metadata_reports_parsed_entity_sso_slo_and_certificate() {
    let (app, _state) = saml_app().await;

    let (status, value) = send(&app, "GET", "/_matrix/client/v3/saml/metadata", None, None).await;
    assert_eq!(status, StatusCode::OK, "metadata 必须 200：{value}");
    assert_eq!(value["entity_id"].as_str(), Some(IDP_ENTITY_ID), "entity_id 必须解析自 EntityDescriptor：{value}");
    assert_eq!(value["sso_url"].as_str(), Some(IDP_SSO_URL), "sso_url 必须解析自 SingleSignOnService：{value}");
    assert_eq!(value["slo_url"].as_str(), Some(IDP_SLO_URL), "slo_url 必须解析自 SingleLogoutService：{value}");
    assert_eq!(value["certificate"].as_str(), Some(IDP_CERT), "certificate 必须解析自 X509Certificate：{value}");
}

/// 登录重定向：302 到 IdP 的 SSO URL，且带上 `SAMLRequest` 与 `RelayState`
/// （C8：未传 redirectUrl 时服务端也要生成 RelayState，否则响应无法与请求关联）。
#[tokio::test]
async fn login_redirect_carries_saml_request_and_generated_relay_state() {
    let (app, _state) = saml_app().await;

    let response = app
        .clone()
        .oneshot(super::with_local_connect_info(request(
            "GET",
            "/_matrix/client/v3/login/sso/redirect/saml",
            None,
            None,
        )))
        .await
        .unwrap();
    assert!(response.status().is_redirection(), "登录必须重定向到 IdP，实际 {}", response.status());
    let location = response
        .headers()
        .get(axum::http::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(location.starts_with(&format!("{IDP_SSO_URL}?")), "重定向目标必须是 IdP 的 SSO URL：{location}");
    assert!(location.contains("SAMLRequest="), "必须带 SAMLRequest：{location}");
    assert!(location.contains("RelayState="), "必须带 RelayState（用于关联响应）：{location}");

    // POST 绑定返回 JSON `{redirect_url}`（同一份 authn request，形状不同）。
    let (status, value) =
        send(&app, "POST", "/_matrix/client/v3/login/sso/redirect/saml", None, Some(&json!({}))).await;
    assert_eq!(status, StatusCode::OK, "POST 登录必须 200：{value}");
    let redirect_url = value["redirect_url"].as_str().unwrap_or_else(|| panic!("必须返回 redirect_url：{value}"));
    assert!(redirect_url.starts_with(&format!("{IDP_SSO_URL}?")), "redirect_url 必须指向 IdP：{redirect_url}");
    assert!(redirect_url.contains("SAMLRequest="), "redirect_url 必须带 SAMLRequest：{redirect_url}");
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. admin 映射 CRUD
// ─────────────────────────────────────────────────────────────────────────────

/// 空库时列表必须是 `{mappings: [], next_token: null}` —— 数组不是 `null`，游标不是 `""`。
#[tokio::test]
async fn admin_mapping_list_is_an_empty_page_with_null_cursor() {
    let (app, _state) = saml_app().await;
    let (admin, _admin_user) = super::get_admin_token(&app).await;

    let (status, value) = send(&app, "GET", "/_synapse/admin/v1/saml/mappings", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "mappings 列表必须 200：{value}");
    let mappings = value["mappings"].as_array().unwrap_or_else(|| panic!("mappings 必须是数组：{value}"));
    assert!(mappings.is_empty(), "新库不该有映射：{value}");
    assert!(value["next_token"].is_null(), "空页的 next_token 必须是 null：{value}");
}

/// 未知 `name_id` 的三个动词都是 404 `M_NOT_FOUND`（含 DELETE，不能"删 0 行也算成功"）。
#[tokio::test]
async fn admin_mapping_unknown_name_id_is_404_on_every_verb() {
    let (app, _state) = saml_app().await;
    let (admin, _admin_user) = super::get_admin_token(&app).await;
    // 写路径属于超管专属（`utils/admin_auth/privileged.rs` 把 `saml/config` 与
    // `saml/mapping/{id}` 的写方法列进黑名单：普通 admin 一律 403），所以这里换超管 token。
    let (super_admin, _super_admin_user) = super::get_admin_token_with_role(&app, "super_admin").await;
    let uri = "/_synapse/admin/v1/saml/mapping/nobody%40idp.test";

    let (status, value) = send(&app, "GET", uri, Some(&admin), None).await;
    assert_error(status, &value, StatusCode::NOT_FOUND, "M_NOT_FOUND", "GET 未知映射");

    let (status, value) = send(&app, "PUT", uri, Some(&super_admin), Some(&json!({"user_id": "@u:test"}))).await;
    assert_error(status, &value, StatusCode::NOT_FOUND, "M_NOT_FOUND", "PUT 未知映射");

    let (status, value) = send(&app, "DELETE", uri, Some(&super_admin), None).await;
    assert_error(status, &value, StatusCode::NOT_FOUND, "M_NOT_FOUND", "DELETE 未知映射");
}

/// PUT 映射必须至少给一个字段，且拒绝未知字段（否则"以为改了属性其实没改"）。
#[tokio::test]
async fn admin_mapping_put_requires_a_known_field() {
    let (app, _state) = saml_app().await;
    let (super_admin, _super_admin_user) = super::get_admin_token_with_role(&app, "super_admin").await;
    let uri = "/_synapse/admin/v1/saml/mapping/alice%40idp.test";

    let (status, value) = send(&app, "PUT", uri, Some(&super_admin), Some(&json!({}))).await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "PUT 空体");

    let (status, value) = send(&app, "PUT", uri, Some(&super_admin), Some(&json!({"matrix_id": "@u:test"}))).await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "PUT 未知字段");
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. admin 配置（脱敏 + 热更白名单）
// ─────────────────────────────────────────────────────────────────────────────

/// 配置读回必须脱敏：只报 `has_sp_private_key` / `has_sp_certificate` 布尔，
/// 绝不能把私钥/证书原文吐给 admin 前端（会进日志、进浏览器缓存）。
#[tokio::test]
async fn admin_config_is_sanitized_and_never_leaks_secrets() {
    let (app, _state) = saml_app().await;
    let (admin, _admin_user) = super::get_admin_token(&app).await;

    let (status, value) = send(&app, "GET", "/_synapse/admin/v1/saml/config", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "config 必须 200：{value}");
    assert_eq!(value["enabled"], json!(true), "启用态必须如实上报：{value}");
    assert_eq!(value["has_metadata_xml"], json!(true), "配置了 metadata_xml 必须报 true：{value}");
    assert!(value["has_sp_private_key"].is_boolean(), "必须用布尔位代替私钥原文：{value}");
    assert!(value["has_sp_certificate"].is_boolean(), "必须用布尔位代替证书原文：{value}");
    // 属性映射必须可见（admin 要能核对）——默认未配置时三项是 `null`，键本身必须存在。
    for key in ["uid", "email", "displayname"] {
        assert!(
            value["attribute_mapping"].get(key).is_some(),
            "attribute_mapping 必须暴露 `{key}` 键（未配置时为 null）：{value}"
        );
    }

    let serialized = value.to_string();
    // 注意匹配 `"字段":`：`has_sp_private_key` 这类布尔位的**键名**本身含子串，不算泄露。
    for leaked in [r#""sp_private_key":"#, r#""sp_certificate":"#, "PRIVATE KEY", "BEGIN CERTIFICATE", IDP_CERT] {
        assert!(!serialized.contains(leaked), "配置响应泄露了敏感字段 `{leaked}`：{value}");
    }
}

/// 热更白名单：密钥类字段 400；可变字段生效并**回读**验证（含持久化到
/// `saml_config_overrides` 的那一步 —— 只改内存会让重启后配置回退）。
#[tokio::test]
async fn admin_config_rejects_secret_fields_and_persists_mutable_ones() {
    let (app, _state) = saml_app().await;
    let (super_admin, _super_admin_user) = super::get_admin_token_with_role(&app, "super_admin").await;
    let uri = "/_synapse/admin/v1/saml/config";

    let (status, value) =
        send(&app, "PUT", uri, Some(&super_admin), Some(&json!({"sp_private_key": "-----BEGIN PRIVATE KEY-----"})))
            .await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "热更私钥");
    assert!(
        value["error"].as_str().unwrap_or_default().contains("sp_private_key"),
        "错误信息必须点名被拒字段，否则运维无从下手：{value}"
    );

    // 非对象体也必须 400（不是一个 JSON patch）。
    let (status, value) = send(&app, "PUT", uri, Some(&super_admin), Some(&json!(["enabled"]))).await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "数组体");

    let (status, value) = send(&app, "PUT", uri, Some(&super_admin), Some(&json!({"session_lifetime": 4242}))).await;
    assert_eq!(status, StatusCode::OK, "可变字段必须 200：{value}");
    assert_eq!(value["session_lifetime"], json!(4242), "PUT 的响应必须反映生效值：{value}");

    let (status, value) = send(&app, "GET", uri, Some(&super_admin), None).await;
    assert_eq!(status, StatusCode::OK, "config 回读必须 200：{value}");
    assert_eq!(value["session_lifetime"], json!(4242), "GET 必须看到 PUT 的值（否则只是改了内存副本）：{value}");
}

/// admin 触发登出：未绑定的用户是**幂等 no-op**（`sessions_invalidated == 0`），
/// 空 `user_id` 是 400 —— 不能把"没会话"当成错误，也不能把空串当成合法用户。
#[tokio::test]
async fn admin_logout_for_unknown_user_is_a_noop() {
    let (app, _state) = saml_app().await;
    let (admin, _admin_user) = super::get_admin_token(&app).await;

    let (status, value) = send(
        &app,
        "POST",
        "/_synapse/admin/v1/saml/logout",
        Some(&admin),
        Some(&json!({"user_id": "@nobody:matrix.test"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "无会话用户登出必须 200：{value}");
    assert_eq!(value["sessions_invalidated"], json!(0), "没有 SAML 会话就不该报作废数：{value}");
    assert!(value["redirect_url"].is_null(), "没有 SLO 就没有 redirect_url：{value}");
    assert_eq!(value["user_id"].as_str(), Some("@nobody:matrix.test"), "必须回显处理对象：{value}");

    let (status, value) =
        send(&app, "POST", "/_synapse/admin/v1/saml/logout", Some(&admin), Some(&json!({"user_id": ""}))).await;
    assert_error(status, &value, StatusCode::BAD_REQUEST, "M_BAD_JSON", "空 user_id");
}

/// 普通用户自助登出：没有 SAML 会话时返回说明性 200，而不是 404/500。
#[tokio::test]
async fn user_logout_without_saml_session_reports_no_session() {
    let (app, _state) = saml_app().await;
    let user = super::create_test_user(&app).await;

    let (status, value) = send(&app, "POST", "/_matrix/client/v3/logout/saml", Some(&user), Some(&json!({}))).await;
    assert_eq!(status, StatusCode::OK, "无会话用户自助登出必须 200：{value}");
    assert!(
        value["message"].as_str().is_some_and(|message| !message.is_empty()),
        "必须说明「没有活动会话」，让客户端知道可以继续本地登出：{value}"
    );
    assert!(value.get("redirect_url").is_none(), "没有会话就不该编造 redirect_url：{value}");
}
