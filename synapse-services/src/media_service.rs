use synapse_common::current_timestamp_millis;
use synapse_common::media_link_signer::MediaLinkSigner;
use synapse_common::task_queue::RedisTaskQueue;
use synapse_common::*;

use image::DynamicImage;
use sqlx::PgPool;
use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use synapse_storage::admin_media::AdminMediaStorage;
use synapse_storage::media::{MediaRoomAccess, MediaRoomAccessStorage};
use tokio::sync::RwLock;

mod construct;
mod lookup;
mod maintenance;
mod room_access;
mod streaming;
mod thumbnail;
mod thumbnail_index;
mod upload;

/// 负缓存（见 [`MediaService::negative_cache`]）容量上限。
///
/// 溢出时淘汰任意一条：淘汰只让下一次查找多做一次 `stat`，不影响正确性。
const MAX_NEGATIVE_CACHE_ENTRIES: usize = 4096;

/// 负缓存条目存活时间。
///
/// 上传成功后会主动清除对应条目，所以这里的 TTL 只兜底「文件不是经本实例写入」
/// 的场景（多实例共享媒体目录、运维手工投递），代价是有界的 404 延迟。
const NEGATIVE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// MEDIA-01 / M-3：缩略图输出单边上限。
///
/// 即使请求方传入 10000×10000，输出也收敛到 2048×2048（人眼可辨阈值 + 防 CPU /
/// 内存 / 磁盘耗尽）。缓存文件名同样必须用这个收敛后的值 —— 否则
/// `?width=1999999999` 这类请求会为每个不同数字生成一份独立的磁盘文件。
const MAX_THUMB_OUTPUT_DIMENSION: u32 = 2048;

/// MED-14：源图单边上限（解码前校验）。
const MAX_IMAGE_DIMENSION: u32 = 8192;

/// MED-14：源图总像素上限（对齐 Synapse `max_image_pixels` 的 32M 默认值）。
///
/// 仅限制单边无法防住 8192×8192 这类「两边都合法但总面积巨大」的图：RGBA 解码
/// 需要约 268 MiB 内存。总像素上限把最坏情况压到 32M px ≈ 128 MiB RGBA。
const MAX_IMAGE_PIXELS: u64 = 32_000_000;

/// MED-14：单次图片解码的内存分配上限（image crate `Limits::max_alloc`）。
const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

/// The `ThumbnailMethod` enum.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThumbnailMethod {
    /// The `Crop` variant.
    Crop,
    /// The `Scale` variant.
    Scale,
}

impl ThumbnailMethod {
    /// Canonical lowercase method string used in cache filenames and metadata.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Crop => "crop",
            Self::Scale => "scale",
        }
    }
}

impl FromStr for ThumbnailMethod {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "crop" => Ok(Self::Crop),
            "scale" => Ok(Self::Scale),
            _ => Err(format!("Invalid thumbnail method: {s}")),
        }
    }
}

/// The `ThumbnailSettings` struct.
#[derive(Debug, Clone)]
pub struct ThumbnailSettings {
    /// The `width` field.
    pub width: u32,
    /// The `height` field.
    pub height: u32,
    /// The `method` field.
    pub method: ThumbnailMethod,
    /// The `quality` field.
    pub quality: u8,
}

impl Default for ThumbnailSettings {
    fn default() -> Self {
        Self { width: 800, height: 600, method: ThumbnailMethod::Scale, quality: 80 }
    }
}

/// The `MediaService` struct.
#[derive(Clone)]
pub struct MediaService {
    media_path: PathBuf,
    thumbnail_path: PathBuf,
    task_queue: Option<Arc<RedisTaskQueue>>,
    default_thumbnail_configs: Vec<ThumbnailSettings>,
    server_name: String,
    admin_media_storage: Option<AdminMediaStorage>,
    /// SEC-06 / MSC3916：房间媒体成员校验的数据来源。
    ///
    /// `None` 表示实例没有接入数据库（单元测试、未配置 pool），下载链路跳过校验。
    room_access_storage: Option<MediaRoomAccessStorage>,
    link_signer: Option<Arc<MediaLinkSigner>>,
    /// Optional metrics sink for the hash-level quarantine hit counter.
    /// `None` in unit tests and any construction path that does not wire it.
    metrics: Option<Arc<MetricsCollector>>,
    /// 已确认磁盘上不存在的 `media_id` 及其失效时刻（负缓存）。
    ///
    /// 磁盘文件名就是 `media_id` 本身（见 `store_media_payload`），查找只需一次
    /// `stat`；负缓存用于压掉重复 404（客户端重试、引用已过期媒体）的系统调用。
    /// 上传成功后写入路径会主动清除条目，TTL 兜底「文件随后出现」的场景。
    negative_cache: Arc<RwLock<HashMap<String, std::time::Instant>>>,
}

impl MediaService {
    /// See [`upload_media`].
    pub async fn upload_media(
        &self,
        user_id: &str,
        content: &[u8],
        content_type: &str,
        filename: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        let media_id = random_string(32);
        self.store_media_with_id(user_id, &media_id, content, content_type, filename).await
    }

    /// See [`upload_media_with_id`].
    pub async fn upload_media_with_id(
        &self,
        user_id: &str,
        media_id: &str,
        content: &[u8],
        content_type: &str,
        filename: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        Self::validate_media_id(media_id)?;
        self.store_media_with_id(user_id, media_id, content, content_type, filename).await
    }
}

/// `TRUE` iff `file_name` is a cached thumbnail of `media_id`.
///
/// Thumbnail names are `{media_id}_{width}x{height}_{method}[_animated].{ext}`.
/// `media_id` may itself contain `_`, so the variant segment cannot be found
/// with `rsplit_once('_')`; parsing is anchored at the `_<digits>x<digits>_`
/// tail instead, which no other part of the name can satisfy by accident.
fn thumbnail_file_matches_id(file_name: &str, media_id: &str) -> bool {
    let Some(rest) = file_name.strip_prefix(media_id).and_then(|rest| rest.strip_prefix('_')) else {
        return false;
    };
    let Some((width, rest)) = rest.split_once('x') else {
        return false;
    };
    if width.is_empty() || !width.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some((height, tail)) = rest.split_once('_') else {
        return false;
    };
    !height.is_empty() && height.bytes().all(|b| b.is_ascii_digit()) && !tail.is_empty()
}

#[cfg(test)]
mod tests;
