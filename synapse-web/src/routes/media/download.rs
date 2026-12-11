use crate::routes::context::MediaContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::{MediaId, ServerName};
use crate::{AuthenticatedUser, OptionalAuthenticatedUser};
use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::json;
use synapse_common::ApiError;
use tokio_util::io::ReaderStream;

mod remote;
mod signature;
pub(crate) use signature::{verify_optional_media_signature, SignedMediaQuery};

/// Query parameters for thumbnail requests.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct ThumbnailQuery {
    pub(crate) width: Option<String>,
    pub(crate) height: Option<String>,
    pub(crate) method: Option<String>,
    pub(crate) animated: Option<String>,
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Media CSP / safety header constants mirroring
/// `synapse-services::media::build_media_response_headers` so that remote
/// media proxied via federation gets the same sandbox treatment as local
/// media.
const MEDIA_CONTENT_SECURITY_POLICY: &str = "sandbox; default-src 'none'; script-src 'none'; \
plugin-types application/pdf; style-src 'unsafe-inline'; media-src 'self'; \
object-src 'self'; img-src 'self';";

const SAFE_INLINE_MEDIA_TYPES: &[&str] = &[
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/webp",
    "audio/mpeg",
    "audio/wav",
    "audio/ogg",
    "audio/flac",
    "video/mp4",
    "video/webm",
    "application/pdf",
];

// ---------------------------------------------------------------------------
// Media ID validation
// ---------------------------------------------------------------------------

// NOTE: media_id validation is centralized in `synapse_services::media_service::validate_media_id`
// (synapse-services/src/media_service.rs:65). The previous route-local duplicate was removed as
// dead code — production download paths delegate to the service-layer validator.

// ---------------------------------------------------------------------------
// Header formatting helpers
// ---------------------------------------------------------------------------

fn sanitize_attachment_filename(filename: &str) -> String {
    filename
        .chars()
        .filter(|c| !c.is_control() && !matches!(*c, '"' | '\\' | '/' | '\0'))
        .take(200)
        .collect::<String>()
        .trim()
        .to_string()
}

fn encode_rfc5987(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric()
                || matches!(c, '!' | '#' | '$' | '&' | '+' | '-' | '.' | '^' | '_' | '`' | '|' | '~')
            {
                c.to_string()
            } else {
                format!("%{:02X}", c as u32)
            }
        })
        .collect()
}

fn build_proxy_media_headers(
    content_type: String,
    content_length: usize,
    filename: Option<&str>,
) -> synapse_services::media::MediaResponseHeaders {
    let primary_type = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let inline_safe = SAFE_INLINE_MEDIA_TYPES.iter().any(|safe| *safe == primary_type);
    let disposition_kind = if inline_safe { "inline" } else { "attachment" };
    let content_disposition = match filename {
        Some(name) if !name.is_empty() => {
            let safe = sanitize_attachment_filename(name);
            if safe.is_empty() {
                disposition_kind.to_string()
            } else {
                let encoded = encode_rfc5987(&safe);
                format!("{disposition_kind}; filename=\"{safe}\"; filename*=UTF-8''{encoded}")
            }
        }
        _ => disposition_kind.to_string(),
    };
    synapse_services::media::MediaResponseHeaders {
        content_type,
        content_length,
        content_disposition,
        x_content_type_options: "nosniff",
        content_security_policy: MEDIA_CONTENT_SECURITY_POLICY,
        cross_origin_resource_policy: "cross-origin",
        referrer_policy: "no-referrer",
    }
}

/// See [`media_response_headers`].
pub(crate) fn media_response_headers(headers: &synapse_services::media::MediaResponseHeaders) -> HeaderMap {
    let mut out = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&headers.content_type) {
        out.insert(header::CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&headers.content_length.to_string()) {
        out.insert(header::CONTENT_LENGTH, v);
    }
    if let Ok(v) = HeaderValue::from_str(&headers.content_disposition) {
        out.insert(header::CONTENT_DISPOSITION, v);
    }
    out.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static(headers.x_content_type_options));
    out.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(headers.content_security_policy));
    out.insert(
        axum::http::HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static(headers.cross_origin_resource_policy),
    );
    out.insert(header::REFERRER_POLICY, HeaderValue::from_static(headers.referrer_policy));
    out
}

