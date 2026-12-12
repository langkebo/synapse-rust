use serde_json::{json, Value};

use super::*;

impl CapabilityGovernance {
    // -----------------------------------------------------------------------
    // Client API version helpers
    // -----------------------------------------------------------------------

    /// Returns the ordered list of client API versions declared by this server.
    pub fn declared_client_api_versions() -> Vec<&'static str> {
        CLIENT_API_VERSION_SUPPORT.iter().map(|support| support.version()).collect()
    }

    /// `unstable_features` 的**唯一生成点**，同时供 `/versions` 与 `/capabilities` 使用。
    ///
    /// 为什么必须只有一个来源：这两个端点都在宣告"本服务器支持哪些不稳定特性"，
    /// 而客户端只按它读到的那一个端点决定是否启用功能。2026-11-21 实测两面键集曾严重不一致
    /// （`/capabilities.unstable_features` 只有 11 个键，`/versions` 有 31 个），只读
    /// `/capabilities` 的客户端会漏判 `msc4143` / `msc4354` / `msc3814` / `msc2666`。
    /// 现在两面都由本函数生成，并由 `test_unstable_features_are_identical_on_both_surfaces`
    /// 锁死"键集与取值逐一相等"。
    ///
    /// 键名以**客户端实际检查的拼写**为准，因此同一特性可能同时出现两种拼写
    /// （如 `org.matrix.msc3245` 与 `org.matrix.msc3245.voice`）：两种都保留，
    /// 任一拼写缺失都会让某类客户端漏判。
    pub(super) fn unstable_feature_flags(&self) -> serde_json::Map<String, Value> {
        let mut features = serde_json::Map::new();

        for (feature, enabled) in BASE_UNSTABLE_FEATURES {
            features.insert((*feature).to_string(), json!(enabled));
        }

        // 滑同步：标准不稳定名 + Element Web 的探测名（`SlidingSyncManager`
        // 用 `org.matrix.simplified_msc3575` 判断原生滑同步），两个都要宣告。
        let sliding_sync = self.sliding_sync_capability().enabled();
        features.insert("org.matrix.msc3886.sliding_sync".to_string(), json!(sliding_sync));
        features.insert("org.matrix.simplified_msc3575".to_string(), json!(sliding_sync));

        // MSC3245（语音）/ MSC3983（线程）：裸名是本仓历史拼写，`.voice` / `.thread`
        // 是客户端实际检查的后缀拼写（既有 `/capabilities` 消费者与
        // `api_auth_routes_tests` 都依赖它）—— 两种拼写同时保留。
        let voice = self.msc3245_capability().enabled();
        features.insert("org.matrix.msc3245".to_string(), json!(voice));
        features.insert("org.matrix.msc3245.voice".to_string(), json!(voice));
        let threads = self.msc3983_capability().enabled();
        features.insert("org.matrix.msc3983".to_string(), json!(threads));
        features.insert("org.matrix.msc3983.thread".to_string(), json!(threads));

        // 路由面驱动的声明：取值一律来自 capability 探针（不硬写 `true`），
        // 这样"宣告了但路由没注册"会被 `test_unstable_features_require_a_route_probe_or_whitelist_entry`
        // 与各 route_surface 用例立刻抓到。
        features.insert("org.matrix.msc3266".to_string(), json!(self.msc3266_capability().enabled()));
        features.insert("org.matrix.msc3814".to_string(), json!(self.msc3814_capability().enabled()));
        features.insert("org.matrix.msc4143".to_string(), json!(self.msc4143_capability().enabled()));
        features.insert("org.matrix.msc4186".to_string(), json!(self.msc4186_capability().enabled()));
        // MSC4195（LiveKit stable 名）：**双重门禁** —— 配置开关 **且** get_token 端点已注册。
        // 目前端点未实现 ⇒ 恒为 false；把配置写成 true 也不会宣告（刻意 fail-closed）。
        // 详见 `msc4195_stable_capability` 的注释。
        features.insert("org.matrix.msc4195.stable".to_string(), json!(self.msc4195_stable_capability().enabled()));
        // MSC4133：与稳定能力位 `m.profile_fields` **同源**（此前这里在 BASE 里硬写 `true`，
        // 而能力位走路由探针 ⇒ 同一能力两个来源，可各自漂移）。
        features.insert("uk.tcpip.msc4133".to_string(), json!(self.profile_fields_capability().enabled()));
        // MSC3882（登录令牌）/ MSC4108（QR 登录）/ MSC4140（定时发送）同理：从 BASE 的
        // 硬编码 `true` 改为路由驱动，避免"路由被门控掉但仍在宣告"。
        features.insert("org.matrix.msc3882".to_string(), json!(self.msc3882_capability().enabled()));
        features.insert("org.matrix.msc4108".to_string(), json!(self.msc4108_capability().enabled()));
        features.insert("org.matrix.msc4140".to_string(), json!(self.msc4140_capability().enabled()));
        // MSC4536: 批量 profile 查询。与 `msc3720` 同型：配置开关 **且** 路由已注册，
        // 默认关闭 ⇒ 空路由面/默认配置下均为 false。
        features.insert("org.matrix.msc4536".to_string(), json!(self.msc4536_capability().enabled()));
        // MSC4354: Sticky events — 上游 v1.163.0 仍在宣告这个不稳定名（其值为
        // `experimental.msc4354_enabled`）。本仓 sticky 路由无条件注册、无配置开关，
        // 故取值由路由面推导（见 `msc4354_capability` 的注释）。此前**只实现不宣告**，
        // 客户端因此发现不了该功能。
        features.insert("org.matrix.msc4354".to_string(), json!(self.msc4354_capability().enabled()));
        // MSC2666: mutual rooms — 此前**只实现不宣告**，客户端因此永远发现不了该功能
        // （matrix-js-sdk 的 `_unstable_getSharedRooms` 先查不稳定特性再选路径）。
        // 键名必须带 `.query_mutual_rooms`：只宣告短名会让 SDK 退回本仓不服务的
        // `/user/shared_rooms/{userId}`（见 `msc2666_capability` 的注释）。
        features
            .insert("uk.half-shot.msc2666.query_mutual_rooms".to_string(), json!(self.msc2666_capability().enabled()));

        // 以下两条是**行为型**能力（无独立路由可探），按
        // `BEHAVIOR_ONLY_UNSTABLE_FEATURES` 的白名单口径字面量宣告：
        // MSC4155 是账户级的 account_data 策略，MSC3873 是 `m.ignored_user_list` 行为。
        // MSC4108 已改为路由驱动（见上）。
        features.insert("org.matrix.msc4155".to_string(), json!(true));
        features.insert("org.matrix.msc3873".to_string(), json!(true));

        // BE-11: private `io.hula.*` extensions are declared on `/versions` too,
        // so a client can discover friend / burn-after-read support before it has
        // a token. Values are gated by `experimental.declare_private_extensions`
        // and the served route surface (same as the authenticated
        // `/capabilities` surface), so a suppressed build reports `false` instead
        // of advertising an unavailable feature. Unknown keys are ignored by
        // stock Matrix clients, so exposing the namespace here is safe.
        features.insert("io.hula.friends".to_string(), json!(self.friends_capability().enabled()));
        features.insert("io.hula.burn_after_read".to_string(), json!(self.burn_after_read_capability().enabled()));

        // 白名单与实现的自洽性：白名单里每个"行为型"键都必须真的被宣告（否则白名单腐化成死条目）。
        // 放在生产路径而不是只放在测试里，是为了让这条不变量在 debug/test 构建中**每次请求**都被检查；
        // 同时也是这个常量在非测试构建中的唯一读者（否则会触发 dead_code）。
        debug_assert!(
            BEHAVIOR_ONLY_UNSTABLE_FEATURES.iter().all(|(key, _)| features.contains_key(*key)),
            "BEHAVIOR_ONLY_UNSTABLE_FEATURES 与 unstable_feature_flags 已漂移"
        );

        features
    }

    /// Build the `GET /_matrix/client/versions` response body (public surface).
    pub fn build_client_versions(&self) -> Value {
        json!({
            "versions": Self::declared_client_api_versions(),
            "unstable_features": self.unstable_feature_flags()
        })
    }
}
