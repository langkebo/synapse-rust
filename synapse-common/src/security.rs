//! Security primitives: URL blacklist checks, constant-time comparison, replay-protection cache.

use crate::current_timestamp_millis;
use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
    Engine as _,
};
use moka::sync::Cache;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

const REPLAY_CACHE_SIZE: u64 = 10000;
const REPLAY_PROTECTION_WINDOW_SECS: u64 = 300;

#[derive(Debug, Clone)]
/// Represents ReplayProtectionConfig.
pub struct ReplayProtectionConfig {
    /// `enabled` field.
    pub enabled: bool,
    /// `cache_size` field.
    pub cache_size: u64,
    /// `window_secs` field.
    pub window_secs: u64,
}

impl Default for ReplayProtectionConfig {
    fn default() -> Self {
        Self { enabled: true, cache_size: REPLAY_CACHE_SIZE, window_secs: REPLAY_PROTECTION_WINDOW_SECS }
    }
}

/// Capacity of the inbound-federation replay cache. An entry is a 43-char hash
/// plus an `Instant`, so even a full cache stays in the low tens of MB.
const FEDERATION_REPLAY_CACHE_SIZE: u64 = 100_000;

impl ReplayProtectionConfig {
    /// Derive the inbound-federation replay configuration from the accepted
    /// signature timestamp tolerance.
    ///
    /// SEC-07: a signature remains acceptable for as long as
    /// `signing_ts_tolerance_ms` allows, so the replay window must be at least
    /// that wide. The previous fixed 300 s window let a captured request be
    /// replayed after its entry expired but while its `ts` was still inside the
    /// tolerance (24 h by default).
    pub fn for_federation(enabled: bool, signing_ts_tolerance_ms: i64) -> Self {
        Self {
            enabled,
            cache_size: FEDERATION_REPLAY_CACHE_SIZE,
            window_secs: Self::federation_window_secs(signing_ts_tolerance_ms),
        }
    }

    /// The replay window (seconds) that covers `signing_ts_tolerance_ms`.
    ///
    /// Single source of truth for both the in-process cache and the
    /// cross-instance Redis lock, so the two can never drift apart.
    pub fn federation_window_secs(signing_ts_tolerance_ms: i64) -> u64 {
        let tolerance_secs = signing_ts_tolerance_ms.max(0) as u64 / 1000;
        tolerance_secs.max(REPLAY_PROTECTION_WINDOW_SECS)
    }
}

/// Represents ReplayProtectionCache.
pub struct ReplayProtectionCache {
    cache: Cache<String, Instant>,
    config: ReplayProtectionConfig,
}

impl ReplayProtectionCache {
    /// Constructs a new instance.
    pub fn new(config: ReplayProtectionConfig) -> Self {
        let cache = Cache::builder()
            .max_capacity(config.cache_size)
            .time_to_idle(Duration::from_secs(config.window_secs))
            .build();
        Self { cache, config }
    }

    /// Checks and record.
    pub fn check_and_record(&self, signature_hash: &str) -> bool {
        if !self.config.enabled {
            return true;
        }

        if let Some(timestamp) = self.cache.get(signature_hash) {
            let elapsed = Instant::now().duration_since(timestamp);
            if elapsed < Duration::from_secs(self.config.window_secs) {
                tracing::warn!(
                    target: "security_audit",
                    event = "replay_attack_detected",
                    signature_hash_prefix = &signature_hash[..8.min(signature_hash.len())],
                    elapsed_secs = elapsed.as_secs(),
                    "Potential replay attack detected: signature already used within window"
                );
                return false;
            }
        }

        self.cache.insert(signature_hash.to_string(), Instant::now());
        true
    }

    /// Cleanups the expired.
    pub fn cleanup_expired(&self) {
        self.cache.run_pending_tasks();
    }

    /// Performs stats.
    pub fn stats(&self) -> ReplayProtectionStats {
        ReplayProtectionStats {
            total_entries: self.cache.entry_count() as usize,
            capacity: self.config.cache_size as usize,
        }
    }
}

#[derive(Debug, Clone)]
/// Represents ReplayProtectionStats.
pub struct ReplayProtectionStats {
    /// `total_entries` field.
    pub total_entries: usize,
    /// `capacity` field.
    pub capacity: usize,
}

