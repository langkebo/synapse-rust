use serde_json::json;

use super::*;

/// MSC4354 must be **derived from the served route surface**, not hardcoded.
///
/// Both directions are asserted, and the second one is the real guard: a
/// hardcoded `true` would keep advertising sticky events on a build where
/// the route is not registered (a promise the server cannot keep), while a
/// hardcoded `false` would hide a feature that *is* being served — which is
/// exactly the defect this declaration was added to fix.
#[test]
fn test_msc4354_is_declared_from_the_sticky_route_surface_only() {
    const STICKY_WRITE: &str = "/_matrix/client/unstable/org.matrix.msc4354/rooms/{room_id}/sticky_events";
    let config = Config::default();

    let served = governance_with_routes(&config, vec![("POST", STICKY_WRITE)]);
    assert_eq!(
        served.build_client_versions()["unstable_features"]["org.matrix.msc4354"],
        json!(true),
        "sticky write route registered => MSC4354 must be advertised"
    );

    // Negative control: same config, route absent. A constant declaration
    // cannot satisfy both this and the assertion above.
    let not_served = governance_with_routes(&config, vec![("POST", "/_matrix/client/v3/createRoom")]);
    assert_eq!(
        not_served.build_client_versions()["unstable_features"]["org.matrix.msc4354"],
        json!(false),
        "sticky write route absent => MSC4354 must NOT be advertised"
    );
}

/// MSC2666 must be **derived from the served route surface**, not hardcoded.
///
/// Same two-direction guard as [`Self::test_msc4354_is_declared_from_the_sticky_route_surface_only`]:
/// the route being registered must advertise the feature (otherwise the
/// implemented endpoint stays undiscoverable), and its absence must not
/// (otherwise the server promises a path it does not serve).
#[test]
fn test_msc2666_is_declared_from_the_mutual_rooms_route_surface_only() {
    const MUTUAL_ROOMS: &str = "/_matrix/client/unstable/uk.half-shot.msc2666/user/mutual_rooms";
    let config = Config::default();

    let served = governance_with_routes(&config, vec![("GET", MUTUAL_ROOMS)]);
    assert_eq!(
        served.build_client_versions()["unstable_features"]["uk.half-shot.msc2666.query_mutual_rooms"],
        json!(true),
        "mutual_rooms 路由在服务 => MSC2666 必须被宣告"
    );

    // Negative control: same config, route absent.
    let not_served = governance_with_routes(&config, vec![("GET", "/_matrix/client/v3/createRoom")]);
    assert_eq!(
        not_served.build_client_versions()["unstable_features"]["uk.half-shot.msc2666.query_mutual_rooms"],
        json!(false),
        "mutual_rooms 路由缺席 => MSC2666 不得被宣告"
    );

    // 只有短名不够：matrix-js-sdk 见短名而不见 `.query_mutual_rooms` 时会退到
    // `/user/shared_rooms/{userId}`（本仓不服务）。短名不得代替长名存在。
    assert!(
        !not_served.build_client_versions()["unstable_features"]
            .as_object()
            .expect("unstable_features")
            .contains_key("uk.half-shot.msc2666"),
        "不得只宣告短名 `uk.half-shot.msc2666`"
    );
}

