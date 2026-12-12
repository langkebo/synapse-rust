use serde_json::{json, Map, Value};

use synapse_common::room_versions::client_room_versions_capability;

use super::*;

impl CapabilityGovernance {
    // -----------------------------------------------------------------------
    // Capability flag functions (route-surface driven)
    // -----------------------------------------------------------------------

    /// MSC4133 `m.profile_fields`：**稳定** `/{keyName}` 路由是否已注册。
    ///
    /// 为什么必须探稳定路径：能力位的语义是"客户端可以走稳定 API"，而不稳定命名空间
    /// （`uk.tcpip.msc4133`）存在并不等于稳定路径存在。此前这里是硬编码 `true`，
    /// 于是"声明"与"实现"可能相反（该形态最容易让客户端 404）。改为按路由面推导后，
    /// 不存在稳定路由时能力位自然为 `false`。
    pub(super) fn profile_fields_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/client/v3/profile/{user_id}/{key_name}"))
    }

    pub(super) fn room_summary_capability(&self) -> CapabilityFlag {
        // 探针必须指向**实际在服务的**路径：房间摘要挂在
        // `/_matrix/client/v1/rooms/{room_id}/summary`（以及 vendor 同名路径），
        // **没有** v3 版本。此前探 `/_matrix/client/v3/...` ⇒ 该能力恒为 false，
        // 而摘要接口一直可用（客户端据此判定"不支持摘要"会静默降级）。
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/client/v1/rooms/{room_id}/summary"))
    }

    /// MSC3266 (Room summary batch) capability is driven by the route surface:
    /// the `org.matrix.msc3266` unstable feature is declared only when the
    /// `POST /_synapse/room_summary/v1/summaries/batch` endpoint is registered.
    pub(super) fn msc3266_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_synapse/room_summary/v1/summaries/batch"))
    }

    /// MSC3814 (Dehydrated device) capability is driven by the route surface:
    /// declared only when the `GET /_matrix/client/unstable/org.matrix.msc3814.v1/dehydrated_device`
    /// endpoint is registered.
    pub(super) fn msc3814_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("GET", "/_matrix/client/unstable/org.matrix.msc3814.v1/dehydrated_device"),
        )
    }

    /// MSC4143 (MatrixRTC transports) capability is driven by the route surface:
    /// declared only when the `GET /_matrix/client/unstable/org.matrix.msc4143/rtc/transports`
    /// endpoint is registered.
    pub(super) fn msc4143_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("GET", "/_matrix/client/unstable/org.matrix.msc4143/rtc/transports"),
        )
    }

    /// MSC4195 `org.matrix.msc4195.stable` 的宣告判定 —— **双重门禁**。
    ///
    /// 必须**同时**满足：
    /// 1. 运维显式打开 `matrix_rtc.advertise_msc4195_stable`（默认 `false`，对齐上游）；
    /// 2. `get_token` 端点已注册（stable 或 unstable 任一命名空间）。
    ///
    /// 为什么必须是两条：
    ///
    /// - **只按配置**会违反 `BEHAVIOR_ONLY_UNSTABLE_FEATURES` 守卫的口径 ——
    ///   那个键表示「客户端可以拿 LiveKit token」，本仓目前**没有**该端点
    ///   （见 `UPSTREAM_ALIGNMENT_v1.167_PLAN.md` §5.2.7.2~5.2.7.4）。宣告了却
    ///   拿不到 token，客户端会一直重试并报「token 无效」，比不宣告更糟。
    /// - **只按路由**不足以表达运维意图：上游把「是否宣告 stable 名」做成显式开关
    ///   （部分部署希望客户端先走 unstable 名以便回退）。
    ///
    /// 因此本函数是 `config_controlled` 语义 —— 它的 `true` 由运维主动开启，
    /// 而不是由路由面推导。守卫在空路由面上看到它为 `false`，不会误报。
    ///
    /// ⚠️ 第 2 条门禁探的是 **stable 或 unstable 任一**路径。只认 stable 会在
    /// 「只注册 unstable」的构建里让宣告静默失效；而两条路径本来就共用同一 handler
    /// （见 `assembly.rs`），对客户端而言能力等价，任一条在就足以支撑宣告。
    pub(super) fn msc4195_stable_capability(&self) -> CapabilityFlag {
        // stable 与 unstable 共用同一 handler，能力等价 ⇒ 任一存在即可宣告。
        // 字面量必须与 `assembly.rs` 的两条 `.route(...)` 逐字一致。
        let endpoint_present = self.manifest_has_route("POST", "/_matrix/client/v1/rtc/livekit/get_token")
            || self.manifest_has_route("POST", "/_matrix/client/unstable/io.element.msc4195/rtc/livekit/get_token");
        CapabilityFlag::config_controlled(self.config.matrix_rtc.advertise_msc4195_stable && endpoint_present)
    }

    /// MSC3245 (Voice messages) unstable feature is driven by the route surface:
    /// declared only when the voice extension endpoints are registered.
    ///
    /// 这里曾错绑 `room_summary_capability()`（房间摘要属 MSC3266），导致未编译
    /// `voice-extended` 的构建也在 `/versions` 宣告 `org.matrix.msc3245`，而客户端
    /// 把这个裸键当语音可用信号，最终打 voice 路由 404（与 BE-01 同型）。
    pub(super) fn msc3245_capability(&self) -> CapabilityFlag {
        self.voice_capability()
    }

    /// MSC3983 (Thread) unstable feature is driven by the route surface:
    /// declared only when the threads endpoint is registered.
    pub(super) fn msc3983_capability(&self) -> CapabilityFlag {
        self.thread_capability()
    }

    pub(super) fn room_suggested_capability(&self) -> CapabilityFlag {
        // `m.room.suggested` reflects the space-suggested-rooms surface, which is
        // served by the room hierarchy endpoint (MSC2946). Derive from the
        // `/_matrix/client/v1/rooms/{room_id}/hierarchy` route registration instead
        // of aliasing `room_summary_capability()`, which tracks a different
        // endpoint (`/_matrix/client/v1/rooms/{room_id}/summary`).
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/client/v1/rooms/{room_id}/hierarchy"))
    }

    pub(super) fn voice_capability(&self) -> CapabilityFlag {
        // BE-01：`m.voice` / `org.matrix.msc3245.voice` 宣告的是**语音消息**（MSC3245）
        // 能力，本仓由 `/_matrix/vendor/v1/voice/*` 扩展承载，而该扩展受
        // `voice-extended` 编译期门控。此前探的是恒注册的
        // `GET /_matrix/client/v3/voip/turnServer`，于是未编译扩展的部署仍然宣告
        // `m.voice: true`，客户端据此展示语音入口、但每个 voice 路由都 404。
        // TURN 凭据是另一件事，由 `/voip/config` 自行探测，不归这个能力位表达。
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/vendor/v1/voice/config"))
    }

    pub(super) fn thread_capability(&self) -> CapabilityFlag {
        // ISSUE-13：线程私有扩展（含全局线程列表）的唯一规范位置是
        // `/_matrix/vendor/v1`，探针必须指向**实际在服务的**路径 ——
        // 否则声明的 capability 会静默翻 false，而功能仍在 vendor 下正常服务。
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/vendor/v1/threads"))
    }

    pub(super) fn sliding_sync_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v1/sync"))
    }

    /// MSC4186 (Simplified Sliding Sync): declared when the stable v4 sync
    /// route is registered. Clients check this to decide whether to use the
    /// simplified v4 endpoint instead of the MSC3575 unstable path.
    pub(super) fn msc4186_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v4/sync"))
    }

    /// MSC3882 (Login token): declared when `POST /_matrix/client/v1/login/get_token`
    /// is registered.
    ///
    /// 该键曾经在 `BASE_UNSTABLE_FEATURES` 里硬写 `true` —— 与"其余能力由路由面反推"的口径
    /// 不一致（路由被门控掉时会静默撒谎）。改为路由驱动后，行为由
    /// `test_unstable_features_require_a_route_probe_or_whitelist_entry` 保证。
    pub(super) fn msc3882_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v1/login/get_token"))
    }

    /// MSC4108 (Sign in with QR code): declared when the QR-token entry point is
    /// registered (`POST /_matrix/client/v1/login/qr_token`). rendezvous 侧的路由
    /// 另有 `create_msc4108_rendezvous_router`，但客户端发起流程必先取 qr_token，
    /// 故以它作为探针（更贴近"客户端能否用起来"）。
    pub(super) fn msc4108_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v1/login/qr_token"))
    }

    /// MSC4140 (Cancellable delayed events): declared when the delayed-events
    /// collection route is registered
    /// (`POST /_matrix/client/unstable/org.matrix.msc4140/delayed_events`).
    ///
    /// 此前该键在 `BASE_UNSTABLE_FEATURES` 里硬写 `true`；改为路由驱动后，"定时发送"的宣告
    /// 与实际挂载的端点严格同源（客户端据此决定是否显示"定时发送"入口）。
    pub(super) fn msc4140_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("POST", "/_matrix/client/unstable/org.matrix.msc4140/delayed_events"),
        )
    }

    /// MSC4267 (`m.forget_forced_upon_leave`): `forget` 是 `POST /rooms/{room_id}/leave`
    /// 的 body 参数，没有独立路由 —— 以"该路由是否注册"作为探针，避免能力位硬写 `true`
    /// 后与路由漂移（此前是 `insert_enabled_capability(..., true)`）。
    pub(super) fn forget_forced_upon_leave_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v3/rooms/{room_id}/leave"))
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
    pub(super) fn msc4354_capability(&self) -> CapabilityFlag {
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
    pub(super) fn msc2666_capability(&self) -> CapabilityFlag {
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
    pub(super) fn msc3720_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("POST", "/_matrix/client/unstable/org.matrix.msc3720/account_status")
                && self.config.experimental.msc3720_enabled,
        )
    }

    /// MSC4536 (profile query): declared only when the route is registered
    /// **and** `experimental.msc4536_enabled` is on.
    ///
    /// 与 [`Self::msc3720_capability`] 同型：上游只按配置开关注册 servlet；
    /// 本仓的路由表静态，必须再叠一条"路由真的在服务"的探针，避免宣告一个
    /// 恒返回 `404 M_UNRECOGNIZED` 的能力。
    pub(super) fn msc4536_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("POST", "/_matrix/client/unstable/org.matrix.msc4536/profile/query")
                && self.config.experimental.msc4536_enabled,
        )
    }

    pub(super) fn change_password_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v3/account/password"))
    }

    /// Public entry-point for external callers that need the boolean value
    /// without depending on the private `CapabilityFlag` type.
    pub fn change_password_capability_enabled(&self) -> bool {
        self.change_password_capability().enabled()
    }

    pub(super) fn set_displayname_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(
            self.manifest_has_route("PUT", "/_matrix/client/v3/profile/{user_id}/displayname"),
        )
    }

    pub(super) fn set_avatar_url_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("PUT", "/_matrix/client/v3/profile/{user_id}/avatar_url"))
    }

    pub(super) fn threepid_changes_capability(&self) -> CapabilityFlag {
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/client/v3/account/3pid"))
    }

    // -----------------------------------------------------------------------
    // Capability flag functions (config-driven)
    // -----------------------------------------------------------------------

    pub(super) fn sso_capability(&self) -> CapabilityFlag {
        CapabilityFlag::config_controlled(!self.sso_providers().is_empty())
    }

    // -----------------------------------------------------------------------
    // Capability flag functions (config + route-surface)
    // -----------------------------------------------------------------------

    pub(super) fn friends_capability(&self) -> CapabilityFlag {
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

    pub(super) fn external_services_capability(&self) -> CapabilityFlag {
        // ISSUE-13: canonical vendor path (same fix as `friends_capability` above).
        // 原先探 `/_matrix/client/v1/external_services/health` —— 那是私有端点在 client
        // 前缀下的死别名，已于 2026-10-08「前缀死别名收敛」批次删除；不改这里会让声明的
        // capability 静默翻成 `false`，而功能仍在 `/_matrix/vendor/v1` 下正常服务。
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/vendor/v1/external_services/health"))
    }

    pub(super) fn voice_extended_capability(&self) -> CapabilityFlag {
        if !self.config.experimental.declare_private_extensions {
            return CapabilityFlag::config_controlled(false);
        }
        // ISSUE-13: canonical vendor path (see `friends_capability`).
        CapabilityFlag::route_surface(self.manifest_has_route("GET", "/_matrix/vendor/v1/voice/config"))
    }

    #[cfg(test)]
    pub(super) fn widget_capability(&self) -> CapabilityFlag {
        // 窗口/Widget 的私有一族只在 `/_matrix/client/v1` 之外存续：
        // `POST /_matrix/vendor/v1/widgets`。探 `/_matrix/client/v1/widgets` 会让
        // 该能力恒为 false（无此路由），与"功能实际可用"矛盾。
        CapabilityFlag::route_surface(self.manifest_has_route("POST", "/_matrix/vendor/v1/widgets"))
    }

    pub(super) fn burn_after_read_capability(&self) -> CapabilityFlag {
        if !self.config.experimental.declare_private_extensions {
            return CapabilityFlag::config_controlled(false);
        }
        // ISSUE-13: canonical vendor path (see `friends_capability`).
        CapabilityFlag::route_surface(self.manifest_has_route("PUT", "/_matrix/vendor/v1/rooms/{room_id}/burn"))
    }

    // -----------------------------------------------------------------------
    // Response builders
    // -----------------------------------------------------------------------

    pub(super) fn insert_enabled_capability(&self, capabilities: &mut Map<String, Value>, name: &str, enabled: bool) {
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

    /// `GET /_matrix/client/v3/capabilities` 的 `unstable_features` 段。
    ///
    /// 与 `/versions.unstable_features` **同源**（[`Self::unstable_feature_flags`]）：两个端点
    /// 宣告同一套键与取值，客户端只读其中一个时不会漏判。此前的实现各自列一份，实测出现
    /// `/capabilities` 少 6 个键、且 `msc3245` / `msc3983` 拼写与 `/versions` 不同的漂移。
    pub(super) fn build_capabilities_unstable_features(&self) -> Value {
        Value::Object(self.unstable_feature_flags())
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
        self.insert_enabled_capability(
            &mut capabilities,
            "m.forget_forced_upon_leave",
            self.forget_forced_upon_leave_capability().enabled(),
        );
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
        // P2-2：能力位与 `GET /_matrix/media/v3/preview_url` 的 403 门控都取
        // `Config::url_preview_enabled()` —— `media.url_preview_enabled`（上游拼写）
        // 优先，未配置时回退到旧的 `experimental.msc4452_enabled`。单一来源保证两者
        // 不会互相矛盾。
        let url_preview_enabled = self.config.url_preview_enabled();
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
