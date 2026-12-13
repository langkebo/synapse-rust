//! 媒体访问的前置检查：隔离状态 + 房间成员资格。
//!
//! ## 为什么单独一个模块
//!
//! download（8 个 handler）与 thumbnail（2 个 handler）都要做同样两步：
//!
//! ```text
//! ensure_media_not_quarantined(...)   媒体被隔离时不可读
//! ensure_media_room_membership(...)   房间内媒体要求访问者是成员
//! ```
//!
//! 重构前这段在 10 个 handler 里逐字重复（`ensure_media_not_quarantined` 10 处、
//! `ensure_room_media_access` 9 处）。口径一旦调整——比如「隔离媒体的管理员例外」
//! 或「签名 URL 是否跳过成员检查」——要改 10 遍，而漏改**不会有编译错**
//! （所有 handler 签名相同）。
//!
//! 现在只有 [`check_media_access`] 一处实现。
//!
//! ## 两种调用者，两种语义
//!
//! * [`MediaAccess::Token`] —— 走 token（或匿名）的路径：先查隔离，再查成员资格。
//! * [`MediaAccess::Signature`] —— 签名 URL：签名有效性由调用方先验过，
//!   这里只查隔离。**成员资格不查**：签名本身就是签发方对该访问者的授权
//!   （MSC3916），签名 URL 可以被下发给非成员。
//!
//! `is_admin` 只在 `Token` 分支有意义；`Signature` 分支固定传 `false`——
//! 签名证明的是「这条 URL 被授权下发」，不是管理员权限。

use crate::routes::context::MediaContext;
use synapse_common::ApiError;

/// 访问凭据的来源。
pub(crate) enum MediaAccess<'a> {
    /// 由 bearer token（或匿名请求）取得身份。
    ///
    /// `user_id` 为 `None` 表示匿名——此时若媒体属于某个房间，
    /// `ensure_media_room_membership` 会拒绝；非房间媒体仍然放行（legacy 语义）。
    Token { user_id: Option<&'a str>, is_admin: bool },
    /// 由 HMAC 签名 URL 取得授权。调用方必须**已经**验过签名。
    Signature,
}

/// 媒体是否可读。`server_name` 是 URL 里那一段（可能是远端服务器名）。
///
/// 返回 `Ok(())` 表示可以继续取内容；`Err` 是应当直接回给客户端的错误
/// （隔离中 → 404，非成员 → 403，均由 `MediaDomainService` 决定）。
pub(crate) async fn check_media_access(
    ctx: &MediaContext,
    server_name: &str,
    media_id: &str,
    access: MediaAccess<'_>,
) -> Result<(), ApiError> {
    match access {
        MediaAccess::Token { user_id, is_admin } => {
            ctx.media_domain_service.ensure_media_not_quarantined(is_admin, server_name, media_id).await?;
            ctx.media_domain_service.ensure_media_room_membership(user_id, is_admin, server_name, media_id).await
        }
        MediaAccess::Signature => {
            // 签名不赋予管理员特权 —— 见模块文档。
            ctx.media_domain_service.ensure_media_not_quarantined(false, server_name, media_id).await
        }
    }
}
