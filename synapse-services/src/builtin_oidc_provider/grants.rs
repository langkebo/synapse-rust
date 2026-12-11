//! 内置 OIDC Provider 的授权码 / 刷新令牌流程（RFC 6749）。
//!
//! 2026-12-11（CQ-04）：从 `builtin_oidc_provider.rs` 拆出，行为不变。

use super::redirect::is_same_origin_redirect;
use super::{
    AuthSession, AuthorizeRequest, BuiltinOidcProvider, OidcTokenRequest, OidcTokenResponse, OidcUserInfo,
    AUTH_CODE_EXPIRY_SECS, OIDC_TOKEN_EXPIRY_SECS,
};
use argon2::{Argon2, PasswordHash, PasswordVerifier};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use synapse_common::error::ApiError;
use synapse_common::BuiltinOidcUser;
use tracing::{info, warn};
use uuid::Uuid;

impl BuiltinOidcProvider {
    /// 处理授权请求
    pub async fn authorize(&self, request: AuthorizeRequest) -> Result<String, ApiError> {
        // 验证用户
        let user = self.verify_user(&request.username, &request.password)?;

        if !self.config.allow_client_ids.is_empty() && !self.config.allow_client_ids.contains(&request.client_id) {
            return Err(ApiError::unauthorized("Invalid client_id".to_string()));
        }

        // WEB-13: 原实现空名单时跳过校验（= 任意回调，授权码可外投）。
        let listed = self.config.allow_redirect_uris.iter().any(|a| a == &request.redirect_uri);
        if !listed && !is_same_origin_redirect(&request.redirect_uri, &self.config.issuer) {
            return Err(ApiError::unauthorized("Invalid redirect_uri".to_string()));
        }

        // 生成授权码
        let code = Uuid::new_v4().to_string();

        // 存储会话
        let session = AuthSession {
            code: code.clone(),
            client_id: request.client_id,
            redirect_uri: request.redirect_uri,
            scope: request.scope,
            state: request.state,
            nonce: request.nonce,
            code_challenge: request.code_verifier,
            user_id: user.id.clone(),
            created_at: Instant::now(),
        };

        self.auth_sessions.write().await.insert(code.clone(), session);

        info!(user_id = %user.id, client_id = %self.config.client_id, "OIDC authorization code generated");
        Ok(code)
    }

    /// RFC 6749 §2.3.1: confidential clients registered in `client_secrets`
    /// must present the matching secret. Clients absent from the map are
    /// public clients, so no secret is required.
    fn authenticate_client(&self, client_id: &str, provided: Option<&str>) -> Result<(), ApiError> {
        let Some(expected) = self.config.client_secrets.get(client_id) else {
            return Ok(());
        };
        let provided = provided.ok_or_else(|| ApiError::unauthorized("Missing client_secret".to_string()))?;
        if !synapse_common::crypto::secure_compare(provided, expected) {
            return Err(ApiError::unauthorized("Invalid client_secret".to_string()));
        }
        Ok(())
    }

    /// 处理令牌请求
    pub async fn token(&self, request: OidcTokenRequest) -> Result<OidcTokenResponse, ApiError> {
        let grant_type = &request.grant_type;

        match grant_type.as_str() {
            "authorization_code" => self.handle_authorization_code_grant(request).await,
            "refresh_token" => self.handle_refresh_token_grant(request).await,
            _ => Err(ApiError::bad_request("Unsupported grant_type".to_string())),
        }
    }

