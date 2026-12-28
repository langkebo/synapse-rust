//! 客户端接入中间件自身独立单测（CS-02）：来源、nonce、路由分类、头解析与错误映射。

use axum::http::{HeaderMap, HeaderValue, Method};
use synapse_common::error::{ApiErrorKind, MatrixErrorCode};
use synapse_services::client_access::{
    ClientAccessError, ClientProofError, ProofRouteKind, HEADER_INSTALL_ID, HEADER_NONCE, HEADER_PROOF,
    HEADER_PROOF_VERSION,
};

use super::binding::proof_route_kind;
use super::nonce::validate_nonce_header;
use super::origin::origin_allowed;
use super::proof::{
    client_access_api_error, error_code, is_browser_fallback_path, is_exempt, matrix_code_for, parse_proof_headers,
};

fn headers_with(name: &str, value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::HeaderName::from_bytes(name.as_bytes()).expect("valid header name"),
        HeaderValue::from_str(value).expect("valid header value"),
    );
    headers
}

#[test]
fn origin_without_header_is_allowed_only_when_not_required() {
    let allowed = vec!["https://app.tjg.example".to_string()];
    assert!(origin_allowed(&allowed, &HeaderMap::new(), false));
    assert!(!origin_allowed(&allowed, &HeaderMap::new(), true));
}

#[test]
fn origin_matching_is_case_and_trailing_slash_insensitive() {
    let allowed = vec!["https://app.tjg.example/".to_string(), "https://TJG.example".to_string()];
    assert!(origin_allowed(&allowed, &headers_with("origin", "https://app.tjg.example"), false));
    assert!(origin_allowed(&allowed, &headers_with("origin", "  https://tjg.example/  "), false));
    assert!(!origin_allowed(&allowed, &headers_with("origin", "https://evil.example"), false));
    assert!(!origin_allowed(&[], &headers_with("origin", "https://app.tjg.example"), false));
}

#[test]
fn nonce_header_is_fast_validated_before_service_layer() {
    assert!(validate_nonce_header(Some("abcdefghijklmnop")).is_ok());
    assert!(validate_nonce_header(Some(&"a".repeat(64))).is_ok());
    assert!(validate_nonce_header(None).is_err());
    assert!(validate_nonce_header(Some("short")).is_err());
    assert!(validate_nonce_header(Some(&"a".repeat(65))).is_err());
    assert!(validate_nonce_header(Some("not/base64url+value")).is_err());
}

#[test]
fn route_kind_classifies_refresh_anonymous_and_access() {
    assert!(matches!(proof_route_kind(&Method::POST, "/_matrix/client/v3/refresh"), ProofRouteKind::Refresh));
    assert!(matches!(proof_route_kind(&Method::GET, "/_matrix/client/v3/refresh"), ProofRouteKind::Access));
    assert!(matches!(proof_route_kind(&Method::POST, "/_matrix/client/v3/login"), ProofRouteKind::Anonymous));
    assert!(matches!(proof_route_kind(&Method::POST, "/_matrix/client/r0/register"), ProofRouteKind::Anonymous));
    assert!(matches!(
        proof_route_kind(&Method::POST, "/_matrix/client/v3/account/password"),
        ProofRouteKind::Anonymous
    ));
    assert!(matches!(proof_route_kind(&Method::POST, "/_synapse/admin/v1/register"), ProofRouteKind::Anonymous));
    assert!(matches!(proof_route_kind(&Method::GET, "/_matrix/client/v3/account/guest"), ProofRouteKind::Anonymous));
    assert!(matches!(proof_route_kind(&Method::POST, "/_matrix/client/v3/account/deactivate"), ProofRouteKind::Access));
    assert!(matches!(proof_route_kind(&Method::GET, "/_matrix/client/v3/sync"), ProofRouteKind::Access));
}

#[test]
fn route_kind_matches_shared_contract_fixture() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../../docs/contracts/fixtures/tjg-client-proof-v1-routes.json"))
            .expect("routes fixture must be valid json");
    for path in fixture["anonymous_paths"].as_array().expect("anonymous_paths must be an array") {
        let path = path.as_str().expect("anonymous path must be a string");
        assert!(
            matches!(proof_route_kind(&Method::GET, path), ProofRouteKind::Anonymous),
            "{path} must be classified as Anonymous"
        );
    }
    for path in fixture["non_anonymous_examples"].as_array().expect("non_anonymous_examples must be an array") {
        let path = path.as_str().expect("non-anonymous path must be a string");
        assert!(
            matches!(proof_route_kind(&Method::GET, path), ProofRouteKind::Access),
            "{path} must be classified as Access"
        );
    }
}

