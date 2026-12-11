//! 验签与公钥获取：本机配置密钥、注册表拉取、server_keys 自签校验与解码。

use super::*;

pub(super) async fn verify_federation_signature(
    ctx: &FederationContext,
    origin: &str,
    key_id: &str,
    signature: &str,
    signed_bytes: &[u8],
    key_fetch_priority: bool,
) -> Result<(), ApiError> {
    let public_key = get_federation_verify_key(ctx, origin, key_id, key_fetch_priority).await?;

    let signature_bytes = match decode_ed25519_signature(signature) {
        Ok(sig) => sig,
        Err(_) => return Err(ApiError::unauthorized("Invalid signature format".to_string())),
    };

    let verifying_key = match ed25519_dalek::VerifyingKey::from_bytes(&public_key) {
        Ok(k) => k,
        Err(_) => return Err(ApiError::unauthorized("Invalid public key".to_string())),
    };

    tracing::debug!(
        origin = %origin,
        key_id = %key_id,
        len = signed_bytes.len(),
        fingerprint = %signature_fingerprint(signed_bytes),
        "Verifying federation signature"
    );

    match verifying_key.verify_strict(signed_bytes, &signature_bytes) {
        Ok(()) => Ok(()),
        Err(e) => {
            tracing::debug!("Signature verification failed: {:?}", e);
            Err(ApiError::unauthorized("Signature verification failed".to_string()))
        }
    }
}

/// WEB-22: validate the attacker-controlled `key_id` from the `X-Matrix` `key=`
/// parameter before it is interpolated into a key-fetch URL and cache/backoff keys.
///
/// Unvalidated, the key id reached:
///   * `/_matrix/key/v2/query/{origin}/{key_id}` — path traversal (`../`) and query
///     injection (`?`) into the key-server request;
///   * `federation:verify_key:{origin}:{key_id}` and
///     `federation:key_fetch_backoff:{origin}:{key_id}` — cache-key aliasing.
///
/// A Matrix key id is `<algorithm>:<version>`; this server only understands
/// `ed25519`. Require that shape, cap the length, and restrict the version to a
/// conservative character set (no `/ ? # % :` or whitespace).
pub(super) fn validate_federation_key_id(key_id: &str) -> Result<(), &'static str> {
    if key_id.is_empty() {
        return Err("empty key id");
    }
    if key_id.len() > 128 {
        return Err("key id too long");
    }
    let (algorithm, version) = key_id.split_once(':').ok_or("key id missing ':' separator")?;
    if algorithm != "ed25519" {
        return Err("unsupported key algorithm");
    }
    if version.is_empty() {
        return Err("empty key version");
    }
    if version.len() > 120 {
        return Err("key version too long");
    }
    if !version.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'+' | b'=')) {
        return Err("invalid character in key version");
    }
    Ok(())
}

pub(super) async fn get_federation_verify_key(
    ctx: &FederationContext,
    origin: &str,
    key_id: &str,
    key_fetch_priority: bool,
) -> Result<[u8; 32], ApiError> {
    // WEB-22 defensive check: never build a URL/cache key from an invalid key id,
    // even if a caller bypassed `authenticate_federation_request`.
    if validate_federation_key_id(key_id).is_err() {
        return Err(ApiError::unauthorized("Invalid federation key id".to_string()));
    }
    let cache_key = format!("federation:verify_key:{origin}:{key_id}");
    if let Ok(Some(cached)) = ctx.cache.get::<String>(&cache_key).await {
        if let Ok(key) = decode_ed25519_public_key(&cached) {
            return Ok(key);
        }
    }

    if origin == ctx.server_name || origin == ctx.config.federation.server_name {
        if let Some(key) = get_local_verify_key(ctx, key_id).await {
            let key_str = base64::engine::general_purpose::STANDARD_NO_PAD.encode(key);
            let ttl = FEDERATION_KEY_CACHE_TTL_SECS;
            if let Err(e) = ctx.cache.set(&cache_key, &key_str, ttl).await {
                tracing::warn!(origin = %origin, key_id = %key_id, "Failed to cache local federation verify key: {e}");
            }
            return Ok(key);
        }
    }

    let (fetched, valid_until_ts) = fetch_federation_verify_key(ctx, origin, key_id, key_fetch_priority).await?;
    let ttl = compute_key_cache_ttl_secs(valid_until_ts);
    if let Err(e) = ctx.cache.set(&cache_key, &fetched, ttl).await {
        tracing::warn!(origin = %origin, key_id = %key_id, "Failed to cache fetched federation verify key: {e}");
    }
    decode_ed25519_public_key(&fetched).map_err(|_| ApiError::unauthorized("Invalid public key".to_string()))
}

