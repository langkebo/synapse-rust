use crate::dead_letter_queue::{DeadLetterQueueApi, DlqEntry};
use crate::key_rotation::KeyRotationManager;
use crate::signing::canonical_federation_request_bytes;
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use ed25519_dalek::Signer;
use ed25519_dalek::SigningKey as DalekSigningKey;
use reqwest::StatusCode;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use synapse_common::current_timestamp_millis;
use synapse_common::http_client;
use synapse_common::ApiError;
use tokio::sync::RwLock;

const MAX_RETRIES: u32 = 3;
const RETRY_BASE_DELAY_MS: u64 = 500;
const MAX_RETRY_DELAY_MS: u64 = 30000;
const KEY_CACHE_TTL_SECS: u64 = 3600;
const WELL_KNOWN_TIMEOUT_SECS: u64 = 5;

/// Maximum server key validity window per Matrix Server-Server API spec v1.6 §1.2
/// ("Server Discovery"): servers MUST advertise `valid_until_ts` of at most
/// `now + 7 days`; we apply the same cap when deriving our cache TTL so that a
/// peer publishing a `valid_until_ts` one year in the future still only gets
/// cached for up to 7 days. This bounds blast radius if a peer key is later
/// compromised (cached stale key would otherwise be served for the full year).
const MAX_SERVER_KEY_VALIDITY_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Effective cache TTL (seconds) for a set of server keys.
///
/// The TTL is the minimum of:
///   - [`KEY_CACHE_TTL_SECS`] (1 hour, our own refresh budget)
///   - `valid_until_ts - now` (don't cache past the peer's own validity)
///   - `now + MAX_SERVER_KEY_VALIDITY_MS - now` (spec §1.2 7-day upper bound)
///
/// Spec reference: <https://spec.matrix.org/v1.6/server-server-api/#server-discovery>
/// "Servers MUST publish a `valid_until_ts` no more than 7 days in the future."
fn effective_cache_ttl_secs(keys: &ServerKeys, now_ms: i64) -> u64 {
    let remaining_secs = ((keys.valid_until_ts - now_ms) / 1000).max(0) as u64;
    let max_validity_secs = (MAX_SERVER_KEY_VALIDITY_MS / 1000) as u64;
    KEY_CACHE_TTL_SECS.min(remaining_secs).min(max_validity_secs)
}

/// FED-01: 远程服务器密钥在缓存前必须验证自签名。
///
/// 矩阵密钥响应要求服务器用自己的 ed25519 私钥对响应体签名；
/// 不验签就缓存会让 MITM 注入伪造的 verify_keys，进而伪造任意联邦请求签名。
/// 至少要求一条 verify_key 持有有效的自签名，否则拒绝。
fn verify_server_keys_self_signature(keys: &ServerKeys) -> Result<(), FederationClientError> {
    let verify_keys = keys
        .verify_keys
        .as_object()
        .ok_or_else(|| FederationClientError::InvalidResponse("verify_keys must be an object".into()))?;
    if verify_keys.is_empty() {
        return Err(FederationClientError::InvalidResponse("verify_keys must not be empty".into()));
    }

    let self_sigs = keys.signatures.get(&keys.server_name).and_then(|v| v.as_object()).ok_or_else(|| {
        FederationClientError::Authentication(format!("server keys for {} lack a self-signature", keys.server_name))
    })?;

    // 待验签内容：完整响应去掉 signatures/unsigned 后的 canonical JSON
    let mut value = serde_json::to_value(keys).map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;
    synapse_common::remove_signatures_and_unsigned(&mut value);
    let message = synapse_common::canonical_json_bytes(&value)
        .map_err(|e| FederationClientError::InvalidResponse(e.to_string()))?;

    let mut any_valid = false;
    for (key_id, key_data) in verify_keys {
        if key_id.split(':').next() != Some("ed25519") {
            continue;
        }
        let Some(public_key_b64) = key_data.get("key").and_then(|v| v.as_str()).or_else(|| key_data.as_str()) else {
            continue;
        };
        let Some(signature_b64) = self_sigs.get(key_id).and_then(|v| v.as_str()) else {
            continue;
        };

        // Matrix 使用 unpadded base64，但对 padded 变体宽容
        let pub_bytes = STANDARD_NO_PAD
            .decode(public_key_b64)
            .or_else(|_| base64::engine::general_purpose::STANDARD.decode(public_key_b64));
        let sig_bytes = STANDARD_NO_PAD
            .decode(signature_b64)
            .or_else(|_| base64::engine::general_purpose::STANDARD.decode(signature_b64));
        let (Ok(pub_bytes), Ok(sig_bytes)) = (pub_bytes, sig_bytes) else {
            continue;
        };
        let (Ok(pub_arr), Ok(sig_arr)) =
            (<[u8; 32]>::try_from(pub_bytes.as_slice()), <[u8; 64]>::try_from(sig_bytes.as_slice()))
        else {
            continue;
        };
        let Ok(verifying_key) = ed25519_dalek::VerifyingKey::from_bytes(&pub_arr) else {
            continue;
        };
        let signature = ed25519_dalek::Signature::from_bytes(&sig_arr);
        if verifying_key.verify_strict(&message, &signature).is_ok() {
            any_valid = true;
            break;
        }
    }

    if any_valid {
        Ok(())
    } else {
        Err(FederationClientError::Authentication(format!(
            "no valid self-signature on server keys for {}",
            keys.server_name
        )))
    }
}

