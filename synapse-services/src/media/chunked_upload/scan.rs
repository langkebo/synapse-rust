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
        let (_, kind) = sniff_content_type(&completed.data, completed.content_type.as_deref());
        scan_when_enabled(scanner, metrics, user_id, completed.data, kind).await
    }
}

/// 分片完成时只需要归一后的 MIME 字符串，扫描分类由调用方另行处理。
pub(crate) fn sniff_mime(data: &[u8], declared: Option<&str>) -> String {
    sniff_content_type(data, declared).0
}

/// 与普通上传一致的字节嗅探：服务端识别类型为准，嗅探失败或与声明冲突时
/// 降级为 `application/octet-stream`，并返回对应的扫描分类。
pub(crate) fn sniff_content_type(data: &[u8], declared: Option<&str>) -> (String, ContentType) {
    let Some(kind) = infer::get(data) else {
        tracing::warn!(
            declared_content_type = ?declared,
            "chunked upload MIME sniffing failed; storing as application/octet-stream"
        );
        return ("application/octet-stream".to_string(), ContentType::MediaFile);
    };
    let sniffed = kind.mime_type();
    let declared = declared.unwrap_or("").split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let ct = if declared.is_empty() || declared == "application/octet-stream" || declared == sniffed {
        sniffed
    } else {
        tracing::warn!(
            declared_content_type = %declared,
            sniffed_content_type = %sniffed,
            "chunked upload declared content type disagrees with sniffed type; storing as application/octet-stream"
        );
        "application/octet-stream"
    };
    (ct.to_string(), classify_content_type(Some(ct)))
}

/// 按归一后的 MIME 归类，供扫描策略选择（与普通上传的映射保持一致）。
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

    #[test]
    fn sniffed_content_type_overrides_forged_declaration() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
        let (ct, kind) = sniff_content_type(&png, Some("image/png"));
        assert_eq!(ct, "image/png");
        assert!(matches!(kind, ContentType::MediaImage));

        let (ct, kind) = sniff_content_type(b"<html>not an image</html>", Some("image/png"));
        assert_eq!(ct, "application/octet-stream");
        assert!(matches!(kind, ContentType::MediaFile));

        let (ct, kind) = sniff_content_type(&png, Some("image/jpeg"));
        assert_eq!(ct, "application/octet-stream", "mismatched declaration must be downgraded");
        assert!(matches!(kind, ContentType::MediaFile));
    }
}
