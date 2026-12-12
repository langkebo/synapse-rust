//! MSC4143 — RTC Transports handler
//!
//! Provides the transports a client may use for MatrixRTC calls, wrapped in an
//! MSC4143 response envelope.
//!
//! 两个**互相独立**的来源（`docs/synapse-rust/UPSTREAM_ALIGNMENT_v1.167_PLAN.md` §5.2.7.0）：
//!
//! 1. `matrix_rtc.transports` → SFU 条目（`type: m.livekit` 稳定 / `livekit` 已弃用，
//!    **原样下发**，见计划 §1.3）；
//! 2. `voip.{stun,turn}_uris` → ICE server 条目（传统 1:1 VoIP / 打洞失败的 TURN 中继）。
//!
//! ⚠️ 早期实现以 `if !voip_service.is_enabled() { return []; }` 整体早退，
//! 把「ICE server 源为空」错误地升级成「整个 transports 列表为空」。
//! 后果：只配 `matrix_rtc`（按上游建议不配 coturn）的部署拿不到 livekit transport。
//! 现在改为逐源收集，**任一源为空都不影响另一源**（不变式 I-1 / I-2 / I-3）。

use crate::routes::context::RoomContext;
use crate::routes::ApiError;
use crate::routes::AuthenticatedUser;
use axum::{extract::State, Json};
use serde_json::{json, Value};
use synapse_common::config::RtcTransport;

/// Transport type string for an ICE server transport (MSC4403).
pub(crate) const TYPE_ICE_SERVER: &str = "org.matrix.msc4403.ice-server-transport";

/// 单个发往客户端的 SFU 条目快照。
///
/// `transport_type` 保存**配置原值**（`m.livekit` / `livekit`），不得归一化：
/// 稳定版客户端按 `type == "m.livekit"` 匹配，改写会让它视作「无可用 SFU」。
///
/// 这里只保留**客户端可见**的三个字段。`livekit_api_key` / `livekit_api_secret` /
/// `livekit_api_url` 是本地签发 JWT 用的服务端秘密（上游 `TransportConfigModel`
/// 压根没有这几个键），**绝不下发** —— 见 [`sfu_entry`]。
#[derive(Debug, Clone, Default)]
pub(crate) struct LivekitTransport {
    /// 配置里的 `type` 原值。
    pub transport_type: String,
    /// 配置里的 `url`；为空表示「只给了旧字段」。
    pub url: String,
    /// 已弃用的 `livekit_service_url`（上游仍原样下发，老客户端只读这个）。
    pub livekit_service_url: Option<String>,
}

/// 单个 transport 条目的输入快照。
///
/// 抽成独立类型是为了让「多源拼接」这段纯逻辑可以脱离 `RoomContext`（它需要
/// DB / 全部服务装配）被直接单测 —— 否则只能测到假想的分支，测不到真实实现。
#[derive(Debug, Clone, Default)]
pub(crate) struct TransportInputs {
    /// `matrix_rtc.transports` 里能下发的条目（URL 非空），按配置顺序、保留原 `type`。
    pub livekit: Vec<LivekitTransport>,
    /// STUN URI 列表（`voip.stun_uris`）。
    pub stun_uris: Vec<String>,
    /// TURN 凭证；`None` = voip 未配置或凭证生成失败。
    pub turn: Option<TurnCredentialSnapshot>,
}

/// TURN 凭证的最小快照（避免测试依赖 `synapse_services` 的具体类型）。
#[derive(Debug, Clone)]
pub(crate) struct TurnCredentialSnapshot {
    /// TURN URI 列表。
    pub uris: Vec<String>,
    /// 临时用户名。
    pub username: String,
    /// 临时口令。
    pub password: String,
}

