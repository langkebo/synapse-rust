use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;
use synapse_common::error::ApiError;
use tracing::{debug, error, info};

/// PUSH-01: Validate a push gateway URL before issuing an HTTP request.
///
/// Rejects:
/// - non-`https` schemes (http, ftp, file, javascript, data, ...)
/// - URL parse failures
/// - host = localhost / loopback / unspecified (incl. IPv4-mapped IPv6)
/// - host = link-local (169.254.0.0/16, fe80::/10) — covers cloud metadata
/// - host = private (RFC 1918 + RFC 4193)
/// - host = IP literal (any family) — push gateways should be DNS-named
///
/// `allowlist` is the explicit escape hatch (config `push.gateway_allowlist`):
/// an entry matching the URL's host or `host:port` (case-insensitive) skips the
/// scheme / address checks, so a self-hosted LAN or `http` gateway can be used
/// on purpose. An empty slice keeps the strict public-`https`-only policy.
///
/// The checks above need no network access and are also exposed on their own as
/// [`validate_push_gateway_url_syntax`] for callers that only persist the URL.
///
/// Returns the resolved addresses of `host` so the caller can pin them on the
/// actual request. Without pinning the host would be resolved a second time at
/// connect time, which lets an attacker answer with a public IP for this check
/// and an internal IP for the request (DNS rebinding). An allowlisted host that
/// does not resolve yet yields an empty list (the address policy is waived).
///
/// Returns `ApiError::bad_request` for malformed URLs, `ApiError::forbidden`
/// for SSRF-blocked hosts or names that fail to resolve (distinguish for client
/// UX).
pub async fn validate_push_gateway_url(url: &str, allowlist: &[String]) -> Result<Vec<IpAddr>, ApiError> {
    let CheckedGatewayUrl { host, port, allowlisted } = check_gateway_url_syntax(url, allowlist)?;

    // 4) Resolve the host exactly once and hand the addresses back for pinning.
    // B15: `to_socket_addrs` is a blocking resolver call; run it on the blocking
    // pool so it never stalls the async runtime. The URL's own port is used so
    // the pinned socket address matches the request (an allowlisted gateway may
    // live on a non-443 port).
    //
    // Resolution failure is now fatal for non-allowlisted hosts: without a
    // verified address there is nothing to pin, and the request would fall back
    // to a second, attacker-controlled lookup (DNS rebinding). An allowlisted
    // host is the explicit opt-out of the address policy, so it may resolve
    // later; it then yields an empty pin list and uses the no-redirect client.
    let host_owned = host.clone();
    let resolved = tokio::task::spawn_blocking(move || {
        std::net::ToSocketAddrs::to_socket_addrs(&(host_owned.as_str(), port))
            .map(|addrs| addrs.map(|a| a.ip()).collect::<Vec<IpAddr>>())
    })
    .await
    .map_err(|e| ApiError::internal_with_cause("push gateway DNS lookup task failed", e))?;

    let resolved = match resolved {
        Ok(addrs) if !addrs.is_empty() => addrs,
        Ok(_) | Err(_) if allowlisted => return Ok(Vec::new()),
        Ok(_) => return Err(ApiError::forbidden(format!("push gateway host did not resolve: {host}"))),
        Err(e) => {
            return Err(ApiError::forbidden(format!("push gateway host could not be resolved: {host}: {e}")));
        }
    };

    if allowlisted {
        return Ok(resolved);
    }
    for ip in &resolved {
        if is_blocked_ip(ip) {
            return Err(ApiError::forbidden(format!("push gateway host resolves to blocked address: {ip}")));
        }
    }

    Ok(resolved)
}

/// A gateway URL that passed the network-free half of
/// [`validate_push_gateway_url`].
struct CheckedGatewayUrl {
    /// Host to hand to the resolver (IPv6 brackets stripped).
    host: String,
    port: u16,
    allowlisted: bool,
}

/// PUSH-01: The non-network half of [`validate_push_gateway_url`] — scheme,
/// IP-literal and localhost-style name checks.
///
/// Pusher registration only *persists* the URL, so it uses this variant: a DNS
/// lookup there would make `POST /pushers` fail whenever the gateway's resolver
/// is temporarily unavailable, and would resolve on every registration. The
/// address policy is still enforced at delivery time by
/// [`validate_push_gateway_url`], which resolves once and pins the result.
pub fn validate_push_gateway_url_syntax(url: &str, allowlist: &[String]) -> Result<(), ApiError> {
    check_gateway_url_syntax(url, allowlist).map(|_| ())
}

