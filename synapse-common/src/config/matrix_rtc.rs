use serde::Deserialize;

use crate::config::loader::resolve_env_in_string;

// ============================================================================
// SECTION: MatrixRTC / LiveKit SFU transports
// ============================================================================

/// `matrix_rtc` section — RTC transports advertised to clients.
///
/// 上游 Synapse 自 1.161 起用 `matrix_rtc.transports` 承载 SFU 传输方式
/// （`type: livekit` + `url`），与 `voip`（coturn 的 ICE server）是**两个独立来源**。
///
/// ⚠️ 本段与 `voip` **互不依赖**：任一为空都不得让
/// `/_matrix/client/v1/rtc/transports` 整体返回空列表。
/// 详见 `docs/synapse-rust/UPSTREAM_ALIGNMENT_v1.167_PLAN.md` §5.2.0 与 §5.2.7.0。
///
/// ⚠️ 顶层键名是 `matrix_rtc`，配置键是 `transports`（**不是** `rtc_foci` ——
/// 后者是 `.well-known/matrix/client` 侧的键名）。
#[derive(Debug, Clone, Deserialize, Default)]
pub struct MatrixRtcConfig {
    /// 是否在 `/_matrix/client/versions` 中宣告 `org.matrix.msc4195.stable`。
    ///
    /// 默认 `false`，对齐上游 `matrix_rtc.advertise_msc4195_stable`。
    /// 只有本部署确实能签发 LiveKit token 时才应置 `true`（宣告了却拿不到 token 会误导客户端）。
    #[serde(default)]
    pub advertise_msc4195_stable: bool,

    /// Advertised RTC transports.
    ///
    /// 合法 `type`：`m.livekit`（稳定，必须配 `url`）与 `livekit`（已弃用，允许回退
    /// `livekit_service_url`）。条目**原样下发**给客户端（见 `rtc/transports`）。
    #[serde(default)]
    pub transports: Vec<RtcTransport>,
}

/// A single advertised RTC transport.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct RtcTransport {
    /// Transport type。合法值见 [`RtcTransport::TYPE_M_LIVEKIT`]（稳定）与
    /// [`RtcTransport::TYPE_LIVEKIT`]（已弃用）。
    ///
    /// ⚠️ 上游 `synapse/config/matrixrtc.py` 的 `type` 是 `StrictStr`（**不枚举**），
    /// 条目原样下发给客户端；`m.livekit` 自上游 1.165 起是稳定值，
    /// `livekit` 的弃用原文见上游 v1.165.0 的 upgrade 说明。
    /// 因此本字段**保留配置原值**，不再重写成统一常量 —— 改写会让稳定版客户端匹配不到 transport。
    #[serde(default, rename = "type")]
    pub transport_type: String,

    /// SFU 的 WebSocket URL，例如 `wss://livekit.example.com`。
    ///
    /// 上游自 1.161 起以此字段替代 `livekit_service_url`。两者同时给出是允许的，
    /// 旧客户端仍读 `livekit_service_url`。
    #[serde(default)]
    pub url: String,

    /// 已弃用但旧客户端仍读的字段（上游 1.161 起弃用）。
    #[serde(default)]
    pub livekit_service_url: Option<String>,

    /// LiveKit API key。与本字段成对的 `livekit_api_secret` 必须同时出现。
    ///
    /// 未配置 key 时该 transport **只宣告、不签发 token**。
    #[serde(default)]
    pub livekit_api_key: Option<String>,

    /// LiveKit API secret（与 `livekit_api_key` 成对）。
    #[serde(default)]
    pub livekit_api_secret: Option<String>,

    /// LiveKit 的 HTTP API 基址（可选）。留空时由 `url` 的 `ws(s)` 推导为 `http(s)`。
    #[serde(default)]
    pub livekit_api_url: Option<String>,
}

impl RtcTransport {
    /// 已弃用的 `type` 值（上游 1.165 起弃用，仍被旧客户端读取）。
    pub const TYPE_LIVEKIT: &'static str = "livekit";

    /// 稳定的 `type` 值（上游 1.165 起推荐）。**必须**配 `url`，不接受 `livekit_service_url` 回退。
    pub const TYPE_M_LIVEKIT: &'static str = "m.livekit";

    /// `type` 是否是上游认可的值（稳定或已弃用）。
    pub fn has_accepted_type(&self) -> bool {
        self.transport_type == Self::TYPE_M_LIVEKIT || self.transport_type == Self::TYPE_LIVEKIT
    }