    async fn handle_authorization_code_grant(&self, request: OidcTokenRequest) -> Result<OidcTokenResponse, ApiError> {
        let code = request.code.as_ref().ok_or(ApiError::bad_request("Missing code".to_string()))?;
        let redirect_uri =
            request.redirect_uri.as_ref().ok_or(ApiError::bad_request("Missing redirect_uri".to_string()))?;
        let client_id = request.client_id.as_ref().ok_or(ApiError::bad_request("Missing client_id".to_string()))?;

        // Authenticate the confidential client before consuming the code.
        self.authenticate_client(client_id, request.client_secret.as_deref())?;

        // 提取会话
        let session = self
            .auth_sessions
            .write()
            .await
            .remove(code)
            .ok_or(ApiError::unauthorized("Invalid or expired code".to_string()))?;

        // 验证会话
        if session.redirect_uri != *redirect_uri {
            return Err(ApiError::unauthorized("Redirect URI mismatch".to_string()));
        }
        if session.client_id != *client_id {
            return Err(ApiError::unauthorized("Client ID mismatch".to_string()));
        }
        if session.created_at.elapsed() > Duration::from_secs(AUTH_CODE_EXPIRY_SECS as u64) {
            return Err(ApiError::unauthorized("Code expired".to_string()));
        }

        // PKCE 验证: 若 authorize 阶段绑定了 code_challenge, 则必须提供并匹配 code_verifier
        if let Some(ref challenge) = session.code_challenge {
            let verifier = request
                .code_verifier
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("Missing code_verifier (PKCE required)".to_string()))?;
            if verifier.len() < 43 || verifier.len() > 128 {
                return Err(ApiError::bad_request("code_verifier length must be 43..=128".to_string()));
            }
            let mut hasher = Sha256::new();
            hasher.update(verifier.as_bytes());
            let computed = URL_SAFE_NO_PAD.encode(hasher.finalize());
            // 常量时间比较, 抵御 timing
            if !synapse_common::crypto::secure_compare(&computed, challenge) {
                return Err(ApiError::unauthorized("PKCE code_verifier mismatch".to_string()));
            }
        }

        // 获取用户信息
        let user = self
            .config
            .users
            .iter()
            .find(|u| u.id == session.user_id)
            .ok_or(ApiError::not_found("User not found".to_string()))?;

        // 生成令牌 (先 access, 再用 access 计算 at_hash)
        let access_token = self.generate_access_token(user, session.scope.as_str())?;
        let id_token = self.generate_id_token(user, client_id, session.nonce.as_deref(), &access_token)?;
        let refresh_token = self.generate_refresh_token(user, session.scope.as_str()).await?;

