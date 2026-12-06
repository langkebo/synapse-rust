//! Unit tests for [`IdentityService`] — focus on the pure validation
//! path (`validate_id_server`) and the trusted-server accessors that
//! have no HTTP/DB dependency.
//!
//! `validate_id_server` is security-critical (SSRF prevention + allow-list
//! enforcement) and has many branches. Coverage is prioritized here.
//!
//! HTTP-backed methods (`bind_three_pid`, `unbind_three_pid`,
//! `request_3pid_verification`, `check_3pid_validity`, `invite_3pid`)
//! are exercised via `wiremock` + the `test-utils` base-URL seam
//! (see `make_service_with_mock`) — the SSRF guard would otherwise
//! reject the mock server's 127.0.0.1 loopback address.
//!
//! `bind_three_pid`'s success path writes through to storage, so only its
//! pre-DB error branches are covered here; the full round-trip stays in
//! the integration tests under `tests/integration/`.

use super::*;
// IdentityService fields are pub(crate), so tests in the same module can
// access them directly. We bypass `new()` to avoid `default_client()` which
// requires a Tokio runtime. The pool is `connect_lazy` so no real connection
// is opened; storage is never queried by these pure-function tests.
fn make_service(trusted: Vec<String>) -> IdentityService {
    let pool = std::sync::Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_lazy("postgresql://x:x@127.0.0.1:1/__test__")
            .expect("connect_lazy should not fail at construction"),
    );
    IdentityService {
        storage: IdentityStorage::new(&pool),
        // Client::new() is fine here — we never send HTTP requests in these tests.
        http_client: reqwest::Client::new(),
        trusted_servers: trusted,
        test_base_url: None,
    }
}

#[cfg(feature = "test-utils")]
/// Build service with test_base_url 接缝，用于 wiremock mock identity server。
fn make_service_with_mock(base_url: String) -> IdentityService {
    let pool = std::sync::Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_lazy("postgresql://x:x@127.0.0.1:1/__test__")
            .expect("connect_lazy should not fail at construction"),
    );
    IdentityService::with_test_base_url(IdentityStorage::new(&pool), vec![], base_url)
}

// --- validate_id_server 测试（已存在） ---
// 这些验证的是纯函数，覆盖 SSRF 防护的分支。

// --- validate_id_server: basic format checks ---

#[tokio::test]
async fn validate_id_server_accepts_valid_hostname() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("identity.example.com").is_ok());
    assert!(svc.validate_id_server("id.matrix.org").is_ok());
}

#[tokio::test]
async fn validate_id_server_accepts_hostname_with_port() {
    let svc = make_service(vec![]);
    // SSRF rule: host (before ':') must be a public hostname; port is fine.
    assert!(svc.validate_id_server("identity.example.com:8443").is_ok());
}

#[tokio::test]
async fn validate_id_server_rejects_empty() {
    let svc = make_service(vec![]);
    let err = svc.validate_id_server("").unwrap_err();
    assert!(err.message.contains("cannot be empty"), "msg: {}", err.message);
}

#[tokio::test]
async fn validate_id_server_rejects_path_traversal() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("example.com/foo").is_err());
    assert!(svc.validate_id_server("example.com\\bar").is_err());
}

#[tokio::test]
async fn validate_id_server_rejects_leading_or_trailing_dot() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server(".example.com").is_err());
    assert!(svc.validate_id_server("example.com.").is_err());
}

// --- SSRF / private address rejection ---

#[tokio::test]
async fn validate_id_server_rejects_localhost() {
    let svc = make_service(vec![]);
    let err = svc.validate_id_server("localhost").unwrap_err();
    assert!(err.message.contains("private/local"), "msg: {}", err.message);
}

#[tokio::test]
async fn validate_id_server_rejects_loopback() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("127.0.0.1").is_err());
    assert!(svc.validate_id_server("127.0.0.1:8443").is_err());
    assert!(svc.validate_id_server("127.255.255.254").is_err());
}