/// Computes the signature.
pub fn compute_signature_hash(origin: &str, key_id: &str, signature: &str, signed_bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(origin.as_bytes());
    hasher.update(key_id.as_bytes());
    hasher.update(signature.as_bytes());
    hasher.update(signed_bytes);
    STANDARD_NO_PAD.encode(hasher.finalize())
}

/// Represents SecurityValidator.
pub struct SecurityValidator;

impl SecurityValidator {
    /// Validates the jwt.
    pub fn validate_jwt_secret(secret: &str) -> Result<(), String> {
        if secret.is_empty() {
            return Err("JWT secret cannot be empty".to_string());
        }

        if secret.len() < 32 {
            return Err(format!(
                "JWT secret must be at least 32 characters (current: {}). \
                 Generate a secure secret with: openssl rand -hex 32",
                secret.len()
            ));
        }

        // 64 字符门槛按 hex 编码（32 字节随机值）设定；base64 编码的 32 字节随机值只有
        // 44 个字符，但同样是 256 bit 强度（`openssl rand -base64 32` 是部署脚本的默认
        // 生成方式）。只按字符数判断会对这类密钥产生误告警，因此识别出 base64(≥32B) 时
        // 不再提示"过短"；熵检查仍在下文执行，弱密钥照样被拒绝。
        if secret.len() < 64 && !Self::is_base64_encoded_32_bytes_or_more(secret) {
            tracing::warn!(
                "JWT secret is shorter than recommended 64 characters. \
                 Consider using a longer secret for production."
            );
        }

        let entropy = Self::calculate_entropy(secret);
        if entropy < 3.0 {
            return Err(format!(
                "JWT secret has low entropy ({entropy:.2} bits/char). \
                 Use a cryptographically secure random secret."
            ));
        }

        Ok(())
    }

    /// Validates the federation.
    pub fn validate_federation_timestamp(signature_ts: i64, tolerance_ms: i64) -> Result<(), String> {
        let now = current_timestamp_millis();
        let diff = (signature_ts - now).abs();

        if diff > tolerance_ms {
            return Err(format!("Signature timestamp out of tolerance: {diff}ms (tolerance: {tolerance_ms}ms)"));
        }

        Ok(())
    }

    /// 判断字符串是否为可解码出至少 32 字节随机材料的 base64（含标准/URL 安全、带/不带填充）。
    fn is_base64_encoded_32_bytes_or_more(secret: &str) -> bool {
        [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD]
            .iter()
            .any(|engine| engine.decode(secret).is_ok_and(|decoded| decoded.len() >= 32))
    }

    fn calculate_entropy(s: &str) -> f64 {
        if s.is_empty() {
            return 0.0;
        }

        let mut freq = [0usize; 256];
        for c in s.bytes() {
            freq[c as usize] += 1;
        }

        let len = s.len() as f64;
        let mut entropy = 0.0;

        for &count in &freq {
            if count > 0 {
                let p = count as f64 / len;
                entropy -= p * p.log2();
            }
        }

        entropy
    }

    /// Validates the origin.
    pub fn validate_origin(origin: &str) -> Result<(), String> {
        if origin.is_empty() {
            return Err("Origin cannot be empty".to_string());
        }

        if origin.len() > 253 {
            return Err("Origin too long (max 253 characters)".to_string());
        }

        let valid_chars = origin.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '.' || c == ':' || c == '_');

        if !valid_chars {
            return Err("Origin contains invalid characters".to_string());
        }

        Ok(())
    }
}

use std::net::IpAddr;

/// Strip the square brackets `url::Url::host_str()` keeps around IPv6 literals
/// (`"[::1]"` → `"::1"`) so the host can be parsed with `IpAddr::from_str`.
///
/// This is the single implementation for that job — the same normalisation is
/// needed by the SSRF checks, the push-gateway IP-literal check and the
/// localhost guard.
pub fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[').and_then(|inner| inner.strip_suffix(']')).unwrap_or(host)
}

