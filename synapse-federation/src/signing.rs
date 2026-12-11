use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::Value;
use synapse_common::canonical_json;
use synapse_common::pdu::event_id_is_a_pdu_field;
use synapse_common::redaction::redact_event;
use synapse_common::secure_compare;
use synapse_common::CanonicalEvent;

const MAX_PDU_SIZE_BYTES: usize = 65536;
const MAX_EVENT_KEYS: usize = 100;
const MAX_CONTENT_KEYS: usize = 100;
const MAX_STRING_LENGTH: usize = 65536;

/// See [`canonical_federation_request_bytes`.
pub fn canonical_federation_request_bytes(
    method: &str,
    uri: &str,
    origin: &str,
    destination: &str,
    content: Option<&Value>,
) -> Result<Vec<u8>, synapse_common::CanonicalJsonError> {
    let mut obj = serde_json::Map::new();
    obj.insert("method".to_string(), Value::String(method.to_string()));
    obj.insert("uri".to_string(), Value::String(uri.to_string()));
    obj.insert("origin".to_string(), Value::String(origin.to_string()));
    obj.insert("destination".to_string(), Value::String(destination.to_string()));
    if let Some(content) = content {
        obj.insert("content".to_string(), content.clone());
    }
    Ok(canonical_json(&Value::Object(obj))?.into_bytes())
}

/// See [`sign_json`.
pub fn sign_json(server_name: &str, key_id: &str, secret_key_base64: &str, value: &mut Value) -> Result<(), String> {
    let canonical = CanonicalEvent::from_event(value).map_err(|e| format!("Canonical JSON error: {e}"))?;
    sign_json_with_canonical(server_name, key_id, secret_key_base64, value, &canonical)
}

/// Sign using a pre-computed [`CanonicalEvent`]. Avoids re-sorting and
/// re-serializing the event when the canonical form is already known
/// (e.g. in `sign_and_hash_event` where the content hash was just computed).
pub fn sign_json_with_canonical(
    server_name: &str,
    key_id: &str,
    secret_key_base64: &str,
    value: &mut Value,
    canonical: &synapse_common::CanonicalEvent,
) -> Result<(), String> {
    let unsigned = canonical.canonical_bytes();

    let secret_bytes: [u8; 32] = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(secret_key_base64)
        .map_err(|e| format!("Invalid secret key base64: {e}"))?
        .try_into()
        .map_err(|_| "Secret key must be 32 bytes".to_string())?;

    let signing_key = SigningKey::from_bytes(&secret_bytes);
    let signature = signing_key.sign(unsigned);
    let sig_b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(signature.to_bytes());

    let signatures = value
        .as_object_mut()
        .ok_or_else(|| "Value must be a JSON object".to_string())?
        .entry("signatures")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));

    let server_sigs = signatures
        .as_object_mut()
        .ok_or_else(|| "signatures must be a JSON object".to_string())?
        .entry(server_name.to_string())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));

    server_sigs
        .as_object_mut()
        .ok_or_else(|| "Server signatures must be a JSON object".to_string())?
        .insert(key_id.to_string(), Value::String(sig_b64));

    Ok(())
}

/// Computes the Matrix event **content hash** (`hashes.sha256`).
///
/// This is the hash of the *unredacted* event, matching upstream Synapse
/// `synapse/crypto/event_signing.py::compute_content_hash` (release-v1.161):
/// remove `age_ts`, `unsigned`, `signatures`, `hashes`, `outlier` and
/// `destinations`, encode the rest as Matrix canonical JSON, SHA-256 it, and
/// encode the digest as unpadded standard Base64.
///
/// Redaction is **not** part of this computation — upstream applies it to the
/// signature material instead (`compute_event_signature`).  The previous
/// implementation redacted first, which produced a `hashes.sha256` that no
/// remote server could reproduce; it was replaced as part of the U-13 fix.
pub fn compute_event_content_hash(event: &Value) -> Option<String> {
    let mut stripped = event.clone();
    let obj = stripped.as_object_mut()?;
    for key in ["age_ts", "unsigned", "signatures", "hashes", "outlier", "destinations"] {
        obj.remove(key);
    }
    let canonical = canonical_json(&stripped).ok()?;
    use sha2::Digest;
    let hash = sha2::Sha256::digest(canonical.as_bytes());
    Some(base64::engine::general_purpose::STANDARD_NO_PAD.encode(hash))
}

