//! MSC4195 — LiveKit SFU 的 `RoomService/CreateRoom` 调用与建房缓存。
//!
//! ## 为什么必须先建房
//!
//! MSC4195 要求 `video.roomCreate` 恒为 `false`：该授权不仅在字面上允许建房，
//! 还允许持有者**删除任意 LiveKit 房间并踢出所有参与者**，是明确的 DoS 面。
//! 因此建房只能由 homeserver 预建，下发的 token 只带 `roomJoin`。
//!
//! ## 为什么必须缓存
//!
//! LiveKit 的 `CreateRoom` 是幂等的（已存在则返回既有房间），但一次 N 人通话会有
//! N 个客户端各自请求 token，若不缓存就是 **N 次 HTTP 往返**，且全部集中在通话建立
//! 的一两秒内 —— 这不是"可以以后再优化"，而是会直接把通话建立拖慢到超时。
//! 缓存键是 `(SFU url, livekit room name)`，TTL 1 分钟（对齐参考实现）。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

/// 建房结果的缓存时长。
///
/// 对齐参考实现的 1 分钟：短到不会让「房间被 SFU 因空置回收」后一直不再重建，
/// 长到足以覆盖一次通话的建立窗口。
pub const CREATE_ROOM_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
/// Errors from the LiveKit SFU control plane.
pub enum LivekitSfuError {
    /// The SFU's HTTP API rejected the call or was unreachable.
    #[error("livekit room service call failed: {0}")]
    Transport(String),
    /// The SFU answered with a non-success status.
    #[error("livekit room service returned HTTP {status}: {body}")]
    Status {
        /// HTTP status code.
        status: u16,
        /// Response body (truncated).
        body: String,
    },
}

/// 已建房间的缓存条目。
struct CachedRoom {
    created_at: Instant,
}

/// LiveKit RoomService 的轻量客户端 + 建房缓存。
///
/// 每个 `LivekitSfuClient` 持有一份自己的缓存；服务以 `Arc` 共享，因此全进程共用一份。
pub struct LivekitSfuClient {
    http: reqwest::Client,
    /// `(sfu_api_base, room_name)` → 建房时间
    created: Mutex<HashMap<(String, String), CachedRoom>>,
}

impl LivekitSfuClient {
    /// 创建一个客户端。复用调用方给的 `reqwest::Client`（便于统一超时 / 代理 / 连接池）。
    pub fn new(http: reqwest::Client) -> Self {
        Self { http, created: Mutex::new(HashMap::new()) }
    }

    /// 便捷构造：用本仓的默认 client。
    pub fn with_default_http() -> Self {
        Self::new(synapse_common::http_client::default_client())
    }

    /// 确保 LiveKit 房间里存在 `room_name`。
    ///
    /// `api_base` 形如 `https://livekit.example.com`（由 focus 的 `livekit_api_url`
    /// 或 `url` 的 `ws(s)→http(s)` 推导）。`api_key` / `api_secret` 用于 Twirp 的
    /// bearer 认证。
    ///
    /// 命中缓存则直接返回；否则调 `CreateRoom`，成功后写缓存。
    pub async fn ensure_room(
        &self,
        api_base: &str,
        api_key: &str,
        api_secret: &str,
        room_name: &str,
    ) -> Result<(), LivekitSfuError> {
        let key = (api_base.to_string(), room_name.to_string());

        // 先查缓存（短暂持锁，不跨 await）。
        {
            let mut guard = self.created.lock().await;
            if let Some(entry) = guard.get(&key) {
                if entry.created_at.elapsed() < CREATE_ROOM_CACHE_TTL {
                    return Ok(());
                }
                // 过期条目顺手删除，避免 map 无界增长。
                guard.remove(&key);
            }
        }

        // Twirp: POST {base}/twirp/livekit.RoomService/CreateRoom
        let url = format!("{}/twirp/livekit.RoomService/CreateRoom", api_base.trim_end_matches('/'));
        let body = serde_json::json!({ "name": room_name });

        let resp = self
            .http
            .post(&url)
            .basic_auth(api_key, Some(api_secret))
            .json(&body)
            .send()
            .await
            .map_err(|e| LivekitSfuError::Transport(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            // 截断，避免把整页 HTML 塞进错误日志。
            let body: String = body.chars().take(256).collect();
            return Err(LivekitSfuError::Status { status: status.as_u16(), body });
        }

        // 写缓存。并发情形下可能有多个请求同时建房 —— LiveKit 幂等，结果一致。
        let mut guard = self.created.lock().await;
        guard.insert(key, CachedRoom { created_at: Instant::now() });
        Ok(())
    }

    /// 清空缓存（测试用）。
    #[cfg(test)]
    pub async fn clear_cache(&self) {
        self.created.lock().await.clear();
    }
}

impl std::fmt::Debug for LivekitSfuClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LivekitSfuClient").finish_non_exhaustive()
    }
}

/// 从 focus 的 `url`（`wss://host`）推导 HTTP API 基址（`https://host`）。
///
/// `livekit_api_url` 显式给出时优先使用它（见 [`resolve_api_base`]）。
pub fn http_base_from_ws_url(ws_url: &str) -> String {
    if let Some(rest) = ws_url.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = ws_url.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        // 已经是 http(s) 或未知 scheme：原样返回，由调用方/配置负责正确性。
        ws_url.to_string()
    }
}

/// 解析某个 transport 的 HTTP API 基址。
///
/// 优先级：`livekit_api_url`（显式） > `url` 的 ws→http 推导。
pub fn resolve_api_base(t: &synapse_common::config::RtcTransport) -> String {
    match t.livekit_api_url.as_deref() {
        Some(u) if !u.is_empty() => u.to_string(),
        _ => http_base_from_ws_url(t.effective_url()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_url_maps_to_https() {
        assert_eq!(http_base_from_ws_url("wss://lk.example.com"), "https://lk.example.com");
    }

    #[test]
    fn insecure_ws_maps_to_http() {
        assert_eq!(http_base_from_ws_url("ws://127.0.0.1:7880"), "http://127.0.0.1:7880");
    }

    #[test]
    fn unknown_scheme_is_passed_through() {
        assert_eq!(http_base_from_ws_url("https://lk.example.com"), "https://lk.example.com");
    }

    /// `livekit_api_url` 显式给出时优先，不被 `url` 覆盖。
    #[test]
    fn explicit_api_url_wins() {
        let mut t = synapse_common::config::RtcTransport {
            transport_type: "livekit".to_string(),
            url: "wss://lk.example.com".to_string(),
            ..Default::default()
        };
        assert_eq!(resolve_api_base(&t), "https://lk.example.com");
        t.livekit_api_url = Some("http://internal-lk:7880".to_string());
        assert_eq!(resolve_api_base(&t), "http://internal-lk:7880", "显式值必须优先");
    }

    #[test]
    fn empty_explicit_api_url_falls_back() {
        let mut t = synapse_common::config::RtcTransport {
            transport_type: "livekit".to_string(),
            url: "wss://lk.example.com".to_string(),
            ..Default::default()
        };
        t.livekit_api_url = Some(String::new());
        assert_eq!(resolve_api_base(&t), "https://lk.example.com", "空串不算显式配置");
    }
}
