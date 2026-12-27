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
fn origin_without_header_is_allowed_for_native_clients() {
    let allowed = vec!["https://app.tjg.example".to_string()];
    assert!(origin_allowed(&allowed, &HeaderMap::new()));
}

#[test]
fn origin_matching_is_case_and_trailing_slash_insensitive() {
    let allowed = vec!["https://app.tjg.example/".to_string(), "https://TJG.example".to_string()];
    assert!(origin_allowed(&allowed, &headers_with("origin", "https://app.tjg.example")));
    assert!(origin_allowed(&allowed, &headers_with("origin", "  https://tjg.example/  ")));
    assert!(!origin_allowed(&allowed, &headers_with("origin", "https://evil.example")));
    assert!(!origin_allowed(&[], &headers_with("origin", "https://app.tjg.example")));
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
    assert!(matches!(proof_route_kind(&Method::GET, "/_matrix/client/v3/sync"), ProofRouteKind::Access));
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
    ] {
        assert!(is_exempt(path), "{path} should be exempt");
    }
    assert!(!is_exempt("/_matrix/client/v3/sync"));
    assert!(!is_exempt("/_matrix/client/v3/login"));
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
