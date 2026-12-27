//! `client_access` / TJG-Client-Proof v1 的端到端行为测试。

use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::StatusCode;
use axum::Router;
use base64::Engine;

use hyper::Request;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use synapse_common::config::ClientAccessMode;

use super::with_local_connect_info;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub(super) struct TestInstall {
    pub(super) install_id: String,
    pub(super) key_id: String,
    pub(super) public_key_b64: String,
    pub(super) signing_key: SigningKey,
}

impl TestInstall {
    pub(super) fn new(label: &str) -> Self {
        let digest = Sha256::digest(label.as_bytes());
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&digest);
        bytes[0] &= 0x7f;
        bytes[31] |= 1;
        let signing_key = SigningKey::from_slice(&bytes).expect("valid scalar");
        let point = signing_key.verifying_key().to_sec1_point(false);
        let x = B64.encode(&point.as_bytes()[1..33]);
        let y = B64.encode(&point.as_bytes()[33..65]);
        let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
        let digest = Sha256::digest(canonical.as_bytes());
        let key_id = B64.encode(&digest[..16]);
        Self {
            install_id: format!("install-{label}-{}", rand::random::<u32>()),
            key_id,
            public_key_b64: B64.encode(canonical.as_bytes()),
            signing_key,
        }
    }

    pub(super) fn proof_headers(
        &self,
        method: &str,
        uri: &str,
        token_hash: &str,
        nonce: &str,
        ts_ms: i64,
        include_public_key: bool,
    ) -> Vec<(&'static str, String)> {
        self.proof_headers_with_attestation(method, uri, token_hash, nonce, ts_ms, include_public_key, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn proof_headers_with_attestation(
        &self,
        method: &str,
        uri: &str,
        token_hash: &str,
        nonce: &str,
        ts_ms: i64,
        include_public_key: bool,
        attestation: Option<&str>,
    ) -> Vec<(&'static str, String)> {
        let payload = json!({
            "install_id": self.install_id,
            "key_id": self.key_id,
            "ts": ts_ms,
            "nonce": nonce,
            "method": method,
            "path": uri,
            "token_hash": token_hash,
        });
        let payload_b64 = B64.encode(serde_json::to_vec(&payload).unwrap());
        let base_signing_input = format!(
            "v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.install_id, self.key_id, ts_ms, nonce, method, uri, token_hash
        );
        let signing_input = match attestation.map(str::trim).filter(|value| !value.is_empty()) {
            Some(attestation) => format!("{base_signing_input}\n{}", sha256_hex(attestation)),
            None => base_signing_input,
        };
        let signature: Signature = self.signing_key.sign(signing_input.as_bytes());
        let proof = format!("v1.{payload_b64}.{}", B64.encode(signature.to_bytes()));
        let mut headers = vec![
            ("X-Tjg-Proof-Version", "1".to_string()),
            ("X-Tjg-Install-Id", self.install_id.clone()),
            ("X-Tjg-Key-Id", self.key_id.clone()),
            ("X-Tjg-Timestamp", ts_ms.to_string()),
            ("X-Tjg-Nonce", nonce.to_string()),
            ("X-Tjg-Token-Hash", token_hash.to_string()),
            ("X-Tjg-Proof", proof),
        ];
        if include_public_key {
            headers.push(("X-Tjg-Public-Key", self.public_key_b64.clone()));
        }
        headers
    }
}

pub(super) fn sha256_hex(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    hex::encode(&digest[..])
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

pub(super) fn unique_nonce() -> String {
    let mut bytes = [0u8; 16];
    for (index, slot) in bytes.iter_mut().enumerate() {
        *slot = (index as u8).wrapping_mul(13).wrapping_add(rand::random::<u8>());
    }
    B64.encode(bytes)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn signed_request(
    app: &Router,
    install: &TestInstall,
    method: &str,
    uri: &str,
    token_hash: &str,
    body: Option<Value>,
    bearer: Option<&str>,
    origin: Option<&str>,
    include_public_key: bool,
    fixed_nonce: Option<&str>,
) -> (StatusCode, Value) {
    let nonce = fixed_nonce.map_or_else(unique_nonce, str::to_string);
    let ts = now_ms();
    let headers = install.proof_headers(method, uri, token_hash, &nonce, ts, include_public_key);
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    if let Some(bearer) = bearer {
        builder = builder.header("Authorization", format!("Bearer {bearer}"));
    }
    if let Some(origin) = origin {
        builder = builder.header("Origin", origin);
    }
    let request = if let Some(body) = body {
        builder.header("Content-Type", "application/json").body(Body::from(body.to_string())).unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 2 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, json)
}

pub(super) async fn setup_app_only() -> (Router, synapse_web::routes::state::AppState) {
    super::setup_fresh_test_app_with_raw_config(|config| {
        config.client_access.mode = ClientAccessMode::AppOnly;
    })
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn signed_request_at(
    app: &Router,
    install: &TestInstall,
    method: &str,
    uri: &str,
    token_hash: &str,
    ts_ms: i64,
    bearer: Option<&str>,
    include_public_key: bool,
) -> (StatusCode, Value) {
    let headers = install.proof_headers(method, uri, token_hash, &unique_nonce(), ts_ms, include_public_key);
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    if let Some(bearer) = bearer {
        builder = builder.header("Authorization", format!("Bearer {bearer}"));
    }
    let request = builder.body(Body::empty()).unwrap();
    let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 2 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, json)
}
