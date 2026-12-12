use serde::Deserialize;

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
    /// 目前只支持 `type: livekit`。v1 只做**宣告**（下发 `rtc/transports`），
    /// 不签发 token —— token 签发（`MSC4195 get_token`）见计划 §5.2.7.2~5.2.7.4。
    #[serde(default)]
    pub transports: Vec<RtcTransport>,
}

/// A single advertised RTC transport.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct RtcTransport {
    /// Transport type. The only accepted value is [`RtcTransport::TYPE_LIVEKIT`].
    ///
    /// ⚠️ 上游合法值是 `livekit`（**不是** `m.livekit`）。写成 `m.livekit` 会被客户端
    /// 静默忽略（服务端也不报错），因此这里在 `validate() `时显式拒绝。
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
    /// The only accepted `type` value.
    pub const TYPE_LIVEKIT: &'static str = "livekit";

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

    /// 启动期校验（fail-closed）。返回 `Err` 时进程应拒绝启动。
    ///
    /// 规则（计划 §5.2.3）：
    /// - `type` 必须是 `livekit`；
    /// - 每个 transport 必须有可用 URL；
    /// - `livekit_api_key` / `livekit_api_secret` 必须成对出现；
    /// - 两个**能签发 token** 的 transport 不能共用同一个 `url`（否则 token 归属有歧义）。
    pub fn validate(&self) -> Result<(), String> {
        use std::collections::HashMap;

        let mut issuing_urls: HashMap<&str, usize> = HashMap::new();

        for (idx, t) in self.transports.iter().enumerate() {
            if t.transport_type != RtcTransport::TYPE_LIVEKIT {
                return Err(format!(
                    "matrix_rtc.transports[{idx}].type must be \"livekit\" (got {:?}); \
                     \"m.livekit\" is a common mistake and is silently ignored by clients",
                    t.transport_type
                ));
            }

            let url = t.effective_url();
            if url.is_empty() {
                return Err(format!(
                    "matrix_rtc.transports[{idx}] must set `url` (the SFU WebSocket URL, e.g. wss://livekit.example.com)"
                ));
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

    /// 上游合法值是 `livekit`；`m.livekit` 会被客户端静默忽略，必须在校验期拒绝。
    #[test]
    fn rejects_m_livekit_typo() {
        let c =
            MatrixRtcConfig { transports: vec![transport("m.livekit", "wss://lk.example.com")], ..Default::default() };
        let err = c.validate().expect_err("m.livekit must be rejected");
        assert!(err.contains("livekit"), "error should name the accepted value: {err}");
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