pub(super) async fn get_local_verify_key(ctx: &FederationContext, key_id: &str) -> Option<[u8; 32]> {
    let config = &ctx.config.federation;

    if !config.enabled {
        return None;
    }

    let config_key_id = config.key_id.as_deref().unwrap_or("ed25519:1");
    if key_id != config_key_id {
        if ctx.key_rotation_manager.load_or_create_key().await.is_err() {
            return None;
        }

        let current_key = match ctx.key_rotation_manager.get_current_key().await {
            Ok(Some(key)) => key,
            Ok(None) => {
                ::tracing::error!("No current federation signing key available");
                return None;
            }
            Err(e) => {
                ::tracing::error!(error = %e, "Failed to fetch current federation signing key from DB");
                return None;
            }
        };

        if current_key.key_id != key_id {
            return None;
        }

        return match decode_ed25519_public_key(&current_key.public_key) {
            Ok(key) => Some(key),
            Err(_) => {
                ::tracing::warn!(
                    key_id = %key_id,
                    "Failed to decode stored federation signing key — federation signature verification will fail for this key"
                );
                None
            }
        };
    }

    if let Some(signing_key) = config.signing_key.as_deref() {
        let signing_key_bytes = decode_base64_32(signing_key)?;
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_bytes);
        let verifying_key = signing_key.verifying_key();
        return Some(*verifying_key.as_bytes());
    }

    if ctx.key_rotation_manager.load_or_create_key().await.is_err() {
        return None;
    }

    let current_key = ctx.key_rotation_manager.get_current_key().await.ok().flatten()?;

    if current_key.key_id != key_id {
        return None;
    }

    match decode_ed25519_public_key(&current_key.public_key) {
        Ok(key) => Some(key),
        Err(_) => {
            ::tracing::warn!(
                key_id = %key_id,
                "Failed to decode stored federation signing key — federation signature verification will fail for this key"
            );
            None
        }
    }
}

pub(super) async fn fetch_federation_verify_key(
    ctx: &FederationContext,
    origin: &str,
    key_id: &str,
    key_fetch_priority: bool,
) -> Result<(String, Option<i64>), ApiError> {
    let backoff_key = format!("federation:key_fetch_backoff:{origin}:{key_id}");
    if let Ok(Some(true)) = ctx.cache.get::<bool>(&backoff_key).await {
        return Err(ApiError::unauthorized("Public key not found".to_string()));
    }

    let semaphore: &Arc<Semaphore> = if key_fetch_priority {
        &ctx.federation_key_fetch_priority_semaphore
    } else {
        &ctx.federation_key_fetch_general_semaphore
    };
    let _permit = semaphore
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| ApiError::internal_with_cause("Rate limit semaphore closed", e))?;

    let timeout_ms = ctx.config.federation.key_fetch_timeout_ms.max(1);
    // S2 修复: 不再使用进程级共享 client（会在连接时重新解析 DNS，存在
    // TOCTOU 风险）。改为对每个 URL 使用 pinned_client_for_url 钉扎到
    // check_url_and_resolve 返回的已验证 IP，杜绝 DNS rebinding 攻击。
    // F-1/E-1: no-redirect policy is preserved via pinned_client_for_url's
    // no_redirect parameter.

    // SSRF protection: reuse the URL preview IP blacklist to block private/loopback addresses.
    // E-2: `allow_http_key_fetch` controls only the HTTP scheme; SSRF protection
    // is independently controlled by `skip_ssrf_check` (both default false).
    let allow_http = ctx.config.federation.allow_http_key_fetch;
    let skip_ssrf = ctx.config.federation.skip_ssrf_check;
    let ip_blacklist = if skip_ssrf { &[][..] } else { &ctx.config.url_preview.ip_range_blacklist };

    let scheme = if allow_http { "http" } else { "https" };

    // Resolve the origin to its federation host/port before building the fetch
    // URLs. Without this step a bare `origin` (no explicit port, no reachable
    // `/.well-known/matrix/server`) would be fetched on the default HTTPS port
    // 443, whereas Matrix federation defaults to 8448 — every such key fetch
    // would fail and inbound signatures could never be verified.
    let authority = match ctx.federation_client.resolve_server(origin).await {
        Ok(resolved) => {
            if resolved.port == 443 {
                resolved.host
            } else {
                format!("{}:{}", resolved.host, resolved.port)
            }
        }
        Err(e) => {
            tracing::warn!(
                origin = %origin,
                error = %e,
                "Failed to resolve federation server for key fetch; falling back to origin as authority"
            );
            origin.to_string()
        }
    };

    let urls = [
        format!("{scheme}://{authority}/_matrix/key/v2/server"),
        format!("{scheme}://{authority}/_matrix/key/v2/query/{origin}/{key_id}"),
    ];

    for url in &urls {
        // S2: check_url_and_resolve 返回 (host, verified_ips)；
        // pinned_client_for_url 用已验证 IP 钉扎 HTTP client，杜绝 DNS 重绑定。
        let (_host, verified_ips) = match check_url_and_resolve(url, ip_blacklist) {
            Ok(result) => result,
            Err(reason) => {
                tracing::warn!(
                    origin = %origin,
                    url = %url,
                    reason = %reason,
                    "Blocked federation key fetch to blacklisted address"
                );
                continue;
            }
        };

        let pinned_client = match synapse_common::http_client::pinned_client_for_url(
            url,
            &verified_ips,
            std::time::Duration::from_millis(timeout_ms),
            true, // no_redirect — preserve SSRF protection
        ) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(
                    origin = %origin,
                    url = %url,
                    error = %e,
                    "Failed to build pinned client for federation key fetch"
                );
                continue;
            }
        };

        let resp = match pinned_client.get(url).send().await {
            Ok(r) => r,
            Err(_) => continue,
        };
        if !resp.status().is_success() {
            continue;
        }
        let json = match resp.json::<Value>().await {
            Ok(v) => v,
            Err(_) => continue,
        };
        if let Some((key, valid_until_ts)) = extract_verify_key_from_server_keys(&json, origin, key_id) {
            if verify_server_keys_signature(&json, origin, key_id, &key) {
                return Ok((key, valid_until_ts));
            }
            tracing::warn!("Server keys signature verification failed for {} key_id={}", origin, key_id);
        }
    }

    if let Err(e) = ctx.cache.set(&backoff_key, true, 30).await {
        tracing::warn!(origin = %origin, key_id = %key_id, "Failed to set federation key backoff marker: {e}");
    }
    Err(ApiError::unauthorized("Public key not found".to_string()))
}

