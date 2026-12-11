//! 联邦请求认证中间件：请求头解析、规范字节构造与注册表/本地密钥验签入口。

use super::*;

pub(super) fn boxed(error: ApiError) -> Box<Response> {
    Box::new(error.into_response())
}

/// F-01: Mirror the 7-day server-key validity cap from Matrix SS API spec §1.2.
/// We use this when deciding the cache TTL for keys fetched from peers.
/// "Servers MUST publish a `valid_until_ts` no more than 7 days in the future."
pub(super) const MAX_SERVER_KEY_VALIDITY_SECS: u64 = 7 * 24 * 60 * 60;

/// Default TTL for caching federation verify keys (1 hour).
pub(super) const FEDERATION_KEY_CACHE_TTL_SECS: u64 = 3600;

/// Effective cache TTL for a federation verify key (F-01).
///
/// The TTL is the minimum of:
///   - [`FEDERATION_KEY_CACHE_TTL_SECS`] (1 hour, our refresh budget)
///   - `valid_until_ts - now` clipped to [`MAX_SERVER_KEY_VALIDITY_SECS`] (spec §1.2)
///
/// When `valid_until_ts` is `None` (malformed peer response or local key
/// without an expiry), we fall back to the default 1-hour budget so the
/// caller still gets a finite, conservative TTL.
pub(super) fn compute_key_cache_ttl_secs(valid_until_ts: Option<i64>) -> u64 {
    let now_ms = current_timestamp_millis();
    let peer_secs_remaining = valid_until_ts.map_or(u64::MAX, |ts| ((ts - now_ms) / 1000).max(0) as u64);
    let spec_capped = peer_secs_remaining.min(MAX_SERVER_KEY_VALIDITY_SECS);
    FEDERATION_KEY_CACHE_TTL_SECS.min(spec_capped)
}

/// 签名时间戳（`X-Matrix` 的 `ts` 参数）应得的处理。
///
/// # 为什么"缺失"必须放行（SEC-14 的裁决）
///
/// Matrix Server-Server API 的「Authentication」一节列出的授权参数只有
/// **`origin` / `destination` / `key` / `sig`**，随后一句是「Unknown parameters are
/// ignored」—— **`ts` 根本不在规范里**。所以"接受但不强制"才是符合规范的读法，
/// 强制要求它会直接切断联邦：
///
/// - 本仓**自己的出站请求就不带 `ts`**（`synapse-federation/src/client.rs:645` 拼的是
///   `X-Matrix origin="…",destination="…",key="…",sig="…"`，与规范参数集逐字一致）；
/// - `ruma` / `matrix-sdk` 的 `XMatrix` 结构体也只有这四个字段。
///
/// 也就是说，"缺 `ts` ⇒ 401" 会让本服务器**连自己发出的请求都拒掉**，并与所有按规范
/// 实现的实现体断联邦。审计 SEC-14 的原建议（"增加拒绝分支"）就是这条，已被本裁决推翻：
/// 保留「有则校验、无则放行」；重放保护靠签名缓存（`replay_protection_enabled`）。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TimestampCheck {
    /// 请求没带 `ts`。规范未定义该参数 ⇒ 放行（只记审计日志）。
    Absent,
    /// `federation.signing_ts_tolerance_ms <= 0`：运维显式关掉了这项检查。
    Disabled,
    /// 带了 `ts` 且在容差窗口内。
    Fresh,
    /// 带了 `ts` 但超出窗口 ⇒ 拒绝（附 `validate_federation_timestamp` 给出的原因）。
    Stale(String),
}

