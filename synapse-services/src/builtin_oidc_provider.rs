//! 内置 OIDC Provider 服务
//!
//! 提供简单的内置 OIDC 认证服务，用于开发测试环境。
//!
//! # 适用场景
//!
//! - **开发/测试环境**: 快速搭建认证服务，无需外部 IdP
//! - **内部部署**: 不需要对接外部身份提供商的小型私有部署
//!
//! # 不适用场景
//!
//! - **生产环境**: 应使用外部 IdP（如 Keycloak、Auth0）通过 `OidcService` 接入
//! - **需要高安全性的场景**: 内置 Provider 的密钥管理较为简单
//!
//! # 与 OidcService 的关系
//!
//! - `OidcService`: 外部 IdP 客户端模式，通过 discovery URL 对接外部身份提供商
//! - `BuiltinOidcProvider`: 内置 Provider 模式，自身充当 OIDC Provider
//!
//! 两者不应同时启用。启动时会检测冲突并发出警告。
//!
//! # 文件拆分（CQ-04）
//!
//! 2026-12-11：本文件原 1566 行，按职责拆为 `types`（DTO / claims / 会话）、
//! `keys`（密钥加载与 discovery/JWKS）、`jwt`（JWT 签发与验签）、`grants`
//! （授权码与刷新令牌流程）、`tests`；行为不变。子模块通过 `impl` 块分担
//! `BuiltinOidcProvider` 的方法，私有字段仅在本模块树内可见。

mod grants;
mod jwt;
mod keys;
mod redirect;
#[cfg(test)]
mod tests;
mod types;

pub use types::{
    AccessTokenClaims, AuthSession, AuthorizeRequest, Jwk, Jwks, JwtClaims, OidcDiscoveryDocument, OidcTokenRequest,
    OidcTokenResponse, OidcUserInfo, RefreshToken,
};

use jsonwebtoken::{DecodingKey, EncodingKey};
use p256::SecretKey;
use rsa::PrivateKey;
use synapse_common::BuiltinOidcConfig;

const OIDC_TOKEN_EXPIRY_SECS: i64 = 3600;
const AUTH_CODE_EXPIRY_SECS: i64 = 600;

// ============ 内置 OIDC Provider ============

/// The `BuiltinOidcProvider` struct.
pub struct BuiltinOidcProvider {
    config: std::sync::Arc<BuiltinOidcConfig>,
    signing_key: PrivateKey,
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
    key_id: String,
    /// P-256 EC private key for ES256 signing (RFC 7518 §3.4).
    /// The EC and RSA keys are independent — both are advertised in the JWKS endpoint.
    ec_signing_key: SecretKey,
    ec_encoding_key: EncodingKey,
    ec_decoding_key: DecodingKey,
    ec_key_id: String,
    auth_sessions: std::sync::Arc<tokio::sync::RwLock<std::collections::HashMap<String, AuthSession>>>,
    refresh_tokens: std::sync::Arc<tokio::sync::RwLock<std::collections::HashMap<String, RefreshToken>>>,
}