#[tokio::test]
async fn validate_id_server_rejects_private_10_dot() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("10.0.0.1").is_err());
    assert!(svc.validate_id_server("10.255.255.255").is_err());
}

#[tokio::test]
async fn validate_id_server_rejects_private_192_168() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("192.168.1.1").is_err());
}

/// 回归：原先的私网判定是一串 `host.starts_with("10.")` 前缀匹配，**漏掉了
/// `172.16.0.0/12`**（与 MED-15 推送网关同一写法）。改用共享
/// `is_ip_in_blacklist` 后必须覆盖到。
#[tokio::test]
async fn validate_id_server_rejects_private_172_16_over_12() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("172.16.0.1").is_err(), "172.16.0.1 在 172.16/12 内");
    assert!(svc.validate_id_server("172.31.255.254").is_err(), "172.31.255.254 是 /12 上界");
    // `172.32.0.1` 在 /12 之外，属公网地址，不应被私网规则拒绝。
    // （白名单为空 ⇒ 不做成员检查，因此这里是 Ok。）
    assert!(svc.validate_id_server("172.32.0.1").is_ok());
}

/// 回归：CGNAT (`100.64.0.0/10`) 同样不在原先的前缀列表里，但共享黑名单包含它。
#[tokio::test]
async fn validate_id_server_rejects_cgnat() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("100.64.0.1").is_err());
}

/// 回归：IPv4-mapped IPv6（`::ffff:127.0.0.1`）在旧实现里既不是 `127.` 前缀
/// 也不是任何已知形式，会被当成普通域名放过。共享黑名单做了 unmap。
#[tokio::test]
async fn validate_id_server_rejects_ipv4_mapped_ipv6() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("::ffff:127.0.0.1").is_err(), "mapped loopback 必须拒绝");
    assert!(svc.validate_id_server("::ffff:10.0.0.1").is_err(), "mapped private 必须拒绝");
}

/// 回归：IPv6 字面量带方括号 + 端口时，`host_of` 必须正确剥出地址本体，
/// 否则 `[::1]:8443` 会被当成域名去解析（旧实现按第一个 `:` 切，得到 "["）。
#[tokio::test]
async fn validate_id_server_rejects_bracketed_ipv6_loopback() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("[::1]").is_err());
    assert!(svc.validate_id_server("[::1]:8443").is_err());
    assert!(svc.validate_id_server("::1").is_err());
}

#[tokio::test]
async fn validate_id_server_rejects_link_local_169_254() {
    let svc = make_service(vec![]);
    // AWS / cloud link-local — must not be reachable as an identity server.
    assert!(svc.validate_id_server("169.254.169.254").is_err());
}

#[tokio::test]
async fn validate_id_server_rejects_broadcast() {
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("0.0.0.0").is_err());
    assert!(svc.validate_id_server("0.1.2.3").is_err());
}

// --- trusted-server allow-list ---

#[tokio::test]
async fn validate_id_server_trusted_empty_list_allows_any_public() {
    // Empty trusted_servers → no allow-list enforcement (back-compat).
    let svc = make_service(vec![]);
    assert!(svc.validate_id_server("any-id-server.example.org").is_ok());
}

#[tokio::test]
async fn validate_id_server_trusted_list_accepts_member() {
    let svc = make_service(vec!["id.example.com".to_string(), "id.matrix.org".to_string()]);
    assert!(svc.validate_id_server("id.example.com").is_ok());
    assert!(svc.validate_id_server("id.matrix.org").is_ok());
}

#[tokio::test]
async fn validate_id_server_trusted_list_rejects_non_member() {
    let svc = make_service(vec!["id.example.com".to_string()]);
    let err = svc.validate_id_server("id.attacker.org").unwrap_err();
    assert!(err.message.contains("not in the trusted servers list"), "msg: {}", err.message);
}

#[tokio::test]
async fn validate_id_server_trusted_list_ignores_private_even_if_listed() {
    // Private/local rejection fires before trusted-list check, so listing
    // "localhost" as trusted does not bypass SSRF protection.
    let svc = make_service(vec!["localhost".to_string()]);
    assert!(svc.validate_id_server("localhost").is_err());
}

