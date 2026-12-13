use super::metrics::RtcMetrics;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use synapse_common::config::{MatrixRtcConfig, RtcTransport, VoipConfig};

use super::livekit_sfu::LivekitSfuClient;
use super::livekit_tracking::LivekitParticipationTracker;
use synapse_common::error::ApiError;

type HmacSha1 = Hmac<Sha1>;

/// The `TurnCredentials` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnCredentials {
    /// The `username` field.
    pub username: String,
    /// The `password` field.
    pub password: String,
    /// The `uris` field.
    pub uris: Vec<String>,
    /// The `ttl` field.
    pub ttl: i64,
}

/// The `RtcInfraSettings` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RtcInfraSettings {
    /// The `turn_uris` field.
    pub turn_uris: Vec<String>,
    /// The `turn_username` field.
    pub turn_username: Option<String>,
    /// The `turn_password` field.
    pub turn_password: Option<String>,
    /// The `stun_uris` field.
    pub stun_uris: Vec<String>,
}

/// Type alias `VoipSettings`.
pub type VoipSettings = RtcInfraSettings;

/// The `RtcInfraService` struct.
///
/// 持有**两个互相独立**的配置来源：
/// - `config`（`voip`）：coturn 的 ICE server（STUN/TURN），服务于传统 1:1 VoIP 与
///   打洞失败时的中继；
/// - `matrix_rtc`：LiveKit SFU 的 transport 宣告，服务于 Element Call 群聊。
///
/// 二者**互不依赖** —— 任一为空都不应让 `/_matrix/client/v1/rtc/transports`
/// 整体返回空列表。见 `docs/synapse-rust/UPSTREAM_ALIGNMENT_v1.167_PLAN.md` §5.2.7.0。
pub struct RtcInfraService {
    config: Arc<VoipConfig>,
    matrix_rtc: Arc<MatrixRtcConfig>,
    /// MSC4195 的 SFU 控制面（CreateRoom + 建房缓存）。进程内共享一份缓存。
    sfu: Arc<LivekitSfuClient>,
    /// MSC4195 的参与登记表：签发过 token 的连接，成员离开时据此摘除。
    participations: LivekitParticipationTracker,
}

impl RtcInfraService {
    /// See [`new`].
    ///
    /// 保持原有签名（只有 `voip`），`matrix_rtc` 取默认值（无 livekit transport）。
    /// 需要宣告 SFU 的装配点应改用 [`new_with_matrix_rtc`]。
    pub fn new(config: Arc<VoipConfig>) -> Self {
        Self {
            config,
            matrix_rtc: Arc::new(MatrixRtcConfig::default()),
            sfu: Arc::new(LivekitSfuClient::with_default_http()),
            participations: LivekitParticipationTracker::new(None),
        }
    }

    /// 两个来源都显式给出。生产装配走这里。
    pub fn new_with_matrix_rtc(config: Arc<VoipConfig>, matrix_rtc: Arc<MatrixRtcConfig>) -> Self {
        Self {
            config,
            matrix_rtc,
            sfu: Arc::new(LivekitSfuClient::with_default_http()),
            participations: LivekitParticipationTracker::new(None),
        }
    }

    /// 把参与登记表挂到共享缓存上（多 worker 部署必需：签发与离开可能落在不同进程）。
    ///
    /// 不挂也能工作，但只在本进程内可见 —— 单进程部署与单测正是这个形态。
    #[must_use]
    pub fn with_cache(mut self, cache: Arc<synapse_cache::CacheManager>) -> Self {
        self.participations = LivekitParticipationTracker::new(Some(cache));
        self
    }

    /// 参与登记表（`get_token` 签发后登记、成员离开时取走）。
    pub fn participations(&self) -> &LivekitParticipationTracker {
        &self.participations
    }