/// 只决定"该拒绝还是该放行"，不写日志也不碰 ctx —— 这样四条分支都能被单测钉住。
///
/// 容差窗口的算术**没有**在这里重写一遍：`Some(ts)` 的情况直接委托给
/// `SecurityValidator::validate_federation_timestamp`，避免出现第二份窗口实现。
pub(super) fn evaluate_signature_timestamp(ts: Option<i64>, tolerance_ms: i64) -> TimestampCheck {
    match ts {
        None => TimestampCheck::Absent,
        Some(_) if tolerance_ms <= 0 => TimestampCheck::Disabled,
        Some(ts) => {
            match synapse_common::security::SecurityValidator::validate_federation_timestamp(ts, tolerance_ms) {
                Ok(()) => TimestampCheck::Fresh,
                Err(reason) => TimestampCheck::Stale(reason),
            }
        }
    }
}

/// The `FederationRequestAuth` struct.
#[derive(Clone, Debug)]
pub struct FederationRequestAuth {
    /// The `origin` field.
    pub origin: String,
    /// The `key_id` field.
    pub key_id: String,
}

/// See [`federation_auth_middleware`].
pub async fn federation_auth_middleware(
    State(ctx): State<FederationContext>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if !ctx.config.federation.enabled || !ctx.config.federation.allow_ingress {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }

    let (mut parts, body) = request.into_parts();

    let body_limit = ctx.config.federation.max_transaction_payload.max(64 * 1024) as usize;

    let body_bytes = match axum::body::to_bytes(body, body_limit).await {
        Ok(b) => b,
        Err(_) => return ApiError::unauthorized("Invalid request body".to_string()).into_response(),
    };

    let auth = match authenticate_federation_request(&ctx, &parts, &body_bytes).await {
        Ok(auth) => auth,
        Err(response) => return *response,
    };

    parts.extensions.insert(auth);

    let request = Request::from_parts(parts, Body::from(body_bytes));
    next.run(request).await
}

