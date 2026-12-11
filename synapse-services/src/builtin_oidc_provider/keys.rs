//! 内置 OIDC Provider 的密钥管理与发现/JWKS 端点数据。
//!
//! 2026-12-11（CQ-04）：从 `builtin_oidc_provider.rs` 拆出，行为不变。

use super::{BuiltinOidcProvider, Jwk, Jwks, OidcDiscoveryDocument};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use jsonwebtoken::{DecodingKey, EncodingKey};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::elliptic_curve::Generate;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use p256::{PublicKey as P256PublicKey, SecretKey};
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::EncodePublicKey;
use rsa::traits::PublicKeyParts;
use rsa::{PrivateKey, PublicKey};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;
use synapse_common::error::ApiError;
use tracing::{info, warn};

impl BuiltinOidcProvider {
    /// See [`new`].
    pub fn new(config: Arc<synapse_common::BuiltinOidcConfig>) -> Result<Self, ApiError> {
        let signing_key = Self::load_or_generate_key(config.signing_key_path.as_deref())?;
        let der = signing_key.to_pkcs1_der().map_err(|e| ApiError::internal_with_cause("OIDC RSA serialize", e))?;
        let encoding_key = EncodingKey::from_rsa_der(der.as_bytes());

        let public_der = signing_key
            .to_public_key()
            .to_public_key_der()
            .map_err(|e| ApiError::internal_with_cause("OIDC RSA pub serialize", e))?;
        let decoding_key = DecodingKey::from_rsa_der(public_der.as_bytes());

        // 计算稳定的 kid: SHA256 over public-key DER, 取前 12B base64url
        let mut hasher = Sha256::new();
        hasher.update(public_der.as_bytes());
        let digest = hasher.finalize();
        let key_id = URL_SAFE_NO_PAD.encode(&digest[..12]);

        // P-256 EC signing key (parallel to RSA path).
        let ec_signing_key = Self::load_or_generate_ec_key(config.signing_key_ec_path.as_deref())?;
        // PEM for EncodingKey::from_ec_pem (PKCS#8 form required)
        let ec_pem = ec_signing_key
            .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
            .map_err(|e| ApiError::internal_with_cause("OIDC EC pem serialize", e))?;
        let ec_encoding_key = EncodingKey::from_ec_pem(ec_pem.as_bytes())
            .map_err(|e| ApiError::internal_with_cause("OIDC EC encoding key", e))?;

        // Derive x/y for JWK and DecodingKey::from_ec_components
        let ec_pub: P256PublicKey = ec_signing_key.public_key();
        let ec_affine_point = ec_pub.to_sec1_point(false);
        let x_bytes = ec_affine_point
            .x()
            .ok_or_else(|| ApiError::internal_with_context("OIDC EC point", &"P-256 affine x coordinate missing"))?;
        let y_bytes = ec_affine_point
            .y()
            .ok_or_else(|| ApiError::internal_with_context("OIDC EC point", &"P-256 affine y coordinate missing"))?;
        let x_b64 = URL_SAFE_NO_PAD.encode(x_bytes);
        let y_b64 = URL_SAFE_NO_PAD.encode(y_bytes);
        let ec_decoding_key = DecodingKey::from_ec_components(&x_b64, &y_b64)
            .map_err(|e| ApiError::internal_with_cause("OIDC EC decoding key", e))?;

        // Stable kid for EC key: SHA256(x || y) first 12 bytes base64url.
        let mut ec_hasher = Sha256::new();
        ec_hasher.update(x_bytes);
        ec_hasher.update(y_bytes);
        let ec_digest = ec_hasher.finalize();
        let ec_key_id = URL_SAFE_NO_PAD.encode(&ec_digest[..12]);

        Ok(Self {
            config,
            signing_key,
            encoding_key,
            decoding_key,
            key_id,
            ec_signing_key,
            ec_encoding_key,
            ec_decoding_key,
            ec_key_id,
            auth_sessions: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            refresh_tokens: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
        })
    }

    /// 从指定路径加载 RSA 私钥, 不存在则生成并持久化.
    /// path 为 None 时仅在内存中生成 (重启后所有 token 失效, 仅适合开发).
    fn load_or_generate_key(path: Option<&Path>) -> Result<PrivateKey, ApiError> {
        if let Some(p) = path {
            if p.exists() {
                let pem = std::fs::read_to_string(p)
                    .map_err(|e| ApiError::internal_with_cause("OIDC signing key read", e))?;
                return PrivateKey::from_pkcs8_pem(&pem)
                    .map_err(|e| ApiError::internal_with_cause("OIDC signing key parse", e));
            }
        }

        info!(
            key_algorithm = %"RSA-2048",
            has_signing_key_path = path.is_some(),
            "Generating new signing key for builtin OIDC provider"
        );
        // `rsa 0.10` 的密钥生成要求 `rand_core 0.10` 的 `CryptoRngCore`；本仓 `rand 0.9`
        // 对应 rand_core 0.9，不是同一 trait ⇒ 用并行引入的 `rand010`（`rand 0.10`）。
        let mut rng = rand010::rng();
        let key = PrivateKey::new(&mut rng, 2048).map_err(|e| ApiError::internal_with_cause("OIDC RSA generate", e))?;

        if let Some(p) = path {
            use rsa::pkcs8::EncodePrivateKey;
            if let Some(parent) = p.parent() {
                drop(std::fs::create_dir_all(parent));
            }
            let pem = key
                .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
                .map_err(|e| ApiError::internal_with_cause("OIDC RSA pem", e))?;
            std::fs::write(p, pem.as_bytes())
                .map_err(|e| ApiError::internal_with_cause("OIDC signing key write", e))?;
            info!(key_path = %p.display(), key_algorithm = %"RSA-2048", "Persisted builtin OIDC signing key");
        } else {
            warn!(
                "BuiltinOidcProvider: signing_key_path not configured; key is ephemeral and \
                 all issued tokens will be invalidated on restart"
            );
        }

        // `rsa 0.10` 与本仓同属 digest 0.11 世代，`Sha256` 是同一类型 ⇒ 直接用本仓的。
        drop(SigningKey::<Sha256>::new(key.clone())); // 探测 SHA256 sign 可用
        Ok(key)
    }

