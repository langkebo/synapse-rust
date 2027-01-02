use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;

use super::der::{parse_cert, verify_chain};
use super::*;

const LEAF_DER: &[u8] = include_bytes!("../testdata/appattest_leaf.der");
const INTERMEDIATE_DER: &[u8] = include_bytes!("../testdata/appattest_intermediate.der");
const ROOT_DER: &[u8] = include_bytes!("../testdata/appattest_root.der");

const TEAM_ID: &str = "TEAM123456";
const BUNDLE_ID: &str = "com.tjg.ios";
const NONCE: &str = "mock-nonce-1234567890";
const FIXTURE_AUTH_DATA_LEN: usize = 63;

fn fixture_auth_data() -> Vec<u8> {
    let rp_hash = sha256(&[format!("{TEAM_ID}.{BUNDLE_ID}").as_bytes()]);
    let mut auth = Vec::with_capacity(FIXTURE_AUTH_DATA_LEN);
    auth.extend_from_slice(&rp_hash);
    auth.push(0x40);
    auth.extend_from_slice(&0u32.to_be_bytes());
    auth.extend_from_slice(&[0u8; 16]);
    auth.extend_from_slice(&8u16.to_be_bytes());
    auth.extend_from_slice(b"cred-001");
    auth
}

fn cbor_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(0x40 | 25);
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn cbor_text(out: &mut Vec<u8>, text: &str) {
    assert!(text.len() < 24);
    out.push(0x60 | text.len() as u8);
    out.extend_from_slice(text.as_bytes());
}

fn attestation_payload(auth_data: &[u8], leaf: &[u8], intermediate: &[u8], receipt: &[u8]) -> String {
    let mut out = Vec::new();
    out.push(0xa3); // map(3)
    cbor_text(&mut out, "fmt");
    cbor_text(&mut out, "apple-appattest");
    cbor_text(&mut out, "attStmt");
    out.push(0xa2); // map(2)
    cbor_text(&mut out, "x5c");
    out.push(0x82); // array(2)
    cbor_bytes(&mut out, leaf);
    cbor_bytes(&mut out, intermediate);
    cbor_text(&mut out, "receipt");
    cbor_bytes(&mut out, receipt);
    cbor_text(&mut out, "authData");
    cbor_bytes(&mut out, auth_data);
    STANDARD.encode(out)
}

fn config() -> AppAttestConfig {
    AppAttestConfig { team_id: TEAM_ID.to_string(), roots: vec![ROOT_DER.to_vec()] }
}

fn verify_payload(cfg: &AppAttestConfig, payload: &str, nonce: &str, package: &str) -> Result<(), ProviderError> {
    let request = ProviderRequest { platform_group: "ios", attestation: payload, nonce, expected_package: package };
    verify(cfg, &request).map(|_| ())
}

#[test]
fn accepts_valid_app_attestation_and_parses_chain() {
    let auth = fixture_auth_data();
    let payload = attestation_payload(&auth, LEAF_DER, INTERMEDIATE_DER, b"receipt");
    let cfg = config();
    let verified = verify(
        &cfg,
        &ProviderRequest { platform_group: "ios", attestation: &payload, nonce: NONCE, expected_package: BUNDLE_ID },
    )
    .unwrap_or_else(|error| panic!("valid attestation rejected: {error:?}"));
    assert_eq!(verified.package_name, BUNDLE_ID);
}