/// **单个 SFU 条目 → 客户端 JSON**（对齐上游「配置条目逐字下发」）。
///
/// 上游 `matrixrtc.py:52` 直接返回 `hs.config.matrix_rtc.transports`，而它的配置类型是
/// `list[dict[str, Any]]` —— 管理员写什么就发什么。本仓用结构体解析配置，因此按
/// 「已知客户端字段逐字、未知键与秘密字段不透传」的规则重建条目：
///
/// - `type`：配置原值（I-4）；
/// - `url`：仅当配置里非空时出现（只配旧字段时不补空串，否则等于伪造一个空地址）；
/// - `livekit_service_url`：非空时出现 —— 老客户端只读这个键，上游也会给（I-5）；
/// - `livekit_api_key` / `livekit_api_secret` / `livekit_api_url`：**永不出现**（I-6）。
///   它们是本地签 JWT 的服务端秘密，上游配置模型里没有这些键，下发等于泄漏。
fn sfu_entry(t: &LivekitTransport) -> Value {
    let mut entry = serde_json::Map::new();
    entry.insert("type".to_owned(), Value::String(t.transport_type.clone()));
    if !t.url.is_empty() {
        entry.insert("url".to_owned(), Value::String(t.url.clone()));
    }
    if let Some(service_url) = t.livekit_service_url.as_deref().filter(|s| !s.is_empty()) {
        entry.insert("livekit_service_url".to_owned(), Value::String(service_url.to_owned()));
    }
    Value::Object(entry)
}

/// **多源拼接**：把两个来源组装成 MSC4143 的 `transports` 数组。
///
/// 这是 §5.2.7.0 的核心不变式所在处，刻意做成纯函数以便逐条断言：
/// - I-1 `livekit` 为空 **不**影响 ICE server 条目；
/// - I-2 `stun_uris` 与 `turn` 都为空 **不**影响 livekit 条目；
/// - I-3 两者都空 ⇒ 空数组（而非错误）；
/// - I-4 SFU 条目的 `type` 是**配置原值**（`m.livekit` 不得被改写成 `livekit`）；
/// - I-5 `livekit_service_url` 原样下发（上游 §1.5 指出的字段裁剪）；
/// - I-6 SFU 条目**不得**携带任何服务端秘密（见 [`sfu_entry`]）。
pub(crate) fn assemble_transports(inputs: &TransportInputs) -> Vec<Value> {
    let mut transports: Vec<Value> = Vec::with_capacity(inputs.livekit.len() + 1);

    // 源 1：livekit（不依赖 voip）
    for t in &inputs.livekit {
        transports.push(sfu_entry(t));
    }

    // 源 2：ICE server（不依赖 matrix_rtc）
    let mut ice_servers: Vec<Value> = Vec::new();
    if !inputs.stun_uris.is_empty() {
        ice_servers.push(json!({ "urls": inputs.stun_uris }));
    }
    if let Some(turn) = &inputs.turn {
        ice_servers.push(json!({
            "urls": turn.uris,
            "username": turn.username,
            "credential": turn.password,
        }));
    }
    if !ice_servers.is_empty() {
        transports.push(json!({ "type": TYPE_ICE_SERVER, "ice_servers": ice_servers }));
    }

    transports
}

/// 收集两个来源的输入快照（`assemble_transports` 之前的一步，需要 `RoomContext`）。
fn collect_inputs(ctx: &RoomContext, user_id: &str) -> TransportInputs {
    let voip = &ctx.rtc_domain_service.infra;

    let livekit: Vec<LivekitTransport> = voip
        .matrix_rtc_transports()
        .iter()
        .filter(|t: &&RtcTransport| !t.effective_url().is_empty())
        .map(|t| LivekitTransport {
            transport_type: t.transport_type.clone(),
            url: t.url.clone(),
            livekit_service_url: t.livekit_service_url.clone(),
        })
        .collect();

    // `generate_turn_credentials` 内部已判空；失败只是「没有 TURN」，不让整体失败。
    let turn = voip.generate_turn_credentials(user_id).ok().map(|c| TurnCredentialSnapshot {
        uris: c.uris,
        username: c.username,
        password: c.password,
    });

    TransportInputs { livekit, stun_uris: voip.get_stun_uris(), turn }
}

/// stable 信封：`{"transports": [...]}`（上游 `synapse/rest/client/matrixrtc.py:52`）。
pub(crate) fn stable_body(transports: &[Value]) -> Value {
    json!({ "transports": transports })
}

