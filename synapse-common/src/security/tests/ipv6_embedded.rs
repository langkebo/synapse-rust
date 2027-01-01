use super::*;

#[test]
fn ipv6_embedded_ipv4_variants_are_blacklisted() {
    let blacklist = ssrf_blacklist();
    for addr in ["::127.0.0.1", "64:ff9b::127.0.0.1", "64:ff9b::10.0.0.1", "2002:7f00:0001::1", "2002:0a00:0001::1"] {
        let ip: IpAddr = addr.parse().unwrap();
        assert!(is_ip_in_blacklist(&ip, &blacklist), "{addr} must be blocked");
    }
    for url in ["https://[::127.0.0.1]/x", "https://[64:ff9b::127.0.0.1]/x", "https://[2002:7f00:1::]/x"] {
        let error = check_url_and_resolve(url, &blacklist).expect_err("embedded private IPv4 must be rejected");
        assert!(error.contains("blacklist"), "{url}: {error}");
    }
}

#[test]
fn teredo_and_6to4_literal_urls_are_rejected() {
    let blacklist = ssrf_blacklist();
    for url in ["https://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]/x", "https://[2002:c000:0204::1]/x"] {
        let error = check_url_and_resolve(url, &blacklist).expect_err("transition IPv6 must be rejected");
        assert!(error.contains("blacklist"), "{url}: {error}");
    }
}