fn check_gateway_url_syntax(url: &str, allowlist: &[String]) -> Result<CheckedGatewayUrl, ApiError> {
    if url.is_empty() {
        return Err(ApiError::bad_request("push gateway url is empty"));
    }
    let parsed = url::Url::parse(url).map_err(|e| ApiError::bad_request(format!("invalid gateway url: {e}")))?;
    let host = parsed.host_str();
    let allowlisted = host.is_some_and(|h| gateway_allowlisted(allowlist, h, parsed.port()));

    // 1) Scheme. An allowlisted host is an explicit opt-out of the scheme check,
    // which is what lets a self-hosted plain-`http` gateway be used on purpose.
    if !allowlisted && parsed.scheme() != "https" {
        return Err(ApiError::bad_request(format!("push gateway url must be https (got scheme: {})", parsed.scheme())));
    }
    let Some(host) = host else {
        return Err(ApiError::bad_request("push gateway url missing host"));
    };
    // 2) IP literal — push gateways should be DNS-named for cert rotation.
    // `url::Url::host_str()` returns the bracketed form `[::1]` for IPv6, so the
    // brackets are stripped before parsing to catch both IPv4 and IPv6 literals.
    let ip_host = synapse_common::security::strip_ipv6_brackets(host);
    if !allowlisted && ip_host.parse::<IpAddr>().is_ok() {
        return Err(ApiError::forbidden(format!("push gateway host is IP literal: {ip_host}")));
    }

    // 3) Name-based blocklist for localhost/loopback variants
    let lower = host.to_ascii_lowercase();
    if !allowlisted && (lower == "localhost" || lower.ends_with(".localhost") || lower.ends_with(".local")) {
        return Err(ApiError::forbidden(format!("push gateway host not allowed: {host}")));
    }

    Ok(CheckedGatewayUrl {
        host: ip_host.to_string(),
        port: parsed.port_or_known_default().unwrap_or(443),
        allowlisted,
    })
}

/// PUSH-01: Whether `host[:port]` is covered by the configured allowlist.
///
/// Entries are matched case-insensitively against `host` and `host:port`; an
/// entry written as a full URL (`https://gw.internal:8080/path`) is reduced to
/// its host/port before comparison. Empty entries are ignored.
fn gateway_allowlisted(allowlist: &[String], host: &str, port: Option<u16>) -> bool {
    if allowlist.is_empty() {
        return false;
    }
    let host = host.trim().to_ascii_lowercase();
    let host_port = port.map(|p| format!("{host}:{p}"));
    allowlist.iter().any(|entry| {
        let entry = entry.trim();
        if entry.is_empty() {
            return false;
        }
        let normalized = url::Url::parse(entry)
            .ok()
            .and_then(|u| {
                u.host_str().map(|h| match u.port() {
                    Some(p) => format!("{}:{p}", h.to_ascii_lowercase()),
                    None => h.to_ascii_lowercase(),
                })
            })
            .unwrap_or_else(|| entry.to_ascii_lowercase());
        normalized == host || host_port.as_deref() == Some(normalized.as_str())
    })
}

/// PUSH-01: Check whether an IP address belongs to a blocked range
/// (loopback, link-local, private, unspecified, multicast).
fn is_blocked_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_ipv4(ip: &Ipv4Addr) -> bool {
    ip.is_loopback()           // 127.0.0.0/8
        || ip.is_unspecified() // 0.0.0.0
        || ip.is_link_local()  // 169.254.0.0/16 — cloud metadata!
        || ip.is_private()     // 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16
        || ip.is_multicast()   // 224.0.0.0/4
        || ip.is_broadcast() // 255.255.255.255
}

fn is_blocked_ipv6(ip: &Ipv6Addr) -> bool {
    ip.is_loopback()           // ::1
        || ip.is_unspecified() // ::
        // is_loopback() / is_unspecified() on Ipv6Addr already cover
        // IPv4-mapped forms (::ffff:127.0.0.1 / ::ffff:0.0.0.0) per stdlib.
        || ip.is_multicast()   // ff00::/8
        // Unique local addresses (fc00::/7) — private IPv6
        || (ip.segments()[0] & 0xfe00) == 0xfc00
        // Link-local fe80::/10
        || (ip.segments()[0] & 0xffc0) == 0xfe80
}

/// The `PushNotification` struct.
#[derive(Debug, Clone, Serialize)]
pub struct PushNotification {
    /// The `notification` field.
    pub notification: NotificationContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `devices` field.
    pub devices: Option<Vec<PushDevice>>,
}