/// 能力声明的**探针路径**必须指向真实注册的路由。
///
/// 这里两条曾经探的是不存在的路径：
/// - `GET /_matrix/client/v3/rooms/{room_id}/summary`（摘要实际在 v1/vendor）；
/// - `POST /_matrix/client/v1/widgets`（widgets 实际在 vendor）。
///
/// 后果是能力恒为 `false`，而接口一直在服务 —— 声明与实现相反，
/// 客户端（含本仓的集成测试 `api_auth_routes_tests`）据此会走降级分支。
/// 正向 + 反向对照一起断言，避免"换个常量"式的伪修复。
#[test]
fn test_room_summary_and_widget_probes_point_at_served_routes() {
    const SUMMARY_V1: &str = "/_matrix/client/v1/rooms/{room_id}/summary";
    const SUMMARY_V3_PHANTOM: &str = "/_matrix/client/v3/rooms/{room_id}/summary";
    const WIDGETS_VENDOR: &str = "/_matrix/vendor/v1/widgets";
    const WIDGETS_CLIENT_PHANTOM: &str = "/_matrix/client/v1/widgets";
    let config = Config::default();

    let summary_served = governance_with_routes(&config, vec![("GET", SUMMARY_V1)]);
    assert!(summary_served.room_summary_capability().enabled(), "摘要路由（v1）在服务 => m.room.summary 必须为 true");
    let summary_phantom = governance_with_routes(&config, vec![("GET", SUMMARY_V3_PHANTOM)]);
    assert!(!summary_phantom.room_summary_capability().enabled(), "v3 摘要路径不存在，不能驱动该能力");

    let widgets_served = governance_with_routes(&config, vec![("POST", WIDGETS_VENDOR)]);
    assert!(widgets_served.widget_capability().enabled(), "vendor widgets 路由在服务 => widget 能力必须为 true");
    let widgets_phantom = governance_with_routes(&config, vec![("POST", WIDGETS_CLIENT_PHANTOM)]);
    assert!(!widgets_phantom.widget_capability().enabled(), "client/v1/widgets 不存在，不能驱动该能力");
}

/// MSC4133 `m.profile_fields` 必须**按稳定路由面推导**，不能硬编码 `true`。
///
/// 这个能力位的语义是"客户端可以走**稳定** `GET /profile/{userId}/{keyName}`"。
/// 此前实现是 `insert_enabled_capability(..., true)`，于是：
///   · 若稳定路由未被注册（例如某个特性/装配分支漏挂），能力位仍然说"有" ⇒
///     客户端直接打稳定路径拿到 404 —— 这正是"对外承诺与实现相反"；
///   · 反过来，只声明不稳定命名空间（`uk.tcpip.msc4133`）也不足以让客户端
///     走稳定 API。
///
/// 正向：稳定路由在服务 ⇒ `true`；反向：只有不稳定路由 ⇒ `false`。
/// 常量实现无法同时满足这两条，因此"改回 `true`"会被本用例立刻挡下。
#[test]
fn test_msc4133_profile_fields_tracks_the_stable_route_only() {
    const STABLE: &str = "/_matrix/client/v3/profile/{user_id}/{key_name}";
    const UNSTABLE_ONLY: &str = "/_matrix/client/unstable/uk.tcpip.msc4133/profile/{user_id}/{key_name}";
    let config = Config::default();

    let served = governance_with_routes(&config, vec![("GET", STABLE)]);
    assert!(
        served.profile_fields_capability().enabled(),
        "稳定 profile/{{user_id}}/{{key_name}} 路由在服务 => m.profile_fields 必须为 true"
    );

    let unstable_only = governance_with_routes(&config, vec![("GET", UNSTABLE_ONLY)]);
    assert!(
        !unstable_only.profile_fields_capability().enabled(),
        "只有不稳定命名空间不能驱动 m.profile_fields（能力位承诺的是稳定 API）"
    );

    // 与响应体一致：能力位取自同一推导，不是另一条硬编码路径。
    let body = served.build_capabilities_response(true);
    assert_eq!(
        body["capabilities"]["m.profile_fields"]["enabled"],
        json!(true),
        "响应体里的 m.profile_fields 必须与推导一致"
    );
    let body_unstable_only = unstable_only.build_capabilities_response(true);
    assert_eq!(
        body_unstable_only["capabilities"]["m.profile_fields"]["enabled"],
        json!(false),
        "缺少稳定路由时响应体也必须报 false"
    );
}

// -----------------------------------------------------------------------
// SSO provider tests
// -----------------------------------------------------------------------
#[test]
#[cfg(not(feature = "cas-sso"))]
fn test_sso_providers_none_by_default() {
    let g = governance_with_default_config();
    let providers = g.sso_providers();
    assert!(providers.is_empty(), "default config should have no SSO providers");
}

