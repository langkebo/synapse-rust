use super::*;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::SigningKey;

fn make_key() -> (SigningKey, String, String) {
    let signing_key = SigningKey::from_slice(&[7u8; 32]).expect("valid scalar");
    let public = signing_key.verifying_key().to_sec1_point(false);
    let x = URL_SAFE_NO_PAD.encode(&public.as_bytes()[1..33]);
    let y = URL_SAFE_NO_PAD.encode(&public.as_bytes()[33..65]);
    let jwk = format!(r#"{{"kty":"EC","crv":"P-256","x":"{x}","y":"{y}"}}"#);
    let (key_id, canonical, _) = parse_public_key_jwk(&jwk).expect("jwk");
    (signing_key, key_id, canonical)
}

struct ProofInput<'a> {
    install_id: &'a str,
    key_id: &'a str,
    ts: i64,
    nonce: &'a str,
    method: &'a str,
    path: &'a str,
    token_hash: &'a str,
}

fn headers_for(
    key: &SigningKey,
    key_id: String,
    nonce: &str,
    method: &str,
    path: &str,
    attestation: Option<&str>,
    token_hash_header: Option<&str>,
) -> ClientProofHeaders {
    let proof = sign_with_attestation(
        key,
        &ProofInput {
            install_id: "install-1",
            key_id: &key_id,
            ts: 1_790_000_000_000,
            nonce,
            method,
            path,
            token_hash: "anonymous",
        },
        attestation,
    );
    ClientProofHeaders {
        version: Some("1".into()),
        install_id: Some("install-1".into()),
        key_id: Some(key_id),
        timestamp: Some("1790000000000".into()),
        nonce: Some(nonce.into()),
        token_hash: token_hash_header.map(str::to_string),
        public_key: None,
        proof: Some(proof),
        attestation: attestation.map(str::to_string),
        platform: None,
    }
}

fn sign_with_attestation(signing_key: &SigningKey, input: &ProofInput<'_>, attestation: Option<&str>) -> String {
    let payload = ProofPayload {
        install_id: input.install_id.to_string(),
        key_id: input.key_id.to_string(),
        ts: input.ts,
        nonce: input.nonce.to_string(),
        method: input.method.to_string(),
        path: input.path.to_string(),
        token_hash: input.token_hash.to_string(),
    };
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
    let base_signing_input = format!(
        "v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        input.install_id, input.key_id, input.ts, input.nonce, input.method, input.path, input.token_hash
    );
    let signing_input = match attestation {
        Some(attestation) => format!("{base_signing_input}\n{}", sha256_hex(attestation)),
        None => base_signing_input,
    };
    let sig: Signature = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    format!("v1.{payload_b64}.{sig_b64}")
}

#[test]
fn binds_attestation_digest_into_signature() {
    let (key, key_id, jwk) = make_key();
    let mut headers = headers_for(
        &key,
        key_id,
        "abcdefghijklmnop1234",
        "GET",
        "/_matrix/client/v3/login",
        Some("device-attestation"),
        Some("anonymous"),
    );
    assert!(verify_proof_headers(
        &headers,
        &jwk,
        "anonymous",
        "GET",
        "/_matrix/client/v3/login",
        60,
        1_790_000_000_000
    )
    .is_ok());
    headers.attestation = Some("tampered-attestation".into());
    let error =
        verify_proof_headers(&headers, &jwk, "anonymous", "GET", "/_matrix/client/v3/login", 60, 1_790_000_000_000)
            .expect_err("attestation swap must invalidate signature");
    assert!(matches!(error, ClientProofError::ProofRequired(_)));
}

#[test]
fn verifies_valid_v1_proof() {
    let (key, key_id, jwk) = make_key();
    let headers = headers_for(
        &key,
        key_id.clone(),
        "abcdefghijklmnop1234",
        "POST",
        "/_matrix/client/v3/sync?timeout=1",
        None,
        Some("anonymous"),
    );
    let verified = verify_proof_headers(
        &headers,
        &jwk,
        "anonymous",
        "POST",
        "/_matrix/client/v3/sync?timeout=1",
        60,
        1_790_000_000_500,
    )
    .expect("valid proof");
    assert_eq!(verified.install_id, "install-1");
    assert_eq!(verified.key_id, key_id);
}

#[test]
fn rejects_tampered_proof_and_stale_timestamp() {
    let (key, key_id, jwk) = make_key();
    let mut headers =
        headers_for(&key, key_id, "abcdefghijklmnop1234", "GET", "/_matrix/client/v3/sync", None, Some("anonymous"));
    assert!(verify_proof_headers(&headers, &jwk, "anonymous", "GET", "/_matrix/client/v3/sync", 60, 1_790_000_000_000)
        .is_ok());
    assert!(verify_proof_headers(&headers, &jwk, "anonymous", "GET", "/_matrix/client/v3/sync", 60, 1_790_000_200_000)
        .is_err());
    headers.proof = Some("v1.bad.sig".into());
    assert!(verify_proof_headers(&headers, &jwk, "anonymous", "GET", "/_matrix/client/v3/sync", 60, 1_790_000_000_000)
        .is_err());
}

#[test]
fn missing_token_hash_header_is_rejected_as_proof_required() {
    let (key, key_id, jwk) = make_key();
    let headers = headers_for(&key, key_id, "abcdefghijklmnop1234", "GET", "/_matrix/client/v3/sync", None, None);
    let error =
        verify_proof_headers(&headers, &jwk, "anonymous", "GET", "/_matrix/client/v3/sync", 60, 1_790_000_000_000)
            .expect_err("missing X-Tjg-Token-Hash must be rejected");
    assert_eq!(error.code(), "M_CLIENT_PROOF_REQUIRED");
}

