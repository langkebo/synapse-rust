//! `FederationClient` 的服务发现、签名传输与服务端密钥方法。

use super::*;

impl FederationClient {
    /// See [`resolve_server`.
    pub async fn resolve_server(&self, server_name: &str) -> Result<ResolvedServer, FederationClientError> {
        // FED-06: Check cache with TTL — expired entries are treated as misses
        // so DNS changes are detected within SERVER_RESOLUTION_TTL_SECS.
        {
            let cache = self.server_resolution_cache.read().await;
            if let Some(cached) = cache.get(server_name) {
                let age = cached.cached_at.elapsed();
                if age.as_secs() < SERVER_RESOLUTION_TTL_SECS {
                    return Ok(cached.resolved.clone());
                }
            }
        }

        // M-1: `server_name` 来自房间别名 / `?via=`，是攻击者可控输入，任何网络
        // I/O 之前必须先校验。三条来源分别处理：
        //  1. 显式 `host[:port]`：纯格式校验（IP 字面量、字符集、端口白名单），不联网；
        //  2. `.well-known` 委派：请求**发出前**做 DNS 黑名单校验并钉扎 IP；
        //  3. 无委派回退：`server_name` 已在第 2 步通过 DNS 校验。
        let resolved = if server_name.starts_with('[') || server_name.rfind(':').is_some() {
            let Some((host, port)) = parse_host_port(server_name) else {
                return Err(FederationClientError::ServerBlocked(format!(
                    "M-1: invalid federation server name {server_name}"
                )));
            };
            validate_federation_destination(&host, port)
                .map_err(|reason| FederationClientError::ServerBlocked(format!("{reason} (host={host})")))?;
            ResolvedServer { server_name: server_name.to_string(), host, port }
        } else {
            match self.resolve_via_well_known(server_name).await {
                Ok(Some(resolved)) => resolved,
                Ok(None) => {
                    validate_federation_destination(server_name, DEFAULT_FEDERATION_PORT).map_err(|reason| {
                        FederationClientError::ServerBlocked(format!("{reason} (host={server_name})"))
                    })?;
                    ResolvedServer {
                        server_name: server_name.to_string(),
                        host: server_name.to_string(),
                        port: DEFAULT_FEDERATION_PORT,
                    }
                }
                Err(reason) => {
                    return Err(FederationClientError::ServerBlocked(format!("{reason} (host={server_name})")));
                }
            }
        };

        {
            let mut cache = self.server_resolution_cache.write().await;
            enforce_cache_bound(&mut cache, |entry| entry.cached_at);
            cache.insert(
                server_name.to_string(),
                CachedResolvedServer { resolved: resolved.clone(), cached_at: std::time::Instant::now() },
            );
        }

        Ok(resolved)
    }

    /// M-1: 拉取 `m.server` 委派，但在请求**发出之前**校验目标，并把 DNS 结果
    /// 钉扎进 HTTP client（禁止重定向），消除"先请求、后校验"的 SSRF 窗口以及
    /// 校验/连接之间的 DNS rebinding。
    ///
    /// 返回 `Err` 表示 `server_name` 本身不是合法联邦目标（调用方不得回退到它）；
    /// `Ok(None)` 表示没有可用委派，走直连 8448 的默认路径。
    async fn resolve_via_well_known(&self, server_name: &str) -> Result<Option<ResolvedServer>, String> {
        let verified_ips = resolve_federation_destination(server_name, 443)?;

        let url = format!("https://{server_name}/.well-known/matrix/server");
        let client = http_client::pinned_client_for_url(
            &url,
            &verified_ips,
            Duration::from_secs(WELL_KNOWN_TIMEOUT_SECS),
            true,
        )?;

        let Ok(response) = client.get(&url).send().await else { return Ok(None) };
        if !response.status().is_success() {
            return Ok(None);
        }

        let Ok(body) = response.json::<serde_json::Value>().await else { return Ok(None) };
        let Some(delegated) = body.get("m.server").and_then(|v| v.as_str()) else { return Ok(None) };

        // 委派结果同样由对端控制：先校验（含 DNS 黑名单）再交给调用方 ——
        // 它随后会真的连过去。不合法就当作"没有委派"，回退到已校验的 server_name。
        let Some((host, port)) = parse_host_port(delegated) else { return Ok(None) };
        if resolve_federation_destination(&host, port).is_err() {
            return Ok(None);
        }
        Ok(Some(ResolvedServer { server_name: server_name.to_string(), host, port }))
    }

