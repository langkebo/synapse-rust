use crate::middleware::FederationRequestAuth;
use crate::routes::context::FederationContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::{MediaId, ServerName};
use axum::body::Body;
use axum::extract::{Extension, State};
use axum::response::{IntoResponse, Response};
use synapse_common::*;
use tokio_util::io::ReaderStream;

/// Query parameters accepted by [`media_thumbnail`].
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct FederationThumbnailQuery {
    width: Option<String>,
    height: Option<String>,
    method: Option<String>,
}

fn validate_federation_media_server_name(ctx: &FederationContext, server_name: &str) -> Result<(), ApiError> {
    if server_name != ctx.server_name {
        return Err(ApiError::not_found("Media is not hosted on this server".to_string()));
    }

    Ok(())
}

/// MED-08: federation media reads must honour quarantine just like client reads.
///
/// Federation callers are never administrators, so quarantined media is treated
/// as absent: the `403` the shared helper returns is remapped to the same `404`
/// used for unknown media, so the response does not reveal that the media exists.
async fn ensure_federation_media_not_quarantined(
    ctx: &FederationContext,
    server_name: &str,
    media_id: &str,
) -> Result<(), ApiError> {
    if ctx.media_domain_service.ensure_media_not_quarantined(false, server_name, media_id).await.is_err() {
        return Err(ApiError::not_found("Media not found".to_string()));
    }
    Ok(())
}

/// Federation media reads are only allowed when the authenticated origin server
/// still has a joined member in at least one room that references the media.
async fn ensure_federation_media_origin_access(
    ctx: &FederationContext,
    origin: &str,
    server_name: &str,
    media_id: &str,
) -> Result<(), ApiError> {
    let Some(access) = ctx.media_service.media_room_access(server_name, media_id, None).await? else {
        return Err(ApiError::not_found("Media not found".to_string()));
    };
    // 未被任何房间引用的本地媒体无法向联邦证明可公开性，默认拒绝（fail-closed）。
    if !access.room_scoped {
        return Err(ApiError::not_found("Media not found".to_string()));
    }
    if ctx.media_service.media_room_server_access(server_name, media_id, origin).await?.unwrap_or(false) {
        return Ok(());
    }
    Err(ApiError::not_found("Media not found".to_string()))
}

fn parse_federation_query_i64(raw: Option<&str>, key: &str, default: i64) -> Result<i64, ApiError> {
    match raw {
        Some(value) => value.parse::<i64>().map_err(|_| ApiError::bad_request(format!("Invalid '{key}' parameter"))),
        None => Ok(default),
    }
}

/// See [`media_download`].
pub(super) async fn media_download(
    State(ctx): State<FederationContext>,
    Extension(auth): Extension<FederationRequestAuth>,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
) -> Result<Response, ApiError> {
    validate_federation_media_server_name(&ctx, &server_name)?;
    ensure_federation_media_origin_access(&ctx, &auth.origin, &server_name, &media_id).await?;
    ensure_federation_media_not_quarantined(&ctx, &server_name, &media_id).await?;

    // BE-16: 复用统一的流式接口，文件边读边转发，不再整份读入内存。
    let payload = ctx.media_domain_service.download_media_stream(&server_name, &media_id, None).await?;
    let headers = federation_media_response_headers(payload.headers.content_type, payload.headers.content_length);

    Ok((headers, Body::from_stream(ReaderStream::new(payload.file))).into_response())
}

/// See [`media_thumbnail`].
pub(super) async fn media_thumbnail(
    State(ctx): State<FederationContext>,
    Extension(auth): Extension<FederationRequestAuth>,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
    MatrixQuery(query): MatrixQuery<FederationThumbnailQuery>,
) -> Result<impl IntoResponse, ApiError> {
    validate_federation_media_server_name(&ctx, &server_name)?;
    ensure_federation_media_origin_access(&ctx, &auth.origin, &server_name, &media_id).await?;
    ensure_federation_media_not_quarantined(&ctx, &server_name, &media_id).await?;

    let width = parse_federation_query_i64(query.width.as_deref(), "width", 100)?;
    let height = parse_federation_query_i64(query.height.as_deref(), "height", 100)?;
    let method = query.method.as_deref().unwrap_or("scale");

    const MAX_FEDERATION_THUMBNAIL_DIMENSION: i64 = 4096;
    if width < 1
        || height < 1
        || width > MAX_FEDERATION_THUMBNAIL_DIMENSION
        || height > MAX_FEDERATION_THUMBNAIL_DIMENSION
    {
        return Err(ApiError::bad_request(format!(
            "Thumbnail dimensions must be between 1 and {MAX_FEDERATION_THUMBNAIL_DIMENSION}"
        )));
    }

    let content =
        ctx.media_service.get_thumbnail(&server_name, &media_id, width as u32, height as u32, method, false).await?;
    let content_type = federation_guess_content_type(&media_id, &content).to_string();
    let headers = federation_media_response_headers(content_type, content.len());

    Ok((headers, content))
}

/// MED-27: federation media responses carry the same defensive headers as local
/// media downloads so a browser that follows a federation URL cannot be tricked
/// into rendering attacker-controlled content.
fn federation_media_response_headers(content_type: String, content_length: usize) -> [(String, String); 6] {
    [
        ("Content-Type".to_string(), content_type),
        ("Content-Length".to_string(), content_length.to_string()),
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
        ("Content-Security-Policy".to_string(), "default-src 'none'".to_string()),
        ("Content-Disposition".to_string(), "attachment".to_string()),
        ("Cross-Origin-Resource-Policy".to_string(), "cross-origin".to_string()),
    ]
}

