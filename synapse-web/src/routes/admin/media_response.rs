//! 媒体元数据的统一 JSON 形态。
//!
//! 四个 admin 媒体接口（全量列表 / 单条详情 / 按用户 / 按房间）原先各写一遍
//! `json!`，字段还不一致：按用户/按房间那两个少了 `last_access_ts`、`user_id`、
//! `quarantined`。统一到这里之后：
//!
//! * 字段集一致，不会再出现「同一个资源，三个接口三种形状」；
//! * `server_name` 与 `content_uri` 一次补齐（前端要它来拼 `mxc://`）；
//! * `media.rs` 里三处 map/inline 构造收缩成一行调用（该文件已逼近 600 行上限）。

use serde_json::{json, Value};
use synapse_services::admin_media_service::AdminMediaInfo;

/// 媒体行 → API 响应对象。
///
/// `content_uri` 由 `server_name` + `media_id` 拼成，与 Matrix 的
/// `mxc://<server>/<media_id>` 形态一致，前端可直接交给 `mxcUrlToHttp`。
pub fn media_row_to_json(row: &AdminMediaInfo) -> Value {
    json!({
        "media_id": row.media_id,
        "media_type": row.content_type,
        "upload_name": row.file_name,
        "created_ts": row.created_ts,
        "last_access_ts": row.last_accessed_at,
        "media_length": row.size,
        "user_id": row.uploader_user_id,
        "quarantined": row.quarantined,
        "server_name": row.server_name,
        "content_uri": format!("mxc://{}/{}", row.server_name, row.media_id),
    })
}
