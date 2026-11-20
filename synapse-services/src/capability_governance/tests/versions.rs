use serde_json::json;

use super::*;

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
