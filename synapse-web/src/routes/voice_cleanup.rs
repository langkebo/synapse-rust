use super::AppState;

/// 语音元数据校验失败时回滚已落盘的媒体，避免孤儿文件与配额泄漏。
pub(super) async fn rollback_uploaded_media(
    app: &AppState,
    server_name: &str,
    media_uri: Option<&str>,
    uploader: &str,
) {
    let Some(media_id) = media_uri.and_then(|uri| uri.rsplit('/').next()) else {
        return;
    };
    if let Err(error) =
        app.services.extensions.media_domain_service.delete_media_for_user(server_name, media_id, uploader).await
    {
        ::tracing::warn!(
            media_id = %media_id,
            error = %error,
            "Failed to clean up voice media after metadata validation failure"
        );
    }
}
