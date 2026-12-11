//! 内置 OIDC Provider 的 JWT 签发与验签。
//!
//! 2026-12-11（CQ-04）：从 `builtin_oidc_provider.rs` 拆出，行为不变。

use super::{AccessTokenClaims, BuiltinOidcProvider, JwtClaims, RefreshToken, OIDC_TOKEN_EXPIRY_SECS};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use synapse_common::error::ApiError;
use synapse_common::BuiltinOidcUser;
use uuid::Uuid;

impl BuiltinOidcProvider {
    /// 计算 at_hash: BASE64URL( left-128-bit( SHA256(access_token) ) ).
    /// 算法无关 (RS256 与 ES256 同样按 RFC 7518 §3.1/§3.4 取 left-128-bit(SHA256(input)))。
    pub(super) fn compute_at_hash(access_token: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(access_token.as_bytes());
        let digest = hasher.finalize();
        URL_SAFE_NO_PAD.encode(&digest[..16])
    }

    /// ID Token / Access Token 签名算法选择。当前双轨期统一 RS256（向后兼容）；
    /// 未来切换 ES256-only 时改这里即可（不影响 JWKS / discovery）。
    fn default_signing_algorithm() -> Algorithm {
        Algorithm::RS256
    }

    /// 生成 ID Token（默认 RS256，可按算法切换）
    pub(super) fn generate_id_token(
        &self,
        user: &BuiltinOidcUser,
        client_id: &str,
        nonce: Option<&str>,
        access_token: &str,
    ) -> Result<String, ApiError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| ApiError::internal_with_cause("clock", e))?
            .as_secs() as i64;

        let claims = JwtClaims {
            iss: self.config.issuer.clone(),
            sub: user.id.clone(),
            aud: client_id.to_string(),
            exp: now + OIDC_TOKEN_EXPIRY_SECS,
            iat: now,
            nonce: nonce.map(String::from),
            at_hash: Some(Self::compute_at_hash(access_token)),
            email: Some(user.email.clone()),
            email_verified: true,
            name: user.displayname.clone(),
            picture: None,
        };

        let alg = Self::default_signing_algorithm();
        let (encoding_key_ref, kid) = self.select_encoding_key(alg)?;
        let mut header = Header::new(alg);
        header.kid = Some(kid.to_string());
        encode(&header, &claims, encoding_key_ref)
            .map_err(|e| ApiError::internal_with_cause("Failed to generate ID token", e))
    }

    /// 生成 Access Token（默认 RS256，与 ID Token 算法一致防止 alg 混淆）
    pub(super) fn generate_access_token(&self, user: &BuiltinOidcUser, scope: &str) -> Result<String, ApiError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| ApiError::internal_with_cause("clock", e))?
            .as_secs() as i64;

        let claims = AccessTokenClaims {
            iss: self.config.issuer.clone(),
            sub: user.id.clone(),
            aud: vec![self.config.issuer.clone()],
            exp: now + OIDC_TOKEN_EXPIRY_SECS,
            iat: now,
            jti: Uuid::new_v4().to_string(),
            scope: scope.to_string(),
        };

        let alg = Self::default_signing_algorithm();
        let (encoding_key_ref, kid) = self.select_encoding_key(alg)?;
        let mut header = Header::new(alg);
        header.kid = Some(kid.to_string());
        encode(&header, &claims, encoding_key_ref)
            .map_err(|e| ApiError::internal_with_cause("Failed to generate access token", e))
    }

    /// 生成 Refresh Token
    pub(super) async fn generate_refresh_token(&self, user: &BuiltinOidcUser, scope: &str) -> Result<String, ApiError> {
        let token = Uuid::new_v4().to_string();
        let expires_at = Instant::now()
            + Duration::from_secs(
                (synapse_common::DEFAULT_REFRESH_TOKEN_EXPIRY_SECS as u64).max(86400), // at least 1 day
            );

        let refresh_token = RefreshToken {
            user_id: user.id.clone(),
            client_id: self.config.client_id.clone(),
            scope: scope.to_string(),
            created_at: Instant::now(),
            expires_at,
        };

        self.refresh_tokens.write().await.insert(token.clone(), refresh_token);

        Ok(token)
    }

    /// 选择 signing key (encoding + kid) 按算法。返回 `(&EncodingKey, &str)`。
    /// 双轨期内 RS256 + ES256 双开；其他算法拒绝。
    fn select_encoding_key(&self, alg: Algorithm) -> Result<(&EncodingKey, &str), ApiError> {
        match alg {
            Algorithm::RS256 => Ok((&self.encoding_key, &self.key_id)),
            Algorithm::ES256 => Ok((&self.ec_encoding_key, &self.ec_key_id)),
            other => Err(ApiError::internal_with_context("OIDC unsupported signing alg", &format!("{other:?}"))),
        }
    }

    /// 选择 decoding key (DecodingKey + kid) 按算法。
    fn select_decoding_key(&self, alg: Algorithm) -> Result<(&DecodingKey, &str), ApiError> {
        match alg {
            Algorithm::RS256 => Ok((&self.decoding_key, &self.key_id)),
            Algorithm::ES256 => Ok((&self.ec_decoding_key, &self.ec_key_id)),
            other => Err(ApiError::internal_with_context("OIDC unsupported verify alg", &format!("{other:?}"))),
        }
    }

    /// 验证 Access Token（按 JWT header.alg 自动选 RSA / EC decoding key）。
    /// 同时支持 RS256（默认签发）与 ES256（双轨期外部签发）。
    pub(super) fn verify_access_token(&self, token: &str) -> Result<AccessTokenClaims, ApiError> {
        // 解析 header.alg 用于选 decoding key
        let alg = Self::peek_jwt_algorithm(token)?;
        let (decoding_key_ref, _kid) = self.select_decoding_key(alg)?;

        let mut validation = Validation::new(alg);
        validation.set_audience(&[&self.config.issuer]);
        validation.set_issuer(&[&self.config.issuer]);
        let claims = decode::<AccessTokenClaims>(token, decoding_key_ref, &validation)
            .map_err(|e| ApiError::unauthorized(format!("Invalid token: {}", e)))?
            .claims;

        Ok(claims)
    }

    /// 从 JWT header 解析 `alg` 字段。
    fn peek_jwt_algorithm(token: &str) -> Result<Algorithm, ApiError> {
        let header_b64 = token.split('.').next().unwrap_or("");
        let header_bytes = URL_SAFE_NO_PAD
            .decode(header_b64)
            .map_err(|e| ApiError::unauthorized(format!("Invalid JWT header: {e}")))?;
        let header: serde_json::Value = serde_json::from_slice(&header_bytes)
            .map_err(|e| ApiError::unauthorized(format!("Invalid JWT header JSON: {e}")))?;
        let alg_str = header.get("alg").and_then(|v| v.as_str()).unwrap_or("");
        match alg_str {
            "RS256" => Ok(Algorithm::RS256),
            "ES256" => Ok(Algorithm::ES256),
            other => Err(ApiError::unauthorized(format!("Unsupported JWT alg: {other}"))),
        }
    }
}
