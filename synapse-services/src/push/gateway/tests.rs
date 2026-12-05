//! Tests for push gateway URL validation (PUSH-01).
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
    for bad in ["https://1.2.3.4", "https://127.0.0.1", "https://0.0.0.0", "https://[::1]", "https://[2001:db8::1]"] {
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
fn test_is_blocked_ip_covers_ipv4_mapped_ipv6() {
    // MED-15: `::ffff:a.b.c.d` is IPv4 in disguise. stdlib `Ipv6Addr::is_loopback`
    // / `is_unspecified` only match `::1` / `::`, so these must be unmapped and
    // checked against the IPv4 ranges.
    let blacklist = synapse_common::security::ssrf_blacklist();
    for blocked in [
        "::ffff:127.0.0.1",
        "::ffff:0.0.0.0",
        "::ffff:10.1.2.3",
        "::ffff:169.254.169.254",
        "::ffff:192.168.1.1",
        "::ffff:172.16.0.1",
    ] {
        let ip: IpAddr = blocked.parse().expect("valid ip");
        assert!(is_blocked_ip(&ip, &blacklist), "{blocked} must be blocked");
    }
    // Public IPv4-mapped and public native IPv6 stay allowed.
    for allowed in ["::ffff:93.184.216.34", "2001:4860:4860::8888"] {
        let ip: IpAddr = allowed.parse().expect("valid ip");
        assert!(!is_blocked_ip(&ip, &blacklist), "{allowed} must be allowed");
    }
}

#[test]
fn test_is_blocked_ip_reuses_shared_ssrf_ranges() {
    // MED-15: the local helper used to miss ranges the shared blacklist covers
    // (CGNAT, benchmark nets, TEST-NET, ...). Keep them in sync by construction.
    let blacklist = synapse_common::security::ssrf_blacklist();
    for blocked in ["127.0.0.1", "0.0.0.0", "100.64.0.1", "198.18.0.1", "203.0.113.9", "169.254.169.254"] {
        let ip: IpAddr = blocked.parse().expect("valid ip");
        assert!(is_blocked_ip(&ip, &blacklist), "{blocked} must be blocked");
    }
    let ip: IpAddr = "8.8.8.8".parse().expect("valid ip");
    assert!(!is_blocked_ip(&ip, &blacklist));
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
