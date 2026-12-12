//! Capability governance — domain logic for Matrix client capabilities,
//! version negotiation, and SSO provider discovery.
//!
//! This module is a pure domain service. It depends on `synapse_common` for
//! config types and room version metadata, but has zero HTTP awareness.
//! Route-surface checks are driven by a pre-computed set of registered
//! `(method, path)` tuples passed in by the HTTP layer.

use std::collections::HashSet;

use synapse_common::config::Config;

mod capabilities;
mod versions;

#[cfg(test)]
mod tests;

// ---------------------------------------------------------------------------
// Route surface — lightweight representation of registered HTTP routes
// ---------------------------------------------------------------------------

/// A single `(method, path)` route entry used for capability gating.
///
/// The capability module does not import the main crate's `RouteEntry` type;
/// instead the HTTP layer converts its route manifests into these lightweight
/// entries before constructing a [`CapabilityGovernance`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RouteCheck {
    /// The `method` field.
    pub method: String,
    /// The `path` field.
    pub path: &'static str,
}

impl RouteCheck {
    /// See [`new`].
    pub fn new(method: String, path: &'static str) -> Self {
        Self { method, path }
    }
}

// ---------------------------------------------------------------------------
// Client API version support
// ---------------------------------------------------------------------------

/// The `ClientApiVersionSupport` struct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ClientApiVersionSupport {
    version: &'static str,
}

impl ClientApiVersionSupport {
    /// See [`stable`].
    pub const fn stable(version: &'static str) -> Self {
        Self { version }
    }

    /// See [`version`].
    pub const fn version(self) -> &'static str {
        self.version
    }
}

/// Constant `CLIENT_API_VERSION_SUPPORT`.
///
/// The server only registers the `/_matrix/client/v3` route surface, so it
/// declares the stable v1 family exclusively. The legacy `r0.x` versions are
/// intentionally NOT advertised: declaring them would promise an r0 endpoint
/// surface that does not exist. (Upstream Synapse still lists `r0.0.1` ..
/// `r0.6.1` for historical reasons — see `rust/src/handlers/versions.py` in
/// `element-hq/synapse`. Clients must not rely on them.)
///
/// The **ceiling** of this list is this repo's declared Matrix baseline, and
/// `AGENTS.md` §"Current external baselines" points at it as the single source
/// of truth. Every entry MUST have a matching row in
/// [`CLIENT_API_VERSION_EVIDENCE`]; `declared_versions_have_evidence` fails
/// otherwise, so "bump the ceiling" can never be a one-line change.
pub(crate) const CLIENT_API_VERSION_SUPPORT: &[ClientApiVersionSupport] = &[
    ClientApiVersionSupport::stable("v1.1"),
    ClientApiVersionSupport::stable("v1.2"),
    ClientApiVersionSupport::stable("v1.3"),
    ClientApiVersionSupport::stable("v1.4"),
    ClientApiVersionSupport::stable("v1.5"),
    ClientApiVersionSupport::stable("v1.6"),
    ClientApiVersionSupport::stable("v1.7"),
    ClientApiVersionSupport::stable("v1.8"),
    ClientApiVersionSupport::stable("v1.9"),
    ClientApiVersionSupport::stable("v1.10"),
    ClientApiVersionSupport::stable("v1.11"),
    ClientApiVersionSupport::stable("v1.12"),
    ClientApiVersionSupport::stable("v1.13"),
    // v1.14 added per VERSION_GAP_ANALYSIS.md audit (2026-06-28).
    // Only 1 niche gap: POST /v3/users/{userId}/report (MSC4260).
    // All other v1.14 changes (server_name removal from join/knock,
    // editorial clarifications) are already supported.
    ClientApiVersionSupport::stable("v1.14"),
    // v1.15 (spec 2025-06-26) — see `CLIENT_API_VERSION_EVIDENCE` for the
    // per-item detail and the explicit gaps.
    ClientApiVersionSupport::stable("v1.15"),
    // v1.16 (spec 2025-09-17) — headline feature MSC4222 is implemented.
    ClientApiVersionSupport::stable("v1.16"),
    // v1.17 (spec 2025-12-18) — no new C-S endpoints; MSC4210 is behavioural.
    ClientApiVersionSupport::stable("v1.17"),
];