/// FED-02: the `server_name` inside a key document must be the server we asked
/// about — the document is a claim about *that* identity, nothing else.
///
/// Without this check a peer can hand back a key document that is internally
/// consistent (validly self-signed, non-empty `verify_keys`) but names a
/// *different* server. Trusting it would bind `destination -> wrong server's
/// keys` in [`FederationClient::key_cache`], i.e. cache poisoning across the
/// destination identity: a later signature check for `destination` would be
/// performed against an unrelated server's `verify_keys`, and every key
/// rotation on the real destination would silently invalidate.
///
/// AGENTS.md is explicit that `server_name` must be validated **before caching
/// remote keys**, which is why this runs ahead of
/// [`verify_server_keys_self_signature`]: the signature is looked up under
/// `keys.server_name`, so pinning the name first is what makes that lookup mean
/// "the destination signed this" rather than "whoever this document claims to
/// be signed this".
///
/// The comparison is intentionally strict (no case folding, no port stripping):
/// Matrix server names appear verbatim in IDs, in `signatures` object keys, and
/// in `m.server` delegation responses, so a peer that reports a different
/// spelling is either misconfigured or substituting identities. Fail closed.
fn verify_server_keys_server_name(keys: &ServerKeys, expected: &str) -> Result<(), FederationClientError> {
    if keys.server_name != expected {
        return Err(FederationClientError::Authentication(format!(
            "server keys name mismatch: requested {expected}, document claims {}",
            keys.server_name
        )));
    }
    Ok(())
}

/// Single trust gate for a remote server-key document.
///
/// Both key-fetching entry points funnel through here so the two checks can
/// never drift apart, and so there is exactly one place to audit when the trust
/// model changes:
///   1. the document names the server we asked for ([`verify_server_keys_server_name`]);
///   2. at least one `ed25519` `verify_key` carries a valid self-signature
///      ([`verify_server_keys_self_signature`]).
fn validate_remote_server_keys(keys: &ServerKeys, expected_server: &str) -> Result<(), FederationClientError> {
    verify_server_keys_server_name(keys, expected_server)?;
    verify_server_keys_self_signature(keys)
}

const DEFAULT_FEDERATION_PORT: u16 = 8448;

/// M-1: 允许的联邦目标端口。Matrix 默认联邦端口是 8448，经 TLS 终止在 443 的
/// 部署由 `.well-known` 委派到 443；其它端口一律拒绝 —— `server_name` 由房间别名
/// 或 `?via=` 参数控制，攻击者不应能把它指到内部主机的任意端口。
const ALLOWED_FEDERATION_PORTS: [u16; 2] = [443, DEFAULT_FEDERATION_PORT];

mod endpoints;
mod models;
mod requests;
pub use models::*;

struct CachedKeys {
    keys: ServerKeys,
    cached_at: std::time::Instant,
}

/// FED-06: Cached server resolution with TTL. DNS changes are detected
/// after `SERVER_RESOLUTION_TTL_SECS` seconds instead of being cached forever.
struct CachedResolvedServer {
    resolved: ResolvedServer,
    cached_at: std::time::Instant,
}

/// FED-06: TTL for server resolution cache (5 minutes). After this period,
/// DNS changes will be detected on the next resolution attempt.
const SERVER_RESOLUTION_TTL_SECS: u64 = 300;

