//! 下载请求的统一执行路径。
//!
//! 8 个 `download_media*` handler 的全部差异被收在这里的两个类型上：
//! [`DownloadAuth`]（取哪种鉴权）与 [`DownloadRequest`]（有没有 `/{filename}`）。
//! handler 本身只剩「解构提取器 → 构造 request → 调 [`serve_download`]」。
//!
//! 访问检查本身不在本文件，而是 [`super::access::check_media_access`]——
//! thumbnail handler 也走同一入口。

use super::access::{check_media_access, MediaAccess};
use super::verify_optional_media_signature;
use super::{download_media_stream_common, media_error_response, SignedMediaQuery};
use crate::routes::context::MediaContext;
use crate::{AuthenticatedUser, OptionalAuthenticatedUser};
use axum::{
    http::Method,
    response::{IntoResponse, Response},
};
use synapse_common::ApiError;

/// 下载路径的三种鉴权策略。
///
/// 7 个 `download_media*` handler 的差异**只有这一处**，其余（隔离检查、房间访问、
/// 流式取流、错误映射）全部相同。把它们收敛成一个枚举，handler 就退化成
/// 「选策略 → 交给 [`serve_download`]」两行。
#[derive(Clone, Copy)]
pub(crate) enum DownloadAuth<'a> {
    /// `/_matrix/media/r0|v1/download/...`：token 可选、签名可选。
    /// 签名有效时跳过房间成员检查（签名本身已证明授权）。
    Optional { auth_user: &'a OptionalAuthenticatedUser, query: &'a SignedMediaQuery },
    /// `/_matrix/client/v1/media/download/...`：必须带 token。
    /// 没有签名这条路——`AuthenticatedUser` 已经通过了 middleware。
    Required { auth_user: &'a AuthenticatedUser },
    /// `/_matrix/client/v1/media/download_signed/...`：**不接受** bearer token，
    /// 只认 HMAC 签名。签名有效即视为授权，因此不做房间访问检查
    /// （与 MSC3916 一致：签名 URL 可被下发给非成员）。
    Signed { query: &'a SignedMediaQuery },
}

/// 下载路径的差异就这么多：取哪种鉴权 + 有没有 `/{filename}` 尾段 + 错误怎么回。
pub(crate) struct DownloadRequest<'a> {
    pub(crate) server_name: &'a str,
    pub(crate) media_id: &'a str,
    /// `/{filename}` 路由段；`None` 表示 URL 里没有它。
    /// 它只影响 `Content-Disposition`，不参与鉴权。
    filename: Option<&'a str>,
    is_head: bool,
    auth: DownloadAuth<'a>,
}

impl<'a> DownloadRequest<'a> {
    /// 由提取器解构出来的字段组装。`filename` 走 [`Self::with_filename`]。
    ///
    /// 有它，handler 才能压到 2–3 行 —— 否则 `DownloadRequest { .. }` 字面量
    /// （7 行）会把「薄壳」又撑回原来的样子。
    pub(crate) fn new(server_name: &'a str, media_id: &'a str, method: &Method, auth: DownloadAuth<'a>) -> Self {
        Self { server_name, media_id, filename: None, is_head: *method == Method::HEAD, auth }
    }

    pub(crate) fn with_filename(mut self, filename: Option<&'a str>) -> Self {
        self.filename = filename;
        self
    }
}

/// 执行一次下载请求：鉴权 → 取流 → 组响应。
///
/// 这是 7 个 handler 的**唯一**实现。各 handler 只负责把提取器（`State` /
/// `MatrixPath` / `MatrixQuery`）解构进 [`DownloadRequest`]，因此任何鉴权口径的
/// 调整只改这一处，不会再出现「v1 改了、v3 忘了」。
///
/// 错误以 `ApiError` 返回，由调用方决定是直接 `?`（v3）还是转成 legacy 的
/// 固定响应体（v1，见 [`media_error_response`]）。
pub(crate) async fn serve_download(ctx: &MediaContext, request: DownloadRequest<'_>) -> Result<Response, ApiError> {
    let DownloadRequest { server_name, media_id, filename, is_head, auth } = request;

    match auth {
        DownloadAuth::Signed { query } => {
            // 签名缺失与签名无效必须分开报：前者是调用方漏传参数，后者可能是过期。
            let signature = query
                .signature
                .as_deref()
                .ok_or_else(|| ApiError::missing_token("Missing signature parameter".to_string()))?;
            if !ctx.media_domain_service.verify_media_download_url(
                server_name,
                media_id,
                signature,
                query.expiry_secs(),
            ) {
                return Err(ApiError::unknown_token("Invalid or expired media signature".to_string()));
            }
            // 签名证明的是「这条 URL 被授权下发」，不是管理员权限——`is_admin` 传 false。
            ctx.media_domain_service.ensure_media_not_quarantined(false, server_name, media_id).await?;
        }
        DownloadAuth::Required { auth_user } => {
            ctx.media_domain_service.ensure_media_not_quarantined(auth_user.is_admin, server_name, media_id).await?;
            ctx.media_domain_service
                .ensure_media_room_membership(
                    Some(auth_user.user_id.as_str()),
                    auth_user.is_admin,
                    server_name,
                    media_id,
                )
                .await?;
        }
        DownloadAuth::Optional { auth_user, query } => {
            // 同步函数（只算 HMAC），不要 `.await`。
            verify_optional_media_signature(ctx, server_name, media_id, query)?;
            // 与重构前逐字一致：带签名就跳过成员检查。判据是「有没有带 signature
            // 参数」，而不是 verify 是否通过（不通过已在上一行返回）。
            if query.signature.is_some() {
                check_media_access(ctx, server_name, media_id, MediaAccess::Signature).await?;
            } else {
                check_media_access(
                    ctx,
                    server_name,
                    media_id,
                    MediaAccess::Token { user_id: auth_user.user_id.as_deref(), is_admin: auth_user.is_admin },
                )
                .await?;
            }
        }
    }

    let (status, headers, body) = download_media_stream_common(ctx, server_name, media_id, filename, is_head).await?;
    Ok((status, headers, body).into_response())
}

/// legacy r0/v1 的错误口径：**任何**失败都转成固定的 `(status, headers, body)` 三元组，
/// 而不是交给 axum 的 `ApiError` → JSON。
///
/// 这两条路由早已废弃，但仍有老客户端在用；它们对错误体的解析方式和 v3 不同，
/// 所以不能直接 `?`。把这段差异收在此处，[`serve_download`] 就能只关心语义。
pub(crate) fn legacy_download_response(served: Result<Response, ApiError>) -> Response {
    match served {
        Ok(response) => response,
        Err(error) => {
            let (status, headers, body) = media_error_response(&error);
            (status, headers, body).into_response()
        }
    }
}