    /// 按 SFU 的 HTTP API 基址找回能签发/管理它的 transport。
    ///
    /// 清理路径只有 `api_base`（登记时**不落盘任何凭据**），密钥必须在这里重新解析。
    /// 配置被改动导致找不到时返回 `None`：那条连接已无从管理，只能放过。
    pub fn transport_for_api_base(&self, api_base: &str) -> Option<&RtcTransport> {
        self.matrix_rtc
            .transports
            .iter()
            .find(|t| t.can_issue_tokens() && super::livekit_sfu::resolve_api_base(t) == api_base)
    }

    /// SFU 控制面（MSC4195 `get_token` 用）。
    pub fn sfu(&self) -> &Arc<LivekitSfuClient> {
        &self.sfu
    }

    /// 找到某个 SFU url 对应的 transport 配置。
    ///
    /// 只返回**能签发 token**（key/secret 齐全）的条目：未配 key 的 focus 只做宣告，
    /// 不签发 —— 这与 `MatrixRtcConfig::validate` 的口径一致。
    pub fn issuing_transport_for_url(&self, url: &str) -> Option<&RtcTransport> {
        self.matrix_rtc.transports.iter().find(|t| t.effective_url() == url && t.can_issue_tokens())
    }

    /// 是否应宣告 `org.matrix.msc4195.stable`（供 capability 探针复用同一口径）。
    pub fn msc4195_stable_declared(&self) -> bool {
        self.matrix_rtc.advertise_msc4195_stable
    }

    /// See [`is_enabled`].
    ///
    /// ⚠️ 这是 **`voip`（ICE server）单独的**启用判定，**不是**「rtc/transports 是否有内容」。
    /// `rtc/transports` 的 handler **不得**以此作为整体早退条件（那会让只配 `matrix_rtc`
    /// 的部署拿到空列表）。
    pub fn is_enabled(&self) -> bool {
        self.config.is_enabled()
    }

    /// 是否有可宣告的 LiveKit transport（来自 `matrix_rtc`，与 `voip` 无关）。
    pub fn has_livekit_transports(&self) -> bool {
        self.matrix_rtc.is_enabled()
    }

    /// `matrix_rtc.transports` 的只读访问。
    pub fn matrix_rtc_transports(&self) -> &[RtcTransport] {
        &self.matrix_rtc.transports
    }

    /// 该部署是否应宣告 `org.matrix.msc4195.stable`。
    pub fn advertise_msc4195_stable(&self) -> bool {
        self.matrix_rtc.advertise_msc4195_stable
    }

    /// See [`get_settings`].
    pub fn get_settings(&self) -> RtcInfraSettings {
        RtcInfraSettings {
            turn_uris: self.config.turn_uris.clone(),
            turn_username: self.config.turn_username.clone(),
            turn_password: self.config.turn_password.clone(),
            stun_uris: self.config.stun_uris.clone(),
        }
    }

    /// See [`generate_turn_credentials`].
    pub fn generate_turn_credentials(&self, user_id: &str) -> Result<TurnCredentials, ApiError> {
        if !self.is_enabled() {
            return Err(ApiError::bad_request("VoIP/TURN is not configured"));
        }

        if self.config.turn_uris.is_empty() {
            return Err(ApiError::bad_request("No TURN URIs configured"));
        }

        let lifetime = self.config.lifetime_seconds();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| ApiError::internal_with_cause("Time error", e))?
            .as_secs() as i64;

        let expiry = now + lifetime;

        let (username, password) = if let Some(ref secret) = self.config.turn_shared_secret {
            let username = format!("{expiry}:{user_id}");
            let password = Self::generate_turn_password(&username, secret)?;
            (username, password)
        } else if let (Some(ref username), Some(ref password)) =
            (&self.config.turn_username, &self.config.turn_password)
        {
            (username.clone(), password.clone())
        } else {
            return Err(ApiError::internal(
                "TURN credentials not configured. Set turn_shared_secret or turn_username/turn_password",
            ));
        };

        RtcMetrics::increment_turn_credentials_issued();