#[test]
fn exempt_routes_skip_proof_verification() {
    for path in [
        "/health",
        "/_matrix/client/versions",
        "/_matrix/client/v3/versions",
        "/.well-known/matrix/client",
        "/_matrix/federation/v1/version",
        "/_matrix/key/v2/server",
        "/_synapse/worker/ping",
        "/_matrix/client/v3/appservice/user",
        "/_matrix/client/v3/appservice/alias",
        "/_matrix/client/v1/appservice/fed_proxy",
        "/_matrix/client/v1/user/@alice:example.com/appservice",
        "/_matrix/app/v1/ping",
    ] {
        assert!(is_exempt(path), "{path} should be exempt");
    }
    assert!(!is_exempt("/_matrix/client/v3/sync"));
    assert!(!is_exempt("/_matrix/client/v3/login"));
    assert!(!is_exempt("/_matrix/client/v1/user/@alice:example.com/profile"));
}

#[test]
fn browser_fallback_paths_are_detected() {
    for path in [
        "/_matrix/static/client/login",
        "/_matrix/static/client/login/",
        "/_matrix/static/client/login/index.html",
        "/_matrix/client/v3/fallback/web",
    ] {
        assert!(is_browser_fallback_path(path), "{path} should be browser fallback");
    }
    assert!(!is_browser_fallback_path("/_matrix/client/v3/sync"));
    assert!(!is_browser_fallback_path("/_matrix/client/v3/fallback/other"));
}

#[test]
fn proof_headers_are_trimmed_and_empty_values_ignored() {
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_PROOF_VERSION, HeaderValue::from_static("  v1  "));
    headers.insert(HEADER_INSTALL_ID, HeaderValue::from_static("install-1"));
    headers.insert(HEADER_NONCE, HeaderValue::from_static("   "));
    headers.insert(HEADER_PROOF, HeaderValue::from_static("v1.payload.signature"));
    let parsed = parse_proof_headers(&headers);
    assert_eq!(parsed.version.as_deref(), Some("v1"));
    assert_eq!(parsed.install_id.as_deref(), Some("install-1"));
    assert_eq!(parsed.nonce, None);
    assert_eq!(parsed.proof.as_deref(), Some("v1.payload.signature"));
    assert_eq!(parsed.key_id, None);
    assert_eq!(parsed.public_key, None);
}

#[test]
fn proof_errors_map_to_protocol_matrix_codes() {
    assert!(matches!(
        matrix_code_for(&ClientProofError::ProofRequired("missing".into())),
        MatrixErrorCode::ClientProofRequired
    ));
    assert!(matches!(matrix_code_for(&ClientProofError::Replay), MatrixErrorCode::ClientProofReplay));
    assert!(matches!(matrix_code_for(&ClientProofError::Forbidden("origin".into())), MatrixErrorCode::ClientForbidden));
    assert!(matches!(matrix_code_for(&ClientProofError::Revoked), MatrixErrorCode::ClientRevoked));
    assert!(matches!(
        matrix_code_for(&ClientProofError::AttestationRequired),
        MatrixErrorCode::ClientAttestationRequired
    ));
    assert!(matches!(
        matrix_code_for(&ClientProofError::AttestationUnavailable),
        MatrixErrorCode::ClientAttestationUnavailable
    ));
    assert_eq!(ClientProofError::AttestationUnavailable.status_code(), 503);
    assert!(matches!(matrix_code_for(&ClientProofError::BindingMismatch), MatrixErrorCode::ClientBindingMismatch));
}

#[test]
fn api_error_status_maps_proof_required_to_401_and_others_to_403() {
    let unauthorized =
        client_access_api_error(ClientAccessError::Proof(ClientProofError::ProofRequired("missing".into())));
    assert!(matches!(unauthorized.kind, ApiErrorKind::Unauthorized));
    assert!(matches!(unauthorized.code, MatrixErrorCode::ClientProofRequired));

    let forbidden = client_access_api_error(ClientAccessError::Proof(ClientProofError::Forbidden("origin".into())));
    assert!(matches!(forbidden.kind, ApiErrorKind::Forbidden));
    assert!(matches!(forbidden.code, MatrixErrorCode::ClientForbidden));

    let internal = client_access_api_error(ClientAccessError::Internal("db down".into()));
    assert!(matches!(internal.kind, ApiErrorKind::Internal));
    assert!(matches!(internal.code, MatrixErrorCode::Unknown));
}