/// B9: Upper bound on the number of entries retained in each of the
/// per-`FederationClient` in-memory caches (`key_cache` and
/// `server_resolution_cache`).
///
/// Both maps are keyed by remote server name, which is attacker-influenced
/// (a message can reference arbitrarily many rooms/servers), so an uncapped map
/// grows without bound on a long-lived process. Concurrent peers number in the
/// dozens at most, so a few thousand entries is ample; inserts beyond the cap
/// evict the oldest entry (see [`enforce_cache_bound`]).
const MAX_CACHE_ENTRIES: usize = 4096;

/// B9: Bound an in-memory cache at [`MAX_CACHE_ENTRIES`] entries.
///
/// Called before every insert. While the map is at capacity, the entry with the
/// smallest `cached_at` (i.e. the oldest insert) is dropped, which keeps the
/// cap without pulling in an LRU dependency. The scan only runs once the map is
/// full, so the common path stays O(1).
fn enforce_cache_bound<T>(cache: &mut HashMap<String, T>, cached_at: impl Fn(&T) -> std::time::Instant) {
    while cache.len() >= MAX_CACHE_ENTRIES {
        let Some(oldest) = cache.iter().min_by_key(|(_, value)| cached_at(value)).map(|(key, _)| key.clone()) else {
            break;
        };
        cache.remove(&oldest);
    }
}

#[derive(Debug, thiserror::Error)]
/// The `FederationClientError` enum.
pub enum FederationClientError {
    /// The `Connection` variant.
    #[error("Connection error: {0}")]
    Connection(String),
    /// The `Authentication` variant.
    #[error("Authentication error: {0}")]
    Authentication(String),
    /// The `Remote` variant.
    #[error("Remote server error: {status} {body}")]
    Remote {
        /// The `status` field.
        status: u16,
        /// The `body` field.
        body: String,
    },
    /// The `NoSigningKey` variant.
    #[error("Signing key not available")]
    NoSigningKey,
    /// The `DiscoveryFailed` variant.
    #[error("Server discovery failed for {0}")]
    DiscoveryFailed(String),
    /// The `InvalidResponse` variant.
    #[error("Invalid response: {0}")]
    InvalidResponse(String),
    /// The `RateLimited` variant.
    #[error("Rate limited, retry after {0}ms")]
    RateLimited(u64),
    /// The `ServerBlocked` variant.
    #[error("Server blocked (possible SSRF): {0}")]
    ServerBlocked(String),
    /// The `Timeout` variant.
    #[error("Timeout")]
    Timeout,
}

/// Implementation of [`From`] methods.
impl From<FederationClientError> for ApiError {
    fn from(e: FederationClientError) -> Self {
        Self::internal(format!("Federation error: {e}"))
    }
}

// ---------------------------------------------------------------------------
// F-04: SSRF prevention for federation destinations
// ---------------------------------------------------------------------------

/// F-04: Reject IP literals as federation destinations to prevent SSRF.
///
/// Matrix federation is name-based — server_name must be a DNS name, not an IP
/// address.  This function rejects ALL IPs (private, loopback, multicast, and
/// public) because:
///  - Private/loopback: obvious internal-resource attack (port scanning, internal
///    service access, database queries, etc.).
///  - Public IPs: if an attacker can set `server_name` to a public IP, they can
///    hijack federation traffic regardless of what DNS says. Federation must go
///    through DNS so that TLS certificate validation secures transport.
pub(crate) fn validate_federation_host_not_ssrf(host: &str) -> Result<(), String> {
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let kind = match ip {
            std::net::IpAddr::V4(v4) => {
                if v4.is_loopback() {
                    "loopback IPv4"
                } else if v4.is_private() {
                    "private IPv4"
                } else if v4.is_link_local() {
                    "link-local IPv4"
                } else if v4.is_multicast() {
                    "multicast IPv4"
                } else if v4.is_unspecified() {
                    "unspecified IPv4"
                } else {
                    "public IPv4"
                }
            }
            std::net::IpAddr::V6(v6) => {
                if v6.is_loopback() {
                    "loopback IPv6"
                } else if v6.is_multicast() {
                    "multicast IPv6"
                } else if v6.is_unspecified() {
                    "unspecified IPv6"
                } else {
                    "public IPv6"
                }
            }
        };
        return Err(format!("F-04: IP literal not allowed as federation destination ({kind} {ip})"));
    }
    Ok(())
}