/// See [`verify_event_content_hash`.
pub fn verify_event_content_hash(event: &Value) -> Result<(), String> {
    let hashes =
        event.get("hashes").and_then(|h| h.as_object()).ok_or_else(|| "Event missing hashes field".to_string())?;

    let sha256_hash =
        hashes.get("sha256").and_then(|h| h.as_str()).ok_or_else(|| "Event missing sha256 hash".to_string())?;

    let computed =
        compute_event_content_hash(event).ok_or_else(|| "Failed to compute event content hash".to_string())?;

    // P3-03: constant-time comparison to avoid leaking hash bytes via timing.
    if !secure_compare(&computed, sha256_hash) {
        return Err(format!("Event content hash mismatch: expected {sha256_hash}, computed {computed}"));
    }

    Ok(())
}

/// See [`check_pdu_size_limits`.
pub fn check_pdu_size_limits(event: &Value) -> Result<(), String> {
    let event_json = serde_json::to_string(event).map_err(|e| format!("Failed to serialize event: {e}"))?;

    if event_json.len() > MAX_PDU_SIZE_BYTES {
        return Err(format!("Event too large: {} bytes (max {})", event_json.len(), MAX_PDU_SIZE_BYTES));
    }

    if let Some(obj) = event.as_object() {
        if obj.len() > MAX_EVENT_KEYS {
            return Err(format!("Event has too many top-level keys: {} (max {})", obj.len(), MAX_EVENT_KEYS));
        }
    }

    if let Some(content) = event.get("content").and_then(|c| c.as_object()) {
        if content.len() > MAX_CONTENT_KEYS {
            return Err(format!("Event content has too many keys: {} (max {})", content.len(), MAX_CONTENT_KEYS));
        }
    }

    check_string_depth(event, 0)
}

fn check_string_depth(value: &Value, depth: usize) -> Result<(), String> {
    if depth > 20 {
        return Err("Event nesting too deep".to_string());
    }

    match value {
        Value::String(s) => {
            if s.len() > MAX_STRING_LENGTH {
                return Err(format!("String value too long: {} bytes (max {})", s.len(), MAX_STRING_LENGTH));
            }
        }
        Value::Array(arr) => {
            if arr.len() > 1000 {
                return Err(format!("Array too long: {} (max 1000)", arr.len()));
            }
            for v in arr {
                check_string_depth(v, depth + 1)?;
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if k.len() > MAX_STRING_LENGTH {
                    return Err(format!("Object key too long: {} bytes", k.len()));
                }
                check_string_depth(v, depth + 1)?;
            }
        }
        _ => {}
    }

    Ok(())
}

/// See [`check_event_federate`.
pub fn check_event_federate(room_create_event: &Value) -> bool {
    room_create_event.get("content").and_then(|c| c.get("m.federate")).and_then(|f| f.as_bool()).unwrap_or(true)
}

/// The exact bytes that are **signed and verified** for a PDU.
///
/// Upstream reference (element-hq/synapse release-v1.161
/// `synapse/crypto/event_signing.py::compute_event_signature`):
/// `redact_event_dict(room_version, event_dict)`, then pop `age_ts`, then pop
/// `unsigned`.
///
/// Two details are protocol, not style:
///
/// * the **redaction** step is applied to what is signed, so an event whose
///   content redaction clears (an `m.room.message` body) signs a different byte
///   string than its unredacted form;
/// * `event_id` is dropped for v3+.  A v3+ federated PDU carries no `event_id`
///   at all (spec room v3 "Event format"), so a signature that covered one could
///   never be reproduced by a receiver — which is exactly how the previous
///   verifier (which canonicalised the raw dict) and the previous signer (which
///   did not redact) both diverged from upstream.
///
/// `signatures` is retained by redaction; both the signer and the verifier strip
/// it afterwards via [`CanonicalEvent::from_event`].  `origin` is retained for
/// v1–v10 and dropped by redaction for v11+, also matching upstream.
///
/// **One implementation, two callers**: `sign_and_hash_event` and every PDU
/// signature verifier must use this function.  Re-deriving the material at a
/// verification site is what made our own signatures unverifiable.
pub fn signature_material(room_version: &str, event: &Value) -> Result<Value, String> {
    let mut material =
        redact_event(room_version, event).map_err(|e| format!("Failed to redact event for signature material: {e}"))?;
    if let Some(obj) = material.as_object_mut() {
        obj.remove("age_ts");
        obj.remove("unsigned");
        if !event_id_is_a_pdu_field(room_version) {
            obj.remove("event_id");
        }
    }
    Ok(material)
}