    /// 该 transport 是否能签发 LiveKit token（即 key/secret 是否齐全）。
    pub fn can_issue_tokens(&self) -> bool {
        self.livekit_api_key.as_deref().is_some_and(|k| !k.is_empty())
            && self.livekit_api_secret.as_deref().is_some_and(|s| !s.is_empty())
    }

    /// 下发给客户端的 URL：优先 `url`，回退到已弃用的 `livekit_service_url`。
    pub fn effective_url(&self) -> &str {
        if !self.url.is_empty() {
            &self.url
        } else {
            self.livekit_service_url.as_deref().unwrap_or("")
        }
    }
}

impl MatrixRtcConfig {
    /// Whether there is anything worth advertising.
    pub fn is_enabled(&self) -> bool {
        !self.transports.is_empty()
    }

    /// 把本段所有字符串字段里的 `${ENV}` 解析掉（**无条件**，不跟随 `is_enabled`）。
    ///
    /// 与 `voip` 的写法有意不同：voip 只在 `is_enabled` 时插值，于是「只填了
    /// `turn_shared_secret` 却忘了 `turn_uris`」这类半配置不会被解析，错误会在运行期才暴露。
    /// 本段字段全是可选字符串，无条件解析的成本可忽略，且能让 §5.2.7.0 的解耦路径
    /// （只配 livekit、不配 voip）正常工作。
    pub(crate) fn resolve_env(&mut self) -> Result<(), String> {
        for t in &mut self.transports {
            t.url = resolve_env_in_string(&t.url)?;
            if let Some(v) = t.livekit_service_url.take() {
                t.livekit_service_url = Some(resolve_env_in_string(&v)?);
            }
            if let Some(v) = t.livekit_api_key.take() {
                t.livekit_api_key = Some(resolve_env_in_string(&v)?);
            }
            if let Some(v) = t.livekit_api_secret.take() {
                t.livekit_api_secret = Some(resolve_env_in_string(&v)?);
            }
            if let Some(v) = t.livekit_api_url.take() {
                t.livekit_api_url = Some(resolve_env_in_string(&v)?);
            }
        }
        Ok(())
    }

