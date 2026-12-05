//! Content Scanner types (MSC3806).
//!
//! This module defines the configuration and request/response types for
//! content scanning services. The actual scanning logic lives in
//! `synapse_services::content_scanner`.

use serde::{Deserialize, Serialize};

/// The `ContentScanResult` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentScanResult {
    /// The `safe` field.
    pub safe: bool,
    /// The `threat_type` field.
    pub threat_type: Option<String>,
    /// The `threat_message` field.
    pub threat_message: Option<String>,
    /// The `scan_timestamp` field.
    pub scan_timestamp: i64,
}

/// The `ScanRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanRequest {
    /// The `content_id` field.
    pub content_id: String,
    /// The `content_type` field.
    pub content_type: ContentType,
    /// The `data` field.
    pub data: Vec<u8>,
}

/// The `ContentType` enum.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContentType {
    /// The `MediaImage` variant.
    MediaImage,
    /// The `MediaVideo` variant.
    MediaVideo,
    /// The `MediaAudio` variant.
    MediaAudio,
    /// The `MediaFile` variant.
    MediaFile,
    /// The `MessageText` variant.
    MessageText,
    /// The `FileAttachment` variant.
    FileAttachment,
}

impl ContentType {
    /// See [`as_str`].
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MediaImage => "media_image",
            Self::MediaVideo => "media_video",
            Self::MediaAudio => "media_audio",
            Self::MediaFile => "media_file",
            Self::MessageText => "message_text",
            Self::FileAttachment => "file_attachment",
        }
    }
}

impl std::str::FromStr for ContentType {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "media_image" => Ok(Self::MediaImage),
            "media_video" => Ok(Self::MediaVideo),
            "media_audio" => Ok(Self::MediaAudio),
            "media_file" => Ok(Self::MediaFile),
            "message_text" => Ok(Self::MessageText),
            "file_attachment" => Ok(Self::FileAttachment),
            _ => Err(()),
        }
    }
}

/// The `ContentScannerConfig` struct.
///
/// `#[serde(default)]` is on the **struct**, not on individual fields, so a
/// partial `content_scanner:` block in `homeserver.yaml` inherits the manual
/// `Default` impl below (`scan_timeout_ms: 30_000`). Field-level defaults would
/// use the *type* default instead and silently set the timeout to 0.
///
/// NB: `block_on_scan_failure` used to live here but was a **write-only** knob —
/// the scan path is unconditionally fail-closed — so it was removed.
///
/// # MED-13: scanning is disabled by default
///
/// `enabled` defaults to `false`, so a stock deployment performs **no AV scanning
/// at all** and accepts any uploaded bytes. There is no silent fallback scanner:
/// when `enabled` is false the upload path is a pass-through. Operators who rely
/// on malware scanning must set `content_scanner.enabled: true` and configure a
/// reachable ClamAV socket / webhook, otherwise uploads of unscannable or
/// malicious types are neither rejected nor quarantined. The service layer emits
/// a startup `WARN` when this setting is disabled (see
/// `synapse_services::container`), so the risk is visible in the boot logs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ContentScannerConfig {
    /// The `enabled` field.
    pub enabled: bool,
    /// The `scanner_type` field.
    pub scanner_type: ScannerType,
    /// The `clamav_socket_path` field.
    pub clamav_socket_path: Option<String>,
    /// The `webhook_url` field.
    pub webhook_url: Option<String>,
    /// The `webhook_secret` field.
    pub webhook_secret: Option<String>,
    /// The `scan_timeout_ms` field.
    pub scan_timeout_ms: u64,
}

impl Default for ContentScannerConfig {
    /// MED-13: intentionally `enabled: false`. See the struct-level docs: a
    /// disabled scanner is a pass-through, not a safe default for untrusted
    /// media. Startup logging warns explicitly when this default is in effect.
    fn default() -> Self {
        Self {
            enabled: false,
            scanner_type: ScannerType::ClamAv,
            clamav_socket_path: None,
            webhook_url: None,
            webhook_secret: None,
            scan_timeout_ms: 30000,
        }
    }
}

/// The `ScannerType` enum.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScannerType {
    #[default]
    /// The `ClamAv` variant.
    ClamAv,
    /// The `Webhook` variant.
    Webhook,
    /// The `Disabled` variant.
    Disabled,
}

/// The `WebhookScanRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookScanRequest {
    /// The `content_id` field.
    pub content_id: String,
    /// The `content_type` field.
    pub content_type: String,
    /// The `file_name` field.
    pub file_name: Option<String>,
    /// The `file_size` field.
    pub file_size: u64,
    /// The `checksum` field.
    pub checksum: Option<String>,
}

/// The `WebhookScanResponse` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookScanResponse {
    /// The `safe` field.
    pub safe: bool,
    /// The `threat_type` field.
    pub threat_type: Option<String>,
    /// The `threat_message` field.
    pub threat_message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::ContentType;

    const ALL: [ContentType; 6] = [
        ContentType::MediaImage,
        ContentType::MediaVideo,
        ContentType::MediaAudio,
        ContentType::MediaFile,
        ContentType::MessageText,
        ContentType::FileAttachment,
    ];

    #[test]
    fn as_str_and_from_str_round_trip_every_variant() {
        // `as_str`/`FromStr` 是走 `content_scanner` 配置与 webhook 载荷的字符串口径，
        // 两者一旦不同步，配置里写的类型就会被静默当成未知值。
        for variant in ALL {
            let text = variant.as_str();
            assert_eq!(text.parse::<ContentType>(), Ok(variant), "as_str 与 FromStr 不同步: {text}");
        }
    }

    #[test]
    fn as_str_uses_the_snake_case_wire_names() {
        // 这些字面量会出现在 homeserver.yaml 与 webhook 请求体里，属于对外契约。
        assert_eq!(ContentType::MediaImage.as_str(), "media_image");
        assert_eq!(ContentType::MediaVideo.as_str(), "media_video");
        assert_eq!(ContentType::MediaAudio.as_str(), "media_audio");
        assert_eq!(ContentType::MediaFile.as_str(), "media_file");
        assert_eq!(ContentType::MessageText.as_str(), "message_text");
        assert_eq!(ContentType::FileAttachment.as_str(), "file_attachment");
    }

    #[test]
    fn from_str_rejects_unknown_and_differently_cased_names() {
        assert_eq!("application_pdf".parse::<ContentType>(), Err(()));
        assert_eq!("".parse::<ContentType>(), Err(()));
        assert_eq!("Media_Image".parse::<ContentType>(), Err(()));
    }
}