/// Authenticate a signed federation request (`X-Matrix` authorization).
///
/// This is the shared verification core used by both the regular federation
/// middleware ([`federation_auth_middleware`]) and the MSC4512 federation proxy
/// fallback (which forwards Server-Server requests without running the full
/// federation router). It performs, in order:
///
/// 1. `Authorization: X-Matrix ...` header parsing.
/// 2. Origin format validation (`SecurityValidator::validate_origin`).
/// 3. Destination matching against the local server name.
/// 4. Canonicalisation of the signed request bytes (fails closed).
/// 5. Signature verification (with the verify-key cache).
/// 6. Signature-timestamp tolerance check (S1).
/// 7. Replay-protection recording (S1).
/// 8. Federation admission check (when admission mode is enabled).
///
/// On success the authenticated [`FederationRequestAuth`] is returned; on
/// failure the caller receives a ready-to-send [`Response`].
pub async fn authenticate_federation_request(
    ctx: &FederationContext,
    parts: &axum::http::request::Parts,
    body_bytes: &[u8],
) -> Result<FederationRequestAuth, Box<Response>> {
    let auth_header =
        parts.headers.get("authorization").or(parts.headers.get("Authorization")).and_then(|h| h.to_str().ok());

    let auth_header = match auth_header {
        Some(v) => v,
        None => return Err(boxed(ApiError::unauthorized("Missing federation signature"))),
    };

    let params = match parse_x_matrix_authorization(auth_header) {
        Some(p) => p,
        None => return Err(boxed(ApiError::unauthorized("Missing federation signature"))),
    };

    // S6: Validate origin format before any further processing.
    // Reject malformed origins (empty, too long, invalid characters) early.
    if let Err(reason) = synapse_common::security::SecurityValidator::validate_origin(&params.origin) {
        ::tracing::warn!(
            target: "security_audit",
            event = "federation_invalid_origin",
            origin = %params.origin,
            reason = %reason,
            "Federation request rejected: invalid origin format"
        );
        return Err(boxed(ApiError::unauthorized("Invalid federation origin")));
    }

    // WEB-22: reject a malformed key id before it is interpolated into the key-fetch
    // URL and the cache/backoff keys (see `validate_federation_key_id`).
    if let Err(reason) = validate_federation_key_id(&params.key) {
        ::tracing::warn!(
            target: "security_audit",
            event = "federation_invalid_key_id",
            origin = %params.origin,
            reason = %reason,
            "Federation request rejected: invalid key id"
        );
        return Err(boxed(ApiError::unauthorized("Invalid federation key id")));
    }

    if let Some(ref dest) = params.destination {
        if !is_local_federation_destination(ctx, dest) {
            ::tracing::warn!(
                target: "security_audit",
                event = "federation_destination_mismatch",
                claimed_destination = dest,
                local_server = ctx.server_name,
                origin = params.origin,
                "Federation request destination does not match local server - possible replay attack"
            );
            return Err(boxed(ApiError::unauthorized("Federation request destination does not match this server")));
        }
    }

    let destination = ctx.server_name.as_str();

    let content = if body_bytes.is_empty() {
        None
    } else {
        match serde_json::from_slice::<Value>(body_bytes) {
            Ok(v) => Some(v),
            Err(_) => return Err(boxed(ApiError::unauthorized("Invalid JSON body"))),
        }
    };

    let request_target =
        parts.uri.path_and_query().map_or_else(|| parts.uri.path().to_string(), |p| p.as_str().to_string());
    let key_fetch_priority = request_target.contains("/_matrix/federation/v1/make_join/")
        || request_target.contains("/_matrix/federation/v1/send_join/")
        || request_target.contains("/_matrix/federation/v1/invite/")
        || request_target.contains("/_matrix/federation/v1/make_leave/")
        || request_target.contains("/_matrix/federation/v1/send_leave/");

    // `canonical_federation_request_bytes` fails closed (an empty or
    // uncanonicalisable payload must never reach the verifier — see its doc).
    let signed_bytes = match canonical_federation_request_bytes(
        parts.method.as_str(),
        &request_target,
        &params.origin,
        destination,
        content.as_ref(),
    ) {
        Ok(bytes) => bytes,
        Err(error) => return Err(boxed(error)),
    };

    let signature_valid = verify_federation_signature_with_cache(
        ctx,
        &params.origin,
        &params.key,
        &params.sig,
        &signed_bytes,
        key_fetch_priority,
    )
    .await;

    if let Err(e) = signature_valid {
        tracing::warn!(
            "Unauthorized federation request from {:?}. Server name: {}. Error: {}",
            parts.headers.get("x-forwarded-for").or(parts.headers.get("host")),
            ctx.server_name,
            e
        );
        return Err(boxed(ApiError::unauthorized("Invalid federation signature")));
    }

    // S1：带 `ts` 就校验容差窗口（防合法签名被无限重放）；缺失一律放行 ——
    // `ts` 不在规范的授权参数集里，强制要求会切断联邦（连本仓自己的出站请求都不带它，
    // 见 `TimestampCheck` 的文档与 `synapse-federation/src/client.rs:645`）。
    match evaluate_signature_timestamp(params.ts, ctx.config.federation.signing_ts_tolerance_ms) {
        TimestampCheck::Stale(reason) => {
            tracing::warn!(
                target: "security_audit",
                event = "federation_timestamp_rejected",
                origin = %params.origin,
                ts = params.ts.unwrap_or_default(),
                tolerance_ms = ctx.config.federation.signing_ts_tolerance_ms,
                reason = %reason,
                "Federation request rejected: signature timestamp out of tolerance"
            );
            return Err(boxed(ApiError::unauthorized("Federation signature timestamp out of tolerance")));
        }
        TimestampCheck::Absent if ctx.config.federation.replay_protection_enabled => {
            tracing::warn!(
                target: "security_audit",
                event = "federation_timestamp_missing",
                origin = %params.origin,
                "Federation request carries no X-Matrix `ts` (not a spec parameter); timestamp check skipped, relying solely on replay-protection cache"
            );
        }
        // `Fresh` / `Disabled` / 未开 replay 的 `Absent`：都不需要动作。
        TimestampCheck::Absent | TimestampCheck::Disabled | TimestampCheck::Fresh => {}
    }

    // S1 修复：重放保护 —— 验签通过后把签名哈希记入 ReplayProtectionCache（含 origin/key_id/signature/signed_bytes）。
    if ctx.config.federation.replay_protection_enabled {
        let sig_hash =
            synapse_common::security::compute_signature_hash(&params.origin, &params.key, &params.sig, &signed_bytes);
        if !ctx.replay_protection_cache.check_and_record(&sig_hash) {
            tracing::warn!(
                target: "security_audit",
                event = "federation_replay_detected",
                origin = %params.origin,
                "Federation request rejected: signature replay detected within protection window"
            );
            global_server_metrics().inspect(|metrics| metrics.record_replay_attack_blocked());
            return Err(boxed(ApiError::unauthorized("Federation request replay detected")));
        }

        // SEC-07：上面的缓存是单实例内存态，多实例部署时同一重放会被每个实例各放行一次。这里叠加
        // 一层 Redis SET NX（窗口与签名容差对齐）；Redis 不可用时 fail-open（本地层已记录），只告警不拦截。
        let replay_window_secs = synapse_common::security::ReplayProtectionConfig::federation_window_secs(
            ctx.config.federation.signing_ts_tolerance_ms,
        );
        match ctx.cache.try_acquire_lock(&format!("fed:replay:{sig_hash}"), replay_window_secs).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    target: "security_audit",
                    event = "federation_replay_detected_cluster",
                    origin = %params.origin,
                    "Federation request rejected: signature already used on another instance"
                );
                global_server_metrics().inspect(|metrics| metrics.record_replay_attack_blocked());
                return Err(boxed(ApiError::unauthorized("Federation request replay detected")));
            }
            Err(error) => {
                tracing::warn!(
                    target: "security_audit",
                    event = "federation_replay_lock_unavailable",
                    origin = %params.origin,
                    %error,
                    "Cross-instance replay lock unavailable; relying on the in-process replay cache"
                );
            }
        }
    }

    let origin_server = &params.origin;

    if ctx.config.federation.admission_mode {
        match ctx.admin_federation_service.check_admission(origin_server).await {
            Ok(Some(status)) if status != "active" => {
                tracing::warn!("Federation request rejected from server '{}' with status '{}'", origin_server, status);
                let message = format!("Server '{origin_server}' is not authorized for federation (status: {status})");
                return Err(boxed(ApiError::forbidden(message)));
            }
            Ok(None) => {
                let message = format!("Server '{origin_server}' is pending federation admission approval");
                return Err(boxed(ApiError::forbidden(message)));
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("Federation admission check failed for server '{}': {}", origin_server, e);
                return Err(boxed(ApiError::internal("Federation admission check failed")));
            }
        }
    }

    Ok(FederationRequestAuth { origin: params.origin, key_id: params.key })
}