    /// Loads a P-256 EC key from a PEM file, or generates a new ephemeral key in-process.
    /// Generated keys are NOT persisted by default — configure `signing_key_ec_path` to persist.
    fn load_or_generate_ec_key(path: Option<&Path>) -> Result<SecretKey, ApiError> {
        if let Some(p) = path {
            if p.exists() {
                let pem =
                    std::fs::read_to_string(p).map_err(|e| ApiError::internal_with_cause("OIDC EC key read", e))?;
                return SecretKey::from_pkcs8_pem(&pem)
                    .map_err(|e| ApiError::internal_with_cause("OIDC EC key parse", e));
            }
        }
        info!(key_algorithm = %"P-256", "Generating new EC signing key (ephemeral, not persisted by default)");
        // p256 0.14: use Generate trait with the getrandom CSPRNG (default feature).
        Ok(SecretKey::generate())
    }

    /// 获取 OIDC 发现文档
    pub fn get_discovery_document(&self) -> OidcDiscoveryDocument {
        let issuer = &self.config.issuer;
        OidcDiscoveryDocument {
            issuer: issuer.clone(),
            authorization_endpoint: format!("{}/_matrix/client/v3/oidc/authorize", issuer),
            token_endpoint: format!("{}/_matrix/client/v3/oidc/token", issuer),
            userinfo_endpoint: format!("{}/_matrix/client/v3/oidc/userinfo", issuer),
            jwks_uri: format!("{}/.well-known/jwks.json", issuer),
            registration_endpoint: None,
            revocation_endpoint: Some(format!("{}/_matrix/client/v3/oidc/revoke", issuer)),
            end_session_endpoint: Some(format!("{}/_matrix/client/v3/oidc/logout", issuer)),
            response_types_supported: vec!["code".to_string()],
            subject_types_supported: vec!["public".to_string()],
            id_token_signing_alg_values_supported: vec!["RS256".to_string(), "ES256".to_string()],
            scopes_supported: vec!["openid".to_string(), "profile".to_string(), "email".to_string()],
            token_endpoint_auth_methods_supported: {
                // Public clients are always supported (`none`). Secret-based
                // methods are only advertised once at least one confidential
                // client is registered (RFC 8414 §2).
                let mut methods = vec!["none".to_string()];
                if !self.config.client_secrets.is_empty() {
                    methods.push("client_secret_basic".to_string());
                    methods.push("client_secret_post".to_string());
                }
                methods
            },
            claims_supported: vec![
                "sub".to_string(),
                "iss".to_string(),
                "aud".to_string(),
                "exp".to_string(),
                "iat".to_string(),
                "nonce".to_string(),
                "email".to_string(),
                "email_verified".to_string(),
                "name".to_string(),
                "picture".to_string(),
            ],
            code_challenge_methods_supported: vec!["S256".to_string()],
        }
    }

    /// 获取 JWKS（同时暴露 RSA-2048 (RS256) 和 P-256 (ES256) 公钥）。
    /// 客户端按 `alg` 协商选择验签密钥；RSA kid 保持兼容现有部署，EC kid 独立命名空间。
    pub fn get_jwks(&self) -> Result<Jwks, ApiError> {
        // RSA RS256 entry
        let rsa_pub: PublicKey = self.signing_key.to_public_key();
        let n = URL_SAFE_NO_PAD.encode(rsa_pub.n().to_be_bytes_trimmed_vartime());
        let e = URL_SAFE_NO_PAD.encode(rsa_pub.e().to_be_bytes_trimmed_vartime());

        // EC P-256 ES256 entry
        let ec_pub: P256PublicKey = self.ec_signing_key.public_key();
        let ec_affine_point = ec_pub.to_sec1_point(false);
        let x_bytes = ec_affine_point.x().ok_or_else(|| ApiError::internal("P-256 affine x coordinate missing"))?;
        let y_bytes = ec_affine_point.y().ok_or_else(|| ApiError::internal("P-256 affine y coordinate missing"))?;
        let x = URL_SAFE_NO_PAD.encode(x_bytes);
        let y = URL_SAFE_NO_PAD.encode(y_bytes);

        Ok(Jwks {
            keys: vec![
                Jwk {
                    kty: "RSA".to_string(),
                    use_: "sig".to_string(),
                    kid: self.key_id.clone(),
                    alg: "RS256".to_string(),
                    n: Some(n),
                    e: Some(e),
                    crv: None,
                    x: None,
                    y: None,
                },
                Jwk {
                    kty: "EC".to_string(),
                    use_: "sig".to_string(),
                    kid: self.ec_key_id.clone(),
                    alg: "ES256".to_string(),
                    n: None,
                    e: None,
                    crv: Some("P-256".to_string()),
                    x: Some(x),
                    y: Some(y),
                },
            ],
        })
    }
}