const BASE_UNSTABLE_FEATURES: &[(&str, bool)] = &[
    ("m.lazy_load_members", true),
    ("m.require_identity_server", false),
    // Phone (MSISDN) verification is not implemented — no SMS service,
    // no msisdn requestToken/submitToken routes. Declaring this as false
    // prevents clients from offering a login-via-phone path that cannot
    // complete. See WEB_FRONTEND_BACKEND_EXECUTION_CHECKLIST feature gap.
    ("m.supports_login_via_phone_number", false),
    // MSC4133 / MSC3882 / MSC4140 曾经在此以字面量 `true` 宣告，与"其余能力由路由面反推"
    // 的口径不一致（同一能力两个来源，可各自漂移）。现统一改为 capability 探针，
    // 见 `versions.rs::unstable_feature_flags`。
    // MSC1763 Extensible Events: server-side text extraction is always
    // available (see `extensible_events::extract_text_from_event_content`),
    // so we declare the unstable feature unconditionally. Clients use this
    // to decide whether to send `m.message`-style extensible events.
    ("org.matrix.msc1763", true),
    // MSC4445: Clarify /sync timeline order. synapse-rust orders initial
    // sync timeline by `origin_server_ts` (the logical event order from the
    // originating server), which is semantically equivalent to topological
    // ordering (depth-based) — NOT stream ordering (arrival time). This
    // matches Synapse's behavior and the MSC's recommended flag. Clients
    // use this to correlate /sync timeline order with /messages order.
    ("org.matrix.msc4445.initial_sync_timeline_topological_ordering", true),
    // MSC3981: recursive `/relations` fetching. The `recurse` parameter (and the
    // unstable `org.matrix.msc3981.recurse` spelling) is honoured on the stable
    // and unstable `/relations` routes, so both the unstable and — since the
    // MSC landed in client-server v1.10 — the stable feature name are declared.
    ("org.matrix.msc3981", true),
    ("org.matrix.msc3981.stable", true),
    // MSC4446: Allow moving the fully read marker to older events. The
    // `allow_backward` body flag on /read_markers and /receipt endpoints
    // enables backward movement of `m.fully_read` (read receipts still
    // enforce monotonicity).
    ("org.matrix.msc4446", true),
    // MSC3912: **部分实现**。本仓只做"内容擦除 + 单层级联"——通过
    // `PUT /rooms/{roomId}/redact/{eventId}/{txnId}` 的 `with_rel_types` 参数把**直接关联**
    // 事件的内容一并擦除，**不创建**真正的 redaction 事件，因此：
    //   * 擦除不可被客户端从 /sync 的 redaction 事件流中观察到；
    //   * 只有一层（不递归 `m.replaces` → 更深层的关系）。
    // 仍然宣告 `true` 是因为客户端可见效果（相关内容不再返回）成立；边界记录在
    // `docs/archive/audit/2026-09-23-msc3912-cascade-redaction.md` 与 `docs/sdk/discovery.md`，
    // 补齐真正级联前不得把该键当作"完全支持"的凭据。
    ("org.matrix.msc3912", true),
];

/// 「行为型」不稳定特性白名单：这些键的能力体现为**路由内的参数、事件内容处理或策略判断**，
/// 没有可探测的独立路由，只能以字面量宣告。
///
/// 与 `BASE_UNSTABLE_FEATURES` 的区别只是"为什么必须硬写"，不是"允许随便加"：
/// 新增键时若能找到承载它的路由，就必须走 capability 探针（如 MSC3882 / MSC4108 / MSC4133 /
/// MSC4140 那样），只有在确实没有路由可探时才加进本表，并写明理由。
///
/// 不变量由 `tests::capabilities::test_unstable_features_require_a_route_probe_or_whitelist_entry`
/// 强制：在**空路由面**上取值为 `true` 的每个键都必须在此表中，且本表的每个键都必须真实出现在
/// 输出里（防止白名单腐化成死条目）。这条守卫针对"宣告 true 但路由被条件编译掉"——
/// 只断言两面一致是发现不了的。
pub(crate) const BEHAVIOR_ONLY_UNSTABLE_FEATURES: &[(&str, &str)] = &[
    ("m.lazy_load_members", "/sync 的 filter 行为，无独立路由"),
    ("m.require_identity_server", "策略：本仓不要求身份服务器（恒 false）"),
    ("m.supports_login_via_phone_number", "策略：无短信通道（恒 false）"),
    ("org.matrix.msc1763", "事件内容侧的文本提取（extensible events），无路由"),
    ("org.matrix.msc3981", "`/relations` 的 `recurse` 参数（参数级能力，路由本身常驻）"),
    ("org.matrix.msc3981.stable", "同上；MSC 已进 client-server v1.10，稳定名与不稳定名同时宣告"),
    ("org.matrix.msc3912", "`/redact` 的 `with_rel_types` 参数；仅内容擦除 + 单层，见上方注释"),
    ("org.matrix.msc4445.initial_sync_timeline_topological_ordering", "timeline 排序语义（origin_server_ts），无路由"),
    ("org.matrix.msc4446", "`/read_markers` 的 `allow_backward` 参数"),
    ("org.matrix.msc4155", "账户级邀请策略（account_data 内容），无路由"),
    ("org.matrix.msc3873", "`m.ignored_user_list` 行为，无路由"),
];