/// The canonical bytes a PDU signature covers: [`signature_material`] run
/// through the same `CanonicalEvent` the signer uses, so signing and verifying
/// cannot drift apart.
pub fn signature_material_bytes(room_version: &str, event: &Value) -> Result<Vec<u8>, String> {
    let material = signature_material(room_version, event)?;
    let canonical = CanonicalEvent::from_event(&material)
        .map_err(|e| format!("Canonical JSON error for signature material: {e}"))?;
    Ok(canonical.canonical_bytes().to_vec())
}

/// Sign and hash a locally-produced PDU so it can be federated to remote
/// servers.
///
/// This function:
/// 1. Computes and inserts the `hashes.sha256` content hash over the
///    **unredacted** event ([`compute_event_content_hash`]).
/// 2. Builds the signature material with [`signature_material`] — the single
///    definition of what a PDU signature covers (redaction per room version,
///    minus `age_ts`/`unsigned`, minus `event_id` for v3+).
/// 3. Signs that material and writes the signature back into the original
///    `event`.
///
/// `origin` is **not** touched here.  It is a primitive PDU field owned by the
/// single assembler [`synapse_common::pdu::build_pdu`]; injecting it inside the
/// signer would mutate the signed bytes behind the assembler's back and make
/// the signature unreproducible by a peer.
///
/// The `secret_key_base64` and `key_id` come from
/// `KeyRotationManager::get_current_key`.
///
/// Reference: element-hq/synapse release-v1.161
/// `synapse/crypto/event_signing.py::add_hashes_and_signatures` /
/// `compute_event_signature`.
pub fn sign_and_hash_event(
    room_version: &str,
    server_name: &str,
    key_id: &str,
    secret_key_base64: &str,
    event: &mut Value,
) -> Result<(), String> {
    if !event.is_object() {
        return Err("Event must be a JSON object".to_string());
    }

    // 1. Compute and set the content hash (over the unredacted event).
    let hash = compute_event_content_hash(event).ok_or_else(|| "Failed to compute event content hash".to_string())?;
    if let Some(obj) = event.as_object_mut() {
        let hashes = obj.entry("hashes").or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(hashes_obj) = hashes.as_object_mut() {
            hashes_obj.insert("sha256".to_string(), Value::String(hash));
        }
    }

    // 2. Signature material: the single definition shared with the verifiers.
    let material = signature_material(room_version, event)?;

    // 3. Compute canonical form of the material once, then sign using the
    //    cached form.  `CanonicalEvent::from_event` strips `signatures`
    //    (retained by redaction) and `unsigned`, matching upstream `sign_json`.
    let canonical = CanonicalEvent::from_event(&material).map_err(|e| format!("Canonical JSON error: {e}"))?;
    sign_json_with_canonical(server_name, key_id, secret_key_base64, event, &canonical)?;

    Ok(())
}

// ============================================================================
// PDU sender-server signature verification (shared utility)
// ============================================================================

/// Extract the server name from a Matrix MXID.
///
/// Example: `@user:example.com` → `Some("example.com")`
pub fn sender_server_name(sender: &str) -> Option<&str> {
    synapse_common::types::mxid_server_name(sender)
}