    pub(super) fn build_url(resolved: &ResolvedServer, path: &str) -> String {
        if resolved.port == 443 {
            format!("https://{}{}", resolved.host, path)
        } else {
            format!("https://{}:{}{}", resolved.host, resolved.port, path)
        }
    }

    /// Signed federation request + metrics + access stats.
    ///
    /// This is the single choke point for outbound signed federation traffic
    /// (every `make_join` / `send_join` / `send_transaction` / `get_state` … call
    /// funnels through it), so it is where the Prometheus federation counters are
    /// observed and where the per-destination access statistics (auto-blacklist
    /// input) are reported via [`synapse_common::federation_access`].
    ///
    /// `success` means "the remote answered with a 2xx". A remote 4xx/5xx and a
    /// transport failure both count as a failed exchange and land on
    /// `federation_request_errors_total` — deliberately *not* on
    /// `federation_signature_errors`, which is reserved for signature
    /// verification (see `ServerMetrics::record_federation_request`).
    pub(super) async fn send_signed_request(
        &self,
        method: &str,
        path: &str,
        destination: &str,
        body: Option<&str>,
    ) -> Result<reqwest::Response, FederationClientError> {
        let started = std::time::Instant::now();
        let result = self.send_signed_request_inner(method, path, destination, body).await;

        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let ok = result.as_ref().is_ok_and(|response| response.status().is_success());
        synapse_common::federation_access::observe_outbound_request(destination, elapsed_ms, ok);

        result
    }

    async fn send_signed_request_inner(
        &self,
        method: &str,
        path: &str,
        destination: &str,
        body: Option<&str>,
    ) -> Result<reqwest::Response, FederationClientError> {
        let auth_header = self.build_auth_header(method, path, destination, body).await?;
        let resolved = self.resolve_server(destination).await?;
        let url = Self::build_url(&resolved, path);

        // MED-03 / MED-04：出网前 DNS + 黑名单校验，并把验证过的 IP 钉扎进本次
        // 请求的 client（禁止重定向）。细节见 `pinned_transport`。
        let http_client = pinned_transport::pinned_client(&resolved.host, resolved.port, &url)?;

        let mut last_error = None;
        for attempt in 0..=MAX_RETRIES {
            if attempt > 0 {
                let delay = std::cmp::min(RETRY_BASE_DELAY_MS * 2u64.pow(attempt - 1), MAX_RETRY_DELAY_MS);
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }

            let retry_request = match method {
                "GET" => http_client.get(&url),
                "PUT" => http_client.put(&url),
                "POST" => http_client.post(&url),
                // MSC4512: the appservice `fed_proxy` endpoint forwards whatever
                // method the appservice chose, including DELETE.
                "DELETE" => http_client.delete(&url),
                _ => return Err(FederationClientError::Connection(format!("Unsupported method: {method}"))),
            };
            let retry_request = retry_request.header("Authorization", &auth_header).header("Host", &resolved.host);
            let retry_request = if let Some(content) = body {
                retry_request.header("Content-Type", "application/json").body(content.to_string())
            } else {
                retry_request
            };

            match retry_request.send().await {
                Ok(response) => {
                    let status = response.status();
                    if status == StatusCode::TOO_MANY_REQUESTS {
                        let retry_after = response
                            .headers()
                            .get("Retry-After")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.parse::<u64>().ok())
                            .unwrap_or(5000);
                        last_error = Some(FederationClientError::RateLimited(retry_after));
                        continue;
                    }
                    return Ok(response);
                }
                Err(e) => {
                    if e.is_timeout() {
                        last_error = Some(FederationClientError::Timeout);
                    } else {
                        last_error = Some(FederationClientError::Connection(e.to_string()));
                    }
                    continue;
                }
            }
        }