        Ok(OidcTokenResponse {
            access_token,
            token_type: "Bearer".to_string(),
            expires_in: OIDC_TOKEN_EXPIRY_SECS,
            id_token,
            refresh_token: Some(refresh_token),
            scope: Some(session.scope),
        })
    }

    async fn handle_refresh_token_grant(&self, request: OidcTokenRequest) -> Result<OidcTokenResponse, ApiError> {
        let refresh_token =
            request.refresh_token.as_ref().ok_or(ApiError::bad_request("Missing refresh_token".to_string()))?;

        // Lazy cleanup: on each grant, evict a batch of expired entries so the
        // in-memory HashMap does not grow unbounded. We do this here rather than
        // a background task because BuiltinOidcProvider is intentionally kept
        // stateless (no wiring dependency on infra shutdown token), making a
        // background task disproportionate for a development-only component.
        let now = Instant::now();
        let mut write = self.refresh_tokens.write().await;
        write.retain(|_token, rt| rt.expires_at > now);
        drop(write);

        // 查找 refresh token
        let token_data = self
            .refresh_tokens
            .read()
            .await
            .get(refresh_token)
            .cloned()
            .ok_or(ApiError::unauthorized("Invalid refresh_token".to_string()))?;

        // SSO-AUDIT: enforce expiry. The RefreshToken struct previously had
        // no expires_at field, so a token issued in 2024 would still be
        // accepted in 2026 if the in-memory map survived. Now that we set
        // expires_at on creation, this guard rejects expired tokens and
        // prevents zombie tokens from accumulating.
        if token_data.expires_at < now {
            self.refresh_tokens.write().await.remove(refresh_token);
            return Err(ApiError::unauthorized("Refresh token expired".to_string()));
        }

        // RFC 6749 §6: confidential clients must authenticate on refresh as
        // well, using the client the refresh token was originally issued to.
        self.authenticate_client(&token_data.client_id, request.client_secret.as_deref())?;
        if let Some(requested_client_id) = request.client_id.as_deref() {
            if requested_client_id != token_data.client_id {
                return Err(ApiError::unauthorized("Client ID mismatch".to_string()));
            }
        }

        // 获取用户
        let user = self
            .config
            .users
            .iter()
            .find(|u| u.id == token_data.user_id)
            .ok_or(ApiError::not_found("User not found".to_string()))?;

        // 生成新令牌
        let access_token = self.generate_access_token(user, token_data.scope.as_str())?;
        let id_token = self.generate_id_token(user, &token_data.client_id, None, &access_token)?;

        Ok(OidcTokenResponse {
            access_token,
            token_type: "Bearer".to_string(),
            expires_in: OIDC_TOKEN_EXPIRY_SECS,
            id_token,
            refresh_token: Some(refresh_token.clone()),
            scope: Some(token_data.scope),
        })
    }

    /// 获取用户信息
    pub fn userinfo(&self, access_token: &str) -> Result<OidcUserInfo, ApiError> {
        let claims = self.verify_access_token(access_token)?;

        let user = self
            .config
            .users
            .iter()
            .find(|u| u.id == claims.sub)
            .ok_or(ApiError::not_found("User not found".to_string()))?;

        Ok(OidcUserInfo {
            sub: user.id.clone(),
            name: user.displayname.clone(),
            given_name: None,
            family_name: None,
            preferred_username: Some(user.username.clone()),
            email: Some(user.email.clone()),
            email_verified: true,
            picture: None,
        })
    }

    /// 验证用户 (优先 argon2 password_hash, 兜底 plaintext + 启动告警)
    fn verify_user(&self, username: &str, password: &str) -> Result<&BuiltinOidcUser, ApiError> {
        let user = self
            .config
            .users
            .iter()
            .find(|u| u.username == username)
            .ok_or(ApiError::unauthorized("Invalid username or password".to_string()))?;

        if let Some(ref phc) = user.password_hash {
            let parsed = PasswordHash::new(phc).map_err(|e| {
                tracing::error!(
                    error = %e,
                    username_present = !username.is_empty(),
                    has_password_hash = true,
                    "Invalid password_hash"
                );
                ApiError::internal("Authentication configuration error".to_string())
            })?;
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .map_err(|_| ApiError::unauthorized("Invalid username or password".to_string()))?;
            return Ok(user);
        }

        if let Some(ref plain) = user.password {
            // SEC-03: 明文密码默认拒绝（生产止血），仅在配置显式
            // allow_plaintext_passwords=true 时放行（开发/测试逃生门）。
            if !self.config.allow_plaintext_passwords {
                tracing::error!(
                    username_present = !username.is_empty(),
                    has_plaintext_password = true,
                    "BuiltinOidcProvider user has plaintext password but allow_plaintext_passwords=false; \
                     refusing authentication. Migrate to password_hash (argon2 PHC)."
                );
                return Err(ApiError::unauthorized("Invalid username or password".to_string()));
            }
            warn!(
                username_present = !username.is_empty(),
                has_plaintext_password = true,
                "BuiltinOidcProvider user has plaintext password configured; migrate to password_hash (argon2 PHC) for production"
            );
            // 常量时间比较
            if synapse_common::crypto::secure_compare(plain, password) {
                return Ok(user);
            }
        }

        Err(ApiError::unauthorized("Invalid username or password".to_string()))
    }

    /// 登出: 仅撤销给定 refresh_token 关联用户的所有 refresh, 不动其他用户.
    /// 不再清空全局 auth_sessions.
    pub async fn logout(&self, refresh_token: Option<&str>) -> Result<(), ApiError> {
        let Some(token) = refresh_token else {
            return Ok(());
        };

        // 找出 token 所属用户
        let owner = {
            let map = self.refresh_tokens.read().await;
            map.get(token).map(|t| t.user_id.clone())
        };

        let Some(user_id) = owner else {
            return Ok(());
        };

        {
            let mut map = self.refresh_tokens.write().await;
            map.retain(|_, t| t.user_id != user_id);
        }

        {
            let mut map = self.auth_sessions.write().await;
            map.retain(|_, s| s.user_id != user_id);
        }

        info!(user_id = %user_id, "OIDC logout revoked sessions");
        Ok(())
    }
}