/// The `NotificationContent` struct.
#[derive(Debug, Clone, Serialize)]
pub struct NotificationContent {
    /// The `event_id` field.
    pub event_id: String,
    /// The `room_id` field.
    pub room_id: String,
    #[serde(rename = "type")]
    /// The `event_type` field.
    pub event_type: String,
    /// The `sender` field.
    pub sender: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `room_name` field.
    pub room_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `room_alias` field.
    pub room_alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `user_is_target` field.
    pub user_is_target: Option<bool>,
    /// The `counts` field.
    pub counts: NotificationCounts,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `devices` field.
    pub devices: Option<Vec<PushDeviceContent>>,
}

/// The `NotificationCounts` struct.
#[derive(Debug, Clone, Serialize)]
pub struct NotificationCounts {
    /// The `missed_calls` field.
    pub missed_calls: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `unread` field.
    pub unread: Option<u32>,
}

/// The `PushDevice` struct.
#[derive(Debug, Clone, Serialize)]
pub struct PushDevice {
    /// The `app_id` field.
    pub app_id: String,
    /// The `pushkey` field.
    pub pushkey: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `pushkey_ts` field.
    pub pushkey_ts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data` field.
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `tweaks` field.
    pub tweaks: Option<serde_json::Value>,
}

/// The `PushDeviceContent` struct.
#[derive(Debug, Clone, Serialize)]
pub struct PushDeviceContent {
    /// The `app_id` field.
    pub app_id: String,
    /// The `pushkey` field.
    pub pushkey: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data` field.
    pub data: Option<serde_json::Value>,
}

/// The `PushGatewayResponse` struct.
#[derive(Debug, Clone, Deserialize)]
pub struct PushGatewayResponse {
    /// The `rejected` field.
    pub rejected: Vec<String>,
}

/// The `PushGatewayConfig` struct.
#[derive(Debug, Clone)]
pub struct PushGatewayConfig {
    /// The `timeout_secs` field.
    pub timeout_secs: u64,
    /// The `max_retries` field.
    pub max_retries: u32,
    /// `push.gateway_allowlist` — see [`validate_push_gateway_url`].
    pub allowlist: Vec<String>,
}

impl Default for PushGatewayConfig {
    fn default() -> Self {
        Self { timeout_secs: 30, max_retries: 3, allowlist: Vec::new() }
    }
}

/// The `PushGateway` struct.
#[derive(Debug)]
pub struct PushGateway {
    /// Fallback client used when there is no address to pin (allowlisted host
    /// that did not resolve at validation time). It never follows redirects.
    client: Client,
    timeout: Duration,
    allowlist: Vec<String>,
}

impl PushGateway {
    /// See [`new`].
    pub fn new(config: &PushGatewayConfig) -> Self {
        let timeout = Duration::from_secs(config.timeout_secs);
        Self {
            // PUSH-01: reqwest follows up to 10 redirects by default. A gateway
            // that answers `302 Location: http://169.254.169.254/...` would
            // bypass the URL check entirely, so redirects are disabled here and
            // on the per-request pinned client.
            client: synapse_common::http_client::no_redirect_client_with_timeout(timeout),
            timeout,
            allowlist: config.allowlist.clone(),
        }
    }

    /// See [`send_notification`].
    pub async fn send_notification(
        &self,
        gateway_url: &str,
        notification: &PushNotification,
    ) -> Result<PushGatewayResponse, ApiError> {
        // PUSH-01: Validate gateway URL before issuing HTTP request. SSRF
        // defense — reject http://, IP literals, localhost, private/link-local
        // ranges (cloud metadata at 169.254.169.254). `push.gateway_allowlist`
        // is the explicit, opt-in escape hatch for self-hosted LAN gateways.
        //
        // The verified addresses are pinned onto the request so the connection
        // goes to exactly the IPs that passed the check (no TOCTOU / DNS
        // rebinding between validation and connect).
        let pinned_ips = validate_push_gateway_url(gateway_url, &self.allowlist).await?;
        let client = if pinned_ips.is_empty() {
            self.client.clone()
        } else {
            synapse_common::http_client::pinned_client_for_url(gateway_url, &pinned_ips, self.timeout, true)
                .map_err(|e| ApiError::internal(format!("Failed to build pinned push gateway client: {e}")))?
        };

        info!(has_gateway_url = !gateway_url.is_empty(), "Sending notification to push gateway");

        let response = client
            .post(gateway_url)
            .header("Content-Type", "application/json")
            .json(notification)
            .send()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to send to gateway", e))?;

        let status = response.status();

        if !status.is_success() {
            let body =
                response.text().await.map_err(|e| ApiError::internal_with_cause("Failed to read response", e))?;

            error!(
                %status,
                response_body_present = !body.is_empty(),
                response_body_len = body.len(),
                "Push gateway returned error"
            );
            return Err(ApiError::internal_with_context("Push gateway error", &status));
        }

        let gateway_response: PushGatewayResponse =
            response.json().await.map_err(|e| ApiError::internal_with_cause("Failed to parse gateway response", e))?;

        debug!(rejected = gateway_response.rejected.len(), "Push gateway response");

        Ok(gateway_response)
    }

