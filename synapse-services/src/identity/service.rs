use super::models::*;
use super::storage::IdentityStorage;
use crate::ApiResult;
use futures::future;
use reqwest::Client;
use synapse_common::error::ApiError;

/// The `IdentityService` struct.
pub struct IdentityService {
    storage: IdentityStorage,
    http_client: Client,
    trusted_servers: Vec<String>,
    /// W5 test-utils 接缝：注入的 base URL（用于 wiremock mock server）。
    /// 仅在 test-utils feature 下使用，生产代码走默认的 https://{id_server}。
    test_base_url: Option<String>,
}

/// 取出 `id_server` 的主机部分（去掉 `:port`），**去掉** IPv6 的方括号。
///
/// `[::1]:8443` 里的冒号在方括号内，不能按第一个 `:` 切；剥括号后剩下的
/// `::1` 必须原样交给 `IpAddr::parse`（带括号会解析失败并被当成域名去查 DNS）。
fn host_of(id_server: &str) -> &str {
    if let Some(rest) = id_server.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((host, _)) => host,
            None => rest,
        };
    }
    // 裸 IPv6 文本（无方括号，如 `::1`、`::ffff:127.0.0.1`）本身含冒号，
    // 按 `:` 切会得到空串并把地址漏掉 —— 先整体试一次 IP 解析。
    if id_server.parse::<std::net::IpAddr>().is_ok() {
        return id_server;
    }
    id_server.split(':').next().unwrap_or("")
}

/// SSRF 拒绝的统一出口：解析细节（含内网 IP / DNS 结果）只写服务端日志，
/// 对外返回通用错误，避免把内网探测结果回显给请求方。
fn id_server_rejected(id_server: &str, reason: &str) -> ApiError {
    tracing::warn!(id_server = %id_server, reason = %reason, "identity id_server rejected by SSRF guard");
    ApiError::bad_request("id_server is not allowed".to_string())
}

/// 构造将 `id_server` 钉扎到已验证 IP 的 HTTP client，并禁止重定向。
///
/// `ips` 必须来自 [`synapse_common::security::resolve_host_checked`] 的返回值；
/// 空集合直接拒绝，避免退化成"校验了但连接时重新解析"。
fn pinned_identity_client(base_url: &str, ips: &[std::net::IpAddr]) -> Result<Client, String> {
    synapse_common::http_client::pinned_client_for_url(base_url, ips, std::time::Duration::from_secs(30), true)
}

impl IdentityService {
    /// See [`new`].
    pub fn new(storage: IdentityStorage, trusted_servers: Vec<String>) -> Self {
        // F-1: 复用共享 HTTP client（带超时与连接池），不再裸用 Client::new()
        Self {
            storage,
            http_client: synapse_common::http_client::default_client(),
            trusted_servers,
            test_base_url: None,
        }
    }

    #[cfg(feature = "test-utils")]
    /// See [`new`]. 供 test-utils feature 下的单元测试使用。
    /// 传入 base_url 以绕过 SSRF 校验，mock wiremock server 的 URL。
    pub fn with_test_base_url(storage: IdentityStorage, trusted_servers: Vec<String>, base_url: String) -> Self {
        Self {
            storage,
            http_client: synapse_common::http_client::default_client(),
            trusted_servers,
            test_base_url: Some(base_url),
        }
    }

    /// W5 test-utils 接缝：构建 identity server URL。
    /// 生产路径：https://{id_server}{path}（SSRF 防护由 validate_id_server 保证）。
    /// test-utils 注入路径：{base_url}{path}（wiremock mock server，SSRF 校验 bypass）。
    fn id_server_url(&self, id_server: &str, path: &str) -> String {
        match &self.test_base_url {
            Some(base) => format!("{base}{path}"),
            None => format!("https://{id_server}{path}"),
        }
    }

    /// 校验 `id_server` 并返回钉扎到已验证 IP 的 client。
    ///
    /// 注入 test_base_url 时跳过（mock server 是 127.0.0.1:port，会被拒）；
    /// 生产路径：格式 / IP 字面量 / 白名单检查 → DNS 只解析一次并全量比对
    /// 黑名单 → 用该解析结果钉扎 client（防 DNS rebinding / TOCTOU），并禁止
    /// 重定向（防 302 跳到内网或云元数据地址）。
    fn validated_client(&self, id_server: &str) -> ApiResult<Client> {
        if self.test_base_url.is_some() {
            return Ok(self.http_client.clone());
        }
        self.validate_id_server(id_server)?;

        let blacklist = synapse_common::security::ssrf_blacklist();
        let ips = synapse_common::security::resolve_host_checked(host_of(id_server), &blacklist)
            .map_err(|reason| id_server_rejected(id_server, &reason))?;

        pinned_identity_client(&format!("https://{id_server}"), &ips).map_err(|e| {
            tracing::error!(error = %e, "failed to build pinned identity client");
            ApiError::internal("Failed to build identity client".to_string())
        })
    }

    /// See [`get_user_three_pids`].
    pub async fn get_user_three_pids(&self, user_id: &str) -> ApiResult<Vec<ThirdPartyId>> {
        self.storage.get_user_three_pids(user_id).await
    }

