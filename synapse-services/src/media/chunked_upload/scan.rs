//! 分片上传完成前的内容扫描（审计 MED-07）。
//!
//! 普通上传在落盘前走 `scan_when_enabled`，但分片上传的完成路径直接把组装好的
//! 字节写进存储，开启 ClamAV 也能被绕过。这里在 `complete_chunked_upload`
//! **之前**对组装结果做同一条 fail-closed 扫描。
//!
//! 本模块是 `media` 的后代模块，因此可以访问 `MediaDomainService` 的私有字段；
//! 这样不必扩大 `media/mod.rs` 的公开接口，也避免触碰文件体量棘轮。

use synapse_common::content_scanner::ContentType;
use synapse_common::metrics::MetricsCollector;
use synapse_common::ApiError;

use crate::content_scanner::{scan_when_enabled, ContentScanner};
use crate::media::MediaDomainService;

impl MediaDomainService {
    /// 对已组装完成的分片上传做内容扫描；扫描不通过则返回错误，调用方不得完成落盘。
    ///
    /// 只加载一次数据：扫描与随后的 `complete_chunked_upload` 各读一次分片表，
    /// 是为了保持完成路径的既有事务/配额语义不变。分片在 `status=complete` 后
    /// 无法再追加，两次读取之间不存在可被用户利用的窗口。
    pub async fn scan_completed_chunked_upload(
        &self,
        upload_id: &str,
        user_id: &str,
        scanner: &ContentScanner,
        metrics: &MetricsCollector,
    ) -> Result<(), ApiError> {
        let completed = self.chunked_upload_service.load_completed_upload(upload_id, user_id).await?;
        let kind = classify_content_type(completed.content_type.as_deref());
        scan_when_enabled(scanner, metrics, user_id, completed.data, kind).await
    }
}

/// 按声明的 MIME 归类，供扫描策略选择（与普通上传的映射保持一致）。
fn classify_content_type(content_type: Option<&str>) -> ContentType {
    let mime = content_type.unwrap_or_default().split(';').next().unwrap_or_default().trim();
    match mime {
        "image/jpeg" | "image/png" | "image/gif" | "image/webp" | "image/svg+xml" => ContentType::MediaImage,
        "video/mp4" | "video/webm" => ContentType::MediaVideo,
        "audio/mpeg" | "audio/wav" | "audio/ogg" | "audio/flac" => ContentType::MediaAudio,
        _ => ContentType::MediaFile,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_known_media_types() {
        assert!(matches!(classify_content_type(Some("image/png")), ContentType::MediaImage));
        assert!(matches!(classify_content_type(Some("video/mp4; codecs=avc1")), ContentType::MediaVideo));
        assert!(matches!(classify_content_type(Some("audio/ogg")), ContentType::MediaAudio));
        assert!(matches!(classify_content_type(Some("application/pdf")), ContentType::MediaFile));
        assert!(matches!(classify_content_type(None), ContentType::MediaFile));
    }
}