// ---------------------------------------------------------------------------
// Capability governance types
// ---------------------------------------------------------------------------

/// The `GovernanceClass` enum.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GovernanceClass {
    /// The `ConfigControlled` variant.
    ConfigControlled,
    /// The `RouteSurface` variant.
    RouteSurface,
}

/// The `CapabilityFlag` struct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CapabilityFlag {
    enabled: bool,
    governance: GovernanceClass,
}

impl CapabilityFlag {
    /// See [`config_controlled`].
    pub const fn config_controlled(enabled: bool) -> Self {
        Self { enabled, governance: GovernanceClass::ConfigControlled }
    }

    /// See [`route_surface`].
    pub const fn route_surface(enabled: bool) -> Self {
        Self { enabled, governance: GovernanceClass::RouteSurface }
    }

    /// See [`enabled`].
    pub const fn enabled(self) -> bool {
        self.enabled
    }

    /// See [`governance`].
    #[cfg(test)]
    pub const fn governance(self) -> GovernanceClass {
        self.governance
    }
}

// ---------------------------------------------------------------------------
// CapabilityGovernance service
// ---------------------------------------------------------------------------

/// Domain service that answers capability, version, and SSO-provider queries.
///
/// # Route surface
///
/// Many Matrix capabilities are gated on whether a specific HTTP route is
/// registered (the "route surface"). The HTTP layer collects all registered
/// `(method, path)` tuples from route manifests and passes them in via
/// [`RouteCheck`] entries. The capability functions then check whether the
/// required route is present in that set, independent of any particular HTTP
/// framework or crate-internal route-registration mechanism.
pub struct CapabilityGovernance {
    config: Config,
    route_surface: HashSet<RouteCheck>,
}

/// List the SSO provider brands clients may see in the login flows.
///
/// This is the **single source of truth** shared by two surfaces that used to
/// drift apart:
///
/// * `GET /capabilities` → `m.sso.providers` ([`CapabilityGovernance::sso_providers`])
/// * `GET /login` → `flows[].identity_providers`
///   (`synapse-web/src/routes/auth_compat.rs::get_login_flows`)
///
/// 判据 = 「配置启用」**且**「承载该 provider 的路由确实编译进来了」，与
/// `CapabilityGovernance::manifest_has_route` 一族同一条不变量：声明的每个 brand
/// 都必须能落到真实路由上，否则客户端按 brand 拼 URL 只会拿到 404
/// （BE-01 同类——`m.voice` 曾无条件 `true` 而 `/_matrix/vendor/v1/voice/*` 全 404）。
///
/// * `saml` —— 25 条路由只在 `saml-sso` feature 下注册；且配置必须真的能拉起
///   SAML 服务，判据与 `SamlConfig::is_enabled()`（`enabled` + metadata）以及
///   `/login/sso/redirect` 逐字一致。
/// * `oidc` —— 只认**外部** OIDC IdP（`config.oidc.is_enabled()`）。外部 OIDC 的
///   `/login/sso/redirect`、`/oidc/callback` 恒注册，故无需 feature 门控。
///   内置 provider（`builtin-oidc`）**不进**这里：它有自己的 `m.login.oidc` 流与
///   `POST /_matrix/client/v3/oidc/login`，`/login/sso/redirect` 并不服务它。
/// * `cas` —— 无配置面，只要编入 `cas-sso` 即注册路由（并有独立的 `m.login.cas` 流）。
///   P4-2 起 `cas-sso` 已从 `all-extensions` 移除（实验性、无配置面 ⇒ 指不到真实
///   IdP），生产组合默认不含 CAS；仅显式 `--features cas-sso` 构建时才宣告。
pub fn sso_provider_brands(config: &Config) -> Vec<&'static str> {
    let mut brands = Vec::new();
    if cfg!(feature = "saml-sso") && config.saml.is_enabled() {
        brands.push("saml");
    }
    if config.oidc.is_enabled() {
        brands.push("oidc");
    }
    #[cfg(feature = "cas-sso")]
    {
        brands.push("cas");
    }
    brands
}

impl CapabilityGovernance {
    /// See [`new`].
    pub fn new(config: &Config, route_surface: Vec<RouteCheck>) -> Self {
        Self { config: config.clone(), route_surface: route_surface.into_iter().collect() }
    }

    // -----------------------------------------------------------------------
    // Route surface helpers
    // -----------------------------------------------------------------------

    fn manifest_has_route(&self, method: &str, path: &str) -> bool {
        self.route_surface.iter().any(|r| r.method == method && r.path == path)
    }
}
