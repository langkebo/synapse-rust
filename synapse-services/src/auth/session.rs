use super::AuthService;
use synapse_common::current_timestamp_millis;
use synapse_common::*;

impl AuthService {
    /// See [`logout`].
    pub async fn logout(&self, access_token: &str, device_id: Option<&str>) -> ApiResult<()> {
        let claims = self.decode_token(access_token).ok();
        let user_id = claims.as_ref().map_or("unknown", |c| c.sub.as_str());

        self.token_storage
            .add_to_blacklist(access_token, user_id, Some("User logout"))
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to add token to blacklist", e))?;

        self.token_storage
            .delete_token(access_token)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete token", e))?;

        // Invalidate the access token cache entry immediately so that subsequent
        // validations of the same token do not rely on the (now-stale) cache and
        // always hit the blacklist/revoked checks in the DB. This also frees the
        // cache memory and keeps the cache consistent with the DB state.
        self.cache.delete_token(access_token).await;
        // S4: 同步失效撤销检查标记，保证 logout 即时生效（不等 TTL）。
        self.invalidate_revocation_ok_by_hash(&synapse_common::crypto::hash_token(access_token)).await;

        // D20：`device_id` 只在用户内唯一，撤销必须带 `user_id`，
        // 否则会连带登出其他账号的同名设备（如 `WEB`）。
        if let (Some(d_id), Some(c)) = (device_id, claims.as_ref()) {
            self.token_storage
                .delete_user_device_tokens(&c.sub, d_id)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to delete device tokens", e))?;

            if let Err(e) = self.refresh_token_storage.revoke_device_tokens(&c.sub, d_id, "user_logout").await {
                ::tracing::error!(
                    target: "security_audit",
                    event = "refresh_token_revoke_failed_after_logout",
                    user_id = c.sub.as_str(),
                    device_id = d_id,
                    error = %e,
                    "Failed to revoke device refresh tokens during logout"
                );
                return Err(ApiError::internal_with_cause("Failed to invalidate refresh tokens", e));
            }
        }

        ::tracing::info!(
            target: "security_audit",
            event = "user_logout",
            user_id = user_id,
            device_id = device_id,
            "User logged out, token blacklisted"
        );

        Ok(())
    }