pub(super) fn extract_verify_key_from_server_keys(
    body: &Value,
    origin: &str,
    key_id: &str,
) -> Option<(String, Option<i64>)> {
    if let Some(result) = extract_verify_key_from_server_keys_object(body, key_id) {
        return Some(result);
    }

    let server_keys = body.get("server_keys")?.as_array()?;
    for entry in server_keys {
        if entry.get("server_name").and_then(|v| v.as_str()).is_some_and(|v| v != origin) {
            continue;
        }

        if let Some(result) = extract_verify_key_from_server_keys_object(entry, key_id) {
            return Some(result);
        }
    }

    None
}

pub(super) fn extract_verify_key_from_server_keys_object(body: &Value, key_id: &str) -> Option<(String, Option<i64>)> {
    let verify_keys = body.get("verify_keys")?.as_object()?;
    let entry = verify_keys.get(key_id)?;
    let key = entry.get("key").and_then(|v| v.as_str())?.to_string();
    // F-01: also extract valid_until_ts so the caller can compute a TTL that
    // respects the server-key validity window (spec §1.2, capped at 7 days).
    let valid_until_ts = body.get("valid_until_ts").and_then(|v| v.as_i64());
    Some((key, valid_until_ts))
}

pub(super) fn verify_server_keys_signature(body: &Value, origin: &str, key_id: &str, verify_key: &str) -> bool {
    let signature =
        match body.get("signatures").and_then(|s| s.get(origin)).and_then(|s| s.get(key_id)).and_then(|s| s.as_str()) {
            Some(sig) => sig,
            None => {
                tracing::warn!("No signature found in server keys response for {} key_id={}", origin, key_id);
                return false;
            }
        };

    let pub_key_bytes = match decode_ed25519_public_key(verify_key) {
        Ok(bytes) => bytes,
        Err(()) => return false,
    };

    let verifying_key = match ed25519_dalek::VerifyingKey::from_bytes(&pub_key_bytes) {
        Ok(key) => key,
        Err(_) => return false,
    };

    let sig = match decode_ed25519_signature(signature) {
        Ok(s) => s,
        Err(()) => return false,
    };

    let mut unsigned = body.clone();
    if let Some(obj) = unsigned.as_object_mut() {
        obj.remove("signatures");
        obj.remove("unsigned");
    }
    let canonical = match synapse_common::canonical_json(&unsigned) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("Canonical JSON error during signature verification: {e}");
            return false;
        }
    };

    verifying_key.verify_strict(canonical.as_bytes(), &sig).is_ok()
}

pub(super) fn decode_ed25519_public_key(key: &str) -> Result<[u8; 32], ()> {
    let engines = [base64::engine::general_purpose::STANDARD, base64::engine::general_purpose::STANDARD_NO_PAD];

    for engine in engines {
        if let Ok(bytes) = engine.decode(key) {
            if bytes.len() == 32 {
                let mut out = [0u8; 32];
                out.copy_from_slice(&bytes);
                return Ok(out);
            }
        }
    }
    Err(())
}

pub(super) fn decode_ed25519_signature(sig: &str) -> Result<ed25519_dalek::Signature, ()> {
    let engines = [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ];

    for engine in engines {
        if let Ok(bytes) = engine.decode(sig) {
            if bytes.len() == 64 {
                if let Ok(sig) = ed25519_dalek::Signature::try_from(&bytes[..]) {
                    return Ok(sig);
                }
            }
        }
    }
    Err(())
}