#[test]
fn rejects_wrong_nonce_and_tampered_auth_data() {
    let auth = fixture_auth_data();
    let payload = attestation_payload(&auth, LEAF_DER, INTERMEDIATE_DER, b"receipt");
    let cfg = config();
    assert_eq!(
        verify_payload(&cfg, &payload, "different-nonce", BUNDLE_ID).err(),
        Some(ProviderError::Invalid("appattest_nonce_mismatch"))
    );
    let mut tampered = auth.clone();
    tampered[32] ^= 0x01;
    let tampered_payload = attestation_payload(&tampered, LEAF_DER, INTERMEDIATE_DER, b"receipt");
    assert!(verify_payload(&cfg, &tampered_payload, NONCE, BUNDLE_ID).is_err());

    let mut rp_tampered = auth;
    rp_tampered[0] ^= 0xff;
    let rp_payload = attestation_payload(&rp_tampered, LEAF_DER, INTERMEDIATE_DER, b"receipt");
    assert_eq!(
        verify_payload(&cfg, &rp_payload, NONCE, BUNDLE_ID).err(),
        Some(ProviderError::Invalid("appattest_rp_id_mismatch"))
    );
}

#[test]
fn rejects_wrong_bundle_or_team_and_untrusted_root() {
    let auth = fixture_auth_data();
    let payload = attestation_payload(&auth, LEAF_DER, INTERMEDIATE_DER, b"receipt");
    let cfg = config();
    assert_eq!(
        verify_payload(&cfg, &payload, NONCE, "com.other.app").err(),
        Some(ProviderError::Invalid("appattest_rp_id_mismatch"))
    );
    let wrong_team = AppAttestConfig { team_id: "TEAM000000".to_string(), roots: vec![ROOT_DER.to_vec()] };
    assert_eq!(
        verify_payload(&wrong_team, &payload, NONCE, BUNDLE_ID).err(),
        Some(ProviderError::Invalid("appattest_rp_id_mismatch"))
    );
    let untrusted = AppAttestConfig { team_id: TEAM_ID.to_string(), roots: vec![LEAF_DER.to_vec()] };
    assert!(matches!(verify_payload(&untrusted, &payload, NONCE, BUNDLE_ID).err(), Some(ProviderError::Invalid(_))));
}

#[test]
fn rejects_non_zero_counter_and_malformed_payload() {
    let mut auth = fixture_auth_data();
    auth[36] = 1;
    let payload = attestation_payload(&auth, LEAF_DER, INTERMEDIATE_DER, b"receipt");
    let cfg = config();
    assert_eq!(
        verify_payload(&cfg, &payload, NONCE, BUNDLE_ID).err(),
        Some(ProviderError::Invalid("appattest_counter_invalid"))
    );
    assert_eq!(
        verify_payload(&cfg, "not-base64!!!", NONCE, BUNDLE_ID).err(),
        Some(ProviderError::Invalid("appattest_payload_invalid_base64"))
    );
    let truncated = STANDARD.encode([0xa1, 0x63, b'f', b'm', b't']);
    assert!(verify_payload(&cfg, &truncated, NONCE, BUNDLE_ID).is_err());
}

#[test]
fn rejects_tampered_signature_and_expired_certificate() {
    let auth = fixture_auth_data();
    let cfg = config();
    let mut leaf = LEAF_DER.to_vec();
    let last = leaf.len() - 1;
    leaf[last] ^= 0x01;
    let tampered = attestation_payload(&auth, &leaf, INTERMEDIATE_DER, b"receipt");
    assert!(verify_payload(&cfg, &tampered, NONCE, BUNDLE_ID).is_err());

    let leaf_cert = parse_cert(LEAF_DER).unwrap_or_else(|error| panic!("parse leaf fixture: {error}"));
    assert!(verify_chain(&leaf_cert, &parse_cert(INTERMEDIATE_DER).unwrap(), &cfg.roots, i64::MAX).is_err());
}

#[test]
fn parses_pem_root_certificates() {
    let b64 = STANDARD.encode(ROOT_DER);
    let pem = format!("-----BEGIN CERTIFICATE-----\n{b64}\n-----END CERTIFICATE-----\n");
    let roots = parse_root_certificates(pem.as_bytes()).unwrap_or_else(|error| panic!("parse pem: {error}"));
    assert_eq!(roots, vec![ROOT_DER.to_vec()]);
    assert_eq!(parse_root_certificates(ROOT_DER).unwrap_or_default(), vec![ROOT_DER.to_vec()]);
}