/// Whether `destination` names this homeserver under any of its configured
/// names. Shared with the MSC4512 `fed_proxy` endpoint, which must refuse to
/// send a federation request to itself.
pub(crate) fn is_local_federation_destination(ctx: &FederationContext, destination: &str) -> bool {
    let server_config = &ctx.config.server;
    [
        ctx.server_name.as_str(),
        server_config.name.as_str(),
        server_config.get_server_name(),
        ctx.config.federation.server_name.as_str(),
    ]
    .into_iter()
    .any(|local_name| !local_name.is_empty() && local_name == destination)
}

/// See [`replication_http_auth_middleware`].
pub async fn replication_http_auth_middleware(
    State(ctx): State<CoreContext>,
    request: Request<Body>,
    next: Next,
) -> Response {
    // FAIL CLOSED. HTTP replication is the only reason this surface exists, and
    // `replication.http.enabled` is the same switch that decides whether the
    // shared secret must be presented. Treating "feature not enabled" as "no
    // authentication needed" (`return next.run(request).await`) was an
    // unauthenticated pass-through on routes that write replication positions,
    // read the event stream, and mutate worker/task state — reachable whenever a
    // deployment set `worker.enabled: true` but left this switch at its `false`
    // default.
    //
    // `WorkerBodyModule` no longer mounts the surface in that case, so this arm
    // is defence in depth: a future mounting path cannot silently reopen it.
    if !ctx.config.worker.replication.http.enabled {
        return ApiError::not_found("Not found".to_string()).into_response();
    }
    let secret = if let Some(s) = &ctx.config.worker.replication.http.secret {
        s.clone()
    } else if let Some(p) = &ctx.config.worker.replication.http.secret_path {
        // tokio::fs：这是每请求中间件路径，阻塞的 std::fs 读会把 tokio worker
        // 线程挂在该文件 IO 上；错误语义不变（读失败 ⇒ 401，fail-closed）。
        match tokio::fs::read_to_string(p).await {
            Ok(s) => s.trim().to_string(),
            Err(_) => return ApiError::unauthorized("Replication secret not available".to_string()).into_response(),
        }
    } else {
        return ApiError::unauthorized("Replication secret not configured".to_string()).into_response();
    };
    // fail-closed：`secure_compare("", "")` 为真，空密钥（含 secret_path 文件全空白）
    // 会让空 header 通过认证，必须在比较前显式拒绝。
    if secret.is_empty() {
        return ApiError::unauthorized("Replication secret not configured".to_string()).into_response();
    }
    let token = request.headers().get("x-synapse-worker-secret").and_then(|h| h.to_str().ok()).unwrap_or_default();
    if !synapse_common::crypto::secure_compare(token, &secret) {
        return ApiError::unauthorized("Invalid replication secret".to_string()).into_response();
    }
    next.run(request).await
}

