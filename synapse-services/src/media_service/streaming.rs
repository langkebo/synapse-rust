//! BE-16：媒体字节读取的统一入口。
//!
//! `get_media` 只服务必须拿到完整字节的小对象（如语音消息）；大对象一律走
//! [`MediaService::get_media_file_path`] 或 `MediaDomainService::download_media_stream`
//! 的流式路径。读取失败必须记录日志，不能再靠 `.ok()` 把磁盘故障伪装成「媒体不存在」。

use super::MediaService;

impl MediaService {
    /// 读取媒体的完整字节。
    ///
    /// 文件不存在返回 `None`（调用方按 404 处理）；真正的 IO 错误以 `error!`
    /// 记录后同样返回 `None`，避免把磁盘故障误报成媒体缺失。
    pub async fn get_media(&self, _server_name: &str, media_id: &str) -> Option<Vec<u8>> {
        let file_name = self.find_media_file_name(media_id).await.ok().flatten()?;
        let path = self.media_path.join(file_name);

        match tokio::task::spawn_blocking(move || std::fs::read(path)).await {
            Ok(Ok(bytes)) => Some(bytes),
            Ok(Err(e)) => {
                tracing::error!(media_id, error = %e, "failed to read media file");
                None
            }
            Err(e) => {
                tracing::error!(media_id, error = %e, "media read task failed");
                None
            }
        }
    }
}