/// unstable 信封：`{"rtc_transports": [...]}`，**空时为 `{}`**（上游 `matrixrtc.py:75-78`）。
///
/// 空对象不是笔误：上游写的是 `if self._transports: return 200, {...}` / `return 200, {}`。
/// 这里也**不**为了兼容而同时发 `transports` 键 —— 两个键并存会让后续无法判断调用方
/// 在读哪个（计划 §1.5「风险注意事项」）。
pub(crate) fn unstable_body(transports: &[Value]) -> Value {
    if transports.is_empty() {
        json!({})
    } else {
        json!({ "rtc_transports": transports })
    }
}

/// unstable 端点门禁：`experimental.msc4143_enabled` 为假时 404 `M_UNRECOGNIZED`。
///
/// 上游是「开关为假就**不注册**该 servlet」（`rest/client/matrixrtc.py:164-165`）。
/// 本仓路由表是静态的（契约链按静态表生成，加一维配置会让账本与快照成倍膨胀），
/// 故改为常注册 + handler 内返回 404 `M_UNRECOGNIZED` —— 客户端可观测结果与
/// 「路由不存在」等价，且 `/versions` 的 `unstable_features` 早已反映该开关。
pub(crate) fn unstable_enabled(enabled: bool) -> Result<(), ApiError> {
    if enabled {
        Ok(())
    } else {
        Err(ApiError::unrecognized(
            "The unstable MSC4143 rtc/transports endpoint is not enabled on this homeserver".to_owned(),
        ))
    }
}

/// MSC4143 — `org.matrix.msc4143/rtc/transports`（MSC4403）入口。
///
/// 返回的 `transports` 是**多源拼接**的结果，不是「某个服务是否启用」的开关。
/// stable 路径**不受** `msc4143_enabled` 影响：它是 v1 曲面的一部分，不是实验。
pub async fn get_rtc_transports(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let transports = assemble_transports(&collect_inputs(&ctx, &auth_user.user_id));
    Ok(Json(stable_body(&transports)))
}

/// MSC4143 unstable 端点（`org.matrix.msc4143/rtc/transports`）。
///
/// 与 stable 的唯一差别是**信封键**（`rtc_transports`）与**门禁**；载荷共用同一份装配。
pub async fn get_rtc_transports_unstable(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    unstable_enabled(ctx.config.experimental.msc4143_enabled)?;
    let transports = assemble_transports(&collect_inputs(&ctx, &auth_user.user_id));
    Ok(Json(unstable_body(&transports)))
}

#[cfg(test)]
mod tests {
    //! 不变式 I-1 至 I-6（计划 §5.2.7.0 与 §1.5）的**真实实现**验证。
    //!
    //! 测试直接调用 [`assemble_transports`] / [`stable_body`] / [`unstable_body`]
    //! —— 即 handler 实际使用的那段逻辑，而不是在测试里重写一遍拼接过程
    //! （后者会让测试与实现脱节，改坏 handler 后测试仍然绿）。

    use super::*;

    fn turn(uri: &str) -> TurnCredentialSnapshot {
        TurnCredentialSnapshot { uris: vec![uri.to_string()], username: "u".into(), password: "p".into() }
    }

    fn lk(t: &str, url: &str) -> LivekitTransport {
        LivekitTransport { transport_type: t.to_string(), url: url.to_string(), ..Default::default() }
    }