// --- trusted_servers accessor ---

#[tokio::test]
async fn get_trusted_servers_returns_configured_list() {
    let svc = make_service(vec!["a.example.com".to_string(), "b.example.com".to_string()]);
    assert_eq!(svc.get_trusted_servers(), &["a.example.com", "b.example.com"]);
}

#[tokio::test]
async fn get_trusted_servers_returns_empty_when_unset() {
    let svc = make_service(vec![]);
    assert!(svc.get_trusted_servers().is_empty());
}

// --- wiremock-backed HTTP method tests (test-utils only) ---
// 这些测试用 make_service_with_mock 注入 wiremock mock server 的 base_url，
// 绕过 SSRF 校验（mock server 是 127.0.0.1:port，本来就会被 validate_id_server 拒绝），
// 从而对 5 个 HTTP 方法做真实请求-响应路径的单元测试。
//
// 边界说明：
// - request_3pid_verification / check_3pid_validity / unbind_three_pid / invite_3pid
//   不写入 DB，可完整覆盖成功与失败分支。
// - bind_three_pid 成功路径会调用 storage.add_three_pid（真实 DB），
//   make_service_with_mock 用 connect_lazy 的惰性 pool 兜底，此处只测
//   不落库的失败分支（响应缺 address / 非 2xx）。

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn request_3pid_verification_success_returns_sid() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/requestAuth"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "sid": "sid_abc123" })))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    // 控制台信息：即使 id_server 是 "127.0.0.1" 也会被接缝跳过 SSRF，
    // 实际用的是 with_test_base_url 注入的 base_url。
    let sid = svc
        .request_3pid_verification("127.0.0.1", "token", "email", "user@example.com", "@user:example.com")
        .await
        .unwrap();
    assert_eq!(sid, "sid_abc123");
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn request_3pid_verification_missing_sid_errors() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/requestAuth"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "medium": "email" })))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    let err = svc
        .request_3pid_verification("127.0.0.1", "token", "email", "user@example.com", "@user:example.com")
        .await
        .unwrap_err();
    assert!(err.message.contains("Missing sid"), "msg: {}", err.message);
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn request_3pid_verification_non_2xx_errors() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/requestAuth"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    let err = svc
        .request_3pid_verification("127.0.0.1", "token", "email", "user@example.com", "@user:example.com")
        .await
        .unwrap_err();
    assert!(err.message.contains("Identity server returned error"), "msg: {}", err.message);
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn check_3pid_validity_valid_true() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/getValidationStatus"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "valid": true })))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    let valid = svc.check_3pid_validity("127.0.0.1", "sid_abc", "secret").await.unwrap();
    assert!(valid);
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn check_3pid_validity_valid_false() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/getValidationStatus"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "valid": false })))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    let valid = svc.check_3pid_validity("127.0.0.1", "sid_abc", "secret").await.unwrap();
    assert!(!valid);
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn check_3pid_validity_non_2xx_returns_false() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/getValidationStatus"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    // 非 2xx（如 404）→ Ok(false)，不报错。
    let valid = svc.check_3pid_validity("127.0.0.1", "sid_abc", "secret").await.unwrap();
    assert!(!valid);
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn unbind_three_pid_success() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/unbind"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    svc.unbind_three_pid("127.0.0.1", "token", "user@example.com", "email").await.unwrap();
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn unbind_three_pid_not_found_is_ok() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/unbind"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    // 404 → 容错（idempotent unbind），不报错。
    svc.unbind_three_pid("127.0.0.1", "token", "user@example.com", "email").await.unwrap();
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn unbind_three_pid_5xx_errors() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/unbind"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    let err = svc.unbind_three_pid("127.0.0.1", "token", "user@example.com", "email").await.unwrap_err();
    assert!(err.message.contains("Identity server returned error"), "msg: {}", err.message);
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn invite_3pid_success_returns_user_id() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v1/invite"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "user_id": "@invitee:example.com",
            "signed": { "signatures": {} }
        })))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    let resp = svc
        .invite_3pid("!room:example.com", "@inviter:example.com", "email", "invitee@example.com", "127.0.0.1", "token")
        .await
        .unwrap();
    assert_eq!(resp.user_id.as_deref(), Some("@invitee:example.com"));
    assert!(resp.signed.is_some());
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn invite_3pid_not_found_returns_empty() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v1/invite"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    // 404 → 返回空 InvitationResponse（address 无对应用户的场景）。
    let resp = svc
        .invite_3pid("!room:example.com", "@inviter:example.com", "email", "invitee@example.com", "127.0.0.1", "token")
        .await
        .unwrap();
    assert_eq!(resp.user_id, None);
    assert_eq!(resp.signed, None);
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn invite_3pid_5xx_errors() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v1/invite"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    let err = svc
        .invite_3pid("!room:example.com", "@inviter:example.com", "email", "invitee@example.com", "127.0.0.1", "token")
        .await
        .unwrap_err();
    assert!(err.message.contains("Identity server returned error"), "msg: {}", err.message);
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn bind_three_pid_missing_address_errors() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/bind"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "medium": "email" })))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    // 响应缺 address → 在写库前返回错误（不触发 DB 写入）。
    let err = svc.bind_three_pid("127.0.0.1", "token", "sid", "secret", "@user:example.com").await.unwrap_err();
    assert!(err.message.contains("did not contain a valid address"), "msg: {}", err.message);
}

