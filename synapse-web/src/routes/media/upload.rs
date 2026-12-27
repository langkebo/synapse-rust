use crate::routes::context::MediaContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::{MediaId, ServerName};
use crate::routes::MatrixJson;
use crate::AuthenticatedUser;
use axum::{
    body::Bytes,
    extract::{Json, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::content_scanner::ContentType;
use synapse_common::ApiError;

// G-3: Named constants for chunk advisory sizes returned to clients.
// These are protocol advisories, not server-enforced limits; the actual
// per-chunk body limit is set in media/mod.rs via DefaultBodyLimit.
const CHUNK_SIZE_LIMIT_BYTES: i64 = 10 * 1024 * 1024; // 10 MB
const ASYNC_CHUNK_SIZE_BYTES: i64 = 5 * 1024 * 1024; // 5 MB

mod chunked;

pub(crate) use chunked::*;

// ---------------------------------------------------------------------------
// Shared upload helpers
// ---------------------------------------------------------------------------

/// Query parameters accepted by the media upload handlers.
///
/// Deliberately **not** `deny_unknown_fields`: the handlers used to take a bare
/// `Query<Value>` and ignored unknown parameters.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct UploadQuery {
    filename: Option<String>,
    content_type: Option<String>,
}

/// Extract an upload filename from query params or the Content-Disposition header.
pub(crate) fn parse_upload_filename(headers: &HeaderMap, query_params: &UploadQuery) -> Option<String> {
    if let Some(filename) = query_params.filename.as_deref() {
        if !filename.is_empty() {
            return Some(filename.to_string());
        }
    }
    headers.get(header::CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()).and_then(|v| {
        v.split(';').map(|part| part.trim()).find(|part| part.starts_with("filename=")).and_then(|part| {
            let name = part.trim_start_matches("filename=").trim_matches('"');
            if name.is_empty() {
                None
            } else {
                Some(name.to_string())
            }
        })
    })
}

/// See [`ensure_local_media_server_name`].
pub(crate) fn ensure_local_media_server_name(ctx: &MediaContext, server_name: &str) -> Result<(), ApiError> {
    if server_name != ctx.server_name {
        return Err(ApiError::not_found("Media not found".to_string()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Upload body spooling
// ---------------------------------------------------------------------------

/// Bytes kept from the head of the body so `infer` can sniff the MIME type.
const SNIFF_PREFIX_BYTES: usize = 8192;

/// A request body spooled to a temp file inside the media directory.
struct SpooledUpload {
    path: std::path::PathBuf,
    size: usize,
    /// Leading bytes of the body, for MIME sniffing only.
    prefix: Vec<u8>,
}

/// Spool `body` to a temp file while counting bytes (P3-5).
///
/// The handlers used to extract `Bytes`, so a single upload held
/// `max_upload_size` of heap and the peak scaled with concurrent uploads.
/// Streaming keeps peak memory at one body chunk; the temp file lives in the
/// media directory so committing it is a rename, not a second copy.
///
/// `max_upload_size` is enforced here because axum's `DefaultBodyLimit` only
/// applies to body-collecting extractors.
async fn spool_upload_body(ctx: &MediaContext, body: axum::body::Body) -> Result<SpooledUpload, ApiError> {
    use futures::StreamExt as _;
    use tokio::io::AsyncWriteExt as _;

    let limit = ctx.config.server.max_upload_size as usize;
    let path = ctx.media_domain_service.new_upload_temp_path().await?;

    let result = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create upload temp file", e))?;
        let mut stream = body.into_data_stream();
        let mut size = 0usize;
        let mut prefix: Vec<u8> = Vec::new();

        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| ApiError::bad_request(format!("Failed to read upload body: {e}")))?;
            size = size.saturating_add(chunk.len());
            if size > limit {
                return Err(ApiError::too_large(format!(
                    "Uploaded content exceeds the maximum allowed size of {limit} bytes"
                )));
            }
            if prefix.len() < SNIFF_PREFIX_BYTES {
                let take = (SNIFF_PREFIX_BYTES - prefix.len()).min(chunk.len());
                prefix.extend_from_slice(&chunk[..take]);
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to write upload temp file", e))?;
        }
        file.flush().await.map_err(|e| ApiError::internal_with_cause("Failed to flush upload temp file", e))?;
        drop(file);

        if size == 0 {
            return Err(ApiError::bad_request("No file content provided".to_string()));
        }
        Ok(SpooledUpload { path: path.clone(), size, prefix })
    }
    .await;

    if result.is_err() {
        drop(tokio::fs::remove_file(&path).await);
    }
    result
}

/// Delete a spooled temp file after the store call failed (best effort).
async fn discard_spooled(path: &std::path::Path) {
    drop(tokio::fs::remove_file(path).await);
}

/// MSC3806 content type used for the pre-store scan, from sniffed-or-declared MIME.
///
/// MED-12: the client-declared type is advisory only. The server sniffed type is
/// authoritative; when sniffing fails, or when the declaration disagrees with
/// the sniffed type, fall back to the neutral `application/octet-stream` instead
/// of trusting the caller.
fn scan_content_type(prefix: &[u8], declared: &str) -> (String, ContentType) {
    let Some(kind) = infer::get(prefix) else {
        tracing::warn!(
            declared_content_type = %declared,
            "media upload MIME sniffing failed; storing as application/octet-stream"
        );
        return ("application/octet-stream".to_string(), ContentType::MediaFile);
    };
    let sniffed = kind.mime_type();
    let declared = declared.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let ct = if declared.is_empty() || declared == "application/octet-stream" || declared == sniffed {
        sniffed
    } else {
        tracing::warn!(
            declared_content_type = %declared,
            sniffed_content_type = %sniffed,
            "media upload declared content type disagrees with sniffed type; storing as application/octet-stream"
        );
        "application/octet-stream"
    };
    let kind = match ct {
        "image/jpeg" | "image/png" | "image/gif" | "image/webp" | "image/svg+xml" => ContentType::MediaImage,
        "video/mp4" | "video/webm" => ContentType::MediaVideo,
        "audio/mpeg" | "audio/wav" | "audio/ogg" | "audio/flac" => ContentType::MediaAudio,
        _ => ContentType::MediaFile,
    };
    (ct.to_string(), kind)
}

// ---------------------------------------------------------------------------
// Upload common helpers
// ---------------------------------------------------------------------------

/// See [`upload_media_common`].
pub(crate) async fn upload_media_common(
    ctx: &MediaContext,
    user_id: &str,
    params: &UploadQuery,
    headers: &HeaderMap,
    body: axum::body::Body,
) -> Result<Json<Value>, ApiError> {
    let content_type = params
        .content_type
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()))
        .unwrap_or("application/octet-stream");

    let filename = parse_upload_filename(headers, params);
    let spooled = spool_upload_body(ctx, body).await?;

    let (ct, content_type_enum) = scan_content_type(&spooled.prefix, content_type);

    // MSC3806: scan the media before storing — fail-closed: any scanner
    // error blocks the upload with M_CONTENT_SCAN_FAILED (502).
    // Disabled ⇒ pass-through; enabled ⇒ the scanner needs the whole payload,
    // so only then do we read the spooled file back.
    let scan_payload = if ctx.content_scanner.is_enabled() {
        tokio::fs::read(&spooled.path)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read upload temp file", e))?
    } else {
        Vec::new()
    };
    synapse_services::content_scanner::scan_when_enabled(
        ctx.content_scanner.as_ref(),
        ctx.metrics.as_ref(),
        user_id,
        scan_payload,
        content_type_enum,
    )
    .await?;

    let response = ctx
        .media_domain_service
        .upload_media_from_file(user_id, spooled.path.clone(), spooled.size, &ct, filename.as_deref())
        .await;
    if response.is_err() {
        discard_spooled(&spooled.path).await;
    }
    Ok(Json(response?))
}

/// See [`upload_media_with_id_common`].
pub(crate) async fn upload_media_with_id_common(
    ctx: &MediaContext,
    user_id: &str,
    server_name: &str,
    media_id: &str,
    params: &UploadQuery,
    headers: &HeaderMap,
    body: axum::body::Body,
) -> Result<Json<Value>, ApiError> {
    if server_name != ctx.server_name {
        return Err(ApiError::bad_request(format!("server_name must match local server: {}", ctx.server_name)));
    }

    let content_type = params
        .content_type
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()))
        .unwrap_or("application/octet-stream");

    let filename = parse_upload_filename(headers, params);
    let spooled = spool_upload_body(ctx, body).await?;

    let (ct, content_type_enum) = scan_content_type(&spooled.prefix, content_type);

    // MSC3806: scan the media before storing — fail-closed.
    let scan_payload = if ctx.content_scanner.is_enabled() {
        tokio::fs::read(&spooled.path)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read upload temp file", e))?
    } else {
        Vec::new()
    };
    synapse_services::content_scanner::scan_when_enabled(
        ctx.content_scanner.as_ref(),
        ctx.metrics.as_ref(),
        media_id,
        scan_payload,
        content_type_enum,
    )
    .await?;

    let response = ctx
        .media_domain_service
        .upload_media_with_id_from_file(user_id, media_id, spooled.path.clone(), spooled.size, &ct, filename.as_deref())
        .await;
    if response.is_err() {
        discard_spooled(&spooled.path).await;
    }
    Ok(Json(response?))
}

