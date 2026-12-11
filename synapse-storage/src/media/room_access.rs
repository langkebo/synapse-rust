//! 房间媒体的访问判定（MSC3916 / SEC-06）。
//!
//! `media_metadata` 不记录媒体属于哪个房间：上传与「把媒体发到房间」是两条独立
//! 路径（上传时没有房间上下文）。因此房间归属只能从事件内容反查：消息 / 贴纸
//! 事件的 `content.url` 形如 `mxc://server_name/media_id`。
//!
//! 这里用与 `idx_events_media_id` 完全一致的表达式取出 `media_id`，一次查询同时
//! 给出「是否被房间引用」与「请求者是否为引用房间的成员」，避免两次往返。
//!
//! 已知盲区（接受）：
//! - `m.room.encrypted` 的 `content` 是密文，没有顶层 `url`，其引用的媒体反查
//!   不到，仍按「非房间媒体」处理；
//! - 房间头像等状态事件（`m.room.avatar`）不参与判定，保持匿名可读；
//! - 仅在消息被发送后才有房间归属：上传后未发送的媒体仍是匿名可读。

use sqlx::PgPool;
use std::sync::Arc;

/// 一次查询得到的「媒体-房间」关系判定结果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaRoomAccess {
    /// 至少有一个消息 / 贴纸事件的 `content.url` 指向该媒体。
    pub room_scoped: bool,
    /// 请求者在引用该媒体的房间里至少有一个 `join` 成员关系；匿名请求恒为 `false`。
    pub is_member: bool,
}

/// [`MediaRoomAccess`] 的查询入口。
#[derive(Clone)]
pub struct MediaRoomAccessStorage {
    pool: Arc<PgPool>,
}

impl MediaRoomAccessStorage {
    /// 基于 `pool` 构造实例。
    pub fn new(pool: &Arc<PgPool>) -> Self {
        Self { pool: pool.clone() }
    }

    /// 查询 `server_name` / `media_id` 指向的媒体被哪些房间引用，以及 `user_id`
    /// 是否为其中任一房间的 `join` 成员。
    ///
    /// `user_id` 为 `None` 时不查成员关系（`is_member` 恒为 `false`），供匿名请求
    /// 先判断「是不是房间媒体」。
    pub async fn lookup(
        &self,
        server_name: &str,
        media_id: &str,
        user_id: Option<&str>,
    ) -> Result<MediaRoomAccess, sqlx::Error> {
        // 表达式与 `idx_events_media_id` 的一致性是索引可用的前提，改动时同步迁移。
        sqlx::query_as!(
            MediaRoomAccess,
            r#"
            WITH refs AS (
                SELECT DISTINCT room_id
                FROM events
                WHERE event_type IN ('m.room.message', 'm.sticker')
                  AND content->>'url' LIKE 'mxc://%'
                  AND SPLIT_PART(SUBSTRING(content->>'url' FROM 7), '/', 1) = $1
                  AND SPLIT_PART(SUBSTRING(content->>'url' FROM 7), '/', 2) = $2
            )
            SELECT
                EXISTS (SELECT 1 FROM refs) AS "room_scoped!",
                EXISTS (
                    SELECT 1
                    FROM refs r
                    JOIN room_memberships rm ON rm.room_id = r.room_id
                    WHERE rm.user_id = $3
                      AND rm.membership = 'join'
                ) AS "is_member!"
            "#,
            server_name,
            media_id,
            user_id
        )
        .fetch_one(&*self.pool)
        .await
    }
}