#[derive(Debug, Clone)]
pub(super) struct XMatrixAuthParams {
    pub(super) origin: String,
    pub(super) key: String,
    pub(super) sig: String,
    pub(super) destination: Option<String>,
    /// S1 修复：X-Matrix Authorization 头中的 `ts` 参数（签名时间戳，毫秒）。
    pub(super) ts: Option<i64>,
}

pub(super) fn parse_x_matrix_authorization(header_value: &str) -> Option<XMatrixAuthParams> {
    let header_value = header_value.trim();
    if !header_value.to_ascii_lowercase().starts_with("x-matrix") {
        return None;
    }
    let header_value = header_value["x-matrix".len()..].trim();

    let mut origin: Option<String> = None;
    let mut key: Option<String> = None;
    let mut sig: Option<String> = None;
    let mut destination: Option<String> = None;
    let mut ts: Option<i64> = None;

    for part in header_value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let k = k.trim().to_ascii_lowercase();
        let mut v = v.trim();
        if v.starts_with('"') && v.ends_with('"') && v.len() >= 2 {
            v = &v[1..v.len() - 1];
        }

        match k.as_str() {
            "origin" => origin = Some(v.to_string()),
            "key" => key = Some(v.to_string()),
            "sig" => sig = Some(v.to_string()),
            "destination" => destination = Some(v.to_string()),
            // S1 修复：解析 X-Matrix 头中的 ts 参数（签名时间戳）
            "ts" => ts = v.parse::<i64>().ok(),
            _ => {}
        }
    }

    Some(XMatrixAuthParams { origin: origin?, key: key?, sig: sig?, destination, ts })
}