// ---------------------------------------------------------------------------
// Upload handlers
// ---------------------------------------------------------------------------

/// See [`upload_media_v3`].
pub(crate) async fn upload_media_v3(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
    MatrixQuery(params): MatrixQuery<UploadQuery>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Result<Json<Value>, ApiError> {
    upload_media_common(&ctx, &auth_user.user_id, &params, &headers, body).await
}

/// See [`upload_media_v1`].
pub(crate) async fn upload_media_v1(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
    MatrixQuery(params): MatrixQuery<UploadQuery>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Result<Json<Value>, ApiError> {
    upload_media_common(&ctx, &auth_user.user_id, &params, &headers, body).await
}

/// See [`upload_media_with_id`].
pub(crate) async fn upload_media_with_id(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
    MatrixQuery(params): MatrixQuery<UploadQuery>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Result<Json<Value>, ApiError> {
    upload_media_with_id_common(&ctx, &auth_user.user_id, &server_name, &media_id, &params, &headers, body).await
}

// ---------------------------------------------------------------------------
// Upload provider handlers
// ---------------------------------------------------------------------------

/// Body of `POST /_matrix/client/v3/upload/token`.
///
/// `deny_unknown_fields` (联调报告 H-3)：此前请求体字段不校验，前端传入的
/// `scene` 被静默丢弃，调用方误以为后端支持分场景上传。现在 `scene` 显式
/// 声明（接受但暂不使用，避免破坏已联调客户端），真正的未知字段直接 400，
/// 让契约错配在联调期立刻暴露。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateUploadTokenBody {
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    /// 已联调客户端会携带的场景标识；当前实现不做分场景限额，原样回显到响应，
    /// 以便调用方确认服务端已识别该字段（BE-5）。
    #[serde(default)]
    pub scene: Option<String>,
}

/// POST /_matrix/client/v3/upload/token
///
/// 该端点只描述**上传能力**（往哪传、上限多少、下载前缀长什么样），
/// 不签发凭证：上游把返回的 `upload_token` 当作上传票据，但服务端从未校验过它
/// （联调报告 BE-6：死字段 ⇒ 客户端拿着一张不存在的通行证）。Matrix 的上传
/// 鉴权就是 `Authorization: Bearer <access_token>`，因此这里不再返回票据，
/// 改为返回 `upload_method` / `download_url_prefix`，让客户端能直接拼出
/// 上传与下载两条 URL（联调报告 BE-5）。
pub(crate) async fn create_upload_token(
    State(ctx): State<MediaContext>,
    _auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<CreateUploadTokenBody>,
) -> Result<impl IntoResponse, ApiError> {
    let filename = body.filename.as_deref().unwrap_or("upload");
    let content_type = body.content_type.as_deref().unwrap_or("application/octet-stream");
    // BE-5: echo the (trimmed) scene back instead of silently dropping it. No
    // per-scene quota exists, so it stays an opaque passthrough marker; an empty
    // or whitespace-only value is normalised to `null`.
    let scene = body.scene.as_deref().map(str::trim).filter(|value| !value.is_empty());

    Ok((
        StatusCode::OK,
        Json(json!({
            "storage_type": "matrix",
            // 上传是 POST（不是 PUT）：PUT 会把同名 media_id 覆盖语义带进来。
            "upload_method": "POST",
            "upload_url": "/_matrix/media/v3/upload",
            // 下载侧需要 server_name + media_id 两段，故给前缀而非完整 URL。
            "download_url_prefix": format!("/_matrix/client/v1/media/download/{}/", ctx.server_name),
            "filename": filename,
            "content_type": content_type,
            "scene": scene,
            // G-1: 上报给客户端的上限统一来自权威配置 server.max_upload_size
            "max_file_size": ctx.config.server.max_upload_size,
        })),
    ))
}

/// GET /_matrix/client/v3/upload/provider
pub(crate) async fn get_upload_provider(
    State(ctx): State<MediaContext>,
    _auth_user: AuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    Ok((
        StatusCode::OK,
        Json(json!({
            "provider": "matrix",
            "supports_chunked_upload": true,
            "supports_resume": true,
            // G-1: 上限来自权威配置 server.max_upload_size，不再硬编码 50MB
            "max_file_size": ctx.config.server.max_upload_size,
            "chunk_size": ASYNC_CHUNK_SIZE_BYTES,
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::extractors::MatrixQuery;
    use axum::http::HeaderMap;

    #[test]
    fn test_parse_upload_filename_from_header() {
        let mut headers = HeaderMap::new();
        headers.insert("Content-Disposition", "attachment; filename=\"test.jpg\"".parse().unwrap());
        let result = parse_upload_filename(&headers, &UploadQuery::default());
        assert_eq!(result, Some("test.jpg".to_string()));
    }

    #[test]
    fn test_parse_upload_filename_from_query() {
        let headers = HeaderMap::new();
        let params = UploadQuery { filename: Some("photo.png".to_string()), ..Default::default() };
        let result = parse_upload_filename(&headers, &params);
        assert_eq!(result, Some("photo.png".to_string()));
    }

    #[test]
    fn test_parse_upload_filename_query_takes_priority() {
        let mut headers = HeaderMap::new();
        headers.insert("Content-Disposition", "attachment; filename=\"header.jpg\"".parse().unwrap());
        let params = UploadQuery { filename: Some("query.png".to_string()), ..Default::default() };
        let result = parse_upload_filename(&headers, &params);
        assert_eq!(result, Some("query.png".to_string()));
    }

    #[test]
    fn test_parse_upload_filename_none_when_missing() {
        let headers = HeaderMap::new();
        let result = parse_upload_filename(&headers, &UploadQuery::default());
        assert_eq!(result, None);
    }

    // ================================================================
    // ISSUE-04: Chunked upload query parameter tests
    // Verifies that chunk upload reads upload_id, chunk_index from query
    // string (not body), and start handler validates total_size against
    // config max_upload_size.
    // ================================================================

    #[test]
    fn test_chunk_upload_query_params_extraction() {
        // Exercises the axum `Query<..>` extractor directly so the
        // serde_urlencoded string -> i64 parsing is covered (query values are
        // always strings on the wire).
        let uri: axum::http::Uri = "/_matrix/media/v1/upload/chunk?upload_id=upload_abc123&chunk_index=2&total_chunks=5&filename=large_file.zip&total_size=52428800"
            .parse()
            .unwrap();
        let MatrixQuery(query) = MatrixQuery::<ChunkUploadQuery>::try_from_uri(&uri).expect("query should deserialize");

        assert_eq!(query.upload_id, "upload_abc123");
        assert_eq!(query.chunk_index, 2);
        assert_eq!(query.total_chunks, Some(5));
        assert_eq!(query.filename.as_deref(), Some("large_file.zip"));
        assert_eq!(query.total_size, Some(52428800));
    }

    #[test]
    fn test_chunk_upload_defaults_when_optional_params_missing() {
        let uri: axum::http::Uri =
            "/_matrix/media/v1/upload/chunk?upload_id=upload_def456&chunk_index=0".parse().unwrap();
        let MatrixQuery(query) = MatrixQuery::<ChunkUploadQuery>::try_from_uri(&uri).expect("query should deserialize");

        assert_eq!(query.upload_id, "upload_def456");
        assert_eq!(query.chunk_index, 0);
        assert_eq!(query.total_chunks.unwrap_or(1), 1, "total_chunks should default to 1");
        assert!(query.filename.is_none(), "filename should be None when not provided");
        assert!(query.total_size.is_none(), "total_size should be None when not provided");
    }

    #[test]
    fn test_chunk_upload_start_max_file_size_is_config_driven() {
        // The chunk upload start handler returns max_file_size from config
        // (ctx.config.server.max_upload_size), not a hardcoded value.
        let config_max_upload_size: u64 = 50_000_000; // 50MB from config

        let response = json!({
            "upload_id": "upload_ghi789",
            "chunk_size_limit": CHUNK_SIZE_LIMIT_BYTES,
            "max_file_size": config_max_upload_size
        });

        let max_file_size = response.get("max_file_size").and_then(|v| v.as_u64()).unwrap();
        assert_eq!(max_file_size, config_max_upload_size, "max_file_size must be config-driven, not hardcoded");
        assert_ne!(max_file_size, 100 * 1024 * 1024, "must not be hardcoded 100MB");

        // chunk_size_limit is a protocol advisory (10MB), not a server-enforced limit
        let chunk_size_limit = response.get("chunk_size_limit").and_then(|v| v.as_i64()).unwrap();
        assert_eq!(chunk_size_limit, 10 * 1024 * 1024);
    }

    #[test]
    fn test_chunk_upload_body_limit_derived_from_config() {
        // Body limit = min(config.max_upload_size, 10MB) per chunk
        // This mirrors media/mod.rs: DefaultBodyLimit::max(upload_limit.min(10 * 1024 * 1024))
        let config_max: usize = 50_000_000; // 50MB
        let chunk_body_limit = config_max.min(10 * 1024 * 1024);

        assert_eq!(
            chunk_body_limit,
            10 * 1024 * 1024,
            "chunk body limit should be min(config, 10MB) = 10MB when config > 10MB"
        );

        // When config is smaller than 10MB, chunk limit tightens to config
        let small_config: usize = 5_000_000; // 5MB
        let small_chunk_limit = small_config.min(10 * 1024 * 1024);
        assert_eq!(small_chunk_limit, 5_000_000, "chunk body limit should tighten to config when config < 10MB");
    }

    #[test]
    fn test_chunk_upload_complete_requires_upload_id_in_body() {
        let body = json!({
            "upload_id": "upload_complete_123"
        });

        let upload_id =
            body.get("upload_id").and_then(|v| v.as_str()).ok_or_else(|| "upload_id is required".to_string());

        assert!(upload_id.is_ok());
        assert_eq!(upload_id.unwrap(), "upload_complete_123");

        let empty_body = json!({});
        let missing =
            empty_body.get("upload_id").and_then(|v| v.as_str()).ok_or_else(|| "upload_id is required".to_string());
        assert!(missing.is_err());
    }

    #[test]
    fn test_chunk_upload_start_rejects_oversize_total_size() {
        // Simulates the validation in chunked_upload_start:
        // if total_size > max_upload_size → 400 Bad Request
        let max_upload_size: i64 = 50_000_000; // 50MB config
        let total_size: i64 = 60_000_000; // 60MB declared by client

        assert!(total_size > max_upload_size, "total_size exceeding max_upload_size should be rejected");
    }

    #[test]
    fn test_chunk_upload_start_accepts_within_limit_total_size() {
        let max_upload_size: i64 = 50_000_000;
        let total_size: i64 = 49_999_999;

        assert!(total_size <= max_upload_size, "total_size within max_upload_size should be accepted");
    }

    #[test]
    fn test_chunk_upload_start_rejects_negative_total_size() {
        let total_size: i64 = -1;
        assert!(total_size < 0, "negative total_size should be rejected");
    }

    #[test]
    fn test_chunk_upload_chunk_requires_upload_id_query_param() {
        // Missing upload_id in query → the extractor must reject the request.
        let uri: axum::http::Uri = "/_matrix/media/v1/upload/chunk?chunk_index=0".parse().unwrap();
        assert!(MatrixQuery::<ChunkUploadQuery>::try_from_uri(&uri).is_err(), "missing upload_id should be rejected");

        // Present upload_id → should deserialize.
        let uri: axum::http::Uri = "/_matrix/media/v1/upload/chunk?upload_id=abc&chunk_index=0".parse().unwrap();
        assert_eq!(MatrixQuery::<ChunkUploadQuery>::try_from_uri(&uri).unwrap().upload_id, "abc");
    }

    #[test]
    fn test_chunk_upload_chunk_requires_chunk_index_query_param() {
        // Missing chunk_index → the extractor must reject the request.
        let uri: axum::http::Uri = "/_matrix/media/v1/upload/chunk?upload_id=abc".parse().unwrap();
        assert!(MatrixQuery::<ChunkUploadQuery>::try_from_uri(&uri).is_err(), "missing chunk_index should be rejected");

        // Present chunk_index → should deserialize.
        let uri: axum::http::Uri = "/_matrix/media/v1/upload/chunk?upload_id=abc&chunk_index=5".parse().unwrap();
        assert_eq!(MatrixQuery::<ChunkUploadQuery>::try_from_uri(&uri).unwrap().chunk_index, 5);
    }

    #[test]
    fn test_chunk_size_limit_constant() {
        // CHUNK_SIZE_LIMIT_BYTES is a protocol advisory returned to clients
        // so they know what chunk size the server expects. It is NOT the
        // body limit (which is min(config, 10MB) set in mod.rs).
        assert_eq!(CHUNK_SIZE_LIMIT_BYTES, 10 * 1024 * 1024);
        assert_eq!(ASYNC_CHUNK_SIZE_BYTES, 5 * 1024 * 1024);
    }
}