    /// I-1: matrix_rtc 为空时，voip 的 ICE server 必须照常产出。
    #[test]
    fn i1_empty_livekit_keeps_ice_server() {
        let inputs = TransportInputs {
            livekit: vec![],
            stun_uris: vec!["stun:example.com:3478".to_string()],
            turn: Some(turn("turn:example.com:3478?transport=udp")),
        };
        let out = assemble_transports(&inputs);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["type"], TYPE_ICE_SERVER);
        assert_eq!(out[0]["ice_servers"].as_array().map(Vec::len), Some(2), "STUN + TURN 两条");
    }

    /// I-2: voip 为空时，matrix_rtc 的 livekit transport 必须照常产出。
    ///
    /// 这是**唯一能证明解耦成功**的用例：改动前 handler 在 voip 未启用时整体早退，
    /// 真实行为会拿到空数组。变异自证：把 `assemble_transports` 里 livekit 的
    /// push 注释掉，本用例必须变红。
    #[test]
    fn i2_empty_voip_keeps_livekit_transport() {
        let inputs = TransportInputs {
            livekit: vec![lk(RtcTransport::TYPE_M_LIVEKIT, "wss://lk.example.com")],
            stun_uris: vec![],
            turn: None,
        };
        let out = assemble_transports(&inputs);
        assert_eq!(out.len(), 1, "voip 为空不得吞掉 livekit transport");
        assert_eq!(out[0]["type"], RtcTransport::TYPE_M_LIVEKIT);
        assert_eq!(out[0]["url"], "wss://lk.example.com");
    }

    /// I-4: 条目 `type` 必须是**配置原值**，两个合法值都不得被归一化。
    ///
    /// 变异自证：把 `assemble_transports` 改回硬编码 `"livekit"`，本用例必须变红
    /// （稳定版客户端按 `type == "m.livekit"` 匹配，改写即静默无可用 SFU）。
    #[test]
    fn i4_transport_type_is_verbatim() {
        let inputs = TransportInputs {
            livekit: vec![
                lk(RtcTransport::TYPE_M_LIVEKIT, "wss://a.example.com"),
                lk(RtcTransport::TYPE_LIVEKIT, "wss://b.example.com"),
            ],
            ..Default::default()
        };
        let out = assemble_transports(&inputs);
        assert_eq!(out[0]["type"], RtcTransport::TYPE_M_LIVEKIT, "稳定值不得被改写");
        assert_eq!(out[1]["type"], RtcTransport::TYPE_LIVEKIT, "弃用值也不得被改写");
    }

    /// I-3: 两源都空 ⇒ 空数组（而非错误）。
    #[test]
    fn i3_both_empty_yields_empty_array() {
        let out = assemble_transports(&TransportInputs::default());
        assert!(out.is_empty(), "两源都空应返回 [], 实际 {out:?}");
    }

    /// 两源都有 ⇒ 两者都在，顺序为 livekit 在前、ICE 在後。
    #[test]
    fn both_present_concatenates_livekit_then_ice() {
        let inputs = TransportInputs {
            livekit: vec![lk(RtcTransport::TYPE_M_LIVEKIT, "wss://lk.example.com")],
            stun_uris: vec!["stun:example.com:3478".to_string()],
            turn: Some(turn("turn:example.com:3478")),
        };
        let out = assemble_transports(&inputs);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["type"], RtcTransport::TYPE_M_LIVEKIT);
        assert_eq!(out[1]["type"], TYPE_ICE_SERVER);
    }

    /// 多个 livekit transport 应各出一条（不是合并成一个）。
    #[test]
    fn multiple_livekit_transports_emit_one_entry_each() {
        let inputs = TransportInputs {
            livekit: vec![
                lk(RtcTransport::TYPE_M_LIVEKIT, "wss://a.example.com"),
                lk(RtcTransport::TYPE_M_LIVEKIT, "wss://b.example.com"),
            ],
            ..Default::default()
        };
        let out = assemble_transports(&inputs);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["url"], "wss://a.example.com");
        assert_eq!(out[1]["url"], "wss://b.example.com");
    }

    /// 只有 STUN、没有 TURN ⇒ 仍然产出 ICE server 条目（一个 ice_server）。
    #[test]
    fn stun_only_still_emits_ice_server() {
        let inputs = TransportInputs { livekit: vec![], stun_uris: vec!["stun:x:3478".into()], turn: None };
        let out = assemble_transports(&inputs);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["ice_servers"].as_array().map(Vec::len), Some(1));
    }

    /// 只有 TURN、没有 STUN ⇒ 仍然产出 ICE server 条目。
    #[test]
    fn turn_only_still_emits_ice_server() {
        let inputs =
            TransportInputs { livekit: vec![], stun_uris: vec![], turn: Some(turn("turn:x:3478?transport=tcp")) };
        let out = assemble_transports(&inputs);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["ice_servers"].as_array().map(Vec::len), Some(1));
    }

    /// I-5: `livekit_service_url` 必须原样下发 —— 老客户端只读这个键。
    ///
    /// 变异自证：删掉 [`sfu_entry`] 里插入 `livekit_service_url` 的分支，本用例变红。
    #[test]
    fn i5_livekit_service_url_is_forwarded() {
        let transport = LivekitTransport {
            transport_type: RtcTransport::TYPE_LIVEKIT.to_string(),
            url: "wss://lk.example.com".to_string(),
            livekit_service_url: Some("https://lk.example.com/livekit/jwt".to_string()),
        };
        let out = assemble_transports(&TransportInputs { livekit: vec![transport], ..Default::default() });
        assert_eq!(out[0]["livekit_service_url"], "https://lk.example.com/livekit/jwt");
    }

    /// 只配了旧字段（`url` 为空）⇒ 条目只含 `livekit_service_url`，**不补空 `url`**。
    #[test]
    fn deprecated_only_transport_omits_url_key() {
        let transport = LivekitTransport {
            transport_type: RtcTransport::TYPE_LIVEKIT.to_string(),
            url: String::new(),
            livekit_service_url: Some("https://lk.example.com/livekit/jwt".to_string()),
        };
        let out = assemble_transports(&TransportInputs { livekit: vec![transport], ..Default::default() });
        assert!(out[0].get("url").is_none(), "不得下发空 url: {}", out[0]);
        assert_eq!(out[0]["livekit_service_url"], "https://lk.example.com/livekit/jwt");
    }

    /// I-6: 条目只允许出现客户端可见键，服务端秘密永不下发。
    ///
    /// 断言「键集合」而非逐键：将来有人往条目里透传 `livekit_api_key`
    /// （或任何新字段）都会在这里变红。
    #[test]
    fn i6_sfu_entry_carries_only_client_visible_keys() {
        let transport = LivekitTransport {
            transport_type: RtcTransport::TYPE_M_LIVEKIT.to_string(),
            url: "wss://lk.example.com".to_string(),
            livekit_service_url: Some("https://lk.example.com/livekit/jwt".to_string()),
        };
        let entry = sfu_entry(&transport);
        let mut keys: Vec<&str> = entry.as_object().expect("条目必须是对象").keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["livekit_service_url", "type", "url"], "条目键集合超出客户端可见字段");
    }

    /// stable 信封用 `transports` 键（上游 `matrixrtc.py:52`）。
    #[test]
    fn stable_body_uses_transports_key() {
        let body = stable_body(&[json!({ "type": "m.livekit" })]);
        assert_eq!(body["transports"].as_array().map(Vec::len), Some(1));
        assert!(body.get("rtc_transports").is_none(), "stable 不得用 unstable 的键");
    }

    /// unstable 信封用 `rtc_transports` 键（上游 `matrixrtc.py:75-78`）。
    #[test]
    fn unstable_body_uses_rtc_transports_key() {
        let body = unstable_body(&[json!({ "type": "m.livekit" })]);
        assert_eq!(body["rtc_transports"].as_array().map(Vec::len), Some(1));
        assert!(body.get("transports").is_none(), "unstable 不得同时发 stable 的键");
    }

    /// unstable 两源都空 ⇒ `{}`（不是 `{"rtc_transports": []}`）。
    #[test]
    fn unstable_body_empty_is_empty_object() {
        assert_eq!(unstable_body(&[]), json!({}));
    }

    /// unstable 门禁：开关为假 ⇒ 404 `M_UNRECOGNIZED`（等价上游「不注册路由」）。
    #[test]
    fn unstable_gate_disabled_is_404_unrecognized() {
        let err = unstable_enabled(false).expect_err("开关为假必须拒绝");
        assert!(err.is_not_found(), "应为 404");
        assert_eq!(err.code_str(), "M_UNRECOGNIZED");
        assert!(unstable_enabled(true).is_ok(), "开关为真必须放行");
    }
}