#[test]
fn error_code_and_text_cover_internal_errors() {
    let error = ClientAccessError::Internal("storage unavailable".into());
    assert_eq!(error_code(&error), "M_UNKNOWN");
    assert_eq!(super::proof::error_text(&error), "storage unavailable");
    let proof_error = ClientAccessError::Proof(ClientProofError::Revoked);
    assert_eq!(error_code(&proof_error), "M_CLIENT_REVOKED");
    assert!(super::proof::error_text(&proof_error).contains("revoked"));
}

fn percent_encode_pem(pem: &str) -> String {
    let mut encoded = String::new();
    for byte in pem.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn mtls_config() -> synapse_common::config::ClientAccessConfig {
    synapse_common::config::ClientAccessConfig {
        require_mtls: true,
        mtls_trusted_proxies: vec!["10.0.0.0/8".to_string(), "127.0.0.1".to_string()],
        ..synapse_common::config::ClientAccessConfig::default()
    }
}

#[test]
fn mtls_requires_trusted_gateway_and_forwarded_certificate() {
    let config = mtls_config();
    let peer = Some("10.1.2.3:4433".parse().expect("peer addr"));
    let untrusted_peer = Some("192.168.1.10:4433".parse().expect("peer addr"));
    let pem = "-----BEGIN CERTIFICATE-----\nZmFrZS1kZXItY2VydA==\n-----END CERTIFICATE-----";

    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-client-cert", HeaderValue::from_str(&percent_encode_pem(pem)).expect("header"));
    assert!(super::mtls::mtls_verified(&config, &headers, peer));
    assert!(!super::mtls::mtls_verified(&config, &headers, untrusted_peer));
    assert!(!super::mtls::mtls_verified(&config, &headers, None));

    let mut xfcc = HeaderMap::new();
    xfcc.insert(
        "x-forwarded-client-cert",
        HeaderValue::from_str(&format!("Hash=abc;Cert=\"{}\";Subject=\"CN=client\"", percent_encode_pem(pem)))
            .expect("header"),
    );
    assert!(super::mtls::mtls_verified(&config, &xfcc, peer));

    let mut invalid = HeaderMap::new();
    invalid.insert("x-forwarded-client-cert", HeaderValue::from_static("not-a-certificate"));
    assert!(!super::mtls::mtls_verified(&config, &invalid, peer));
    assert!(!super::mtls::mtls_verified(&config, &HeaderMap::new(), peer));
}

#[test]
fn mtls_fingerprint_allowlist_matches_certificate_der_sha256() {
    use sha2::{Digest, Sha256};

    let mut config = mtls_config();
    let peer = Some("127.0.0.1:8443".parse().expect("peer addr"));
    // HTTP 头不能携带裸换行，网关透传时会对 PEM 做百分号编码（如 nginx `$ssl_client_escaped_cert`）。
    let encoded_pem = "-----BEGIN%20CERTIFICATE-----%0AZmFrZS1kZXItY2VydA%3D%3D%0A-----END%20CERTIFICATE-----";
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-client-cert", HeaderValue::from_static(encoded_pem));

    let digest = Sha256::digest(b"fake-der-cert");
    let fingerprint = digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    config.mtls_allowed_cert_sha256 = vec![fingerprint.to_uppercase()];
    assert!(super::mtls::mtls_verified(&config, &headers, peer));

    config.mtls_allowed_cert_sha256 = vec!["0".repeat(64)];
    assert!(!super::mtls::mtls_verified(&config, &headers, peer));
}

#[test]
fn mtls_proxy_chain_requires_every_intermediate_proxy_trusted() {
    let encoded_pem = "-----BEGIN%20CERTIFICATE-----%0AZmFrZS1kZXItY2VydA%3D%3D%0A-----END%20CERTIFICATE-----";
    let peer = Some("10.9.9.9:8443".parse().expect("peer addr"));
    let build = |xff: Option<&str>| {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-client-cert", HeaderValue::from_static(encoded_pem));
        if let Some(xff) = xff {
            headers.insert("x-forwarded-for", HeaderValue::from_str(xff).expect("xff header"));
        }
        headers
    };

    let single = mtls_config();
    assert!(super::mtls::mtls_verified(&single, &build(None), peer));
    assert!(super::mtls::mtls_verified(&single, &build(Some("203.0.113.7")), peer));
    assert!(!super::mtls::mtls_verified(&single, &build(Some("203.0.113.7, 10.1.0.5")), peer));

    let mut multi = mtls_config();
    multi.mtls_trusted_proxy_hops = 2;
    assert!(!super::mtls::mtls_verified(&multi, &build(None), peer), "multi-hop requires chain header");
    assert!(super::mtls::mtls_verified(&multi, &build(Some("203.0.113.7, 10.1.0.5")), peer));
    assert!(!super::mtls::mtls_verified(&multi, &build(Some("203.0.113.7, 192.168.1.5")), peer));
    assert!(!super::mtls::mtls_verified(&multi, &build(Some("203.0.113.7")), peer));
    assert!(!super::mtls::mtls_verified(&multi, &build(Some("198.51.100.9, 203.0.113.7, 10.1.0.5")), peer));
    assert!(!super::mtls::mtls_verified(&multi, &build(Some("10.2.0.5, 10.1.0.5")), peer));
    assert!(!super::mtls::mtls_verified(&multi, &build(Some("unknown, 10.1.0.5")), peer));
}

#[test]
fn mobile_platform_header_defers_missing_mtls_to_client_proof() {
    assert!(super::mtls::mobile_proof_platform(&headers_with("x-tjg-platform", "android")));
    assert!(super::mtls::mobile_proof_platform(&headers_with("x-tjg-platform", "ios")));
    assert!(super::mtls::mobile_proof_platform(&headers_with("x-tjg-platform", "iPhone")));
    assert!(!super::mtls::mobile_proof_platform(&headers_with("x-tjg-platform", "macos")));
    assert!(!super::mtls::mobile_proof_platform(&headers_with("x-tjg-platform", "windows")));
    assert!(!super::mtls::mobile_proof_platform(&headers_with("x-tjg-platform", "linux")));
    assert!(!super::mtls::mobile_proof_platform(&headers_with("x-tjg-platform", "unknown")));
    assert!(!super::mtls::mobile_proof_platform(&HeaderMap::new()));
}

#[test]
fn mtls_mode_rejection_matrix_distinguishes_optional_and_required() {
    use synapse_common::config::MtlsMode;

    use super::mtls::{mtls_rejection, MtlsStatus};

    assert_eq!(mtls_rejection(MtlsMode::Off, MtlsStatus::Missing), None);
    assert_eq!(mtls_rejection(MtlsMode::Off, MtlsStatus::Invalid), None);
    assert_eq!(mtls_rejection(MtlsMode::Optional, MtlsStatus::Missing), None);
    assert_eq!(mtls_rejection(MtlsMode::Optional, MtlsStatus::Verified), None);
    assert_eq!(mtls_rejection(MtlsMode::Optional, MtlsStatus::Invalid).map(|(reason, _)| reason), Some("mtls_invalid"));
    assert_eq!(
        mtls_rejection(MtlsMode::Required, MtlsStatus::Missing).map(|(reason, _)| reason),
        Some("mtls_required")
    );
    assert_eq!(mtls_rejection(MtlsMode::Required, MtlsStatus::Invalid).map(|(reason, _)| reason), Some("mtls_invalid"));
    assert_eq!(mtls_rejection(MtlsMode::Required, MtlsStatus::Verified), None);
}

#[test]
fn mtls_allowed_forwarder_identity_checks_xfcc_by() {
    let encoded_pem = "-----BEGIN%20CERTIFICATE-----%0AZmFrZS1kZXItY2VydA%3D%3D%0A-----END%20CERTIFICATE-----";
    let peer = Some("10.1.2.3:4433".parse().expect("peer addr"));
    let mut config = mtls_config();
    config.mtls_allowed_forwarder_identities = vec!["spiffe://cluster.local/ns/edge/sa/nginx".to_string()];
    let build = |by: Option<&str>| {
        let mut headers = HeaderMap::new();
        let value = match by {
            Some(by) => format!("By=\"{by}\";Cert=\"{encoded_pem}\""),
            None => format!("Cert=\"{encoded_pem}\""),
        };
        headers.insert("x-forwarded-client-cert", HeaderValue::from_str(&value).expect("xfcc header"));
        headers
    };
    assert!(super::mtls::mtls_verified(&config, &build(Some("spiffe://cluster.local/ns/edge/sa/nginx")), peer));
    assert!(!super::mtls::mtls_verified(&config, &build(Some("spiffe://evil/proxy")), peer));
    assert!(!super::mtls::mtls_verified(&config, &build(None), peer));
}
