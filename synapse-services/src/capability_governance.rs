//! Capability governance — domain logic for Matrix client capabilities,
//! version negotiation, and SSO provider discovery.
//!
//! This module is a pure domain service. It depends on `synapse_common` for
//! config types and room version metadata, but has zero HTTP awareness.
//! Route-surface checks are driven by a pre-computed set of registered
//! `(method, path)` tuples passed in by the HTTP layer.

use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::config::Config;
use crate::room_versions::client_room_versions_capability;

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

/// One `(version, evidence)` row per [`CLIENT_API_VERSION_SUPPORT`] entry.
///
/// `evidence` is the concrete, greppable justification for declaring the
/// version: the spec changelog that introduced it, the C-S API items it
/// contains, and an explicit `GAP:` marker for anything this server does
/// **not** implement. Marking a gap in the open is deliberate — declaring a
/// version is an interop promise, so an unimplemented item has to be visible
/// here rather than discovered by a client at runtime.
///
/// `declared_versions_have_evidence` pins this list 1:1 to
/// [`CLIENT_API_VERSION_SUPPORT`] (same order, same length, no duplicates) and
/// requires every row's evidence to cite **its own** spec changelog file
/// (`content/changelog/<version>.md`). Copy-pasting a neighbouring row
/// therefore fails the guard instead of silently mislabelling a version.
///
/// `#[cfg(test)]` because the guard is the only consumer: this table carries no
/// runtime behavior, it exists so that the declaration above can never drift
/// away from its justification.
#[cfg(test)]
const CLIENT_API_VERSION_EVIDENCE: &[(&str, &str)] = &[
    ("v1.1", "matrix-spec content/changelog/v1.1.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.2", "matrix-spec content/changelog/v1.2.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.3", "matrix-spec content/changelog/v1.3.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.4", "matrix-spec content/changelog/v1.4.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.5", "matrix-spec content/changelog/v1.5.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.6", "matrix-spec content/changelog/v1.6.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.7", "matrix-spec content/changelog/v1.7.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.8", "matrix-spec content/changelog/v1.8.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.9", "matrix-spec content/changelog/v1.9.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.10", "matrix-spec content/changelog/v1.10.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.11", "matrix-spec content/changelog/v1.11.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.12", "matrix-spec content/changelog/v1.12.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    ("v1.13", "matrix-spec content/changelog/v1.13.md —— 历史基线；本仓 `/_matrix/client/v3` 路由面已覆盖"),
    (
        "v1.14",
        "matrix-spec content/changelog/v1.14.md —— MSC4239（默认房间版本）等；\
         GAP: POST /v3/users/{userId}/report (MSC4260) 见 VERSION_GAP_ANALYSIS.md",
    ),
    (
        "v1.15",
        "matrix-spec content/changelog/v1.15.md —— 新增 GET /v1/room_summary/{roomIdOrAlias}(MSC3266)、\
         GET /v1/auth_metadata(MSC2965)、m.topic 富文本(MSC3765)、Olm 事件携带设备密钥(MSC4147)、\
         OAuth2 认证 API(MSC3861)；GAP: room_summary 路径未注册、OAuth2 API 未实现、\
         hierarchy 的 allowed_room_ids/encryption/room_version 未返回。\
         `GET /v1/auth_metadata` 已实现（derived_route_table_always.inc.rs）",
    ),
    (
        "v1.16",
        "matrix-spec content/changelog/v1.16.md —— MSC4222 `use_state_after`/`state_after`（已实现，稳定+不稳定双拼写）；\
         GAP: `?format=` on GET /v3/rooms/{roomId}/state/{eventType}/{stateKey} 未读取；\
         MSC4133 `m.profile_fields`：稳定 `/{keyName}` 路由**已注册**（assembly.rs），\
         且能力位自 2026-10-17 起按该路由面推导（不再硬编码 true）；\
         room v12 相关 MSC4289/4291/4297/4307 与 MSC4175/MSC4311 见 room v12 审计文档",
    ),
    (
        "v1.17",
        "matrix-spec content/changelog/v1.17.md —— 无新增 C-S 端点；\
         MSC4210 默认移除 legacy mention 推送规则；MSC4326/MSC4312/MSC4190（appservice 设备伪装、\
         m.oauth UIA、appservice 免 legacy 认证）；GAP: MSC4210 默认规则集未收口、\
         MSC4326/MSC4312/MSC4190 未实现",
    ),
];

const BASE_UNSTABLE_FEATURES: &[(&str, bool)] = &[
    ("m.lazy_load_members", true),
    ("m.require_identity_server", false),
    // Phone (MSISDN) verification is not implemented — no SMS service,
    // no msisdn requestToken/submitToken routes. Declaring this as false
    // prevents clients from offering a login-via-phone path that cannot
    // complete. See WEB_FRONTEND_BACKEND_EXECUTION_CHECKLIST feature gap.
    ("m.supports_login_via_phone_number", false),
    ("org.matrix.msc3882", true),
    ("uk.tcpip.msc4133", true),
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
    // MSC4140: Cancellable delayed events. The management endpoint
    // (POST /_matrix/client/unstable/org.matrix.msc4140/delayed_events/{delay_id})
    // is implemented with cancel/restart/send actions. Clients use this flag to
    // decide whether to offer delayed/scheduled message sending.
    ("org.matrix.msc4140", true),
    // MSC4446: Allow moving the fully read marker to older events. The
    // `allow_backward` body flag on /read_markers and /receipt endpoints
    // enables backward movement of `m.fully_read` (read receipts still
    // enforce monotonicity).
    ("org.matrix.msc4446", true),
    // MSC3912: Cascade redaction of related events. Client-side single-layer
    // cascade via `PUT /rooms/{roomId}/redact/{eventId}/{txnId}` with
    // `with_rel_types` body parameter. Note: This is content erasure only
    // (not creating real redaction events); see docs/audit/2026-09-23-msc3912-cascade-redaction.md.
    ("org.matrix.msc3912", true),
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

    // -----------------------------------------------------------------------
    // Client API version helpers
    // -----------------------------------------------------------------------

    /// Returns the ordered list of client API versions declared by this server.
    pub fn declared_client_api_versions() -> Vec<&'static str> {
        CLIENT_API_VERSION_SUPPORT.iter().map(|support| support.version()).collect()
    }

    /// Build the `GET /_matrix/client/versions` response body (public surface).
    pub fn build_client_versions(&self) -> Value {
        let mut unstable_features = serde_json::Map::new();

        for (feature, enabled) in BASE_UNSTABLE_FEATURES {
            unstable_features.insert((*feature).to_string(), json!(enabled));
        }

        // Route-surface driven unstable feature declarations. These are kept
        // consistent with the `/capabilities.unstable_features` surface so that
        // clients observe the same availability on both endpoints.
        unstable_features
            .insert("org.matrix.msc3886.sliding_sync".to_string(), json!(self.sliding_sync_capability().enabled()));
        // Element Web checks `org.matrix.simplified_msc3575` to detect native
        // sliding sync support (see SlidingSyncManager.nativeSlidingSyncSupport).
        unstable_features
            .insert("org.matrix.simplified_msc3575".to_string(), json!(self.sliding_sync_capability().enabled()));
        unstable_features.insert("org.matrix.msc3266".to_string(), json!(self.msc3266_capability().enabled()));
        unstable_features.insert("org.matrix.msc3245".to_string(), json!(self.msc3245_capability().enabled()));
        unstable_features.insert("org.matrix.msc3983".to_string(), json!(self.msc3983_capability().enabled()));
        unstable_features.insert("org.matrix.msc3814".to_string(), json!(self.msc3814_capability().enabled()));
        unstable_features.insert("org.matrix.msc4143".to_string(), json!(self.msc4143_capability().enabled()));
        unstable_features.insert("org.matrix.msc4186".to_string(), json!(self.msc4186_capability().enabled()));
        // MSC4354: Sticky events — 上游 v1.163.0 仍在宣告这个不稳定名（其值为
        // `experimental.msc4354_enabled`）。本仓 sticky 路由无条件注册、无配置开关，
        // 故取值由路由面推导（见 `msc4354_capability` 的注释）。此前**只实现不宣告**，
        // 客户端因此发现不了该功能。
        unstable_features.insert("org.matrix.msc4354".to_string(), json!(self.msc4354_capability().enabled()));
        // MSC2666: mutual rooms — 此前**只实现不宣告**，客户端因此永远发现不了该功能
        // （matrix-js-sdk 的 `_unstable_getSharedRooms` 先查不稳定特性再选路径）。
        // 键名必须带 `.query_mutual_rooms`：只宣告短名会让 SDK 退回本仓不服务的
        // `/user/shared_rooms/{userId}`（见 `msc2666_capability` 的注释）。
        unstable_features
            .insert("uk.half-shot.msc2666.query_mutual_rooms".to_string(), json!(self.msc2666_capability().enabled()));
        // MSC4155: Invite permission config — account-level invite policy
        unstable_features.insert("org.matrix.msc4155".to_string(), json!(true));
        // MSC3873: Ignore user for invites — block invites from ignored users
        unstable_features.insert("org.matrix.msc3873".to_string(), json!(true));
        // MSC4108: Sign in with QR code — rendezvous endpoints are always available
        unstable_features.insert("org.matrix.msc4108".to_string(), json!(true));
        // BE-11: private `io.hula.*` extensions are declared on `/versions` too,
        // so a client can discover friend / burn-after-read support before it has
        // a token. Values are gated by `experimental.declare_private_extensions`
        // and the served route surface (same as the authenticated
        // `/capabilities` surface), so a suppressed build reports `false` instead
        // of advertising an unavailable feature. Unknown keys are ignored by
        // stock Matrix clients, so exposing the namespace here is safe.
        unstable_features.insert("io.hula.friends".to_string(), json!(self.friends_capability().enabled()));
        unstable_features
            .insert("io.hula.burn_after_read".to_string(), json!(self.burn_after_read_capability().enabled()));

        json!({
            "versions": Self::declared_client_api_versions(),
            "unstable_features": unstable_features
        })
    }

    // -----------------------------------------------------------------------
    // Capability flag functions (route-surface driven)
    // -----------------------------------------------------------------------

    /// MSC4133 `m.profile_fields`：**稳定** `/{keyName}` 路由是否已注册。
    ///
    /// 为什么必须探稳定路径：能力位的语义是"客户端可以走稳定 API"，而不稳定命名空间
    /// （`uk.tcpip.msc4133`）存在并不等于稳定路径存在。此前这里是硬编码 `true`，
    /// 于是"声明"与"实现"可能相反（该形态最容易让客户端 404）。改为按路由面推导后，
    /// 不存在稳定路由时能力位自然为 `false`。
    fn profile_fields_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/client/v3/profile/{user_id}/{key_name}"))
    }

    fn room_summary_capability(&self) -> CapabilityFlag {
        // 探针必须指向**实际在服务的**路径：房间摘要挂在
        // `/_matrix/client/v1/rooms/{room_id}/summary`（以及 vendor 同名路径），
        // **没有** v3 版本。此前探 `/_matrix/client/v3/...` ⇒ 该能力恒为 false，
        // 而摘要接口一直可用（客户端据此判定"不支持摘要"会静默降级）。
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/client/v1/rooms/{room_id}/summary"))
    }

    /// MSC3266 (Room summary batch) capability is driven by the route surface:
    /// the `org.matrix.msc3266` unstable feature is declared only when the
    /// `POST /_synapse/room_summary/v1/summaries/batch` endpoint is registered.
    fn msc3266_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_synapse/room_summary/v1/summaries/batch"))
    }

    /// MSC3814 (Dehydrated device) capability is driven by the route surface:
    /// declared only when the `GET /_matrix/client/unstable/org.matrix.msc3814.v1/dehydrated_device`
    /// endpoint is registered.
    fn msc3814_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("GET", "/_matrix/client/unstable/org.matrix.msc3814.v1/dehydrated_device"),
        )
    }

    /// MSC4143 (MatrixRTC transports) capability is driven by the route surface:
    /// declared only when the `GET /_matrix/client/unstable/org.matrix.msc4143/rtc/transports`
    /// endpoint is registered.
    fn msc4143_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("GET", "/_matrix/client/unstable/org.matrix.msc4143/rtc/transports"),
        )
    }

    /// MSC3245 (Voice messages) unstable feature is driven by the route surface:
    /// declared only when the voice extension endpoints are registered.
    ///
    /// 这里曾错绑 `room_summary_capability()`（房间摘要属 MSC3266），导致未编译
    /// `voice-extended` 的构建也在 `/versions` 宣告 `org.matrix.msc3245`，而客户端
    /// 把这个裸键当语音可用信号，最终打 voice 路由 404（与 BE-01 同型）。
    fn msc3245_capability(&self) -> CapabilityFlag {
        self.voice_capability()
    }

    /// MSC3983 (Thread) unstable feature is driven by the route surface:
    /// declared only when the threads endpoint is registered.
    fn msc3983_capability(&self) -> CapabilityFlag {
        self.thread_capability()
    }

    fn room_suggested_capability(&self) -> CapabilityFlag {
        // `m.room.suggested` reflects the space-suggested-rooms surface, which is
        // served by the room hierarchy endpoint (MSC2946). Derive from the
        // `/_matrix/client/v1/rooms/{room_id}/hierarchy` route registration instead
        // of aliasing `room_summary_capability()`, which tracks a different
        // endpoint (`/_matrix/client/v1/rooms/{room_id}/summary`).
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/client/v1/rooms/{room_id}/hierarchy"))
    }

    fn voice_capability(&self) -> CapabilityFlag {
        // BE-01：`m.voice` / `org.matrix.msc3245.voice` 宣告的是**语音消息**（MSC3245）
        // 能力，本仓由 `/_matrix/vendor/v1/voice/*` 扩展承载，而该扩展受
        // `voice-extended` 编译期门控。此前探的是恒注册的
        // `GET /_matrix/client/v3/voip/turnServer`，于是未编译扩展的部署仍然宣告
        // `m.voice: true`，客户端据此展示语音入口、但每个 voice 路由都 404。
        // TURN 凭据是另一件事，由 `/voip/config` 自行探测，不归这个能力位表达。
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/vendor/v1/voice/config"))
    }

    fn thread_capability(&self) -> CapabilityFlag {
        // ISSUE-13：线程私有扩展（含全局线程列表）的唯一规范位置是
        // `/_matrix/vendor/v1`，探针必须指向**实际在服务的**路径 ——
        // 否则声明的 capability 会静默翻 false，而功能仍在 vendor 下正常服务。
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/vendor/v1/threads"))
    }

    fn sliding_sync_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v1/sync"))
    }

    /// MSC4186 (Simplified Sliding Sync): declared when the stable v4 sync
    /// route is registered. Clients check this to decide whether to use the
    /// simplified v4 endpoint instead of the MSC3575 unstable path.
    fn msc4186_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v4/sync"))
    }

    /// MSC4354 (Sticky events): declared when the sticky-events write route is
    /// registered (`POST /_matrix/client/unstable/org.matrix.msc4354/rooms/{room_id}/sticky_events`).
    ///
    /// ⚠️ **本仓与上游的门控形状不同，宣告值因此也不同 —— 这是有意的**：
    /// 上游把 MSC4354 藏在 `experimental.msc4354_enabled`（默认 **false**）后面，
    /// 于是 `org.matrix.msc4354` 报告的是那个开关；本仓自 `08d014626` 起
    /// sticky 路由**只按路由面注册**（`synapse-web/src/routes/room.rs` 的
    /// `create_room_msc4354_router()` 被无条件 `.nest()`，全仓无
    /// `msc4354` 配置项 —— 检索 `msc4354` 在 `synapse-common/src/config/` 下 0 命中），
    /// 即"路由在服务 = 功能可用"。因此这里必须由**路由面**推导：
    ///
    /// * 硬写 `true` 会在路由被门控掉时对客户端撒谎；
    /// * 硬写 `false` 会与"端点真的在服务"矛盾，客户端于是永远发现不了这个已实现的功能
    ///   （这正是本项被登记为差距的原因）。
    ///
    /// 路由面推导同时保证了这条不可变量：**声明的能力永不指向本机未注册的路径**。
    fn msc4354_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route(
                "POST",
                "/_matrix/client/unstable/org.matrix.msc4354/rooms/{room_id}/sticky_events",
            ),
        )
    }

    /// MSC2666 (Mutual rooms): declared when the mutual-rooms route is registered
    /// (`GET /_matrix/client/unstable/uk.half-shot.msc2666/user/mutual_rooms`).
    ///
    /// 键名取 `uk.half-shot.msc2666.query_mutual_rooms`，这是**该路由**对应的不稳定
    /// 特性名（ruma-client-api 的 `mutual_rooms` 端点即以此名绑定上述路径）。不能
    /// 只宣告更短的 `uk.half-shot.msc2666`：matrix-js-sdk 见到它而没见到
    /// `query_mutual_rooms` 时会退到 `/user/shared_rooms/{userId}` 旧路径，而本仓
    /// 不服务该路径 ⇒ 宣告了一个必然 404 的能力。
    ///
    /// 与 `msc4354_capability` 同型：本仓该路由无条件注册、无配置开关，
    /// 故取值由路由面推导 —— 硬写 `true` 会在路由缺席时撒谎，硬写 `false` 会让
    /// 已实现的功能永远发现不了（此前正是"只实现不宣告"）。
    fn msc2666_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("GET", "/_matrix/client/unstable/uk.half-shot.msc2666/user/mutual_rooms"),
        )
    }

    /// MSC3720 (Account status): declared only when the route is registered
    /// **and** the feature is switched on in config.
    ///
    /// Upstream Synapse gates this purely on `experimental.msc3720_enabled`
    /// (default false); this repo additionally requires the route to exist so
    /// the capability can never advertise a path the server does not serve
    /// (the invariant the rest of this module enforces).
    fn msc3720_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("POST", "/_matrix/client/unstable/org.matrix.msc3720/account_status")
                && self.config.experimental.msc3720_enabled,
        )
    }

    fn change_password_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v3/account/password"))
    }

    /// Public entry-point for external callers that need the boolean value
    /// without depending on the private `CapabilityFlag` type.
    pub fn change_password_capability_enabled(&self) -> bool {
        self.change_password_capability().enabled()
    }

    fn set_displayname_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("PUT", "/_matrix/client/v3/profile/{user_id}/displayname"),
        )
    }

    fn set_avatar_url_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("PUT", "/_matrix/client/v3/profile/{user_id}/avatar_url"))
    }

    fn threepid_changes_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v3/account/3pid"))
    }

    // -----------------------------------------------------------------------
    // Capability flag functions (config-driven)
    // -----------------------------------------------------------------------

    fn sso_capability(&self) -> CapabilityFlag {
        CapabilityFlag::config_controlled(!self.sso_providers().is_empty())
    }

    // -----------------------------------------------------------------------
    // Capability flag functions (config + route-surface)
    // -----------------------------------------------------------------------

    fn friends_capability(&self) -> CapabilityFlag {
        if !self.config.experimental.declare_private_extensions {
            return CapabilityFlag::config_controlled(false);
        }
        // ISSUE-13: the capability probe must name the CANONICAL private path.
        // It used to probe `/_matrix/client/v3/friends`, one of the 77 dead
        // client-prefix aliases deleted on 2026-10-08 — left unchanged, this
        // would have silently flipped the declared capability to `false` while
        // the feature kept working under `/_matrix/vendor/v1`.
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/vendor/v1/friends"))
    }

    fn external_services_capability(&self) -> CapabilityFlag {
        // ISSUE-13: canonical vendor path (same fix as `friends_capability` above).
        // 原先探 `/_matrix/client/v1/external_services/health` —— 那是私有端点在 client
        // 前缀下的死别名，已于 2026-10-08「前缀死别名收敛」批次删除；不改这里会让声明的
        // capability 静默翻成 `false`，而功能仍在 `/_matrix/vendor/v1` 下正常服务。
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/vendor/v1/external_services/health"))
    }

    fn voice_extended_capability(&self) -> CapabilityFlag {
        if !self.config.experimental.declare_private_extensions {
            return CapabilityFlag::config_controlled(false);
        }
        // ISSUE-13: canonical vendor path (see `friends_capability`).
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/vendor/v1/voice/config"))
    }

    #[cfg(test)]
    fn widget_capability(&self) -> CapabilityFlag {
        // 窗口/Widget 的私有一族只在 `/_matrix/client/v1` 之外存续：
        // `POST /_matrix/vendor/v1/widgets`。探 `/_matrix/client/v1/widgets` 会让
        // 该能力恒为 false（无此路由），与"功能实际可用"矛盾。
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/vendor/v1/widgets"))
    }

    fn burn_after_read_capability(&self) -> CapabilityFlag {
        if !self.config.experimental.declare_private_extensions {
            return CapabilityFlag::config_controlled(false);
        }
        // ISSUE-13: canonical vendor path (see `friends_capability`).
        CapabilityFlag::route_surface(self.manifest_has_route("PUT", "/_matrix/vendor/v1/rooms/{room_id}/burn"))
    }

    // -----------------------------------------------------------------------
    // Response builders
    // -----------------------------------------------------------------------

    fn insert_enabled_capability(&self, capabilities: &mut Map<String, Value>, name: &str, enabled: bool) {
        capabilities.insert(name.to_string(), json!({ "enabled": enabled }));
    }

    /// List the SSO provider brands that should be declared in `m.sso.providers`.
    ///
    /// Returns a list of brand strings (e.g. `"saml"`, `"oidc"`) that clients
    /// use to render login buttons. Delegates to [`sso_provider_brands`] so that
    /// `GET /capabilities` and `GET /login` can never declare different sets.
    pub fn sso_providers(&self) -> Vec<&'static str> {
        sso_provider_brands(&self.config)
    }

    fn build_capabilities_unstable_features(&self) -> Value {
        json!({
            "io.hula.friends": self.friends_capability().enabled(),
            "org.matrix.msc3245.voice": self.voice_capability().enabled(),
            "org.matrix.msc3983.thread": self.thread_capability().enabled(),
            "org.matrix.msc3886.sliding_sync": self.sliding_sync_capability().enabled(),
            "org.matrix.simplified_msc3575": self.sliding_sync_capability().enabled(),
            "org.matrix.msc4186": self.msc4186_capability().enabled(),
            "org.matrix.msc4155": true,
            "org.matrix.msc3873": true,
            "io.hula.burn_after_read": self.burn_after_read_capability().enabled(),
            // MSC4108: Sign in with QR code — rendezvous endpoints are always available
            "org.matrix.msc4108": true,
            // MSC4133: Extended profile (about/sex/region/birthday) — endpoints implemented in extended_profile.rs
            "uk.tcpip.msc4133": true
        })
    }

    /// Build the `GET /_matrix/client/v3/capabilities` response body.
    ///
    /// When `authenticated` is `false`, only the public capability surface is
    /// returned (no `m.sso`, no `io.hula.*` private extensions).
    pub fn build_capabilities_response(&self, authenticated: bool) -> Value {
        let mut capabilities = Map::new();
        let sso_providers = self.sso_providers();

        self.insert_enabled_capability(
            &mut capabilities,
            "m.change_password",
            self.change_password_capability().enabled(),
        );
        capabilities.insert("m.room_versions".to_string(), client_room_versions_capability());
        self.insert_enabled_capability(
            &mut capabilities,
            "m.set_displayname",
            self.set_displayname_capability().enabled(),
        );
        self.insert_enabled_capability(
            &mut capabilities,
            "m.set_avatar_url",
            self.set_avatar_url_capability().enabled(),
        );
        self.insert_enabled_capability(
            &mut capabilities,
            "m.3pid_changes",
            self.threepid_changes_capability().enabled(),
        );
        self.insert_enabled_capability(&mut capabilities, "m.room.summary", self.room_summary_capability().enabled());
        self.insert_enabled_capability(
            &mut capabilities,
            "m.room.suggested",
            self.room_suggested_capability().enabled(),
        );
        self.insert_enabled_capability(&mut capabilities, "m.voice", self.voice_capability().enabled());
        self.insert_enabled_capability(&mut capabilities, "m.thread", self.thread_capability().enabled());
        // MSC4133: Extended profile fields. **按稳定路由面推导**，不再无条件 `true` ——
        // 这个能力位承诺的是"稳定 `/{keyName}` 可用"，而 `uk.tcpip.msc4133` 命名空间
        // 只代表不稳定拼写（客户端只看能力位就会直接打稳定路径）。
        self.insert_enabled_capability(
            &mut capabilities,
            "m.profile_fields",
            self.profile_fields_capability().enabled(),
        );
        // MSC4267: Auto-forget rooms on leave. When a user leaves a room with
        // `forget: true`, the server atomically marks the membership as 'forget'
        // in the same transaction as the leave event, preventing a race window
        // where a subsequent explicit /forget call could be reordered.
        // Enabled so clients know they can use the combined leave+forget flow.
        self.insert_enabled_capability(&mut capabilities, "m.forget_forced_upon_leave", true);
        // Sliding sync is declared via the standard `org.matrix.msc3886.sliding_sync`
        // unstable feature in `/versions` and `/capabilities.unstable_features`.
        // The private `io.hula.sliding_sync` capability is intentionally omitted
        // from the public surface — stock Element discovers sliding sync via the
        // standard MSC3886 identifier, not the `io.hula.*` namespace.

        // MSC4452 / 上游 20298: URL 预览能力。
        //
        // Matrix v1.17 把该能力**稳定化**为 `m.preview_url`，所以稳定名要**无条件**
        // 声明 —— 只认稳定名的客户端此前在本仓什么都发现不了。上游另外仍保留
        // 稳定化前的 `io.element.msc4452.preview_url`（"Keep around while clients
        // migrate away from MSC4452"），本仓沿用该别名。
        //
        // GAP（相对上游）：上游两者都取 `media.url_preview_enabled`，但本仓**没有**
        // media 级开关 —— 承载 `url_preview_enabled` 的 `MediaStoreConfig` 在
        // `synapse-common/src/config/mod.rs` 里仍是整段注释掉的未实现 stub，而
        // 生效的 `url_preview` 只有 `ip_range_blacklist`。因此这里报的是**端点实际
        // 执行的那个开关**（`experimental.msc4452_enabled`），保证能力声明与
        // `GET /_matrix/media/v3/preview_url` 的 403 门控不会互相矛盾。
        let url_preview_enabled = self.config.experimental.msc4452_enabled;
        self.insert_enabled_capability(&mut capabilities, "m.preview_url", url_preview_enabled);
        self.insert_enabled_capability(&mut capabilities, "io.element.msc4452.preview_url", url_preview_enabled);

        // MSC3720: Account status. Upstream advertises the unstable identifier
        // `org.matrix.msc3720.account_status` (the MSC has not been stabilised),
        // gated on the same config flag the endpoints check. Declared only when
        // the route exists, per this module's route-surface invariant.
        self.insert_enabled_capability(
            &mut capabilities,
            "org.matrix.msc3720.account_status",
            self.msc3720_capability().enabled(),
        );

        if authenticated {
            capabilities.insert("io.hula.friends".to_string(), json!(self.friends_capability().enabled()));
            capabilities.insert(
                "m.sso".to_string(),
                json!({
                    "enabled": self.sso_capability().enabled(),
                    "providers": sso_providers
                }),
            );
            self.insert_enabled_capability(
                &mut capabilities,
                "external_services",
                self.external_services_capability().enabled(),
            );
            self.insert_enabled_capability(
                &mut capabilities,
                "io.hula.voice_extended",
                self.voice_extended_capability().enabled(),
            );
            self.insert_enabled_capability(
                &mut capabilities,
                "io.hula.burn_after_read",
                self.burn_after_read_capability().enabled(),
            );
        }

        json!({
            "capabilities": capabilities,
            "unstable_features": self.build_capabilities_unstable_features()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    /// Build a `CapabilityGovernance` with an empty route surface. This is the
    /// common case for tests that exercise config-driven behaviour or verify
    /// key presence rather than specific boolean values.
    fn governance_with_default_config() -> CapabilityGovernance {
        CapabilityGovernance::new(&Config::default(), vec![])
    }

    /// Build a `CapabilityGovernance` with a specific config and the given
    /// route entries.
    fn governance_with_routes(config: &Config, routes: Vec<(&str, &'static str)>) -> CapabilityGovernance {
        CapabilityGovernance::new(
            config,
            routes.into_iter().map(|(method, path)| RouteCheck::new(method.to_string(), path)).collect(),
        )
    }

    /// Build a `CapabilityGovernance` that has all the standard route-surface
    /// routes enabled. This is used for tests that need route-surface
    /// capabilities to return `true`.
    fn governance_with_full_routes(config: &Config) -> CapabilityGovernance {
        let routes = vec![
            ("GET", "/_matrix/client/v1/rooms/{room_id}/summary"),
            ("POST", "/_synapse/room_summary/v1/summaries/batch"),
            ("GET", "/_matrix/client/unstable/org.matrix.msc3814.v1/dehydrated_device"),
            ("GET", "/_matrix/client/unstable/org.matrix.msc4143/rtc/transports"),
            ("GET", "/_matrix/client/v1/rooms/{room_id}/hierarchy"),
            ("GET", "/_matrix/client/v3/voip/turnServer"),
            ("GET", "/_matrix/vendor/v1/threads"),
            ("POST", "/_matrix/client/v1/sync"),
            ("POST", "/_matrix/client/v3/account/password"),
            ("PUT", "/_matrix/client/v3/profile/{user_id}/displayname"),
            ("PUT", "/_matrix/client/v3/profile/{user_id}/avatar_url"),
            ("GET", "/_matrix/client/v3/profile/{user_id}/{key_name}"),
            ("POST", "/_matrix/client/v3/account/3pid"),
            ("GET", "/_matrix/vendor/v1/friends"),
            ("GET", "/_matrix/vendor/v1/external_services/health"),
            ("GET", "/_matrix/vendor/v1/voice/config"),
            ("POST", "/_matrix/vendor/v1/widgets"),
            ("PUT", "/_matrix/vendor/v1/rooms/{room_id}/burn"),
            ("POST", "/_matrix/client/unstable/org.matrix.msc3720/account_status"),
            ("POST", "/_matrix/client/unstable/org.matrix.msc4354/rooms/{room_id}/sticky_events"),
        ];
        CapabilityGovernance::new(
            config,
            routes.into_iter().map(|(method, path)| RouteCheck::new(method.to_string(), path)).collect(),
        )
    }

    // -----------------------------------------------------------------------
    // Client version support tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_build_client_versions_keeps_supported_versions_ordered_and_unique() {
        let g = governance_with_default_config();
        let body = g.build_client_versions();
        let versions = body["versions"].as_array().expect("versions should be an array");

        assert_eq!(versions.len(), CLIENT_API_VERSION_SUPPORT.len());
        for expected in CLIENT_API_VERSION_SUPPORT {
            assert_eq!(
                versions.iter().filter(|version| version.as_str() == Some(expected.version())).count(),
                1,
                "version {} should appear exactly once",
                expected.version()
            );
        }
    }

    #[test]
    fn test_no_legacy_r0_versions_declared() {
        // The server only registers the `/_matrix/client/v3` route surface, so
        // it must not advertise the legacy `r0.x` versions.
        assert!(
            CLIENT_API_VERSION_SUPPORT.iter().all(|support| !support.version().starts_with("r0")),
            "no legacy r0 versions should be declared"
        );

        let g = governance_with_default_config();
        let body = g.build_client_versions();
        let versions = body["versions"].as_array().expect("versions should be an array");
        assert!(
            versions.iter().all(|version| !version.as_str().unwrap_or_default().starts_with("r0")),
            "the /versions response must not include legacy r0 versions"
        );
    }

    /// Pure predicate behind [`declared_versions_have_evidence`].
    ///
    /// Returns one human-readable violation per problem, so the checker itself
    /// can be proven non-vacuous by the two red-proof tests below — "守卫存在"
    /// 不等于"守卫在工作"（AGENTS.md 铁律 8）。
    fn evidence_violations(support: &[ClientApiVersionSupport], evidence: &[(&str, &str)]) -> Vec<String> {
        let mut found = Vec::new();

        if support.len() != evidence.len() {
            found.push(format!(
                "CLIENT_API_VERSION_EVIDENCE 有 {} 行，但 CLIENT_API_VERSION_SUPPORT 有 {} 项 —— \
                 每声明一个版本都必须同步写一行证据",
                evidence.len(),
                support.len()
            ));
        }

        for (index, declared) in support.iter().enumerate() {
            let version = declared.version();
            let Some((row_version, text)) = evidence.get(index) else {
                found.push(format!("{version} 没有对应的证据行"));
                continue;
            };
            if *row_version != version {
                found.push(format!("第 {index} 行版本错位：support 为 {version}，evidence 为 {row_version}"));
            }
            if text.trim().len() < 8 {
                found.push(format!("{version} 的证据过短：{text:?}"));
            }
            // 必须引用**自己的**规格 changelog 文件：复制相邻行会在这里变红。
            let citation = format!("content/changelog/{version}.md");
            if !text.contains(&citation) {
                found.push(format!("{version} 的证据未引用其自身的规格 changelog（应含 `{citation}`）：{text}"));
            }
            for placeholder in ["TODO", "FIXME", "XXX"] {
                if text.contains(placeholder) {
                    found.push(format!("{version} 的证据仍是占位符（{placeholder}）"));
                }
            }
        }

        found
    }

    #[test]
    fn declared_versions_have_evidence() {
        let violations = evidence_violations(CLIENT_API_VERSION_SUPPORT, CLIENT_API_VERSION_EVIDENCE);
        assert!(
            violations.is_empty(),
            "声明客户端 API 版本时必须同步在 CLIENT_API_VERSION_EVIDENCE 里写明依据与缺口：\n  - {}",
            violations.join("\n  - ")
        );
    }

    /// **红证明**：把上一行原样复制成下一行（版本与引用文件都没改）必须被判违规。
    #[test]
    fn the_evidence_checker_rejects_a_copy_pasted_row() {
        let support = &[ClientApiVersionSupport::stable("v1.16"), ClientApiVersionSupport::stable("v1.17")];
        let copy_pasted = &[
            ("v1.16", "matrix-spec content/changelog/v1.16.md —— 复制来源行"),
            ("v1.17", "matrix-spec content/changelog/v1.16.md —— 忘了改版本与文件"),
        ];
        let violations = evidence_violations(support, copy_pasted);
        assert!(
            violations.iter().any(|violation| violation.contains("v1.17")),
            "复制粘贴的证据必须被判违规，实际：{violations:?}"
        );
    }

    /// **红证明**：漏写一行证据（长度不匹配）必须被判违规。
    #[test]
    fn the_evidence_checker_rejects_a_missing_row() {
        let support = &[ClientApiVersionSupport::stable("v1.16"), ClientApiVersionSupport::stable("v1.17")];
        let only_one = &[("v1.16", "matrix-spec content/changelog/v1.16.md —— 只有一行")];
        let violations = evidence_violations(support, only_one);
        assert!(
            violations.iter().any(|violation| violation.contains("v1.17")),
            "漏写证据行必须被判违规，实际：{violations:?}"
        );
    }

    /// **红证明**：证据里留占位符必须被判违规。
    #[test]
    fn the_evidence_checker_rejects_a_placeholder() {
        let support = &[ClientApiVersionSupport::stable("v1.17")];
        let placeholder = &[("v1.17", "matrix-spec content/changelog/v1.17.md TODO")];
        let violations = evidence_violations(support, placeholder);
        assert!(
            violations.iter().any(|violation| violation.contains("占位符")),
            "占位符证据必须被判违规，实际：{violations:?}"
        );
    }

    #[test]
    fn test_versions_response_snapshot_keys() {
        let g = governance_with_default_config();
        let body = g.build_client_versions();

        let versions = body["versions"].as_array().expect("versions should be an array");
        assert!(!versions.is_empty(), "versions array must not be empty");

        let unstable = body["unstable_features"].as_object().expect("unstable_features should be an object");
        let expected_unstable: &[&str] = &[
            "m.lazy_load_members",
            "m.require_identity_server",
            "m.supports_login_via_phone_number",
            "org.matrix.msc3882",
            "uk.tcpip.msc4133",
            "org.matrix.msc1763",
            "org.matrix.msc3886.sliding_sync",
            "org.matrix.simplified_msc3575",
            "org.matrix.msc3266",
            "org.matrix.msc3245",
            "org.matrix.msc3983",
            "org.matrix.msc3814",
            "org.matrix.msc4143",
            "org.matrix.msc4445.initial_sync_timeline_topological_ordering",
            "org.matrix.msc4140",
            // MSC3981: `/relations` honours `recurse`. The MSC is stable since
            // client-server v1.10, so both the unstable and the stable feature
            // names are advertised.
            "org.matrix.msc3981",
            "org.matrix.msc3981.stable",
            // MSC4354: sticky events — 上游 v1.163.0 宣告该名；本仓由路由面推导
            "org.matrix.msc4354",
            // MSC2666: 共同房间 —— 键名与 `GET /uk.half-shot.msc2666/user/mutual_rooms`
            // 绑定（只宣告短名会让 matrix-js-sdk 退回本仓不服务的 shared_rooms 路径）
            "uk.half-shot.msc2666.query_mutual_rooms",
        ];
        for key in expected_unstable {
            assert!(unstable.contains_key(*key), "missing unstable feature: {key}");
        }

        // BE-11: private `io.hula.*` extensions must be declared consistently on
        // `/versions` and `/capabilities`; the value stays gated by
        // `experimental.declare_private_extensions` + the served route surface.
        assert_eq!(unstable["io.hula.friends"], json!(g.friends_capability().enabled()));
        assert_eq!(unstable["io.hula.burn_after_read"], json!(g.burn_after_read_capability().enabled()));
    }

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
        assert!(
            summary_served.room_summary_capability().enabled(),
            "摘要路由（v1）在服务 => m.room.summary 必须为 true"
        );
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
        config2.builtin_oidc.users.push(crate::config::BuiltinOidcUser {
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

    // -----------------------------------------------------------------------
    // Capabilities response tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_capabilities_public_surface_hides_private_extensions() {
        let g = governance_with_full_routes(&Config::default());
        let body = g.build_capabilities_response(false);
        let capabilities = body["capabilities"].as_object().expect("capabilities should be an object");

        assert_eq!(capabilities["m.change_password"]["enabled"], g.change_password_capability().enabled());
        assert_eq!(capabilities["m.set_displayname"]["enabled"], g.set_displayname_capability().enabled());
        assert_eq!(capabilities["m.set_avatar_url"]["enabled"], g.set_avatar_url_capability().enabled());
        assert_eq!(capabilities["m.3pid_changes"]["enabled"], g.threepid_changes_capability().enabled());
        assert_eq!(capabilities["m.room.summary"]["enabled"], g.room_summary_capability().enabled());
        assert_eq!(capabilities["m.room.suggested"]["enabled"], g.room_suggested_capability().enabled());
        assert_eq!(capabilities["m.voice"]["enabled"], g.voice_capability().enabled());
        assert_eq!(capabilities["m.thread"]["enabled"], g.thread_capability().enabled());
        assert!(capabilities.contains_key("m.room_versions"));
        assert!(!capabilities.contains_key("m.sso"));
        assert!(!capabilities.contains_key("io.hula.friends"));
        assert!(!capabilities.contains_key("io.hula.widget"));
        assert!(!capabilities.contains_key("io.hula.burn_after_read"));
        // Private sliding sync capability must not leak to the public surface;
        // clients discover sliding sync via the standard MSC3886 identifier.
        assert!(!capabilities.contains_key("io.hula.sliding_sync"));
    }

    #[test]
    fn test_msc3720_capability_requires_both_config_and_route() {
        let route = ("POST", "/_matrix/client/unstable/org.matrix.msc3720/account_status");

        // Config off + route present -> disabled (fail closed).
        let g = governance_with_routes(&Config::default(), vec![route]);
        assert!(!g.msc3720_capability().enabled(), "MSC3720 must be off by default");

        // Config on + route absent -> disabled (capability can never advertise
        // a route the server does not serve).
        let mut config = Config::default();
        config.experimental.msc3720_enabled = true;
        let g = governance_with_routes(&config, vec![]);
        assert!(!g.msc3720_capability().enabled(), "no route => no capability");

        // Config on + route present -> enabled and advertised.
        let g = governance_with_routes(&config, vec![route]);
        assert!(g.msc3720_capability().enabled());
        let body = g.build_capabilities_response(true);
        assert_eq!(
            body["capabilities"]["org.matrix.msc3720.account_status"]["enabled"], true,
            "enabled MSC3720 must be advertised under the unstable identifier"
        );

        // Config off + route present -> advertised as disabled, not omitted.
        let g = governance_with_routes(&Config::default(), vec![route]);
        let body = g.build_capabilities_response(true);
        assert_eq!(body["capabilities"]["org.matrix.msc3720.account_status"]["enabled"], false);
    }

    #[test]
    fn test_capabilities_authenticated_surface_tracks_config_and_feature_flags() {
        let mut config = Config::default();
        config.saml.enabled = true;
        // `SamlConfig::is_enabled()` 还要求 metadata，`/login/sso/redirect` 同判据。
        config.saml.metadata_url = Some("https://idp.example.com/metadata".to_string());

        let g = governance_with_full_routes(&config);
        let body = g.build_capabilities_response(true);
        let capabilities = body["capabilities"].as_object().expect("capabilities should be an object");

        assert_eq!(capabilities["m.sso"]["enabled"], g.sso_capability().enabled());
        // saml 只有在 `saml-sso` 编译进来的构建里才会出现在 providers 中：声明
        // 的 brand 必须能落到真实路由上（BE-01 同类不变量）。
        let declared_providers = capabilities["m.sso"]["providers"].as_array().expect("providers should be an array");
        assert_eq!(
            declared_providers.contains(&serde_json::Value::String("saml".to_string())),
            cfg!(feature = "saml-sso")
        );
        assert_eq!(capabilities["io.hula.friends"], g.friends_capability().enabled());
        assert_eq!(capabilities["external_services"]["enabled"], g.external_services_capability().enabled());
        assert_eq!(capabilities["io.hula.voice_extended"]["enabled"], g.voice_extended_capability().enabled());
        assert_eq!(capabilities["io.hula.burn_after_read"]["enabled"], g.burn_after_read_capability().enabled());
        assert_eq!(body["unstable_features"]["org.matrix.msc3245.voice"], g.voice_capability().enabled());
        assert_eq!(body["unstable_features"]["org.matrix.msc3983.thread"], g.thread_capability().enabled());
        assert_eq!(body["unstable_features"]["org.matrix.msc3886.sliding_sync"], g.sliding_sync_capability().enabled());
        // Private io.hula.* extensions remain on the authenticated
        // `/capabilities.unstable_features` surface for opt-in clients.
        assert_eq!(body["unstable_features"]["io.hula.friends"], g.friends_capability().enabled());
        assert_eq!(body["unstable_features"]["io.hula.burn_after_read"], g.burn_after_read_capability().enabled());
    }

    #[test]
    fn test_declare_private_extensions_suppresses_hula_capabilities() {
        // When `declare_private_extensions = false`, all `io.hula.*`
        // capabilities should be disabled regardless of feature gates.
        let mut config = Config::default();
        config.experimental.declare_private_extensions = false;
        let g = governance_with_full_routes(&config);

        assert!(!g.friends_capability().enabled(), "friends should be suppressed");
        assert!(!g.voice_extended_capability().enabled(), "voice_extended should be suppressed");
        assert!(!g.burn_after_read_capability().enabled(), "burn_after_read should be suppressed");

        // Governance switches to ConfigControlled when suppressed.
        assert_eq!(g.friends_capability().governance(), GovernanceClass::ConfigControlled);
        assert_eq!(g.voice_extended_capability().governance(), GovernanceClass::ConfigControlled);
        assert_eq!(g.burn_after_read_capability().governance(), GovernanceClass::ConfigControlled);

        // The /capabilities response should not declare them as enabled.
        let body = g.build_capabilities_response(true);
        assert_eq!(body["capabilities"]["io.hula.friends"], false);
        assert_eq!(body["capabilities"]["io.hula.voice_extended"]["enabled"], false);
        assert_eq!(body["capabilities"]["io.hula.burn_after_read"]["enabled"], false);
    }

    /// BE-01：`m.voice` 必须随 voice 扩展的路由面变化，**不能**被恒注册的
    /// `/voip/turnServer` 带成 `true`。正反双证：只有 TURN 路由时为 false，
    /// 只有 voice 扩展路由时为 true。
    #[test]
    fn test_voice_capability_follows_voice_extension_route_not_turn_route() {
        let g = governance_with_routes(&Config::default(), vec![("GET", "/_matrix/client/v3/voip/turnServer")]);
        assert!(!g.voice_capability().enabled(), "turnServer must not imply voice messages");
        let body = g.build_capabilities_response(true);
        assert_eq!(body["capabilities"]["m.voice"]["enabled"], false);
        assert_eq!(body["unstable_features"]["org.matrix.msc3245.voice"], false);

        let g = governance_with_routes(&Config::default(), vec![("GET", "/_matrix/vendor/v1/voice/config")]);
        assert!(g.voice_capability().enabled(), "voice extension route must declare m.voice");
    }

    /// 同 BE-01 型：`/versions` 的裸键 `org.matrix.msc3245` 必须跟随 voice 扩展，
    /// **不能**由房间摘要（MSC3266）路由带成 `true` —— 客户端把裸键当语音可用信号。
    #[test]
    fn test_msc3245_versions_key_follows_voice_route_not_room_summary() {
        let summary_only =
            governance_with_routes(&Config::default(), vec![("GET", "/_matrix/client/v1/rooms/{room_id}/summary")]);
        assert!(
            !summary_only.build_client_versions()["unstable_features"]["org.matrix.msc3245"].as_bool().unwrap(),
            "room summary (MSC3266) must not imply voice messages (MSC3245)"
        );

        let voice = governance_with_routes(&Config::default(), vec![("GET", "/_matrix/vendor/v1/voice/config")]);
        assert!(
            voice.build_client_versions()["unstable_features"]["org.matrix.msc3245"].as_bool().unwrap(),
            "voice extension route must declare the MSC3245 unstable feature"
        );
    }

    #[test]
    fn test_capability_governance_classifies_route_and_config_sources() {
        let g = governance_with_full_routes(&Config::default());

        assert_eq!(g.room_summary_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.room_suggested_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.voice_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.thread_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.sliding_sync_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.change_password_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.set_displayname_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.set_avatar_url_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.threepid_changes_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.friends_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.external_services_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.voice_extended_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.widget_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.burn_after_read_capability().governance(), GovernanceClass::RouteSurface);
        assert_eq!(g.sso_capability().governance(), GovernanceClass::ConfigControlled);
    }

    #[test]
    fn test_capabilities_response_snapshot_public_surface() {
        let g = governance_with_full_routes(&Config::default());
        let body = g.build_capabilities_response(false);
        let capabilities = body["capabilities"].as_object().expect("capabilities should be an object");

        let expected_public: &[&str] = &[
            "m.change_password",
            "m.room_versions",
            "m.set_displayname",
            "m.set_avatar_url",
            "m.3pid_changes",
            "m.room.summary",
            "m.room.suggested",
            "m.voice",
            "m.thread",
        ];
        for key in expected_public {
            assert!(capabilities.contains_key(*key), "missing public capability: {key}");
        }

        let private_only: &[&str] =
            &["m.sso", "io.hula.friends", "io.hula.widget", "io.hula.burn_after_read", "io.hula.sliding_sync"];
        for key in private_only {
            assert!(!capabilities.contains_key(*key), "private capability leaked to unauthenticated user: {key}");
        }
    }

    #[test]
    fn test_capabilities_response_snapshot_authenticated_surface() {
        let g = governance_with_full_routes(&Config::default());
        let body = g.build_capabilities_response(true);
        let capabilities = body["capabilities"].as_object().expect("capabilities should be an object");

        let authenticated_only: &[&str] =
            &["io.hula.friends", "m.sso", "external_services", "io.hula.voice_extended", "io.hula.burn_after_read"];
        for key in authenticated_only {
            assert!(capabilities.contains_key(*key), "missing authenticated capability: {key}");
        }
    }

    #[test]
    fn test_all_capabilities_have_governance_classification() {
        let g = governance_with_full_routes(&Config::default());
        let body = g.build_capabilities_response(true);
        let capabilities = body["capabilities"].as_object().expect("capabilities should be an object");

        let known_keys: &[&str] = &[
            "m.change_password",
            "m.room_versions",
            "m.set_displayname",
            "m.set_avatar_url",
            "m.3pid_changes",
            "m.room.summary",
            "m.room.suggested",
            "m.voice",
            "m.thread",
            "m.profile_fields",
            "m.forget_forced_upon_leave",
            "io.hula.friends",
            "m.sso",
            "external_services",
            "io.hula.voice_extended",
            "io.hula.burn_after_read",
            "m.preview_url",
            "io.element.msc4452.preview_url",
            "org.matrix.msc3720.account_status",
        ];

        for key in capabilities.keys() {
            assert!(known_keys.contains(&key.as_str()), "unexpected capability key in response: {key}");
        }

        for key in known_keys {
            if *key != "m.room_versions" {
                // m.room_versions is a special case with its own structure
                assert!(capabilities.contains_key(*key), "known capability missing from response: {key}");
            }
        }
    }

    #[test]
    fn test_no_residual_static_stable_governance() {
        // After P1-03.2 cleanup, no capability should use the legacy
        // StaticStable governance.  All capabilities must be either
        // RouteSurface or ConfigControlled.
        let g = governance_with_full_routes(&Config::default());
        let all_capabilities: &[CapabilityFlag] = &[
            g.change_password_capability(),
            g.set_displayname_capability(),
            g.set_avatar_url_capability(),
            g.threepid_changes_capability(),
            g.room_summary_capability(),
            g.room_suggested_capability(),
            g.voice_capability(),
            g.thread_capability(),
            g.sliding_sync_capability(),
            g.sso_capability(),
            g.friends_capability(),
            g.external_services_capability(),
            g.voice_extended_capability(),
            g.widget_capability(),
            g.burn_after_read_capability(),
        ];

        for flag in all_capabilities {
            match flag.governance() {
                GovernanceClass::RouteSurface | GovernanceClass::ConfigControlled => {}
            }
        }
    }
}
