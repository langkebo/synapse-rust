//! 联邦远端媒体/缩略图抓取：限流读取与错误体预览。
//!
//! 独立的唯一原因是 `download.rs` 的单文件行数上限；这里的逻辑与本地媒体的
//! 鉴权、房间成员校验无关，调用方通过 `super::build_proxy_media_headers`
//! 统一构造代理响应头。

use super::{build_proxy_media_headers, MediaContext};
use axum::body::Bytes;
use futures::{Stream, StreamExt};
use synapse_common::ApiError;

/// How much of a **failed** federation response body we read for diagnostics.
///
/// The preview is only ever logged; 4 KiB is enough for an error string while
/// keeping a hostile peer from making us allocate an unbounded buffer.
pub(super) const MAX_ERROR_BODY_BYTES: usize = 4096;

/// Read at most `limit` bytes from a remote body.
///
/// Returns the bytes consumed and whether the stream still had more data. A
/// chunk that would cross the ceiling is truncated, so the returned buffer is
/// never larger than `limit`.
pub(super) async fn read_body_capped<S, E>(stream: S, limit: usize) -> Result<(Vec<u8>, bool), String>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: std::fmt::Display,
{
    futures::pin_mut!(stream);
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        let remaining = limit.saturating_sub(body.len());
        if chunk.len() > remaining {
            body.extend_from_slice(&chunk[..remaining]);
            return Ok((body, true));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, false))
}

/// Read a bounded preview of a failed federation response body, for logging.
///
/// The text never reaches the client: echoing a peer's error body would reflect
/// whatever it chose to send (proxies, internal host names, HTML pages).
pub(super) async fn read_error_body_preview(resp: reqwest::Response) -> (usize, String) {
    match read_body_capped(resp.bytes_stream(), MAX_ERROR_BODY_BYTES).await {
        Ok((bytes, truncated)) => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let preview =
                if truncated { format!("{text}…<truncated at {MAX_ERROR_BODY_BYTES} bytes>") } else { text };
            (bytes.len(), preview)
        }
        Err(e) => (0, format!("<failed to read body: {e}>")),
    }
}

/// Fetch remote thumbnail via federation.
pub(super) async fn fetch_remote_thumbnail_via_federation(
    ctx: &MediaContext,
    server_name: &str,
    media_id: &str,
    width: u32,
    height: u32,
    method: &str,
    animated: bool,
) -> Result<synapse_services::media::MediaResponsePayload, ApiError> {
    let federation_client = ctx.federation_client.clone();
    let resp = federation_client
        .media_thumbnail(server_name, server_name, media_id, width, height, method, animated)
        .await
        .map_err(|e| ApiError::not_found(format!("Remote thumbnail not reachable: {e}")))?;

    let status = resp.status();
    if !status.is_success() {
        let (preview_len, preview) = read_error_body_preview(resp).await;
        tracing::warn!(
            %status,
            body_bytes = preview_len,
            body = %preview,
            "remote thumbnail fetch failed"
        );
        return Err(ApiError::not_found(format!("Remote thumbnail fetch failed: {status}")));
    }

    // Animated thumbnails use WebP, static use JPEG
    let content_type = if animated { "image/webp" } else { "image/jpeg" };

    let max_bytes = usize::try_from(ctx.config.media.remote_thumbnail_max_bytes).unwrap_or(usize::MAX);
    let content = match read_body_capped(resp.bytes_stream(), max_bytes).await {
        Ok((content, false)) => content,
        Ok((_, true)) => {
            return Err(ApiError::too_large(format!("Remote thumbnail exceeds the {max_bytes}-byte limit")));
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to read remote thumbnail body");
            return Err(ApiError::internal("Failed to read remote thumbnail body"));
        }
    };

    let headers = build_proxy_media_headers(content_type.to_string(), content.len(), None);
    Ok(synapse_services::media::MediaResponsePayload { content, headers })
}
