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
#[derive(Debug, Clone, Default)]
pub(crate) struct LivekitTransport {
    /// 配置里的 `type` 原值。
    pub transport_type: String,
    /// 下发给客户端的 URL（`url`，或旧字段回退）。
    pub url: String,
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

/// **多源拼接**：把两个来源组装成 MSC4143 的 `transports` 数组。
///
/// 这是 §5.2.7.0 的核心不变式所在处，刻意做成纯函数以便逐条断言：
/// - I-1 `livekit` 为空 **不**影响 ICE server 条目；
/// - I-2 `stun_uris` 与 `turn` 都为空 **不**影响 livekit 条目；
/// - I-3 两者都空 ⇒ 空数组（而非错误）；
/// - I-4 SFU 条目的 `type` 是**配置原值**（`m.livekit` 不得被改写成 `livekit`）。
pub(crate) fn assemble_transports(inputs: &TransportInputs) -> Vec<Value> {
    let mut transports: Vec<Value> = Vec::with_capacity(inputs.livekit.len() + 1);

    // 源 1：livekit（不依赖 voip）
    for t in &inputs.livekit {
        transports.push(json!({ "type": t.transport_type, "url": t.url }));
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

/// MSC4143 — `org.matrix.msc4143/rtc/transports`（MSC4403）入口。
///
/// 返回的 `transports` 是**多源拼接**的结果，不是「某个服务是否启用」的开关。
pub async fn get_rtc_transports(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let voip = &ctx.rtc_domain_service.infra;

    let livekit: Vec<LivekitTransport> = voip
        .matrix_rtc_transports()
        .iter()
        .filter(|t: &&RtcTransport| !t.effective_url().is_empty())
        .map(|t| LivekitTransport { transport_type: t.transport_type.clone(), url: t.effective_url().to_string() })
        .collect();

    // `generate_turn_credentials` 内部已判空；失败只是「没有 TURN」，不让整体失败。
    let turn = voip.generate_turn_credentials(&auth_user.user_id).ok().map(|c| TurnCredentialSnapshot {
        uris: c.uris,
        username: c.username,
        password: c.password,
    });

    let inputs = TransportInputs { livekit, stun_uris: voip.get_stun_uris(), turn };

    Ok(Json(json!({ "transports": assemble_transports(&inputs) })))
}

#[cfg(test)]
mod tests {
    //! 不变式 I-1 / I-2 / I-3（计划 §5.2.7.0）的**真实实现**验证。
    //!
    //! 测试直接调用 [`assemble_transports`] —— 即 handler 实际使用的那段逻辑，
    //! 而不是在测试里重写一遍拼接过程（后者会让测试与实现脱节，
    //! 改坏 handler 后测试仍然绿）。

    use super::*;

    fn turn(uri: &str) -> TurnCredentialSnapshot {
        TurnCredentialSnapshot { uris: vec![uri.to_string()], username: "u".into(), password: "p".into() }
    }

    fn lk(t: &str, url: &str) -> LivekitTransport {
        LivekitTransport { transport_type: t.to_string(), url: url.to_string() }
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
}
