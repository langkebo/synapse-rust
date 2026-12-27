use super::*;

/// `docs/sdk/discovery.md` 的内容（编译期内联）：用于校验文档里的 `unstable_features`
/// 快照没有与代码漂移。路径相对本文件：`…/src/capability_governance/tests/` → 仓库根。
const DISCOVERY_DOC: &str = include_str!("../../../../docs/sdk/discovery.md");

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

/// MSC4195 `org.matrix.msc4195.stable` 的**双重门禁**（计划 §5.2.7.1）。
///
/// 三条组合，缺一不可：
/// 1. 配置关 + 端点有 ⇒ false（默认就是这一档）；
/// 2. 配置开 + 端点**无** ⇒ **仍为 false**（fail-closed：宣告了却拿不到 token
///    比不宣告更糟，客户端会一直重试并报「token 无效」）；
/// 3. 配置开 + 端点有 ⇒ true。
#[test]
fn test_msc4195_stable_capability_requires_both_config_and_route() {
    const KEY: &str = "org.matrix.msc4195.stable";
    let route = ("POST", "/_matrix/client/v1/rtc/livekit/get_token");

    // 1) 默认配置（advertise_msc4195_stable = false）+ 端点存在 ⇒ false
    let g = governance_with_routes(&Config::default(), vec![route]);
    assert!(!g.msc4195_stable_capability().enabled(), "MSC4195 stable 必须默认关闭");

    // 2) 配置开 + 端点缺失 ⇒ 仍为 false（本项的核心安全语义）
    let mut config = Config::default();
    config.matrix_rtc.advertise_msc4195_stable = true;
    let g = governance_with_routes(&config, vec![]);
    assert!(
        !g.msc4195_stable_capability().enabled(),
        "没有 get_token 端点时不得宣告 msc4195.stable —— 宣告却拿不到 token 会让客户端反复失败"
    );

    // 3) 配置开 + 端点存在 ⇒ true
    let g = governance_with_routes(&config, vec![route]);
    assert!(g.msc4195_stable_capability().enabled());
    assert_eq!(g.build_client_versions()["unstable_features"][KEY], true, "门禁齐全时必须在 /versions 宣告");

    // 4) 配置关 + 端点存在 ⇒ 宣告为 false（而不是省略该键）——
    //    客户端靠「键存在且为 false」区分「不支持」与「未实现」。
    let g = governance_with_routes(&Config::default(), vec![route]);
    assert_eq!(g.build_client_versions()["unstable_features"][KEY], false);
}

/// **端到端正向路径**：`get_token` 路由真实注册后，配置打开即宣告。
///
/// 上一条测试用的是**注入**的路由清单（`governance_with_routes`），只能证明判定逻辑；
/// 本条用**与 `assembly.rs` 完全一致的字面量**，证明「路由真的注册了」这条链也通。
///
/// ⚠️ 字面量必须与 `synapse-web/src/routes/assembly.rs` 的两条 `.route(...)` 逐字一致。
/// 改路由路径时若不同步这里，本条会静默变成「验证了一个不存在的路径」——
/// 因此下面额外断言：一旦把路径改错，判定必须退回 false（自证非空洞）。
#[test]
fn test_msc4195_stable_turns_on_with_the_real_get_token_route() {
    const KEY: &str = "org.matrix.msc4195.stable";
    const STABLE: &str = "/_matrix/client/v1/rtc/livekit/get_token";
    const UNSTABLE: &str = "/_matrix/client/unstable/io.element.msc4195/rtc/livekit/get_token";

    let mut config = Config::default();
    config.matrix_rtc.advertise_msc4195_stable = true;

    // 真实的两条注册路径都在 ⇒ 宣告为 true。
    for path in [STABLE, UNSTABLE] {
        let g = governance_with_routes(&config, vec![("POST", path)]);
        assert!(g.msc4195_stable_capability().enabled(), "`{path}` 已注册且配置打开时，msc4195.stable 必须宣告");
        assert_eq!(g.build_client_versions()["unstable_features"][KEY], true);
    }

    // 自证：路径写错一个字符 ⇒ 退回 false（证明上面的 true 不是空洞成立）。
    let g = governance_with_routes(&config, vec![("POST", "/_matrix/client/v1/rtc/livekit/get_tokenX")]);
    assert!(
        !g.msc4195_stable_capability().enabled(),
        "路径不匹配时必须退回 false —— 否则本条测试无法区分「路由在」与「探针恒真」"
    );
}