/// M-1: `host[:port]` 拆解，支持 `.well-known` 的 IPv6 方括号形式。
///
/// 端口缺省为 [`DEFAULT_FEDERATION_PORT`]；显式端口必须能解析为 `u16`，否则
/// 返回 `None` 让调用方 fail-closed（不再像旧实现那样 `unwrap_or` 成 8448 ——
/// 那会把 `host:abc` 这类畸形输入悄悄"修正"成一个可连接的目标）。
pub(crate) fn parse_host_port(authority: &str) -> Option<(String, u16)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = rest[..close].to_string();
        let after = &rest[close + 1..];
        if after.is_empty() {
            return Some((host, DEFAULT_FEDERATION_PORT));
        }
        let port = after.strip_prefix(':')?.parse().ok()?;
        return Some((host, port));
    }
    match authority.rfind(':') {
        Some(pos) => Some((authority[..pos].to_string(), authority[pos + 1..].parse().ok()?)),
        None => Some((authority.to_string(), DEFAULT_FEDERATION_PORT)),
    }
}

/// M-1: 纯同步的目标格式校验（不做 DNS）。
///
/// 覆盖 `server_name`、`.well-known` 返回的 `m.server`、以及显式 `host:port`
/// 三条来源：拒绝 IP 字面量（沿用 F-04）、非 DNS 字符（防止把 `//`、`@`、`?`
/// 之类塞进 URL）、超长主机名、以及非联邦端口。
///
/// 之所以不在这里做 DNS：`resolve_server` 的 `host:port` 分支必须在离线测试里
/// 可用；需要解析的场景走 [`resolve_federation_destination`]。
pub(crate) fn validate_federation_destination(host: &str, port: u16) -> Result<(), String> {
    validate_federation_host_not_ssrf(host)?;
    if host.is_empty() {
        return Err("M-1: empty federation host not allowed".to_string());
    }
    if host.len() > 255 {
        return Err("M-1: federation host longer than 255 bytes not allowed".to_string());
    }
    if !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
        return Err(format!("M-1: federation host contains characters not allowed in a DNS name: {host}"));
    }
    if !ALLOWED_FEDERATION_PORTS.contains(&port) {
        return Err(format!("M-1: federation port {port} not allowed (expected 443 or 8448)"));
    }
    Ok(())
}

/// M-1: 目标格式校验 + DNS 解析，并要求解析出的**每个**地址都在 SSRF 黑名单外。
///
/// 返回已验证的 IP 集合，供调用方钉扎进 HTTP client（"校验用的地址 == 连接用的
/// 地址"），从而消除校验与连接之间的 DNS rebinding 窗口。解析失败或结果为空时
/// fail-closed。
pub(crate) fn resolve_federation_destination(host: &str, port: u16) -> Result<Vec<IpAddr>, String> {
    validate_federation_destination(host, port)?;
    synapse_common::security::resolve_host_checked(host, &synapse_common::security::ssrf_blacklist())
}

/// 构造联邦目标 URL；IPv6 主机自动加方括号，默认 443 端口省略。
pub(crate) fn federation_url(host: &str, port: u16, path: &str) -> String {
    let authority = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() };
    if port == 443 {
        format!("https://{authority}{path}")
    } else {
        format!("https://{authority}:{port}{path}")
    }
}

/// The `FederationClient` type.
pub struct FederationClient {
    server_name: String,
    key_rotation_manager: Arc<KeyRotationManager>,
    key_cache: Arc<RwLock<HashMap<String, CachedKeys>>>,
    server_resolution_cache: Arc<RwLock<HashMap<String, CachedResolvedServer>>>,
    /// FED-07: Optional dead letter queue for persisting failed transactions.
    dlq: Option<Arc<dyn DeadLetterQueueApi>>,
}

/// Implementation of [`std`] methods.
impl std::fmt::Debug for FederationClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FederationClient").field("server_name", &self.server_name).finish()
    }
}

impl FederationClient {
    /// See [`new`.
    pub fn new(server_name: String, key_rotation_manager: Arc<KeyRotationManager>) -> Self {
        Self {
            server_name,
            key_rotation_manager,
            key_cache: Arc::new(RwLock::new(HashMap::new())),
            server_resolution_cache: Arc::new(RwLock::new(HashMap::new())),
            dlq: None,
        }
    }

    /// FED-07: Attach a dead letter queue to this client.
    ///
    /// When set, [`send_transaction`](Self::send_transaction) will persist
    /// failed transactions (after retries are exhausted) to the DLQ for
    /// audit and manual retry.
    pub fn with_dlq(mut self, dlq: Arc<dyn DeadLetterQueueApi>) -> Self {
        self.dlq = Some(dlq);
        self
    }

    /// FED-07: Returns the dead letter queue if one is attached.
    pub fn dead_letter_queue(&self) -> Option<&Arc<dyn DeadLetterQueueApi>> {
        self.dlq.as_ref()
    }