/// See [`media_error_response`].
pub(crate) fn media_error_response(error: &ApiError) -> (StatusCode, HeaderMap, Vec<u8>) {
    let status = error.http_status();
    let error_body = serde_json::to_vec(&json!({
        "errcode": error.code(),
        "error": error.message()
    }))
    .unwrap_or_else(|_| br#"{"errcode":"M_UNKNOWN","error":"Internal error"}"#.to_vec());
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(v) = HeaderValue::from_str(&error_body.len().to_string()) {
        headers.insert(header::CONTENT_LENGTH, v);
    }
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    (status, headers, error_body)
}

// ---------------------------------------------------------------------------
// Remote media fetch helpers
//
// 具体实现见 `download/remote.rs`：这里是限流读取与联邦缩略图抓取，
// 与本地媒体下载的鉴权/房间校验无关，拆出去以控制单文件规模。
// ---------------------------------------------------------------------------
use remote::{fetch_remote_thumbnail_via_federation, read_error_body_preview};

// ---------------------------------------------------------------------------
// S3: Streaming download helpers (replaces full-buffer download_media_common)
// ---------------------------------------------------------------------------

/// Fetch remote media via federation and return a **streaming** response.
///
/// Uses `resp.bytes_stream()` to forward the remote body in chunks rather than
/// buffering the entire response into a `Vec<u8>`.
async fn fetch_remote_media_stream_via_federation(
    ctx: &MediaContext,
    server_name: &str,
    media_id: &str,
    response_filename: Option<&str>,
    is_head: bool,
) -> Result<(HeaderMap, Body), ApiError> {
    let federation_client = ctx.federation_client.clone();
    let resp = federation_client
        .media_download(server_name, server_name, media_id)
        .await
        .map_err(|e| ApiError::not_found(format!("Remote media not reachable: {e}")))?;

    let status = resp.status();
    if !status.is_success() {
        let (preview_len, preview) = read_error_body_preview(resp).await;
        tracing::warn!(
            %status,
            body_bytes = preview_len,
            body = %preview,
            "remote media fetch failed"
        );
        return Err(ApiError::not_found(format!("Remote media fetch failed: {status}")));
    }

    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map_or_else(|| "application/octet-stream".to_string(), |s| s.to_string());

    let content_length: usize = resp
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    let headers = build_proxy_media_headers(content_type, content_length, response_filename);
    let header_map = media_response_headers(&headers);

    // HEAD keeps the remote response headers but forwards no bytes.
    if is_head {
        return Ok((header_map, Body::empty()));
    }

    // Stream the remote body directly — no buffering into Vec<u8>.
    let body = Body::from_stream(resp.bytes_stream());
    Ok((header_map, body))
}

/// Streaming variant of [`download_media_common`].
///
/// For local media: opens the file and streams it via `ReaderStream`.
/// For remote media: forwards the federation response body as a stream.
///
/// When `is_head` is set the body is always empty: local media is served from
/// [`MediaDomainService::download_media_headers`] (a `stat`, no file `open`),
/// and the remote branch keeps the upstream headers without forwarding bytes.
///
/// Returns `(StatusCode, HeaderMap, Body)` ready to be converted into a
/// `Response` via `IntoResponse`.
pub(crate) async fn download_media_stream_common(
    ctx: &MediaContext,
    server_name: &str,
    media_id: &str,
    response_filename: Option<&str>,
    is_head: bool,
) -> Result<(StatusCode, HeaderMap, Body), ApiError> {
    if server_name == ctx.server_name {
        if is_head {
            // HEAD must not read the media file: headers come from metadata.
            let headers =
                ctx.media_domain_service.download_media_headers(server_name, media_id, response_filename).await?;
            return Ok((StatusCode::OK, media_response_headers(&headers), Body::empty()));
        }

        // Local media: stream from file handle.
        let payload = ctx.media_domain_service.download_media_stream(server_name, media_id, response_filename).await?;
        let headers = media_response_headers(&payload.headers);
        let body = Body::from_stream(ReaderStream::new(payload.file));
        Ok((StatusCode::OK, headers, body))
    } else {
        // Remote media: stream from federation response.
        let (headers, body) =
            fetch_remote_media_stream_via_federation(ctx, server_name, media_id, response_filename, is_head).await?;
        Ok((StatusCode::OK, headers, body))
    }
}

/// See [`thumbnail_request_params`].
pub(crate) fn thumbnail_request_params(query: &ThumbnailQuery) -> (u32, u32, &str, bool) {
    let width =
        query.width.as_deref().and_then(|v| v.parse::<u64>().ok()).filter(|&w| w <= 10000).unwrap_or(800) as u32;
    let height =
        query.height.as_deref().and_then(|v| v.parse::<u64>().ok()).filter(|&h| h <= 10000).unwrap_or(600) as u32;
    let method = query.method.as_deref().unwrap_or("scale");
    // Animated thumbnail support (Phase 1: detection + first-frame fallback)
    let animated = query.animated.as_deref().and_then(|v| v.parse::<bool>().ok()).unwrap_or(false);
    (width, height, method, animated)
}

/// See [`thumbnail_response_common`].
pub(crate) async fn thumbnail_response_common(
    ctx: &MediaContext,
    server_name: &str,
    media_id: &str,
    params: &ThumbnailQuery,
) -> Result<synapse_services::media::MediaResponsePayload, ApiError> {
    let has_width = params.width.is_some();
    let has_height = params.height.is_some();
    if !has_width && !has_height {
        return Err(ApiError::bad_request(
            "Missing width and height query parameters: at least one must be provided".to_string(),
        ));
    }
    let (width, height, method, animated) = thumbnail_request_params(params);

    if server_name == ctx.server_name {
        return ctx.media_domain_service.get_thumbnail(server_name, media_id, width, height, method, animated).await;
    }

    fetch_remote_thumbnail_via_federation(ctx, server_name, media_id, width, height, method, animated).await
}

/// SEC-06 / MSC3916：房间内媒体要求访问者是引用房间的成员。
///
/// 带有效签名的 URL（`?signature=&expires=`）由签发方保证了访问者资格，直接放行；
/// 其余请求交给 [`MediaDomainService::ensure_media_room_membership`]，其中
/// 「非房间媒体」仍然匿名可读，保持 Matrix legacy 语义。
async fn ensure_room_media_access(
    ctx: &MediaContext,
    user_id: Option<&str>,
    is_admin: bool,
    server_name: &str,
    media_id: &str,
    signature_authorized: bool,
) -> Result<(), ApiError> {
    if signature_authorized {
        return Ok(());
    }
    ctx.media_domain_service.ensure_media_room_membership(user_id, is_admin, server_name, media_id).await
}

// ---------------------------------------------------------------------------
// Download handlers (S3: streaming — no full buffering into Vec<u8>)
// ---------------------------------------------------------------------------

/// See [`download_media`].
pub(crate) async fn download_media(
    State(ctx): State<MediaContext>,
    method: Method,
    auth_user: OptionalAuthenticatedUser,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
    MatrixQuery(query): MatrixQuery<SignedMediaQuery>,
) -> Result<Response, ApiError> {
    verify_optional_media_signature(&ctx, &server_name, &media_id, &query)?;
    ctx.media_domain_service.ensure_media_not_quarantined(auth_user.is_admin, &server_name, &media_id).await?;
    ensure_room_media_access(
        &ctx,
        auth_user.user_id.as_deref(),
        auth_user.is_admin,
        &server_name,
        &media_id,
        query.signature.is_some(),
    )
    .await?;
    let (status, headers, body) =
        download_media_stream_common(&ctx, &server_name, &media_id, None, method == Method::HEAD).await?;
    Ok((status, headers, body).into_response())
}

/// See [`download_media_with_filename`].
pub(crate) async fn download_media_with_filename(
    State(ctx): State<MediaContext>,
    method: Method,
    auth_user: OptionalAuthenticatedUser,
    MatrixPath((server_name, media_id, filename)): MatrixPath<(ServerName, MediaId, String)>,
    MatrixQuery(query): MatrixQuery<SignedMediaQuery>,
) -> Result<Response, ApiError> {
    verify_optional_media_signature(&ctx, &server_name, &media_id, &query)?;
    ctx.media_domain_service.ensure_media_not_quarantined(auth_user.is_admin, &server_name, &media_id).await?;
    ensure_room_media_access(
        &ctx,
        auth_user.user_id.as_deref(),
        auth_user.is_admin,
        &server_name,
        &media_id,
        query.signature.is_some(),
    )
    .await?;
    let (status, headers, body) =
        download_media_stream_common(&ctx, &server_name, &media_id, Some(&filename), method == Method::HEAD).await?;
    Ok((status, headers, body).into_response())
}

/// Signed media download — verifies HMAC signature before serving.
pub(crate) async fn download_media_signed(
    State(ctx): State<MediaContext>,
    method: Method,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
    MatrixQuery(query): MatrixQuery<SignedMediaQuery>,
) -> Result<Response, ApiError> {
    let signature =
        query.signature.as_deref().ok_or_else(|| ApiError::missing_token("Missing signature parameter".to_string()))?;

    if !ctx.media_domain_service.verify_media_download_url(&server_name, &media_id, signature, query.expiry_secs()) {
        return Err(ApiError::unknown_token("Invalid or expired media signature".to_string()));
    }

    // Check quarantine status — signed URLs prove ownership, not admin privilege
    ctx.media_domain_service.ensure_media_not_quarantined(false, &server_name, &media_id).await?;

    let (status, headers, body) =
        download_media_stream_common(&ctx, &server_name, &media_id, None, method == Method::HEAD).await?;
    Ok((status, headers, body).into_response())
}

/// Signed media download with filename.
pub(crate) async fn download_media_signed_with_filename(
    State(ctx): State<MediaContext>,
    method: Method,
    MatrixPath((server_name, media_id, filename)): MatrixPath<(ServerName, MediaId, String)>,
    MatrixQuery(query): MatrixQuery<SignedMediaQuery>,
) -> Result<Response, ApiError> {
    let signature =
        query.signature.as_deref().ok_or_else(|| ApiError::missing_token("Missing signature parameter".to_string()))?;

    if !ctx.media_domain_service.verify_media_download_url(&server_name, &media_id, signature, query.expiry_secs()) {
        return Err(ApiError::unknown_token("Invalid or expired media signature".to_string()));
    }

    // Check quarantine status — signed URLs prove ownership, not admin privilege
    ctx.media_domain_service.ensure_media_not_quarantined(false, &server_name, &media_id).await?;

    let (status, headers, body) =
        download_media_stream_common(&ctx, &server_name, &media_id, Some(&filename), method == Method::HEAD).await?;
    Ok((status, headers, body).into_response())
}

/// See [`download_media_authenticated`].
pub(crate) async fn download_media_authenticated(
    State(ctx): State<MediaContext>,
    method: Method,
    auth_user: AuthenticatedUser,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
) -> Result<Response, ApiError> {
    ctx.media_domain_service.ensure_media_not_quarantined(auth_user.is_admin, &server_name, &media_id).await?;
    ensure_room_media_access(
        &ctx,
        Some(auth_user.user_id.as_str()),
        auth_user.is_admin,
        &server_name,
        &media_id,
        false,
    )
    .await?;
    let (status, headers, body) =
        download_media_stream_common(&ctx, &server_name, &media_id, None, method == Method::HEAD).await?;
    Ok((status, headers, body).into_response())
}

/// See [`download_media_authenticated_with_filename`].
pub(crate) async fn download_media_authenticated_with_filename(
    State(ctx): State<MediaContext>,
    method: Method,
    auth_user: AuthenticatedUser,
    MatrixPath((server_name, media_id, filename)): MatrixPath<(ServerName, MediaId, String)>,
) -> Result<Response, ApiError> {
    ctx.media_domain_service.ensure_media_not_quarantined(auth_user.is_admin, &server_name, &media_id).await?;
    ensure_room_media_access(
        &ctx,
        Some(auth_user.user_id.as_str()),
        auth_user.is_admin,
        &server_name,
        &media_id,
        false,
    )
    .await?;
    let (status, headers, body) =
        download_media_stream_common(&ctx, &server_name, &media_id, Some(&filename), method == Method::HEAD).await?;
    Ok((status, headers, body).into_response())
}

/// See [`download_media_v1`].
pub(crate) async fn download_media_v1(
    State(ctx): State<MediaContext>,
    method: Method,
    auth_user: OptionalAuthenticatedUser,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
    MatrixQuery(query): MatrixQuery<SignedMediaQuery>,
) -> Response {
    if let Err(error) = verify_optional_media_signature(&ctx, &server_name, &media_id, &query) {
        let (status, headers, body) = media_error_response(&error);
        return (status, headers, body).into_response();
    }
    if let Err(error) =
        ctx.media_domain_service.ensure_media_not_quarantined(auth_user.is_admin, &server_name, &media_id).await
    {
        let (status, headers, body) = media_error_response(&error);
        return (status, headers, body).into_response();
    }
    if let Err(error) = ensure_room_media_access(
        &ctx,
        auth_user.user_id.as_deref(),
        auth_user.is_admin,
        &server_name,
        &media_id,
        query.signature.is_some(),
    )
    .await
    {
        let (status, headers, body) = media_error_response(&error);
        return (status, headers, body).into_response();
    }
    match download_media_stream_common(&ctx, &server_name, &media_id, None, method == Method::HEAD).await {
        Ok((status, headers, body)) => (status, headers, body).into_response(),
        Err(error) => {
            let (status, headers, body) = media_error_response(&error);
            (status, headers, body).into_response()
        }
    }
}

/// See [`download_media_v1_with_filename`].
pub(crate) async fn download_media_v1_with_filename(
    State(ctx): State<MediaContext>,
    method: Method,
    auth_user: OptionalAuthenticatedUser,
    MatrixPath((server_name, media_id, filename)): MatrixPath<(ServerName, MediaId, String)>,
    MatrixQuery(query): MatrixQuery<SignedMediaQuery>,
) -> Response {
    if let Err(error) = verify_optional_media_signature(&ctx, &server_name, &media_id, &query) {
        let (status, headers, body) = media_error_response(&error);
        return (status, headers, body).into_response();
    }
    if let Err(error) =
        ctx.media_domain_service.ensure_media_not_quarantined(auth_user.is_admin, &server_name, &media_id).await
    {
        let (status, headers, body) = media_error_response(&error);
        return (status, headers, body).into_response();
    }
    if let Err(error) = ensure_room_media_access(
        &ctx,
        auth_user.user_id.as_deref(),
        auth_user.is_admin,
        &server_name,
        &media_id,
        query.signature.is_some(),
    )
    .await
    {
        let (status, headers, body) = media_error_response(&error);
        return (status, headers, body).into_response();
    }
    match download_media_stream_common(&ctx, &server_name, &media_id, Some(&filename), method == Method::HEAD).await {
        Ok((status, headers, body)) => (status, headers, body).into_response(),
        Err(error) => {
            let (status, headers, body) = media_error_response(&error);
            (status, headers, body).into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// Thumbnail handlers
// ---------------------------------------------------------------------------

/// See [`get_thumbnail`].
pub(crate) async fn get_thumbnail(
    State(ctx): State<MediaContext>,
    auth_user: OptionalAuthenticatedUser,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
    MatrixQuery(query): MatrixQuery<ThumbnailQuery>,
) -> Result<impl IntoResponse, ApiError> {
    ctx.media_domain_service.ensure_media_not_quarantined(auth_user.is_admin, &server_name, &media_id).await?;
    ensure_room_media_access(&ctx, auth_user.user_id.as_deref(), auth_user.is_admin, &server_name, &media_id, false)
        .await?;
    let response = thumbnail_response_common(&ctx, &server_name, &media_id, &query).await?;
    let headers = media_response_headers(&response.headers);
    Ok((StatusCode::OK, headers, response.content))
}

/// See [`get_thumbnail_authenticated`].
pub(crate) async fn get_thumbnail_authenticated(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
    MatrixQuery(query): MatrixQuery<ThumbnailQuery>,
) -> Result<impl IntoResponse, ApiError> {
    ctx.media_domain_service.ensure_media_not_quarantined(auth_user.is_admin, &server_name, &media_id).await?;
    ensure_room_media_access(
        &ctx,
        Some(auth_user.user_id.as_str()),
        auth_user.is_admin,
        &server_name,
        &media_id,
        false,
    )
    .await?;
    let response = thumbnail_response_common(&ctx, &server_name, &media_id, &query).await?;
    let headers = media_response_headers(&response.headers);
    Ok((StatusCode::OK, headers, response.content))
}

#[cfg(test)]
mod tests;