        Err(last_error.unwrap_or(FederationClientError::Connection("Max retries exceeded".into())))
    }

    pub(super) async fn handle_response<T: serde::de::DeserializeOwned>(
        &self,
        response: reqwest::Response,
    ) -> Result<T, FederationClientError> {
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(FederationClientError::Remote { status: status.as_u16(), body });
        }
        response.json::<T>().await.map_err(|e| FederationClientError::InvalidResponse(e.to_string()))
    }

    /// Fetch server signing keys from a remote federation peer.
    ///
    /// Dup1 注释: 此 origin 路径与 web 层 keys.rs 的 notary 路径服务不同场景。
    ///   - 此处通过联邦签名请求获取已知对等方的密钥，destination 来自房间成员列表，
    ///     SSRF 风险由联邦信任模型（server_name 格式校验 + resolve_server 端口归一化）控制。
    ///   - Notary 路径需要抓取第三方服务器密钥，必须走直接 HTTP + SSRF IP 钉扎。
    ///
    /// 如需在联邦 client 层加强 SSRF 防护，可参考 web 层 keys.rs 使用
    /// synapse_common::security::validate_origin 对 destination 做格式校验。
    pub async fn get_server_keys(&self, destination: &str) -> Result<ServerKeys, FederationClientError> {
        {
            let cache = self.key_cache.read().await;
            if let Some(cached) = cache.get(destination) {
                let now_ms = current_timestamp_millis();
                if cached.cached_at.elapsed().as_secs() < effective_cache_ttl_secs(&cached.keys, now_ms) {
                    return Ok(cached.keys.clone());
                }
            }
        }

        let path = "/_matrix/key/v2/server";
        let response = self.send_signed_request("GET", path, destination, None).await?;
        let keys: ServerKeys = self.handle_response(response).await?;

        // FED-01/FED-02: 验签与身份匹配通过前不得写入缓存
        self.admit_server_keys(destination, keys).await
    }

    /// Validate a remote key document and, only if it passes, admit it to the cache.
    ///
    /// Splitting validation from transport is what makes the security property
    /// directly testable: the invariant is not "we call a validator" but
    /// "**no unvalidated key ever reaches `key_cache`**". A test can assert the
    /// latter by handing this function a forged document and checking the cache
    /// is still empty — which a network-level test could not do without a live,
    /// TLS-speaking, non-IP-literal federation peer.
    ///
    /// `expected_server` is the cache key, so binding the document's
    /// `server_name` to it here is what stops cache poisoning across identities.
    pub(super) async fn admit_server_keys(
        &self,
        expected_server: &str,
        keys: ServerKeys,
    ) -> Result<ServerKeys, FederationClientError> {
        validate_remote_server_keys(&keys, expected_server)?;

        {
            let mut cache = self.key_cache.write().await;
            enforce_cache_bound(&mut cache, |entry| entry.cached_at);
            cache.insert(
                expected_server.to_string(),
                CachedKeys { keys: keys.clone(), cached_at: std::time::Instant::now() },
            );
        }

        Ok(keys)
    }

    /// See [`query_server_keys`.
    pub async fn query_server_keys(
        &self,
        destination: &str,
        server_name: &str,
        key_id: Option<&str>,
    ) -> Result<ServerKeys, FederationClientError> {
        let path = match key_id {
            Some(kid) => format!("/_matrix/key/v2/query/{server_name}/{kid}"),
            None => format!("/_matrix/key/v2/query/{server_name}"),
        };
        let response = self.send_signed_request("GET", &path, destination, None).await?;
        let keys: ServerKeys = self.handle_response(response).await?;

        // S-1: 与 `get_server_keys` 走同一个信任门禁。此前这里直接 `return`，
        // 同一份文档经 `/key/v2/server` 会被拒、经 `/key/v2/query` 却会被接受 ——
        // 校验缺口不该取决于调用的是哪个端点。
        //
        // 期望值取 `server_name` 而非 `destination`：`destination` 是承载请求的
        // 传输对端，`server_name` 才是"我们要的是谁的密钥"。规范允许 `/query`
        // 的响应文档描述 `server_name` 这个身份。
        validate_remote_server_keys(&keys, server_name)?;

        Ok(keys)
    }

    /// See [`get_version`.
    pub async fn get_version(&self, destination: &str) -> Result<VersionResponse, FederationClientError> {
        let path = "/_matrix/federation/v1/version";
        let response = self.send_signed_request("GET", path, destination, None).await?;
        self.handle_response(response).await
    }
}