/// Returns true if ip in blacklist.
///
/// IPv4-mapped IPv6 addresses (`::ffff:127.0.0.1`) are checked **twice**: once as
/// given and once as the IPv4 address they embed. `ipnet::IpNet::contains` never
/// matches a V6 address against a V4 network, so without the second test a mapped
/// address slips past every `127.0.0.0/8` / `10.0.0.0/8` style entry — a classic
/// SSRF bypass. The embedded check is done against the caller's own list rather
/// than by canonicalising to IPv4 first, so a mapped *public* address
/// (`::ffff:8.8.8.8`, which embeds no blocked network) stays allowed.
pub fn is_ip_in_blacklist(ip: &IpAddr, blacklist: &[String]) -> bool {
    if blacklist_matches(ip, blacklist) {
        return true;
    }
    match ip {
        IpAddr::V6(v6) => {
            // 除 IPv4-mapped 外，还需要检查 IPv4-compatible / NAT64 / 6to4 中嵌入的 IPv4。
            embedded_ipv4(v6).is_some_and(|v4| blacklist_matches(&IpAddr::V4(v4), blacklist))
        }
        IpAddr::V4(_) => false,
    }
}

/// 提取 IPv6 地址中嵌入的 IPv4（IPv4-mapped `::ffff:a.b.c.d`、IPv4-compatible
/// `::a.b.c.d`、NAT64 well-known `64:ff9b::/96`、6to4 `2002::/16`）。
fn embedded_ipv4(v6: &std::net::Ipv6Addr) -> Option<std::net::Ipv4Addr> {
    use std::net::Ipv4Addr;
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return Some(mapped);
    }
    let segments = v6.segments();
    let last_two =
        |s: &[u16; 8]| Ipv4Addr::new((s[6] >> 8) as u8, (s[6] & 0xff) as u8, (s[7] >> 8) as u8, (s[7] & 0xff) as u8);
    if segments[..6] == [0, 0, 0, 0, 0, 0] {
        return Some(last_two(&segments));
    }
    if segments[0] == 0x0064 && segments[1] == 0xff9b && segments[2..6] == [0, 0, 0, 0] {
        return Some(last_two(&segments));
    }
    if segments[0] == 0x2002 {
        return Some(Ipv4Addr::new(
            (segments[1] >> 8) as u8,
            (segments[1] & 0xff) as u8,
            (segments[2] >> 8) as u8,
            (segments[2] & 0xff) as u8,
        ));
    }
    None
}

fn blacklist_matches(ip: &IpAddr, blacklist: &[String]) -> bool {
    let ip_str = ip.to_string();
    for cidr in blacklist {
        if cidr.contains('/') {
            if let Ok(network) = cidr.parse::<ipnet::IpNet>() {
                if network.contains(ip) {
                    return true;
                }
            }
        } else if ip_str == *cidr {
            return true;
        }
    }
    false
}

/// S2 修复（SSRF DNS rebinding / TOCTOU）：解析主机并校验所有解析结果
/// 不在黑名单中，返回**校验通过的 IP 列表**。调用方必须将返回的 IP 通过
/// `http_client::pinned_client_for_url` 钉扎到 HTTP 客户端，确保"连接时
/// 使用的地址 == 校验时的地址"，杜绝攻击者在校验与连接之间切换 DNS 记录。
///
/// 与旧行为的两处差异（均为安全收紧）：
/// - 解析失败（DNS 错误/无记录）现在返回 Err（fail-closed），旧实现静默放行；
/// - 返回解析结果而非丢弃，供钉扎复用。
pub fn resolve_host_checked(host: &str, blacklist: &[String]) -> Result<Vec<IpAddr>, String> {
    // `Url::host_str()` hands back IPv6 literals still wrapped in brackets, and
    // `"[::1]".parse::<IpAddr>()` fails — which used to send every IPv6 literal
    // into the DNS branch, where it failed with a confusing "nodename nor
    // servname provided". That blocked loopback by accident, but it also made
    // every legitimate IPv6 target unusable. Normalise first so the literal is
    // parsed (and therefore blacklist-checked) as the address it is.
    let host = strip_ipv6_brackets(host);
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_intrinsically_forbidden_ip(&ip) || is_ip_in_blacklist(&ip, blacklist) {
            return Err(format!("IP {ip} is in blacklist"));
        }
        return Ok(vec![ip]);
    }
    match dns_lookup::lookup_host(host) {
        Ok(addrs) => {
            let addrs: Vec<IpAddr> = addrs.collect();
            if addrs.is_empty() {
                return Err(format!("Host {host} resolved to no addresses"));
            }
            for addr in &addrs {
                if is_intrinsically_forbidden_ip(addr) || is_ip_in_blacklist(addr, blacklist) {
                    return Err(format!("Host {host} resolves to blacklisted IP {addr}"));
                }
            }
            Ok(addrs)
        }
        Err(e) => Err(format!("Failed to resolve host {host}: {e}")),
    }
}