/// Verify a PDU's sender-server signature using a [`FederationClientApi`]
/// to fetch the sender server's verify keys.
///
/// This is the backfill/outbound counterpart to the inbound transaction
/// path's `verify_pdu_sender_signature` (which uses the `FederationContext`
/// cache).  Both perform the same cryptographic check: the PDU must carry at
/// least one valid ed25519 signature from the sender's home server — **over the
/// same bytes [`sign_and_hash_event`] signed** ([`signature_material_bytes`]).
///
/// Before U-13 this canonicalised the raw PDU minus `signatures`/`unsigned`,
/// which is *not* what upstream signs: redaction changes the bytes.  The result
/// was that a signature produced by our own signer (correct, redacted) failed
/// our own verifier.
///
/// `room_version` is required and must never be guessed: redaction — hence the
/// signed bytes — differs per version.
///
/// The real `FederationClient::get_server_keys` already validates the
/// server-key self-signature (FED-01), so keys returned here are trusted.
pub async fn verify_pdu_signature_with_client(
    federation_client: &dyn crate::client_api::FederationClientApi,
    room_version: &str,
    pdu: &Value,
) -> Result<(), String> {
    let sender = pdu.get("sender").and_then(|v| v.as_str()).ok_or_else(|| "Missing sender on PDU".to_string())?;
    let sender_server = sender_server_name(sender).ok_or_else(|| format!("Unparseable sender mxid: {sender}"))?;

    let signatures =
        pdu.get("signatures").and_then(|v| v.as_object()).ok_or_else(|| "PDU missing signatures field".to_string())?;
    let server_sigs = signatures
        .get(sender_server)
        .and_then(|v| v.as_object())
        .ok_or_else(|| format!("PDU has no signatures from sender server {sender_server}"))?;
    if server_sigs.is_empty() {
        return Err(format!("PDU signatures.{sender_server} is empty"));
    }

    // Signed bytes: the single definition, shared with the signer.
    let signed_bytes = signature_material_bytes(room_version, pdu)?;

    // Fetch server keys — try cache first, then fetch from remote.
    let server_keys = match federation_client.get_cached_key(sender_server).await {
        Some(keys) => keys,
        None => federation_client
            .get_server_keys(sender_server)
            .await
            .map_err(|e| format!("Failed to fetch server keys for {sender_server}: {e}"))?,
    };

    let verify_keys =
        server_keys.verify_keys.as_object().ok_or_else(|| "Server keys verify_keys is not an object".to_string())?;

    let mut last_error: Option<String> = None;
    for (key_id, sig_value) in server_sigs {
        let Some(signature) = sig_value.as_str() else {
            continue;
        };

        let Some(key_data) = verify_keys.get(key_id) else {
            last_error = Some(format!("No verify key for {key_id} on {sender_server}"));
            continue;
        };

        let public_key_b64 = key_data
            .get("key")
            .and_then(|v| v.as_str())
            .or_else(|| key_data.as_str())
            .ok_or_else(|| format!("Invalid verify key format for {key_id}"))?;

        let pub_bytes = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(public_key_b64)
            .or_else(|_| base64::engine::general_purpose::STANDARD.decode(public_key_b64))
            .map_err(|e| format!("Invalid public key base64: {e}"))?;

        let pub_arr: [u8; 32] =
            pub_bytes.as_slice().try_into().map_err(|_| "Public key must be 32 bytes".to_string())?;

        let verifying_key =
            ed25519_dalek::VerifyingKey::from_bytes(&pub_arr).map_err(|e| format!("Invalid verifying key: {e}"))?;

        let sig_bytes = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(signature)
            .or_else(|_| base64::engine::general_purpose::STANDARD.decode(signature))
            .map_err(|e| format!("Invalid signature base64: {e}"))?;

        let sig_arr: [u8; 64] =
            sig_bytes.as_slice().try_into().map_err(|_| "Signature must be 64 bytes".to_string())?;

        let sig = ed25519_dalek::Signature::from_bytes(&sig_arr);

        match verifying_key.verify_strict(&signed_bytes, &sig) {
            Ok(()) => return Ok(()),
            Err(e) => last_error = Some(format!("Signature verification failed for {key_id}: {e}")),
        }
    }

    Err(last_error.unwrap_or_else(|| "No verifiable PDU signature".to_string()))
}

#[cfg(test)]
mod tests;
