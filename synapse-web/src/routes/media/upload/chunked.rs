//! Chunked media upload endpoints (`/_matrix/media/v1/upload/chunk*`).

use super::*;

/// Narrow a client-supplied `i64` to the `i32` the service uses.
///
/// A bare `as i32` silently wraps: `chunk_index=4294967296` became `0`, which
/// then overwrote the first chunk instead of being rejected. Both fields are
/// client-controlled, so an out-of-range value is a 400, not a truncation.
fn narrow_i32(value: i64, field: &str) -> Result<i32, ApiError> {
    i32::try_from(value).map_err(|_| ApiError::bad_request(format!("{field} {value} is out of range")))
}

// ---------------------------------------------------------------------------
// Chunked upload handlers
// ---------------------------------------------------------------------------

/// Query parameters for `POST /_matrix/media/v1/upload/chunk`.
///
/// Deserialised by axum's `Query<..>` extractor, which parses the query string
/// through `serde_urlencoded`; numeric fields therefore accept the string form
/// (e.g. `chunk_index=2`) natively.
#[derive(Debug, Deserialize)]
pub(crate) struct ChunkUploadQuery {
    pub upload_id: String,
    pub chunk_index: i64,
    pub total_chunks: Option<i64>,
    pub filename: Option<String>,
    pub total_size: Option<i64>,
}

/// Query parameters for `GET /_matrix/media/v1/upload/chunk/progress`.
#[derive(Debug, Deserialize)]
pub(crate) struct ChunkProgressQuery {
    pub upload_id: String,
}

/// Body of `POST /_matrix/media/v1/upload/chunk/start`.
#[derive(Debug, Deserialize)]
pub(crate) struct ChunkedUploadStartBody {
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub total_size: Option<i64>,
    #[serde(default)]
    pub total_chunks: Option<i64>,
}

/// POST /_matrix/media/v1/upload/chunk/start
pub(crate) async fn chunked_upload_start(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<ChunkedUploadStartBody>,
) -> Result<Json<Value>, ApiError> {
    let filename = body.filename.as_deref();
    let content_type = body.content_type.as_deref();
    let total_size = body.total_size;
    let total_chunks = narrow_i32(body.total_chunks.unwrap_or(1), "total_chunks")?;

    if total_chunks < 1 {
        return Err(ApiError::bad_request("total_chunks must be at least 1".to_string()));
    }

    // ISSUE-04: early rejection if declared total_size exceeds server max_upload_size.
    // FUNC-06: 超限必须回 413 `M_TOO_LARGE`（而非 400），与普通上传的语义一致。
    if let Some(size) = total_size {
        if size < 0 {
            return Err(ApiError::bad_request("total_size must not be negative".to_string()));
        }
        let max = ctx.config.server.max_upload_size as i64;
        if size > max {
            return Err(ApiError::too_large(format!("total_size ({size}) exceeds server max_upload_size ({max})")));
        }
    }

    let upload_id = ctx
        .media_domain_service
        .start_chunked_upload(&auth_user.user_id, filename, content_type, total_size, total_chunks)
        .await?;

    Ok(Json(json!({
        "upload_id": upload_id,
        "chunk_size_limit": CHUNK_SIZE_LIMIT_BYTES,
        "max_file_size": ctx.config.server.max_upload_size
    })))
}

/// POST /_matrix/media/v1/upload/chunk
pub(crate) async fn chunked_upload_chunk(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
    headers: HeaderMap,
    MatrixQuery(query): MatrixQuery<ChunkUploadQuery>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    // ISSUE-04: upload_id and chunk_index are required query params (read from
    // query, not body); the extractor rejects a missing required field with 400.
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(|s| s.to_string());

    let request = synapse_services::media::chunked_upload::ChunkUploadRequest {
        upload_id: Some(query.upload_id),
        chunk_index: narrow_i32(query.chunk_index, "chunk_index")?,
        total_chunks: narrow_i32(query.total_chunks.unwrap_or(1), "total_chunks")?,
        chunk_data: body.to_vec(),
        filename: query.filename,
        content_type,
        total_size: query.total_size,
    };

    let response = ctx.media_domain_service.upload_chunk(request, &auth_user.user_id).await?;

    Ok(Json(json!({
        "upload_id": response.upload_id,
        "chunk_index": response.chunk_index,
        "uploaded_chunks": response.uploaded_chunks,
        "total_chunks": response.total_chunks,
        "uploaded_size": response.uploaded_size,
        "status": response.status
    })))
}

/// Body of `POST /_matrix/media/v1/upload/chunk/{complete,cancel}`.
#[derive(Debug, Deserialize)]
pub(crate) struct ChunkedUploadIdBody {
    pub upload_id: String,
}

/// POST /_matrix/media/v1/upload/chunk/complete
pub(crate) async fn chunked_upload_complete(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<ChunkedUploadIdBody>,
) -> Result<Json<Value>, ApiError> {
    let upload_id = body.upload_id.as_str();

    // MED-07: 完成即落盘，扫描必须发生在落盘之前（与普通上传同一条 fail-closed 路径）。
    ctx.media_domain_service
        .scan_completed_chunked_upload(
            upload_id,
            &auth_user.user_id,
            ctx.content_scanner.as_ref(),
            ctx.metrics.as_ref(),
        )
        .await?;

    let response = ctx.media_domain_service.complete_chunked_upload(upload_id, &auth_user.user_id).await?;

    Ok(Json(json!({
        "content_uri": response.content_uri,
        "media_id": response.media_id,
        "size": response.size
    })))
}

/// POST /_matrix/media/v1/upload/chunk/cancel
pub(crate) async fn chunked_upload_cancel(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<ChunkedUploadIdBody>,
) -> Result<Json<Value>, ApiError> {
    let upload_id = body.upload_id.as_str();

    ctx.media_domain_service.cancel_chunked_upload(upload_id, &auth_user.user_id).await?;

    Ok(Json(json!({
        "cancelled": true,
        "upload_id": upload_id
    })))
}

/// GET /_matrix/media/v1/upload/chunk/progress
pub(crate) async fn chunked_upload_progress(
    State(ctx): State<MediaContext>,
    auth_user: AuthenticatedUser,
    MatrixQuery(query): MatrixQuery<ChunkProgressQuery>,
) -> Result<Json<Value>, ApiError> {
    let progress = ctx.media_domain_service.get_chunked_upload_progress(&query.upload_id).await?;

    if progress.user_id != auth_user.user_id {
        return Err(ApiError::forbidden("Upload does not belong to user"));
    }

    Ok(Json(json!({
        "upload_id": progress.upload_id,
        "filename": progress.filename,
        "content_type": progress.content_type,
        "total_size": progress.total_size,
        "uploaded_size": progress.uploaded_size,
        "total_chunks": progress.total_chunks,
        "uploaded_chunks": progress.uploaded_chunks,
        "status": progress.status,
        "expires_at": progress.expires_at
    })))
}