#[test]
fn test_capabilities_authenticated_surface_tracks_config_and_feature_flags() {
    let config = Config::default();

    let g = governance_with_full_routes(&config);
    let body = g.build_capabilities_response(true);
    let capabilities = body["capabilities"].as_object().expect("capabilities should be an object");

    assert!(!capabilities.contains_key("m.sso"));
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

/// CS-12：`GET /capabilities` 的认证能力位由单一真源声明表推导 ——
/// 每条声明的探针路由存在时该能力位必须为 true，路由缺席时必须为 false。
#[test]
fn test_auth_capabilities_follow_single_source_declarations() {
    for declaration in crate::auth_capabilities::AUTH_CAPABILITY_DECLARATIONS {
        let enabled = governance_with_routes(&Config::default(), vec![(declaration.method, declaration.route)]);
        assert!(
            enabled.auth_capability(declaration.capability).enabled(),
            "{} 应在探针路由 {} {} 存在时启用",
            declaration.capability,
            declaration.method,
            declaration.route
        );
        let body = enabled.build_capabilities_response(false);
        assert_eq!(body["capabilities"][declaration.capability]["enabled"], true);

        let disabled = governance_with_routes(&Config::default(), vec![]);
        assert!(
            !disabled.auth_capability(declaration.capability).enabled(),
            "{} 不得在探针路由缺席时宣告",
            declaration.capability
        );
        let body = disabled.build_capabilities_response(false);
        assert_eq!(body["capabilities"][declaration.capability]["enabled"], false);
    }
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
        &["io.hula.friends", "io.hula.widget", "io.hula.burn_after_read", "io.hula.sliding_sync"];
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
        &["io.hula.friends", "external_services", "io.hula.voice_extended", "io.hula.burn_after_read"];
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

// -----------------------------------------------------------------------
// Cross-surface invariant
// -----------------------------------------------------------------------

/// `/versions.unstable_features` 与 `/capabilities.unstable_features` 必须**键集与取值逐一相等**。
///
/// 事由（2026-11-21）：两面各自维护一份列表时发生漂移 —— `/capabilities` 只有 11 个键，
/// `/versions` 有 31 个；`msc4143` / `msc4354` / `msc3814` / `msc3266` / `msc2666` / `msc4140`
/// 只在 `/versions` 出现，`msc3245` / `msc3983` 两面的拼写还不同。只读 `/capabilities`
/// 的客户端因此漏判这些特性。现在两面共用 [`CapabilityGovernance::unstable_feature_flags`]，
/// 本测试锁死该不变量：把任何一面改回"自己列一份"都会立刻判红。
#[test]
fn test_unstable_features_are_identical_on_both_surfaces() {
    let g = governance_with_full_routes(&Config::default());
    let versions = g.build_client_versions();
    // 未认证面也要一致：`unstable_features` 位于 `capabilities` 对象之外，与登录态无关。
    let capabilities = g.build_capabilities_response(false);

    let from_versions = versions["unstable_features"].as_object().expect("versions.unstable_features 应为对象");
    let from_capabilities =
        capabilities["unstable_features"].as_object().expect("capabilities.unstable_features 应为对象");

    let mut versions_keys: Vec<&str> = from_versions.keys().map(String::as_str).collect();
    let mut capabilities_keys: Vec<&str> = from_capabilities.keys().map(String::as_str).collect();
    versions_keys.sort_unstable();
    capabilities_keys.sort_unstable();
    assert_eq!(versions_keys, capabilities_keys, "两面的 unstable_features 键集必须一致");

    for key in &versions_keys {
        assert_eq!(from_versions[*key], from_capabilities[*key], "`{key}` 在两面的取值必须一致");
    }

    // 反向守住"用删键的方式让两面相等"：这批键曾只在 `/versions` 出现，必须留在能力面。
    for key in [
        "org.matrix.msc4140",
        "org.matrix.msc4143",
        "org.matrix.msc4354",
        "org.matrix.msc3814",
        "org.matrix.msc3266",
        "uk.half-shot.msc2666.query_mutual_rooms",
    ] {
        assert!(from_capabilities.contains_key(key), "`/capabilities` 必须宣告 `{key}`");
    }
    // 拼写别名：客户端按后缀名探测，两个拼写都要在。
    for key in ["org.matrix.msc3245", "org.matrix.msc3245.voice", "org.matrix.msc3983", "org.matrix.msc3983.thread"] {
        assert!(from_capabilities.contains_key(key), "`/capabilities` 必须同时宣告别名 `{key}`");
        assert!(from_versions.contains_key(key), "`/versions` 必须同时宣告别名 `{key}`");
    }
}

/// **反向守卫**：宣告 `true` 的键必须"有实现可查"。
///
/// 判据用的是"空路由面"这个极端输入：此时任何仍为 `true` 的键都不可能来自
/// `manifest_has_route()`，因此必须登记在 [`BEHAVIOR_ONLY_UNSTABLE_FEATURES`] 里
/// （附理由）。这样"新增一个幻影键"或"把路由条件编译掉但忘了改宣告"都会立刻判红 ——
/// 只断言两面一致的守卫是抓不到这两类问题的。
///
/// 反向也查一遍：白名单里的每个键都必须真实出现在输出里，否则白名单会腐化成死条目。
#[test]
fn test_unstable_features_require_a_route_probe_or_whitelist_entry() {
    let g = governance_with_default_config();
    let features =
        g.build_client_versions()["unstable_features"].as_object().cloned().expect("unstable_features 应为对象");

    let mut unbacked: Vec<&str> = Vec::new();
    for (key, value) in &features {
        if value.as_bool() != Some(true) {
            continue;
        }
        if !BEHAVIOR_ONLY_UNSTABLE_FEATURES.iter().any(|(whitelisted, _)| whitelisted == key) {
            unbacked.push(key);
        }
    }
    // 非空性：白名单里那 9 条"恒为 true"的键必须在，否则下面的断言会**空洞通过**
    // （全部为 false ⇒ unbacked 恒空 ⇒ 守卫形同不存在）。
    let true_count = features.values().filter(|value| value.as_bool() == Some(true)).count();
    assert!(true_count >= 9, "空路由面上仍应为 true 的键少于预期（实际 {true_count}），守卫可能已空洞化");
    assert!(
        unbacked.is_empty(),
        "以下不稳定特性在空路由面上仍宣告 true，却既没有路由探针、也不在行为型白名单里：{unbacked:?}"
    );

    for (key, reason) in BEHAVIOR_ONLY_UNSTABLE_FEATURES {
        assert!(features.contains_key(*key), "白名单条目 `{key}`（{reason}）已不在输出里，请同步白名单");
    }
}

/// `docs/sdk/discovery.md` 的两段 `unstable_features` 快照必须与代码实际输出一致。
///
/// 事由（2026-11-21）：该文档手工抄了两份快照 —— `/versions` 停在 27 键（缺
/// `msc3245.voice` / `msc3983.thread`），`/capabilities` 还停在修复前的 11 键。两面
/// 代码统一后文档没有同步，读者会按过期快照判断服务器能力。
///
/// 守卫只覆盖 `unstable_features`（以及 `/versions` 的版本数组）；快照里的其余字段
/// （`capabilities` 对象本身）仍是人工内容，改动时需人工核对。
#[test]
fn test_discovery_doc_unstable_feature_snapshots_match_the_code() {
    /// 取 `marker` 之后第一个 ```json 代码块并解析。
    fn json_block_after(marker: &str) -> serde_json::Value {
        let start = DISCOVERY_DOC
            .find(marker)
            .unwrap_or_else(|| std::panic::panic_any(format!("docs/sdk/discovery.md 里找不到标记 `{marker}`")));
        let rest = &DISCOVERY_DOC[start..];
        let fence = rest.find("```json").expect("标记之后应有 json 代码块");
        let body = &rest[fence + "```json".len()..];
        let end = body.find("```").expect("json 代码块未闭合");
        serde_json::from_str(body[..end].trim()).expect("docs/sdk/discovery.md 的 json 代码块必须可解析")
    }

    let g = governance_with_full_routes(&Config::default());

    let versions_doc = json_block_after("**响应（实测）**");
    let versions_code = g.build_client_versions();
    assert_eq!(
        versions_doc["versions"], versions_code["versions"],
        "docs/sdk/discovery.md 的 `versions` 数组与 `declared_client_api_versions()` 不一致"
    );
    assert_eq!(
        versions_doc["unstable_features"], versions_code["unstable_features"],
        "docs/sdk/discovery.md 的 `/versions.unstable_features` 快照已过期（实际输出见左）"
    );

    let capabilities_doc = json_block_after("**响应（实测整份）**");
    let capabilities_code = g.build_capabilities_response(false);
    assert_eq!(
        capabilities_doc["unstable_features"], capabilities_code["unstable_features"],
        "docs/sdk/discovery.md 的 `/capabilities.unstable_features` 快照已过期（实际输出见左）"
    );
}