        Ok(TurnCredentials { username, password, uris: self.config.turn_uris.clone(), ttl: lifetime })
    }

    fn generate_turn_password(username: &str, secret: &str) -> Result<String, ApiError> {
        let mut mac =
            HmacSha1::new_from_slice(secret.as_bytes()).map_err(|e| ApiError::internal_with_cause("HMAC error", e))?;
        mac.update(username.as_bytes());
        let result = mac.finalize();
        Ok(BASE64.encode(result.into_bytes()))
    }

    /// See [`can_guest_use_turn`].
    pub fn can_guest_use_turn(&self) -> bool {
        self.config.turn_allow_guests
    }

    /// See [`get_turn_uris`].
    pub fn get_turn_uris(&self) -> Vec<String> {
        self.config.turn_uris.clone()
    }

    /// See [`get_stun_uris`].
    pub fn get_stun_uris(&self) -> Vec<String> {
        self.config.stun_uris.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_config() -> VoipConfig {
        VoipConfig {
            turn_uris: vec![
                "turn:turn.example.com:3478?transport=udp".to_string(),
                "turn:turn.example.com:3478?transport=tcp".to_string(),
            ],
            turn_shared_secret: Some("test_secret_key".to_string()),
            turn_shared_secret_path: None,
            turn_username: None,
            turn_password: None,
            turn_user_lifetime: "1h".to_string(),
            turn_allow_guests: true,
            stun_uris: vec!["stun:stun.example.com:3478".to_string()],
        }
    }

    #[test]
    fn test_voip_config_enabled() {
        let config = create_test_config();
        assert!(config.is_enabled());
    }

    #[test]
    fn test_voip_config_disabled() {
        let config = VoipConfig::default();
        assert!(!config.is_enabled());
    }

    #[test]
    fn test_lifetime_seconds() {
        let config = create_test_config();
        assert_eq!(config.lifetime_seconds(), 3600);
    }

    #[test]
    fn test_lifetime_seconds_custom() {
        let config = VoipConfig { turn_user_lifetime: "30m".to_string(), ..Default::default() };
        assert_eq!(config.lifetime_seconds(), 1800);
    }

    #[test]
    fn test_generate_turn_credentials() {
        let config = Arc::new(create_test_config());
        let service = RtcInfraService::new(config);

        let creds = service.generate_turn_credentials("@alice:example.com").unwrap();

        assert!(!creds.username.is_empty());
        assert!(!creds.password.is_empty());
        assert_eq!(creds.uris.len(), 2);
        assert_eq!(creds.ttl, 3600);
        assert!(creds.username.contains(':'));
    }

    #[test]
    fn test_generate_turn_credentials_static() {
        let config = Arc::new(VoipConfig {
            turn_uris: vec!["turn:turn.example.com:3478".to_string()],
            turn_shared_secret: None,
            turn_username: Some("static_user".to_string()),
            turn_password: Some("static_pass".to_string()),
            ..Default::default()
        });
        let service = RtcInfraService::new(config);

        let creds = service.generate_turn_credentials("@alice:example.com").unwrap();

        assert_eq!(creds.username, "static_user");
        assert_eq!(creds.password, "static_pass");
    }

    #[test]
    fn test_turn_password_generation() {
        let config = Arc::new(create_test_config());
        let _service = RtcInfraService::new(config);

        let password1 = RtcInfraService::generate_turn_password("test_user", "secret").unwrap();
        let password2 = RtcInfraService::generate_turn_password("test_user", "secret").unwrap();

        assert_eq!(password1, password2);
        assert!(!password1.is_empty());
    }

    #[test]
    fn test_guest_access() {
        let config = Arc::new(create_test_config());
        let service = RtcInfraService::new(config);
        assert!(service.can_guest_use_turn());
    }

    #[test]
    fn test_get_uris() {
        let config = Arc::new(create_test_config());
        let service = RtcInfraService::new(config);

        assert_eq!(service.get_turn_uris().len(), 2);
        assert_eq!(service.get_stun_uris().len(), 1);
    }
}