/// Canonical bytes to verify a federation request signature over.
///
/// FAIL CLOSED on a canonicalisation error.
///
/// This used to return `Vec::new()` on error, and the caller passed that
/// straight to `verify_federation_signature_with_cache`. `synapse-common`'s
/// canonical JSON rejects **every** float and any integer beyond 2^53
/// (`CanonicalJsonError::FloatNotAllowed`), and the request body is entirely
/// attacker-controlled — so a peer could put one float in the body, drop the
/// whole `method`/`uri`/`origin`/`destination`/`content` object from the signed
/// bytes, and replay a signature it had computed once over the empty message.
/// The signature check then succeeded for an arbitrary URI, method and body.
///
/// An empty payload is never legitimate: with `content: None` the canonical form
/// is still `{"destination":..,"method":..,"origin":..,"uri":..}`.
pub(super) fn canonical_federation_request_bytes(
    method: &str,
    uri: &str,
    origin: &str,
    destination: &str,
    content: Option<&Value>,
) -> Result<Vec<u8>, ApiError> {
    match crate::federation::signing::canonical_federation_request_bytes(method, uri, origin, destination, content) {
        Ok(result) if !result.is_empty() => {
            tracing::debug!(
                origin = %origin,
                len = result.len(),
                fingerprint = %signature_fingerprint(&result),
                "Canonical federation request bytes built"
            );
            Ok(result)
        }
        Ok(_) => {
            tracing::warn!("Canonical federation request bytes were empty; rejecting the request");
            Err(ApiError::unauthorized("Invalid federation request".to_string()))
        }
        Err(e) => {
            tracing::warn!("Canonical JSON error for federation request: {e}");
            Err(ApiError::unauthorized("Invalid federation request".to_string()))
        }
    }
}

/// See [`verify_federation_signature_with_cache`].
pub(crate) async fn verify_federation_signature_with_cache(
    ctx: &FederationContext,
    origin: &str,
    key_id: &str,
    signature: &str,
    signed_bytes: &[u8],
    key_fetch_priority: bool,
) -> Result<(), ApiError> {
    use synapse_cache::CacheEntryKey;

    // S5 修复：缓存键纳入签名本身。此前 cache_key 仅哈希 signed_bytes（不含
    // signature），同内容换任意签名即命中已验证缓存直接放行。现在使用
    // compute_signature_hash（含 origin + key_id + signature + signed_bytes
    // 四元组）作为 content_hash，确保不同签名产生不同缓存键。
    let content_hash = synapse_common::security::compute_signature_hash(origin, key_id, signature, signed_bytes);
    let cache_key = CacheEntryKey::new(origin, key_id, &content_hash);

    if let Some(entry) = ctx.federation_signature_cache.get_signature(&cache_key) {
        if !entry.is_expired() {
            tracing::debug!("Signature cache hit for {}:{}", origin, key_id);
            // Metric: this is the only production caller of
            // `record_federation_signature_verification`. Without it
            // `federation_signature_errors` stays at 0 even while inbound
            // federation signatures are being rejected.
            if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                metrics.record_federation_signature_verification(entry.verified);
            }
            if entry.verified {
                return Ok(());
            }
            return Err(ApiError::unauthorized("Cached signature verification failed".to_string()));
        }
    }

    let result = verify_federation_signature(ctx, origin, key_id, signature, signed_bytes, key_fetch_priority).await;

    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
        metrics.record_federation_signature_verification(result.is_ok());
    }

    // S5 修复：只缓存验证通过的结果，不缓存失败。此前失败结果也被缓存，
    // 攻击者先发坏签名请求可使后续合法请求在 TTL 内被负缓存拒绝（DoS）。
    if result.is_ok() {
        ctx.federation_signature_cache.set_signature(&cache_key, true);
    }

    result
}

pub(super) fn compute_signature_content_hash(content: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(content);
    let result = hasher.finalize();
    base64::engine::general_purpose::STANDARD_NO_PAD.encode(result)
}

/// SEC-13: a short, non-reversible stand-in for the signed request bytes.
///
/// The canonical form embeds the whole request body (room messages, to-device
/// payloads, …). Logging it at DEBUG puts user data — and, for the signature
/// itself, a replayable value — into the log the moment anyone raises the level
/// for troubleshooting. Eight base64 characters of the SHA-256 are enough to
/// correlate two log lines about the same request and can't be turned back into
/// the payload.
pub(super) fn signature_fingerprint(signed_bytes: &[u8]) -> String {
    compute_signature_content_hash(signed_bytes).chars().take(8).collect()
}