/// 即使调用方传入的黑名单不完整，也必须拒绝的特殊用途地址：
/// unspecified、loopback、link-local、multicast、保留/私有/文档等网段。
fn is_intrinsically_forbidden_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            a == 0
                || a == 10
                || a == 127
                || (a == 100 && (b & 0xc0) == 64)
                || (a == 169 && b == 254)
                || (a == 172 && (b & 0xf0) == 16)
                || (a == 192 && b == 168)
                || (a == 192 && b == 0 && c == 0)
                || (a == 192 && b == 0 && c == 2)
                || (a == 198 && (b == 18 || b == 19))
                || (a == 198 && b == 51 && c == 100)
                || (a == 203 && b == 0 && c == 113)
                || a >= 224
                || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = embedded_ipv4(v6) {
                if is_intrinsically_forbidden_ip(&IpAddr::V4(mapped)) {
                    return true;
                }
            }
            let segments = v6.segments();
            let first = segments[0];
            v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (first & 0xffc0) == 0xfe80
                || (first & 0xfe00) == 0xfc00
                || (first == 0x2001 && segments[1] == 0x0db8)
                || (first == 0x2001 && segments[1] == 0x0000) // Teredo
                || first == 0x2002 // 6to4
                || (first == 0x0064 && segments[1] == 0xff9b && segments[2] == 0x0001) // NAT64 local-use
                || (first == 0x0100 && segments[1] == 0 && segments[2] == 0 && segments[3] == 0)
        }
    }
}

/// S2 修复：校验 URL 并返回 (host, 已验证 IP 列表)，供调用方做 IP 钉扎。
pub fn check_url_and_resolve(url: &str, blacklist: &[String]) -> Result<(String, Vec<IpAddr>), String> {
    let parsed = url::Url::parse(url).map_err(|e| format!("Invalid URL: {e}"))?;
    let host = parsed.host_str().ok_or_else(|| format!("URL has no host: {url}"))?;
    let ips = resolve_host_checked(host, blacklist)?;
    Ok((host.to_string(), ips))
}

/// 标准 SSRF 黑名单：覆盖所有 RFC 1918 / 3330 / 6598 私有与链路本地地址，
/// 防止 federation / device-sync 拉取远程服务器时窥探内网元数据服务
/// (169.254.169.254)、本地环回 (127.0.0.1) 或 Docker/RFC 1918 网段。
///
/// 调用方应将此黑名单传给 `check_url_and_resolve`，然后用返回的 IP 列表
/// 构造 `http_client::pinned_client_for_url` 钉扎客户端 — 杜绝 DNS
/// 重绑定 (DNS rebinding) 攻击。
pub fn ssrf_blacklist() -> Vec<String> {
    vec![
        // IPv4 private / link-local / loopback
        "0.0.0.0/8".to_string(),
        "10.0.0.0/8".to_string(),
        "100.64.0.0/10".to_string(), // CGNAT
        "127.0.0.0/8".to_string(),
        "169.254.0.0/16".to_string(), // cloud metadata
        "172.16.0.0/12".to_string(),
        "192.0.0.0/24".to_string(),
        "192.0.2.0/24".to_string(),    // TEST-NET-1
        "192.52.193.0/24".to_string(), // AMT
        "192.88.99.0/24".to_string(),  // 6to4 anycast
        "192.168.0.0/16".to_string(),
        "198.18.0.0/15".to_string(),
        "198.51.100.0/24".to_string(),    // TEST-NET-2
        "203.0.113.0/24".to_string(),     // TEST-NET-3
        "224.0.0.0/4".to_string(),        // multicast
        "240.0.0.0/4".to_string(),        // reserved
        "255.255.255.255/32".to_string(), // broadcast
        // IPv6 private / link-local / loopback
        "::1/128".to_string(),
        "::/128".to_string(),
        "fc00::/7".to_string(),  // ULA
        "fe80::/10".to_string(), // link-local
        "ff00::/8".to_string(),  // multicast
    ]
}

#[cfg(test)]
mod tests;
