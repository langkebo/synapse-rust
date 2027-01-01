//! 房间媒体的访问判定（MSC3916 / SEC-06）。
//!
//! `media_metadata` 不记录媒体属于哪个房间：上传与「把媒体发到房间」是两条独立
//! 路径（上传时没有房间上下文）。因此房间归属只能从事件内容反查：消息 / 贴纸 /
//! 加密事件的 `content.url`、`content.file.url` 及其缩略图引用均形如
//! `mxc://server_name/media_id`。
//!
//! 一次查询同时给出「是否被房间引用」与「请求者是否为引用房间的成员」，避免两次
//! 往返。未接入数据库时由服务层跳过校验；接入后未被引用的本地媒体默认拒绝匿名访问
//! （见 `MediaDomainService::ensure_media_room_membership`）。
//!
//! 已知盲区（接受）：
//! - 房间头像等状态事件（`m.room.avatar`）不参与判定，登录用户仍可访问；
//! - 仅在消息被发送后才有房间归属。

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
        // 覆盖明文消息、贴纸与加密事件（content.file.url / info.thumbnail_url 等），
        // 避免加密附件或缩略图逃出房间归属反查。
        sqlx::query_as!(
            MediaRoomAccess,
            r#"
            WITH refs AS (
                SELECT DISTINCT room_id
                FROM events
                CROSS JOIN LATERAL (
                    VALUES
                        (content->>'url'),
                        (content->'file'->>'url'),
                        (content->'info'->>'thumbnail_url'),
                        (content->>'thumbnail_url'),
                        (content->'info'->'thumbnail_file'->>'url')
                ) AS candidate(url)
                WHERE event_type IN ('m.room.message', 'm.sticker', 'm.room.encrypted')
                  AND candidate.url LIKE 'mxc://%'
                  AND SPLIT_PART(SUBSTRING(candidate.url FROM 7), '/', 1) = $1
                  AND SPLIT_PART(SUBSTRING(candidate.url FROM 7), '/', 2) = $2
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

    /// 媒体被房间引用时，检查 `origin_server` 在任一引用房间中是否仍有 `join` 成员。
    pub async fn lookup_server_access(
        &self,
        server_name: &str,
        media_id: &str,
        origin_server: &str,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar!(
            r#"
            WITH refs AS (
                SELECT DISTINCT room_id
                FROM events
                CROSS JOIN LATERAL (
                    VALUES
                        (content->>'url'),
                        (content->'file'->>'url'),
                        (content->'info'->>'thumbnail_url'),
                        (content->>'thumbnail_url'),
                        (content->'info'->'thumbnail_file'->>'url')
                ) AS candidate(url)
                WHERE event_type IN ('m.room.message', 'm.sticker', 'm.room.encrypted')
                  AND candidate.url LIKE 'mxc://%'
                  AND SPLIT_PART(SUBSTRING(candidate.url FROM 7), '/', 1) = $1
                  AND SPLIT_PART(SUBSTRING(candidate.url FROM 7), '/', 2) = $2
            )
            SELECT EXISTS (
                SELECT 1
                FROM refs r
                JOIN room_memberships rm ON rm.room_id = r.room_id
                WHERE rm.membership = 'join'
                  AND SUBSTRING(rm.user_id FROM POSITION(':' IN rm.user_id) + 1) = $3
            ) AS "allowed!"
            "#,
            server_name,
            media_id,
            origin_server
        )
        .fetch_one(&*self.pool)
        .await
    }
}