    /// See [`add_three_pid`].
    pub async fn add_three_pid(&self, address: &str, medium: &str, user_id: &str) -> ApiResult<()> {
        let three_pid = ThirdPartyId::new(address, medium, user_id);
        self.storage.add_three_pid(&three_pid).await
    }

    /// See [`remove_three_pid`].
    pub async fn remove_three_pid(&self, address: &str, medium: &str, user_id: &str) -> ApiResult<()> {
        self.storage.remove_three_pid(address, medium, user_id).await
    }

    /// See [`bind_three_pid`].
    pub async fn bind_three_pid(
        &self,
        id_server: &str,
        id_access_token: &str,
        sid: &str,
        client_secret: &str,
        user_id: &str,
    ) -> ApiResult<()> {
        let client = self.validated_client(id_server)?;
        let url = self.id_server_url(id_server, "/_matrix/identity/v3/3pid/bind");

        let body = serde_json::json!({
            "sid": sid,
            "client_secret": client_secret,
            "mxid": user_id,
            "token": id_access_token
        });

        let response = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to bind 3PID", e))?;

        if !response.status().is_success() {
            return Err(ApiError::internal_with_context("Identity server returned error", &response.status()));
        }

        // Parse the bind response to extract the real address and medium.
        // Per MSC2133 / Matrix Identity Service v2, the response contains
        // `address`, `medium`, and `ts`. Fall back to the request parameters
        // if the response body is missing or malformed.
        let response_json: serde_json::Value = response.json().await.unwrap_or_else(|_| serde_json::json!({}));

        let address = response_json.get("address").and_then(|v| v.as_str()).unwrap_or("");
        let medium = response_json.get("medium").and_then(|v| v.as_str()).unwrap_or("email");

        if address.is_empty() {
            return Err(ApiError::internal(
                "Identity server bind response did not contain a valid address".to_string(),
            ));
        }

        let three_pid = ThirdPartyId::new(address, medium, user_id);
        self.storage.add_three_pid(&three_pid).await?;

        Ok(())
    }

    /// See [`unbind_three_pid`].
    pub async fn unbind_three_pid(
        &self,
        id_server: &str,
        id_access_token: &str,
        address: &str,
        medium: &str,
    ) -> ApiResult<()> {
        let client = self.validated_client(id_server)?;
        let url = self.id_server_url(id_server, "/_matrix/identity/v3/3pid/unbind");

        let body = serde_json::json!({
            "address": address,
            "medium": medium,
            "id_server": id_server,
            "id_access_token": id_access_token
        });

        let response = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to unbind 3PID", e))?;

        if !response.status().is_success() && response.status().as_u16() != 404 {
            return Err(ApiError::internal_with_context("Identity server returned error", &response.status()));
        }

        Ok(())
    }

    /// See [`request_3pid_verification`].
    pub async fn request_3pid_verification(
        &self,
        id_server: &str,
        id_access_token: &str,
        medium: &str,
        address: &str,
        user_id: &str,
    ) -> ApiResult<String> {
        let client = self.validated_client(id_server)?;
        let url = self.id_server_url(id_server, "/_matrix/identity/v3/3pid/requestAuth");

        let body = serde_json::json!({
            "medium": medium,
            "address": address,
            "client_secret": "synapse_rust",
            "send_attempt": 1,
            "mxid": user_id,
            "token": id_access_token
        });

        let response = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to request verification", e))?;

        if !response.status().is_success() {
            return Err(ApiError::internal_with_context("Identity server returned error", &response.status()));
        }

        let json: serde_json::Value =
            response.json().await.map_err(|e| ApiError::internal_with_cause("Failed to parse response", e))?;

        let sid = json
            .get("sid")
            .and_then(|v| v.as_str())
            .map(String::from)
            .ok_or_else(|| ApiError::internal("Missing sid in response".to_string()))?;

        Ok(sid)
    }

    /// See [`check_3pid_validity`].
    pub async fn check_3pid_validity(&self, id_server: &str, sid: &str, client_secret: &str) -> ApiResult<bool> {
        let client = self.validated_client(id_server)?;
        let url = self.id_server_url(id_server, "/_matrix/identity/v3/3pid/getValidationStatus");

        let body = serde_json::json!({
            "sid": sid,
            "client_secret": client_secret
        });

        let response = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check validity", e))?;

        if !response.status().is_success() {
            return Ok(false);
        }

        let json: serde_json::Value =
            response.json().await.map_err(|e| ApiError::internal_with_cause("Failed to parse response", e))?;

        Ok(json.get("valid").and_then(|v| v.as_bool()).unwrap_or(false))
    }

    /// See [`lookup_3pid`].
    pub async fn lookup_3pid(&self, medium: &str, address: &str) -> ApiResult<Option<String>> {
        self.storage.get_three_pid_user(address, medium).await
    }