/// SAML brand 必须同时满足「配置启用」与「路由已编译」。
///
/// 反证：此前只看 `config.saml.enabled`，于是 `saml-sso` 未编译的构建
/// （例如 `ENABLED_EXTENSIONS=friends,burn-after-read`）一旦配置里写了
/// `saml.enabled = true`，`/capabilities.m.sso.providers` 会声明 `saml`，
/// 而 25 条 saml 路由全部 `404 M_UNRECOGNIZED`（BE-01 同类）。
///
/// 另外 `enabled` 单独为真也不够：`SamlConfig::is_enabled()` 还要求 metadata
/// （`metadata_url` / `metadata_xml`），`/login/sso/redirect` 用的正是后者，
/// 两边必须逐字一致，否则会出现「声明了 saml 但重定向 400」。
#[test]
fn test_sso_providers_saml_requires_both_config_and_compiled_routes() {
    let mut enabled_config = Config::default();
    enabled_config.saml.enabled = true;
    enabled_config.saml.metadata_url = Some("https://idp.example.com/metadata".to_string());
    let enabled_governance = CapabilityGovernance::new(&enabled_config, vec![]);
    assert_eq!(
        enabled_governance.sso_providers().contains(&"saml"),
        cfg!(feature = "saml-sso"),
        "saml brand must follow the saml-sso compile gate, not the config flag alone"
    );

    // `enabled = true` 但没有 metadata：`is_enabled()` 为 false，任何构建都不得声明。
    let mut missing_metadata = Config::default();
    missing_metadata.saml.enabled = true;
    assert!(
        !CapabilityGovernance::new(&missing_metadata, vec![]).sso_providers().contains(&"saml"),
        "saml without metadata is not a runnable provider and must never be declared"
    );

    let disabled_config = Config::default();
    assert!(
        !CapabilityGovernance::new(&disabled_config, vec![]).sso_providers().contains(&"saml"),
        "saml disabled in config must never be declared"
    );
}

#[test]
fn test_sso_providers_includes_oidc_when_enabled() {
    // Regression: `sso_providers()` previously omitted OIDC even when an
    // external IdP or builtin provider was configured, causing the
    // `m.sso.providers` capability to miss the `oidc` brand.
    let mut config = Config::default();
    assert!(
        !governance_with_routes(&config, vec![]).sso_providers().contains(&"oidc"),
        "default config should not list oidc provider"
    );

    // Simulate external OIDC enabled.
    config.oidc.enabled = true;
    config.oidc.issuer = "https://idp.example.com".to_string();
    config.oidc.client_id = "synapse-rust".to_string();
    assert!(
        governance_with_routes(&config, vec![]).sso_providers().contains(&"oidc"),
        "enabled external OIDC should appear as an sso provider"
    );

    // Simulate builtin OIDC enabled (without external OIDC).
    // 内置 provider **不进** `m.sso.providers`：`/login/sso/redirect` 不服务它，
    // 它通过独立的 `m.login.oidc` 流 + `POST /_matrix/client/v3/oidc/login` 表达。
    // 因此不论 `builtin-oidc` 是否编译，这里都不应出现 `oidc` brand。
    let mut config2 = Config::default();
    config2.builtin_oidc.enabled = true;
    config2.builtin_oidc.issuer = "https://hs.example.com".to_string();
    config2.builtin_oidc.users.push(synapse_common::config::BuiltinOidcUser {
        id: "@alice:example.com".to_string(),
        username: "alice".to_string(),
        password: Some("password".to_string()),
        password_hash: None,
        email: "alice@example.com".to_string(),
        displayname: Some("Alice".to_string()),
    });
    assert!(
        !governance_with_routes(&config2, vec![]).sso_providers().contains(&"oidc"),
        "builtin OIDC must not be declared in m.sso.providers; it has its own m.login.oidc flow"
    );
}