fn federation_guess_content_type(filename: &str, data: &[u8]) -> &'static str {
    if let Some(kind) = infer::get(data) {
        return kind.mime_type();
    }

    let lower = filename.to_ascii_lowercase();

    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else if lower.ends_with(".webm") {
        "video/webm"
    } else if lower.ends_with(".ogg") {
        "audio/ogg"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else {
        "application/octet-stream"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::assembly::declared_ledger_all;
    use crate::routes::route_ledger::RouteEntry;

    /// Helper: extract media routes from the real derived route ledger
    fn media_route_manifest() -> Vec<RouteEntry> {
        declared_ledger_all()
            .iter()
            .filter(|e| {
                e.registered_by == "federation" && (e.path.contains("/download") || e.path.contains("/thumbnail"))
            })
            .cloned()
            .collect()
    }

    #[test]
    fn test_federation_media_routes_from_real_ledger() {
        // Validate that federation media routes are properly registered
        let routes = media_route_manifest();
        assert!(!routes.is_empty(), "Expected at least one federation media route");

        // Check for expected endpoints
        let paths: Vec<&str> = routes.iter().map(|e| e.path).collect();
        assert!(paths.iter().any(|p| p.contains("/download")), "Missing /download endpoint");
        assert!(paths.iter().any(|p| p.contains("/thumbnail")), "Missing /thumbnail endpoint");
    }

    #[test]
    fn test_federation_media_routes_have_correct_methods() {
        let routes = media_route_manifest();
        let methods: Vec<_> = routes.iter().map(|e| e.method.as_str()).collect();

        // Both download and thumbnail should be GET
        assert!(methods.contains(&"GET"), "Expected GET method for media routes");
    }

    #[test]
    fn test_parse_federation_query_i64_parses_numeric_string() {
        assert_eq!(parse_federation_query_i64(Some("200"), "width", 100).unwrap(), 200);
    }

    #[test]
    fn test_parse_federation_query_i64_parses_other_numeric_string() {
        assert_eq!(parse_federation_query_i64(Some("300"), "width", 100).unwrap(), 300);
    }

    #[test]
    fn test_parse_federation_query_i64_with_default_when_missing() {
        assert_eq!(parse_federation_query_i64(None, "width", 100).unwrap(), 100);
    }

    #[test]
    fn test_parse_federation_query_i64_rejects_bracketed_value() {
        let result = parse_federation_query_i64(Some("[1, 2]"), "width", 100);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().http_status(), http::StatusCode::BAD_REQUEST);
    }

    #[test]
    fn test_parse_federation_query_i64_rejects_invalid_string() {
        let result = parse_federation_query_i64(Some("abc"), "width", 100);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().http_status(), http::StatusCode::BAD_REQUEST);
    }

    #[test]
    fn test_federation_media_response_headers_structure() {
        let headers = federation_media_response_headers("image/png".to_string(), 1024);
        assert_eq!(headers[0].0, "Content-Type");
        assert_eq!(headers[0].1, "image/png");
        assert_eq!(headers[1].0, "Content-Length");
        assert_eq!(headers[1].1, "1024");
    }

    #[test]
    fn test_federation_media_response_headers_are_hardened() {
        let headers = federation_media_response_headers("text/html".to_string(), 10);
        let value = |name: &str| headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
        assert_eq!(value("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(value("Content-Security-Policy"), Some("default-src 'none'"));
        assert_eq!(value("Content-Disposition"), Some("attachment"));
        assert_eq!(value("Cross-Origin-Resource-Policy"), Some("cross-origin"));
    }

    #[test]
    fn test_federation_guess_content_type_from_infer() {
        // PNG magic bytes: 89 50 4E 47
        let data = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(federation_guess_content_type("anything.bin", &data), "image/png");
    }

    #[test]
    fn test_federation_guess_content_type_from_extension_jpeg() {
        // infer library might not detect JPEG from partial bytes, so the
        // extension fallback should handle it.
        let data = [0xFF, 0xD8, 0xFF]; // partial JPEG
        assert_eq!(federation_guess_content_type("photo.jpg", &data), "image/jpeg");
    }

    #[test]
    fn test_federation_guess_content_type_from_extension_png() {
        let data = [0x00; 1]; // no infer match
        assert_eq!(federation_guess_content_type("icon.png", &data), "image/png");
    }

    #[test]
    fn test_federation_guess_content_type_from_extension_svg() {
        let data = [0x00; 1];
        assert_eq!(federation_guess_content_type("drawing.svg", &data), "image/svg+xml");
    }

    #[test]
    fn test_federation_guess_content_type_from_extension_webm() {
        let data = [0x00; 1];
        assert_eq!(federation_guess_content_type("video.webm", &data), "video/webm");
    }

    #[test]
    fn test_federation_guess_content_type_unknown_extension() {
        let data = [0x00; 1];
        assert_eq!(federation_guess_content_type("file.xyz", &data), "application/octet-stream");
    }

    #[test]
    fn test_federation_guess_content_type_no_extension() {
        let data = [0x00; 1];
        assert_eq!(federation_guess_content_type("file", &data), "application/octet-stream");
    }

    #[test]
    fn test_federation_guess_content_type_uppercase_extension() {
        let data = [0x00; 1];
        assert_eq!(federation_guess_content_type("ICON.PNG", &data), "image/png");
        assert_eq!(federation_guess_content_type("VIDEO.MP4", &data), "video/mp4");
    }
}