    /// See [`server_name`.
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    async fn get_signing_key_and_id(&self) -> Result<(String, String), FederationClientError> {
        let key = self.key_rotation_manager.get_current_key().await.map_err(|_| FederationClientError::NoSigningKey)?;
        match key {
            Some(k) => Ok((k.secret_key, k.key_id)),
            None => Err(FederationClientError::NoSigningKey),
        }
    }

    async fn build_auth_header(
        &self,
        method: &str,
        path: &str,
        destination: &str,
        body: Option<&str>,
    ) -> Result<String, FederationClientError> {
        let (secret_key, key_id) = self.get_signing_key_and_id().await?;

        let secret_bytes_vec = STANDARD_NO_PAD
            .decode(&secret_key)
            .map_err(|e| FederationClientError::Authentication(format!("Invalid key: {e}")))?;
        let secret_bytes: [u8; 32] = secret_bytes_vec
            .try_into()
            .map_err(|_| FederationClientError::Authentication("Key must be 32 bytes".into()))?;
        let signing_key = DalekSigningKey::from_bytes(&secret_bytes);

        let message = canonical_federation_request_bytes(
            method,
            path,
            &self.server_name,
            destination,
            body.and_then(|s| serde_json::from_str(s).ok()).as_ref(),
        )
        .map_err(|e| FederationClientError::Authentication(format!("Canonical JSON error: {e}")))?;

        let signature = signing_key.sign(&message);
        let sig_b64 = STANDARD_NO_PAD.encode(signature.to_bytes());

        Ok(format!(
            "X-Matrix origin=\"{}\",destination=\"{}\",key=\"{}\",sig=\"{}\"",
            self.server_name, destination, key_id, sig_b64
        ))
    }
}

impl FederationClient {
    /// See [`invalidate_key_cache`.
    pub fn invalidate_key_cache(&self, server_name: &str) {
        let cache = self.key_cache.clone();
        let name = server_name.to_string();
        tokio::spawn(async move {
            cache.write().await.remove(&name);
        });
    }

    /// See [`get_cached_key`.
    pub async fn get_cached_key(&self, server_name: &str) -> Option<ServerKeys> {
        let cache = self.key_cache.read().await;
        cache.get(server_name).map(|c| c.keys.clone())
    }

    /// See [`health_check`.
    pub async fn health_check(&self, destination: &str) -> bool {
        self.get_version(destination).await.is_ok()
    }

    /// MSC4512: sign and send an arbitrary federation request on behalf of an
    /// appservice, returning the remote HTTP status code and the decoded JSON
    /// body (which becomes the `content` of the `fed_proxy` response).
    ///
    /// `path` is the full federation path **including** the query string, e.g.
    /// `/_matrix/federation/v1/version?foo=bar`. A non-2xx response from the
    /// remote is *not* an error: the caller relays the status back to the
    /// appservice, so only signing / transport failures surface as `Err`.
    pub async fn proxy_federation_request(
        &self,
        destination: &str,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<(u16, serde_json::Value), FederationClientError> {
        let response = self.send_signed_request(method, path, destination, body).await?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(|e| FederationClientError::Connection(e.to_string()))?;
        let content = if text.trim().is_empty() {
            serde_json::Value::Object(serde_json::Map::new())
        } else {
            match serde_json::from_str(&text) {
                Ok(value) => value,
                Err(_) => serde_json::Value::String(text),
            }
        };
        Ok((status, content))
    }
}

/// 联邦缩略图请求的路径（含 query）。
///
/// 抽成自由函数是为了**能被单测**：`media_thumbnail` 本身要发签名请求，没有远端就没法断言
/// URL。`animated` 是唯一一个"看起来不影响 URL、实际决定上游产物格式"的参数 ——
/// 审计 NEW-01 的缺陷正是它被漏传，所以这里用一条只断言字符串的用例把它钉住。
pub(crate) fn media_thumbnail_path(
    server_name: &str,
    media_id: &str,
    width: u32,
    height: u32,
    method: &str,
    animated: bool,
) -> String {
    let mut path = format!(
        "/_matrix/federation/v1/media/thumbnail/{}/{}?width={}&height={}&method={}",
        urlencoding::encode(server_name),
        urlencoding::encode(media_id),
        width,
        height,
        method
    );
    if animated {
        path.push_str("&animated=true");
    }
    path
}

mod pinned_transport;
#[cfg(test)]
mod tests;