#[test]
fn shared_fixture_vectors_match_protocol_contract() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../../docs/contracts/fixtures/tjg-client-proof-v1-vectors.json"))
            .expect("fixture json");
    let jwk = fixture["test_key"]["canonical_public_jwk"].as_str().expect("canonical jwk");
    let expected_key_id = fixture["test_key"]["key_id"].as_str().expect("key id");
    assert_eq!(fixture["test_key"]["key_id"].as_str(), Some(key_id_for_jwk(jwk).expect("key id").as_str()));
    let vectors = fixture["vectors"].as_array().expect("vectors");
    assert!(vectors.len() >= 9);
    for vector in vectors {
        let name = vector["name"].as_str().expect("name");
        let raw_headers = &vector["headers"];
        let header = |key: &str| raw_headers.get(key).and_then(Value::as_str).map(str::to_string);
        let headers = ClientProofHeaders {
            version: header("X-Tjg-Proof-Version"),
            install_id: header("X-Tjg-Install-Id"),
            key_id: header("X-Tjg-Key-Id"),
            timestamp: header("X-Tjg-Timestamp"),
            nonce: header("X-Tjg-Nonce"),
            token_hash: header("X-Tjg-Token-Hash"),
            public_key: header("X-Tjg-Public-Key"),
            proof: header("X-Tjg-Proof"),
            attestation: None,
            platform: None,
        };
        let verify = &vector["verify"];
        let expected_token_hash = verify["expected_token_hash"].as_str().expect("expected token hash");
        let result = verify_proof_headers(
            &headers,
            verify["public_key_jwk"].as_str().expect("jwk"),
            expected_token_hash,
            verify["method"].as_str().expect("method"),
            verify["path"].as_str().expect("path"),
            verify["max_clock_skew_seconds"].as_i64().expect("skew"),
            verify["now_ms"].as_i64().expect("now"),
        );
        let expected = &vector["expected"];
        if expected["valid"].as_bool() == Some(true) {
            let verified = result.unwrap_or_else(|error| panic!("{name}: expected valid, got {}", error.code()));
            assert_eq!(verified.key_id, expected_key_id, "{name}");
            assert_eq!(verified.token_hash, expected_token_hash, "{name}");
        } else {
            let error = result.expect_err(&format!("{name}: expected rejection, got ok"));
            assert_eq!(error.code(), expected["matrix_code"].as_str().expect("matrix code"), "{name}");
        }
        let payload_part = headers.proof.as_deref().expect("proof").split('.').nth(1).expect("payload");
        let payload: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload_part).expect("b64")).expect("payload json");
        assert_eq!(payload["install_id"].as_str(), headers.install_id.as_deref(), "{name}");
        assert_eq!(payload["nonce"].as_str(), headers.nonce.as_deref(), "{name}");
        assert_eq!(payload["ts"].as_i64().map(|ts| ts.to_string()), headers.timestamp, "{name}");
    }
}

#[test]
fn shared_contract_source_matches_rust_headers_and_error_codes() {
    let contract: Value = serde_json::from_str(include_str!("../../../../docs/contracts/client-access-contract.json"))
        .expect("contract source json");
    let headers = &contract["headers"];
    let header = |key: &str| headers[key].as_str().expect("header value");
    assert_eq!(header("proof_version"), crate::client_access::proof::HEADER_PROOF_VERSION);
    assert_eq!(header("install_id"), crate::client_access::proof::HEADER_INSTALL_ID);
    assert_eq!(header("key_id"), crate::client_access::proof::HEADER_KEY_ID);
    assert_eq!(header("timestamp"), crate::client_access::proof::HEADER_TIMESTAMP);
    assert_eq!(header("nonce"), crate::client_access::proof::HEADER_NONCE);
    assert_eq!(header("token_hash"), crate::client_access::proof::HEADER_TOKEN_HASH);
    assert_eq!(header("public_key"), crate::client_access::proof::HEADER_PUBLIC_KEY);
    assert_eq!(header("proof"), crate::client_access::proof::HEADER_PROOF);
    assert_eq!(header("attestation"), crate::client_access::proof::HEADER_ATTESTATION);
    assert_eq!(header("platform"), crate::client_access::proof::HEADER_PLATFORM);
    assert_eq!(header("key_backing"), crate::client_access::proof::HEADER_KEY_BACKING);
    assert_eq!(contract["anonymous_token_hash"].as_str(), Some(crate::client_access::proof::ANONYMOUS_TOKEN_HASH));
    let contract_codes: Vec<&str> =
        contract["error_codes"].as_object().expect("error codes").values().filter_map(|v| v["code"].as_str()).collect();
    let rust_codes: Vec<&str> = [
        crate::client_access::proof::ClientProofError::ProofRequired(String::new()),
        crate::client_access::proof::ClientProofError::Replay,
        crate::client_access::proof::ClientProofError::Forbidden(String::new()),
        crate::client_access::proof::ClientProofError::Revoked,
        crate::client_access::proof::ClientProofError::AttestationRequired,
        crate::client_access::proof::ClientProofError::AttestationUnavailable,
        crate::client_access::proof::ClientProofError::BindingMismatch,
    ]
    .iter()
    .map(crate::client_access::proof::ClientProofError::code)
    .collect();
    let mut contract_codes = contract_codes;
    let mut rust_codes = rust_codes;
    contract_codes.sort_unstable();
    rust_codes.sort_unstable();
    assert_eq!(contract_codes, rust_codes);
}
