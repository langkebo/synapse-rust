//! MSC3916 / SEC-06：房间媒体的访问判定。
//!
//! 从 `media/mod.rs` 拆出以控制单文件行数；判定逻辑本身仍属于
//! `MediaDomainService`（这里是对它的另一个 `impl` 块）。

use synapse_common::ApiError;

impl super::MediaDomainService {
    /// MSC3916 / SEC-06：房间内媒体只允许房间成员（或管理员）访问。
    ///
    /// Matrix 的 legacy `/_matrix/media/*` 匿名读语义只对「不属于任何房间」的媒体
    /// 成立：媒体一旦被消息 / 贴纸事件引用（`content.url = mxc://server/id`），
    /// 就必须由引用房间的成员访问。归属判定见
    /// [`crate::media_service::MediaService::media_room_access`]（数据层在
    /// `synapse_storage::media::MediaRoomAccessStorage`）。
    ///
    /// - 管理员：放行（与 quarantine 口径一致）；
    /// - 未接入数据库：放行（单元测试 / 未配置 pool）；
    /// - 非房间媒体：放行（头像、表情、上传后未发送的文件）；
    /// - 房间媒体 + 匿名：401 `M_MISSING_TOKEN`；
    /// - 房间媒体 + 非成员：403 `M_FORBIDDEN`。
    ///
    /// 带有效签名（`?signature=&expires=`）的 URL 由 web 层直接放行，不进入这里。
    pub async fn ensure_media_room_membership(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        server_name: &str,
        media_id: &str,
    ) -> Result<(), ApiError> {
        if is_admin {
            return Ok(());
        }

        let Some(access) = self.media_service.media_room_access(server_name, media_id, user_id).await? else {
            return Ok(());
        };

        if !access.room_scoped || access.is_member {
            return Ok(());
        }

        match user_id {
            Some(_) => Err(ApiError::forbidden(format!(
                "Media {server_name}/{media_id} is referenced by a room the user has not joined"
            ))),
            None => Err(ApiError::missing_token(format!(
                "Media {server_name}/{media_id} is referenced by a room; an access token is required"
            ))),
        }
    }
}