#[cfg(feature = "test-utils")]
#[tokio::test]
async fn bind_three_pid_non_2xx_errors() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_matrix/identity/v3/3pid/bind"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&mock_server)
        .await;

    let svc = make_service_with_mock(mock_server.uri());
    let err = svc.bind_three_pid("127.0.0.1", "token", "sid", "secret", "@user:example.com").await.unwrap_err();
    assert!(err.message.contains("Identity server returned error"), "msg: {}", err.message);
}

// --- validate_id_server: SSRF 解析混淆 ---
// `id_server_url` 以字符串拼接 `https://{id_server}{path}`；若 id_server 含
// `@` / `?` / `#`，`host_of` 校验的 host 与实际连接目标不一致，例如
// `evil.com:8448@127.0.0.1` 通过校验却连到 127.0.0.1。
#[tokio::test]
async fn validate_id_server_rejects_userinfo_and_delimiter_confusion() {
    let svc = make_service(vec![]);
    for bad in ["evil.com:8448@127.0.0.1", "127.0.0.1:443@evil.com", "127.0.0.1?x=1", "127.0.0.1#frag"] {
        assert!(svc.validate_id_server(bad).is_err(), "must reject {bad:?}");
    }
}

#[tokio::test]
async fn validate_id_server_rejects_whitespace_and_control_chars() {
    let svc = make_service(vec![]);
    for bad in ["identity.example.com ", "identity.example.com\t", "identity.example.com\n", "identity.example.com\r"] {
        assert!(svc.validate_id_server(bad).is_err(), "must reject {bad:?}");
    }
}

// 拒绝原因只进服务端日志；对外错误不得回显解析到的内网 IP。
#[test]
fn id_server_rejection_does_not_echo_resolved_ip() {
    let err = id_server_rejected("evil.example", "Host evil.example resolves to blacklisted IP 10.1.2.3");
    assert!(!err.message.contains("10.1.2.3"), "leaked IP: {}", err.message);
    assert!(!err.message.contains("resolves to"), "leaked detail: {}", err.message);
    assert!(err.message.contains("not allowed"), "unexpected message: {}", err.message);
}

// 钉扎 client：必须拿到已验证 IP 才能构造，空集合直接拒绝（fail-closed）。
#[test]
fn pinned_identity_client_requires_verified_ips() {
    assert!(pinned_identity_client("https://identity.example.com", &[]).is_err());
    let ip: std::net::IpAddr = "1.1.1.1".parse().unwrap();
    assert!(pinned_identity_client("https://identity.example.com", &[ip]).is_ok());
}