    /// 启动期校验（fail-closed）。返回 `Err` 时进程应拒绝启动。
    ///
    /// 规则（计划 §5.2.3）：
    /// - `type` 必须是 `m.livekit`（稳定）或 `livekit`（已弃用）；
    /// - `m.livekit` 必须配 `url`；`livekit` 允许回退到已弃用的 `livekit_service_url`（对齐上游）；
    /// - `livekit_api_key` / `livekit_api_secret` 必须成对出现；
    /// - 两个**能签发 token** 的 transport 不能共用同一个 `url`（否则 token 归属有歧义）。
    pub fn validate(&self) -> Result<(), String> {
        use std::collections::HashMap;

        let mut issuing_urls: HashMap<&str, usize> = HashMap::new();

        for (idx, t) in self.transports.iter().enumerate() {
            if !t.has_accepted_type() {
                return Err(format!(
                    "matrix_rtc.transports[{idx}].type must be \"{}\" (stable) or \"{}\" (deprecated); got {:?}",
                    RtcTransport::TYPE_M_LIVEKIT,
                    RtcTransport::TYPE_LIVEKIT,
                    t.transport_type
                ));
            }

            // 上游只对 `m.livekit` 强制 `url`；`livekit` 仍可回退到 `livekit_service_url`。
            let stable = t.transport_type == RtcTransport::TYPE_M_LIVEKIT;
            let url = if stable { t.url.as_str() } else { t.effective_url() };
            if url.is_empty() {
                return Err(if stable {
                    format!(
                        "matrix_rtc.transports[{idx}]: `type: {}` requires `url` (the SFU WebSocket URL, \
                         e.g. wss://livekit.example.com); `livekit_service_url` is not accepted for this type",
                        RtcTransport::TYPE_M_LIVEKIT
                    )
                } else {
                    format!(
                        "matrix_rtc.transports[{idx}] must set `url` (the SFU WebSocket URL, e.g. wss://livekit.example.com)"
                    )
                });
            }

            let has_key = t.livekit_api_key.as_deref().is_some_and(|k| !k.is_empty());
            let has_secret = t.livekit_api_secret.as_deref().is_some_and(|s| !s.is_empty());
            if has_key != has_secret {
                return Err(format!(
                    "matrix_rtc.transports[{idx}]: livekit_api_key and livekit_api_secret must be set together"
                ));
            }

            if t.can_issue_tokens() {
                let count = issuing_urls.entry(url).or_insert(0);
                *count += 1;
                if *count > 1 {
                    return Err(format!(
                        "matrix_rtc: two token-issuing transports share the same url ({url}); \
                         tokens would be ambiguous about which SFU they target"
                    ));
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transport(t: &str, url: &str) -> RtcTransport {
        RtcTransport { transport_type: t.to_string(), url: url.to_string(), ..Default::default() }
    }

    #[test]
    fn default_is_disabled_and_valid() {
        let c = MatrixRtcConfig::default();
        assert!(!c.is_enabled());
        assert!(!c.advertise_msc4195_stable);
        assert!(c.validate().is_ok(), "空配置必须合法（这是「不配也能起」的前提）");
    }

    #[test]
    fn accepts_canonical_livekit_transport() {
        let c =
            MatrixRtcConfig { transports: vec![transport("livekit", "wss://lk.example.com")], ..Default::default() };
        assert!(c.is_enabled());
        assert!(c.validate().is_ok());
    }

    /// `m.livekit` 是上游 1.165 起的**稳定**值，必须接受（否则把旧配置搬过来就起不来，
    /// 且稳定版客户端会静默忽略 `livekit` 条目）。
    #[test]
    fn accepts_stable_m_livekit() {
        let c =
            MatrixRtcConfig { transports: vec![transport("m.livekit", "wss://lk.example.com")], ..Default::default() };
        assert!(c.validate().is_ok(), "`m.livekit` 必须被接受");
        assert!(c.transports[0].has_accepted_type());
    }

    /// 上游对 `m.livekit` 只认 `url`：只给 `livekit_service_url` 必须判红。
    #[test]
    fn rejects_m_livekit_without_url() {
        let mut t = transport("m.livekit", "");
        t.livekit_service_url = Some("https://lk.example.com/livekit/jwt".to_string());
        let c = MatrixRtcConfig { transports: vec![t], ..Default::default() };
        let err = c.validate().expect_err("`m.livekit` 缺 `url` 必须拒绝");
        assert!(err.contains("requires `url`"), "错误信息应指明缺 url: {err}");
    }

    /// 上游 `type` 虽不枚举，但本仓只对两个已知值负责：其它值仍然 fail-closed。
    #[test]
    fn rejects_unknown_transport_type() {
        let c =
            MatrixRtcConfig { transports: vec![transport("livekitx", "wss://lk.example.com")], ..Default::default() };
        let err = c.validate().expect_err("未知 type 必须拒绝");
        assert!(err.contains("m.livekit"), "错误信息应列出合法值: {err}");
    }

    #[test]
    fn rejects_missing_url() {
        let c = MatrixRtcConfig { transports: vec![transport("livekit", "")], ..Default::default() };
        assert!(c.validate().is_err());
    }

    #[test]
    fn accepts_deprecated_livekit_service_url_as_fallback() {
        let mut t = transport("livekit", "");
        t.livekit_service_url = Some("https://lk.example.com/livekit/jwt".to_string());
        let c = MatrixRtcConfig { transports: vec![t], ..Default::default() };
        assert!(c.validate().is_ok(), "旧字段应作为回退，不算缺 url");
    }

    #[test]
    fn rejects_half_configured_credentials() {
        let mut t = transport("livekit", "wss://lk.example.com");
        t.livekit_api_key = Some("k".to_string());
        let c = MatrixRtcConfig { transports: vec![t], ..Default::default() };
        assert!(c.validate().is_err(), "只有 key 没有 secret 必须拒绝");
    }

    #[test]
    fn rejects_duplicate_issuing_url() {
        let mut a = transport("livekit", "wss://lk.example.com");
        a.livekit_api_key = Some("k".to_string());
        a.livekit_api_secret = Some("s".to_string());
        let b = a.clone();
        let c = MatrixRtcConfig { transports: vec![a, b], ..Default::default() };
        assert!(c.validate().is_err(), "两个签发 token 的 transport 共用 url 必须拒绝");
    }

    #[test]
    fn allows_duplicate_url_when_not_issuing() {
        // 只宣告、不签发的两个条目共用 url 是允许的（无 token 归属歧义）。
        let c = MatrixRtcConfig {
            transports: vec![
                transport("livekit", "wss://lk.example.com"),
                transport("livekit", "wss://lk.example.com"),
            ],
            ..Default::default()
        };
        assert!(c.validate().is_ok());
    }

    #[test]
    fn can_issue_tokens_requires_both() {
        let mut t = transport("livekit", "wss://lk.example.com");
        assert!(!t.can_issue_tokens());
        t.livekit_api_key = Some("k".to_string());
        assert!(!t.can_issue_tokens());
        t.livekit_api_secret = Some("s".to_string());
        assert!(t.can_issue_tokens());
    }
}
