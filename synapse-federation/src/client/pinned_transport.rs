//! 联邦出站请求的连接层防护（审计 MED-03 / MED-04）。
//!
//! `resolve_server` 的 `host:port` 分支只做格式校验，保证离线单元测试可用，
//! 但这也意味着出网前必须再补一次 DNS + 黑名单校验，否则 `host:port` 会绕过
//! `resolve_via_well_known` 上的 SSRF 防护。校验得到的 IP 直接钉扎进本次请求
//! 的 client，并禁止重定向 —— 校验地址 == 连接地址，消除 DNS rebinding 与
//! 「302 跳出黑名单」的窗口。

use std::time::Duration;

use super::{resolve_federation_destination, FederationClientError};

/// 单次联邦请求的超时（含上层重试循环）。
const REQUEST_TIMEOUT_SECS: u64 = 30;

/// 为一次联邦出站请求构造钉扎到已验证 IP 的 client。
pub(super) fn pinned_client(
    destination_host: &str,
    destination_port: u16,
    url: &str,
) -> Result<reqwest::Client, FederationClientError> {
    let verified_ips = resolve_federation_destination(destination_host, destination_port)
        .map_err(|reason| FederationClientError::ServerBlocked(format!("{reason} (host={destination_host})")))?;
    super::http_client::pinned_client_for_url(url, &verified_ips, Duration::from_secs(REQUEST_TIMEOUT_SECS), true)
        .map_err(|error| FederationClientError::ServerBlocked(format!("pinned federation client: {error}")))
}