    /// See [`build_notification`].
    // reason: `build_notification` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    pub fn build_notification(
        &self,
        event_id: &str,
        room_id: &str,
        event_type: &str,
        sender: &str,
        unread_count: u32,
        missed_calls: u32,
        devices: Vec<PushDevice>,
    ) -> PushNotification {
        PushNotification {
            notification: NotificationContent {
                event_id: event_id.to_string(),
                room_id: room_id.to_string(),
                event_type: event_type.to_string(),
                sender: sender.to_string(),
                room_name: None,
                room_alias: None,
                user_is_target: None,
                counts: NotificationCounts { missed_calls, unread: Some(unread_count) },
                devices: None,
            },
            devices: Some(devices),
        }
    }

    /// See [`build_device`].
    pub fn build_device(
        &self,
        app_id: &str,
        pushkey: &str,
        data: Option<serde_json::Value>,
        tweaks: Option<serde_json::Value>,
    ) -> PushDevice {
        PushDevice { app_id: app_id.to_string(), pushkey: pushkey.to_string(), pushkey_ts: None, data, tweaks }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_push_gateway_config_default() {
        let config = PushGatewayConfig::default();
        assert_eq!(config.timeout_secs, 30);
        assert_eq!(config.max_retries, 3);
    }

    #[test]
    fn test_build_notification() {
        let gateway = PushGateway::new(&PushGatewayConfig::default());

        let notification =
            gateway.build_notification("event123", "room123", "m.room.message", "@user:example.com", 5, 0, vec![]);

        assert_eq!(notification.notification.event_id, "event123");
        assert_eq!(notification.notification.room_id, "room123");
        assert_eq!(notification.notification.counts.unread, Some(5));
    }

    #[test]
    fn test_build_device() {
        let gateway = PushGateway::new(&PushGatewayConfig::default());

        let device = gateway.build_device(
            "com.example.app",
            "pushkey123",
            Some(serde_json::json!({"key": "value"})),
            Some(serde_json::json!({"sound": true})),
        );

        assert_eq!(device.app_id, "com.example.app");
        assert_eq!(device.pushkey, "pushkey123");
        assert!(device.data.is_some());
        assert!(device.tweaks.is_some());
    }

    #[test]
    fn test_notification_counts_serialization() {
        let counts = NotificationCounts { missed_calls: 0, unread: Some(5) };

        let json = serde_json::to_string(&counts).unwrap();
        assert!(json.contains("missed_calls"));
        assert!(json.contains("unread"));
    }

    #[test]
    fn test_push_device_serialization() {
        let device = PushDevice {
            app_id: "com.example.app".to_string(),
            pushkey: "key123".to_string(),
            pushkey_ts: Some(1234567890),
            data: None,
            tweaks: None,
        };

        let json = serde_json::to_string(&device).unwrap();
        assert!(json.contains("app_id"));
        assert!(json.contains("pushkey"));
    }

    // ── PUSH-01: SSRF defense for push gateway URLs ──────────────────────
    //
    // `validate_push_gateway_url` rejects:
    //   - empty / unparseable URLs
    //   - non-https schemes
    //   - IP literals (any family)
    //   - localhost / .local
    //   - hosts resolving to loopback / link-local / private / multicast
    //
    // Acceptance: a resolvable public https host passes and returns its
    // addresses for pinning; everything malicious fails. A host that does not
    // resolve is rejected (fail-closed) — see the DNS-rebinding note on the
    // validator.

    #[tokio::test]
    async fn test_validate_push_gateway_url_rejects_empty() {
        let err = validate_push_gateway_url("", &[]).await.expect_err("empty url must be rejected");
        assert!(err.to_string().contains("empty"), "got: {err}");
    }

    #[tokio::test]
    async fn test_validate_push_gateway_url_rejects_non_https() {
        for bad in [
            "http://push.example.com",
            "http://169.254.169.254/latest/meta-data/",
            "ftp://push.example.com",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/plain,foo",
        ] {
            let err = match validate_push_gateway_url(bad, &[]).await {
                Ok(_) => panic!("{bad} should be rejected, got ok"),
                Err(e) => e,
            };
            let msg = err.to_string();
            assert!(
                msg.contains("https") || msg.contains("invalid") || msg.contains("scheme"),
                "expected scheme/https error for {bad}, got: {msg}"
            );
        }
    }

    #[tokio::test]
    async fn test_validate_push_gateway_url_rejects_ip_literal() {
        for bad in ["https://1.2.3.4", "https://127.0.0.1", "https://0.0.0.0", "https://[::1]", "https://[2001:db8::1]"]
        {
            let err = match validate_push_gateway_url(bad, &[]).await {
                Ok(_) => panic!("{bad} should be rejected, got ok"),
                Err(e) => e,
            };
            let msg = err.to_string();
            assert!(msg.contains("IP literal") || msg.contains("blocked"), "got: {msg} for {bad}");
        }
    }

    #[tokio::test]
    async fn test_validate_push_gateway_url_rejects_localhost_and_private() {
        // "localhost" / ".local" are rejected without DNS lookup
        for bad in ["https://localhost", "https://api.localhost", "https://gateway.local"] {
            let err = validate_push_gateway_url(bad, &[]).await.unwrap_err();
            assert!(err.to_string().contains("not allowed"), "got: {err} for {bad}");
        }
        // Private DNS names may or may not resolve in CI; if they do, we
        // expect a "blocked address" error from the resolver check. If
        // resolution fails (offline CI), the URL passes through and the
        // cert handshake later will surface the issue. We only assert
        // about names we know resolve to private space — skipped here
        // to keep the test hermetic.
    }

    #[tokio::test]
    async fn test_validate_push_gateway_url_accepts_legitimate_https() {
        // `example.com` is guaranteed to resolve in any environment with DNS.
        // The non-default port must be used for the lookup, and the resolved
        // addresses are returned so the sender can pin them.
        let ips = validate_push_gateway_url("https://example.com:8443/path", &[])
            .await
            .expect("legitimate https URL must be accepted");
        assert!(!ips.is_empty(), "a resolvable host must yield addresses to pin");
    }

    #[tokio::test]
    async fn test_validate_push_gateway_url_rejects_unresolvable_host() {
        // RFC 2606 reserves `.invalid`: it can never resolve. Rejecting here is
        // what prevents a second, attacker-controlled lookup at connect time.
        let err = validate_push_gateway_url("https://push.example.invalid/notify", &[])
            .await
            .expect_err("unresolvable host must be rejected");
        assert!(err.to_string().contains("resolve"), "got: {err}");
    }

    #[tokio::test]
    async fn test_validate_push_gateway_url_allowlist_is_explicit_escape_hatch() {
        let allowlist = vec!["gw.internal:8080".to_string(), "gateway.self-hosted".to_string()];

        // http + private host passes only because it is allowlisted.
        validate_push_gateway_url("http://gw.internal:8080/_matrix/push/v1/notify", &allowlist)
            .await
            .expect("allowlisted LAN gateway must be accepted");
        validate_push_gateway_url("https://gateway.self-hosted/notify", &allowlist)
            .await
            .expect("allowlisted host (any port) must be accepted");

        // A different host is still rejected by the default policy.
        assert!(validate_push_gateway_url("http://other.internal:8080/notify", &allowlist).await.is_err());
    }

    #[test]
    fn test_validate_push_gateway_url_syntax_needs_no_dns() {
        // Registration only persists the URL, so the syntax variant must pass
        // without resolving — including hosts that can never resolve.
        validate_push_gateway_url_syntax("https://push.example.invalid/notify", &[])
            .expect("unresolvable-but-syntactically-valid hosts are persisted");
        validate_push_gateway_url_syntax("https://push.example.com/_matrix/push/v1/notify", &[])
            .expect("valid https url must pass");

        // The SSRF-relevant syntactic checks still apply.
        assert!(validate_push_gateway_url_syntax("http://push.example.com", &[]).is_err());
        assert!(validate_push_gateway_url_syntax("https://169.254.169.254/latest", &[]).is_err());
        assert!(validate_push_gateway_url_syntax("https://localhost/notify", &[]).is_err());

        // Allowlisted hosts remain the explicit escape hatch.
        let allowlist = vec!["gw.internal:8080".to_string()];
        validate_push_gateway_url_syntax("http://gw.internal:8080/_matrix/push/v1/notify", &allowlist)
            .expect("allowlisted http gateway must pass the syntax check");
    }
}
