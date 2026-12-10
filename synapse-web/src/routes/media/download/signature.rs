//! 下载链接签名：query 参数解析与可选签名校验（ROUTE_CONTRACT 附录 B M-01）。

use crate::routes::context::MediaContext;
use synapse_common::ApiError;

/// Query parameters for signed media download URLs.
///
/// `expires` 是本服务 `MediaLinkSigner` 生成链接时的拼法，`ts` 是 matrix-js-sdk
/// 的拼法（ROUTE_CONTRACT 附录 B M-01）。两者是同一个过期时间戳，不是两个语义；
/// 时间戳一律按**秒**解释，13 位毫秒值会被换算（见 [`SignedMediaQuery::expiry_secs`]）。
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct SignedMediaQuery {
    pub(crate) signature: Option<String>,
    pub(crate) expires: Option<String>,
    pub(crate) ts: Option<String>,
}

/// 1e11 秒是公元 5138 年，1e11 毫秒是 1973 年 —— 两个量级不会混淆，可安全按位判。
const EPOCH_MILLIS_THRESHOLD: u64 = 100_000_000_000;

impl SignedMediaQuery {
    /// 过期时间戳（秒）；`expires` 优先，其次 `ts`。
    ///
    /// 签名载荷里的过期时间就是秒值。客户端传 13 位毫秒（`Date.now()` 的原样值，
    /// 或把服务端给的秒值乘了 1000）时换算回秒，避免仅因单位不同就验签失败。
    pub(crate) fn expiry_secs(&self) -> u64 {
        let raw =
            self.expires.as_deref().or(self.ts.as_deref()).and_then(|value| value.parse::<u64>().ok()).unwrap_or(0);
        if raw >= EPOCH_MILLIS_THRESHOLD {
            raw / 1000
        } else {
            raw
        }
    }
}

/// 在**公开**下载端点上校验可选的签名参数。
///
/// 背景（ROUTE_CONTRACT 附录 B M-01）：matrix-js-sdk 把 `signature`/`ts` 直接挂在
/// 普通 `download` 上，而本服务此前只在 `/download_signed` 校验 —— SDK 传来的签名被
/// 静默忽略，客户端「以为校验了、其实没有」。这里改成 fail-closed：
///
/// * 完全没带签名参数 ⇒ 维持 Matrix 规范允许的公开下载；
/// * 带了 `signature` ⇒ 必须校验通过，否则 403；
/// * 只带了 `ts`/`expires` 却没带 `signature` ⇒ 403（残缺的签名 URL 不能悄悄退化成公开下载）。
pub(crate) fn verify_optional_media_signature(
    ctx: &MediaContext,
    server_name: &str,
    media_id: &str,
    query: &SignedMediaQuery,
) -> Result<(), ApiError> {
    let Some(signature) = query.signature.as_deref() else {
        return if query.expires.is_some() || query.ts.is_some() {
            Err(ApiError::missing_token("Missing signature parameter".to_string()))
        } else {
            Ok(())
        };
    };

    if ctx.media_domain_service.verify_media_download_url(server_name, media_id, signature, query.expiry_secs()) {
        Ok(())
    } else {
        Err(ApiError::unknown_token("Invalid or expired media signature".to_string()))
    }
}