    /// See [`hash_lookup`].
    pub async fn hash_lookup(&self, addresses: &[String], mediums: &[String]) -> ApiResult<Vec<serde_json::Value>> {
        // P3: Run all (address × medium) lookups concurrently with join_all.
        // Each lookup is an independent DB query — no ordering dependency.
        let addresses: Vec<String> = addresses.to_vec();
        let mediums: Vec<String> = mediums.to_vec();

        let futures: Vec<_> = addresses
            .iter()
            .flat_map(|address| mediums.iter().map(move |medium| (address.clone(), medium.clone())))
            .map(|(address, medium)| async move {
                let result = self.lookup_3pid(&medium, &address).await;
                (address, medium, result)
            })
            .collect();

        let results = future::join_all(futures).await;

        Ok(results
            .into_iter()
            .filter_map(|(address, medium, result)| {
                if let Ok(Some(_user_id)) = result {
                    Some(serde_json::json!({
                        "address": address,
                        "medium": medium,
                    }))
                } else {
                    None
                }
            })
            .collect())
    }

    /// See [`invite_3pid`].
    pub async fn invite_3pid(
        &self,
        room_id: &str,
        inviter: &str,
        medium: &str,
        address: &str,
        id_server: &str,
        id_access_token: &str,
    ) -> ApiResult<InvitationResponse> {
        let client = self.validated_client(id_server)?;
        let url = self.id_server_url(id_server, "/_matrix/identity/v1/invite");

        let body = serde_json::json!({
            "room_id": room_id,
            "sender": inviter,
            "medium": medium,
            "address": address,
            "id_access_token": id_access_token
        });

        let response = client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to invite", e))?;

        if !response.status().is_success() {
            let status = response.status();
            if status.as_u16() == 404 {
                return Ok(InvitationResponse { user_id: None, signed: None });
            }
            return Err(ApiError::internal_with_context("Identity server returned error", &status));
        }

        let json: serde_json::Value =
            response.json().await.map_err(|e| ApiError::internal_with_cause("Failed to parse response", e))?;

        let user_id = json.get("user_id").and_then(|v| v.as_str()).map(String::from);
        let signed = json.get("signed").cloned();

        Ok(InvitationResponse { user_id, signed })
    }

    /// See [`get_trusted_servers`].
    pub fn get_trusted_servers(&self) -> &[String] {
        &self.trusted_servers
    }

    /// See [`validate_id_server`].
    ///
    /// 只做**同步、离线**的检查：格式、IP 字面量是否落在 SSRF 黑名单、白名单成员资格。
    /// 域名的 DNS 解析（可能是内网地址）放在 [`Self::validated_client`]，
    /// 因为那一步必须联网、且只在真正发请求前才需要。
    ///
    /// 私网判定**复用** [`synapse_common::security::is_ip_in_blacklist`]：原先这里是一串
    /// `host.starts_with("10.")` / `"192.168."` 前缀匹配，漏了 `172.16.0.0/12`、CGNAT
    /// (`100.64/10`)、以及 IPv6 与 IPv4-mapped (`::ffff:127.0.0.1`) 形式 —— 与 MED-15
    /// 修掉的推送网关缺陷是同一种写法。共享实现同时覆盖上述全部网段，并且已对
    /// `::ffff:` 做解映射。
    pub fn validate_id_server(&self, id_server: &str) -> ApiResult<()> {
        if id_server.is_empty() {
            return Err(ApiError::bad_request("id_server cannot be empty".to_string()));
        }

        // SSRF：请求 URL 由 `https://{id_server}{path}` 字符串拼接，userinfo /
        // query / fragment 分隔符会让 `host_of` 校验的 host 与实际连接目标不一致
        // （如 `evil.com:8448@127.0.0.1` 校验 evil.com、实际连 127.0.0.1）。
        // 空白与控制字符会被 URL 解析器剥离，同样可绕过 host 比对，一并拒绝。
        if id_server.contains('@')
            || id_server.contains('?')
            || id_server.contains('#')
            || id_server.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(ApiError::bad_request("id_server must be a hostname only".to_string()));
        }

        if id_server.contains('/') || id_server.contains('\\') {
            return Err(ApiError::bad_request("id_server must be a hostname only".to_string()));
        }

        if id_server.starts_with('.') || id_server.ends_with('.') {
            return Err(ApiError::bad_request("id_server has invalid format".to_string()));
        }

        let host = host_of(id_server);
        if host.is_empty() {
            return Err(ApiError::bad_request("id_server has empty hostname".to_string()));
        }

        if host.eq_ignore_ascii_case("localhost") {
            return Err(ApiError::bad_request("id_server must not be a private/local address".to_string()));
        }

        // IP 字面量（含 IPv6 与 `::ffff:` 形式）走共享黑名单。`host_of` 已剥掉
        // `[::1]` 的方括号，这里拿到的就是可直接解析的地址文本。
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            if synapse_common::security::is_ip_in_blacklist(&ip, &synapse_common::security::ssrf_blacklist()) {
                return Err(ApiError::bad_request("id_server must not be a private/local address".to_string()));
            }
        }

        if !self.trusted_servers.is_empty() && !self.trusted_servers.iter().any(|s| s == id_server) {
            return Err(ApiError::bad_request(format!("id_server '{id_server}' is not in the trusted servers list")));
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