    /// See [`logout_all`].
    pub async fn logout_all(&self, user_id: &str) -> ApiResult<()> {
        let tokens = self
            .token_storage
            .get_user_tokens(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get user tokens", e))?;

        for token in &tokens {
            if let Err(e) =
                self.token_storage.add_hash_to_blacklist(&token.token_hash, user_id, Some("Logout all devices")).await
            {
                ::tracing::warn!(
                    error = %e,
                    user_id = %user_id,
                    token_id = token.id,
                    "Failed to add token to blacklist during logout_all"
                );
            }
        }

        // S4: 在删除 token 之前失效撤销检查标记，因为 invalidate_revocation_ok_for_user
        // 需要枚举用户 token 来计算哈希键。删除后枚举返回空集，标记会残留至 TTL 过期。
        self.invalidate_revocation_ok_for_user(user_id).await;

        self.token_storage
            .delete_user_tokens(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete tokens", e))?;

        self.refresh_token_storage
            .revoke_all_user_tokens(user_id, "Logout all devices")
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to revoke refresh tokens", e))?;

        self.device_storage
            .delete_all_devices(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete devices", e))?;

        // B-4: logout-all removes every device row, so every device's keys must
        // go too; otherwise peers keep a ghost device they can still encrypt to.
        self.purge_all_device_keys(user_id).await;

        let logout_marker = format!("user:logout_all:{user_id}");
        let now_ms = current_timestamp_millis();
        self.cache.set_raw(&logout_marker, &now_ms.to_string(), super::TOKEN_CACHE_TTL_SECS).await;

        Ok(())
    }

    /// See [`refresh_token`].
    pub async fn refresh_token(&self, refresh_token: &str) -> ApiResult<(String, String, String, String)> {
        let token_hash = synapse_common::crypto::hash_token(refresh_token);

        let token_data = self
            .refresh_token_storage
            .get_token(&token_hash)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?
            .ok_or_else(|| ApiError::authentication("Invalid refresh token".to_string()))?;
        let t = token_data;
        if t.is_revoked {
            // S4：refresh token 重放只作废**这一条会话链**（该 device 的 refresh 及其
            // 换出的 access token），其余设备保持登录。只有拿不到 device_id 的旧式
            // token 才退回用户级兜底。
            let device_id = t.device_id.as_deref();

            let revoke_result = match device_id {
                Some(device_id) => self
                    .refresh_token_storage
                    .revoke_device_tokens(&t.user_id, device_id, "refresh_token_reuse_detected")
                    .await
                    .map(|_| ()),
                None => self
                    .refresh_token_storage
                    .revoke_all_user_tokens(&t.user_id, "refresh_token_reuse_detected")
                    .await
                    .map(|_| ()),
            };
            if let Err(e) = revoke_result {
                ::tracing::warn!(
                    target: "security_audit",
                    event = "refresh_token_reuse_revoke_failed",
                    user_id = t.user_id.as_str(),
                    error = %e,
                    "Failed to revoke tokens after reuse detection"
                );
            }

            // NEW-18：复用检出必须**同时掐断已下发的 access token**。
            // 按 device 过滤，只作废同一会话的 access token：
            // ① 按 hash 拉黑 —— 校验路径里黑名单检查**早于** token 缓存命中，最可靠；
            // ② 失效 `token:revocation_ok:{hash}` 短 TTL 缓存，否则 30s 内仍会跳过 DB 检查；
            // ③ 删该设备的 `access_tokens` 行 —— 跨实例、缓存全失效后也生效。
            //
            // SEC-08：①② 失败不能只告警。①与③都是落库操作，任一成功都能让 access token
            // 失效；两者**同时**失败说明撤销链路整体不可用，此时若照旧返回 401，调用方会
            // 以为会话已终止 —— 必须 fail-closed 返回 5xx 交给上层告警。
            let mut blacklist_failed = false;
            let revoked_access_tokens = match self.token_storage.get_user_tokens(&t.user_id).await {
                Ok(tokens) => {
                    let scoped: Vec<_> = tokens
                        .iter()
                        .filter(|token| device_id.is_none() || token.device_id.as_deref() == device_id)
                        .collect();
                    for token in &scoped {
                        if let Err(e) = self
                            .token_storage
                            .add_hash_to_blacklist(&token.token_hash, &t.user_id, Some("refresh_token_reuse_detected"))
                            .await
                        {
                            blacklist_failed = true;
                            ::tracing::warn!(
                                target: "security_audit",
                                event = "refresh_token_reuse_blacklist_failed",
                                user_id = t.user_id.as_str(),
                                token_id = token.id,
                                error = %e,
                                "Failed to blacklist access token after reuse detection"
                            );
                        }
                    }
                    scoped.len()
                }
                Err(e) => {
                    blacklist_failed = true;
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "refresh_token_reuse_enumerate_failed",
                        user_id = t.user_id.as_str(),
                        error = %e,
                        "Failed to enumerate access tokens after reuse detection"
                    );
                    0
                }
            };

            // ② 必须在 ③ 之前：`invalidate_revocation_ok_for_user` 靠枚举用户 token 算哈希键，
            // 删完行再枚举就只剩空集会漏掉标记（与 `logout_all` 里的同一条顺序约束）。
            self.invalidate_revocation_ok_for_user(&t.user_id).await;

            let delete_result = match device_id {
                Some(device_id) => self.token_storage.delete_user_device_tokens(&t.user_id, device_id).await,
                None => self.token_storage.delete_user_tokens(&t.user_id).await,
            };
            let mut delete_failed = false;
            if let Err(e) = delete_result {
                delete_failed = true;
                ::tracing::warn!(
                    target: "security_audit",
                    event = "refresh_token_reuse_delete_access_tokens_failed",
                    user_id = t.user_id.as_str(),
                    error = %e,
                    "Failed to delete access tokens after reuse detection"
                );
            }

            // 设备级靠黑名单+删行即可生效；`user:logout_all:` 会误踢其它设备，故只在无
            // device_id 的兜底路径置该标记。
            if device_id.is_none() {
                let logout_marker = format!("user:logout_all:{}", t.user_id);
                let now_ms = current_timestamp_millis();
                self.cache.set_raw(&logout_marker, &now_ms.to_string(), super::TOKEN_CACHE_TTL_SECS).await;
            }

            if blacklist_failed && delete_failed {
                ::tracing::error!(
                    target: "security_audit",
                    event = "refresh_token_reuse_revocation_incomplete",
                    user_id = t.user_id.as_str(),
                    device_id = device_id.unwrap_or("<none>"),
                    "Refresh token reuse detected but access token revocation failed on every path"
                );
                return Err(ApiError::internal(
                    "Refresh token reuse detected but access token revocation failed".to_string(),
                ));
            }

            ::tracing::warn!(
                target: "security_audit",
                event = "refresh_token_reuse_detected",
                user_id = t.user_id.as_str(),
                device_id = device_id.unwrap_or("<none>"),
                revoked_access_tokens,
                "Revoked refresh token replayed; revoked the affected session's refresh **and** access tokens"
            );
            return Err(ApiError::authentication("Refresh token has been revoked".to_string()));
        }

        if let Some(expires_at) = t.expires_at {
            if expires_at < current_timestamp_millis() {
                return Err(ApiError::authentication("Refresh token expired".to_string()));
            }
        }

        let user = self
            .user_storage
            .get_user_by_id(&t.user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        match user {
            Some(u) => {
                if u.is_deactivated {
                    return Err(ApiError::user_deactivated("User account has been deactivated"));
                }

                let device_id = match t.device_id.clone() {
                    Some(d) if !d.is_empty() => d,
                    _ => {
                        return Err(ApiError::authentication("Refresh token has no associated device".to_string()));
                    }
                };

                // B-06：旧 refresh token 轮换时，在同一事务内显式吊销其关联的旧
                // access token、写入黑名单并解绑旧 Token 绑定；不能只删缓存，
                // 否则缓存未命中后重新解码仍会接受旧 access token。
                let old_access_token = t.access_token_id.as_deref().filter(|token| !token.is_empty());
                let old_access_token_hash = old_access_token.map(synapse_common::crypto::hash_token);
                let old_access_binding_hash = old_access_token.map(crate::client_access::sha256_hex);
                let mut binding_hashes = vec![crate::client_access::sha256_hex(refresh_token)];
                binding_hashes.extend(old_access_binding_hash);
                let blacklist_expires_at_ms = current_timestamp_millis() + self.token_expiry * 1000;
                let rotation = self
                    .refresh_token_storage
                    .revoke_on_rotation(
                        &token_hash,
                        old_access_token_hash.as_deref(),
                        &binding_hashes,
                        &u.user_id,
                        "Rotated",
                        blacklist_expires_at_ms,
                    )
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to rotate refresh token", e))?;
                let Some(rotation) = rotation else {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "refresh_token_concurrent_use",
                        user_id = u.user_id.as_str(),
                        "Concurrent refresh of the same token rejected"
                    );
                    return Err(ApiError::authentication("Refresh token has been revoked".to_string()));
                };

                if let Some(old_access_token) = old_access_token {
                    // 幂等补偿：DB 事务已吊销；此处在内存/异常路径下同步撤销状态。
                    if let Err(error) = self.token_storage.delete_token(old_access_token).await {
                        ::tracing::warn!(%error, "idempotent access token revoke failed after rotation");
                    }
                    if let Some(hash) = rotation.old_access_token_hash.as_deref() {
                        if let Err(error) =
                            self.token_storage.add_hash_to_blacklist(hash, &u.user_id, Some("Rotated")).await
                        {
                            ::tracing::warn!(%error, "idempotent access token blacklist failed after rotation");
                        }
                    }
                    self.cache.delete_token(old_access_token).await;
                    ::tracing::debug!(
                        target: "token_rotation",
                        user_id = u.user_id.as_str(),
                        "B-06: revoked old access_token during refresh_token rotation"
                    );
                }
                if let Some(hash) = rotation.old_access_token_hash.as_deref() {
                    self.invalidate_revocation_ok_by_hash(hash).await;
                }
                for binding_hash in &rotation.deleted_binding_hashes {
                    self.cache.delete(&format!("client:binding:{binding_hash}")).await;
                }

                let new_access_token = self.generate_access_token(&u.user_id, &device_id, u.is_admin).await?;
                // Link the new refresh_token to the new access_token for the
                // next rotation cycle.
                let new_refresh_token = self.generate_refresh_token(&u.user_id, &device_id, &new_access_token).await?;

                Ok((new_access_token, new_refresh_token, device_id, u.user_id))
            }
            _ => Err(ApiError::authentication("User not found".to_string())),
        }
    }
}
