//! `auth_secrets.token_signing` 非对称密钥环与 JWT 签发/校验（ES256 / EdDSA）。
//!
//! 密钥环在启动阶段从 `SecretRef` 解析 PKCS#8 PEM 私钥并常驻内存；未配置时
//! access token 沿用既有 HS256 行为。配置后新签发的 access token 使用
//! `active_kid` 对应的私钥签名，`kid` 写入 JWS header；校验同时接受密钥环内
//! 任意 `kid`（正常轮换期间旧会话不被误伤），移除旧 `kid` 后其签发 token 立即失效。

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};

use crate::claims::Claims;
use crate::config::auth_secrets::{is_valid_kid, SecretKeyEntry};

/// JWT 过期 leeway（秒）；B-07 起 token_signing 与 HS256 / `validate_token` 统一使用该值。
pub const JWT_LEEWAY_SECS: i64 = 5;

/// 支持的 `token_signing` 签名算法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenSigningAlgorithm {
    Es256,
    EdDsa,
}

impl TokenSigningAlgorithm {
    fn jws_name(self) -> &'static str {
        match self {
            Self::Es256 => "ES256",
            Self::EdDsa => "EdDSA",
        }
    }

    fn parse_jws(alg: &str) -> Option<Self> {
        match alg {
            "ES256" => Some(Self::Es256),
            "EdDSA" => Some(Self::EdDsa),
            _ => None,
        }
    }
}

/// `token_signing` JWT 校验失败原因（`Invalid` 统一映射为 401，`Expired` 便于日志区分）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenSigningJwtError {
    /// 签名、header、claims 或 `iss`/`aud` 校验失败。
    Invalid,
    /// `exp` 已过期。
    Expired,
}

enum TokenSigningKeyMaterial {
    Es256(Box<p256::ecdsa::SigningKey>),
    EdDsa(Box<ed25519_dalek::SigningKey>),
}

struct TokenSigningKey {
    kid: String,
    algorithm: TokenSigningAlgorithm,
    material: TokenSigningKeyMaterial,
}

impl TokenSigningKey {
    fn sign(&self, input: &[u8]) -> Vec<u8> {
        match &self.material {
            TokenSigningKeyMaterial::Es256(key) => {
                use p256::ecdsa::signature::Signer as _;
                let signature: p256::ecdsa::Signature = key.sign(input);
                signature.normalize_s().to_bytes().to_vec()
            }
            TokenSigningKeyMaterial::EdDsa(key) => {
                use ed25519_dalek::Signer as _;
                key.sign(input).to_bytes().to_vec()
            }
        }
    }

    fn verify(&self, input: &[u8], signature: &[u8]) -> bool {
        match &self.material {
            TokenSigningKeyMaterial::Es256(key) => {
                use p256::ecdsa::signature::Verifier as _;
                let Ok(signature) = p256::ecdsa::Signature::from_slice(signature) else {
                    return false;
                };
                key.verifying_key().verify(input, &signature).is_ok()
            }
            TokenSigningKeyMaterial::EdDsa(key) => {
                use ed25519_dalek::Verifier as _;
                let Ok(signature): Result<[u8; 64], _> = signature.try_into() else {
                    return false;
                };
                let signature = ed25519_dalek::Signature::from_bytes(&signature);
                key.verifying_key().verify(input, &signature).is_ok()
            }
        }
    }
}

/// 已解析的 `token_signing` 密钥环（`active_kid` 必定存在于 `keys` 中）。
pub(crate) struct TokenSigningRing {
    active_kid: String,
    keys: Vec<TokenSigningKey>,
}

impl TokenSigningRing {
    pub(crate) fn active_kid(&self) -> &str {
        &self.active_kid
    }

    pub(crate) fn configured_kids(&self) -> Vec<String> {
        self.keys.iter().map(|key| key.kid.clone()).collect()
    }

    fn active_key(&self) -> Result<&TokenSigningKey, String> {
        self.keys
            .iter()
            .find(|key| key.kid == self.active_kid)
            .ok_or_else(|| "auth_secrets.token_signing.active_kid is missing from loaded keys".to_string())
    }

    fn key(&self, kid: &str) -> Option<&TokenSigningKey> {
        self.keys.iter().find(|key| key.kid == kid)
    }

    pub(crate) fn encode_jwt(&self, claims: &Claims) -> Result<String, String> {
        let key = self.active_key()?;
        let header = serde_json::to_vec(&SignedJwtHeader { alg: key.algorithm.jws_name(), kid: &key.kid, typ: "JWT" })
            .map_err(|error| format!("encode token signing header failed: {error}"))?;
        let payload =
            serde_json::to_vec(claims).map_err(|error| format!("encode token signing payload failed: {error}"))?;
        let signing_input = format!("{}.{}", URL_SAFE_NO_PAD.encode(header), URL_SAFE_NO_PAD.encode(payload));
        let signature = key.sign(signing_input.as_bytes());
        Ok(format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }

    pub(crate) fn decode_jwt(&self, token: &str, server_name: &str) -> Result<Option<Claims>, TokenSigningJwtError> {
        let mut parts = token.split('.');
        let (Some(header_b64), Some(payload_b64), Some(signature_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Ok(None);
        };
        let Ok(header_bytes) = URL_SAFE_NO_PAD.decode(header_b64) else {
            return Ok(None);
        };
        let Ok(header) = serde_json::from_slice::<ParsedJwtHeader>(&header_bytes) else {
            return Ok(None);
        };
        // 非 ES256/EdDSA（含旧 HS256 token）交回既有校验路径，保持滚动切换兼容。
        let Some(algorithm) = TokenSigningAlgorithm::parse_jws(&header.alg) else {
            return Ok(None);
        };
        if header.typ.as_deref().is_some_and(|typ| !typ.eq_ignore_ascii_case("JWT")) {
            return Err(TokenSigningJwtError::Invalid);
        }
        let kid = header.kid.as_deref().filter(|kid| !kid.is_empty()).ok_or(TokenSigningJwtError::Invalid)?;
        if !is_valid_kid(kid) {
            return Err(TokenSigningJwtError::Invalid);
        }
        let signature = URL_SAFE_NO_PAD.decode(signature_b64).map_err(|_| TokenSigningJwtError::Invalid)?;
        let signing_input_len = header_b64.len() + 1 + payload_b64.len();
        let signing_input = token.as_bytes().get(..signing_input_len).ok_or(TokenSigningJwtError::Invalid)?;
        let key = self.key(kid).ok_or(TokenSigningJwtError::Invalid)?;
        if key.algorithm != algorithm || !key.verify(signing_input, &signature) {
            return Err(TokenSigningJwtError::Invalid);
        }
        let payload = URL_SAFE_NO_PAD.decode(payload_b64).map_err(|_| TokenSigningJwtError::Invalid)?;
        let claims: Claims = serde_json::from_slice(&payload).map_err(|_| TokenSigningJwtError::Invalid)?;
        validate_claims(&claims, server_name)?;
        Ok(Some(claims))
    }
}

#[derive(Serialize)]
struct SignedJwtHeader<'a> {
    alg: &'a str,
    kid: &'a str,
    typ: &'a str,
}

#[derive(Deserialize)]
struct ParsedJwtHeader {
    alg: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    typ: Option<String>,
}

fn validate_claims(claims: &Claims, server_name: &str) -> Result<(), TokenSigningJwtError> {
    let now = chrono::Utc::now().timestamp();
    if claims.exp + JWT_LEEWAY_SECS < now {
        return Err(TokenSigningJwtError::Expired);
    }
    if claims.sub.is_empty() {
        return Err(TokenSigningJwtError::Invalid);
    }
    if claims.iss.as_deref() != Some(server_name) || claims.aud.as_deref() != Some(server_name) {
        return Err(TokenSigningJwtError::Invalid);
    }
    Ok(())
}

/// 解析 `token_signing` 密钥环；`active_kid` 必须存在于 `entries`。
#[cfg(test)]
pub(crate) fn resolve_ring(active_kid: &str, entries: &[SecretKeyEntry]) -> Result<TokenSigningRing, String> {
    resolve_ring_with(active_kid, entries, |entry| entry.key.resolve())
}

/// 使用启动校验阶段已解析的 PEM 值构建密钥环，避免重复读取 `SecretRef`。
pub(crate) fn resolve_ring_from_values(
    active_kid: &str,
    entries: &[SecretKeyEntry],
    values: &[(String, String)],
) -> Result<TokenSigningRing, String> {
    resolve_ring_with(active_kid, entries, |entry| super::lookup_resolved_key(values, &entry.kid))
}

fn resolve_ring_with<F>(
    active_kid: &str,
    entries: &[SecretKeyEntry],
    mut resolve: F,
) -> Result<TokenSigningRing, String>
where
    F: FnMut(&SecretKeyEntry) -> Result<String, String>,
{
    if active_kid.trim().is_empty() {
        return Err("auth_secrets.token_signing.active_kid must not be empty".to_string());
    }
    if !is_valid_kid(active_kid) {
        return Err(format!(
            "auth_secrets.token_signing.active_kid '{}' must match [A-Za-z0-9._-]{{1,64}}",
            active_kid
        ));
    }
    if entries.is_empty() {
        return Err("auth_secrets.token_signing.keys must not be empty".to_string());
    }
    let mut keys = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.kid.trim().is_empty() {
            return Err("auth_secrets.token_signing.keys contains an empty kid".to_string());
        }
        if !is_valid_kid(&entry.kid) {
            return Err(format!("auth_secrets.token_signing.keys.{} must match [A-Za-z0-9._-]{{1,64}}", entry.kid));
        }
        if keys.iter().any(|key: &TokenSigningKey| key.kid == entry.kid) {
            return Err(format!("auth_secrets.token_signing.keys contains duplicate kid '{}'", entry.kid));
        }
        let pem = resolve(entry).map_err(|error| format!("auth_secrets.token_signing.keys.{}: {error}", entry.kid))?;
        keys.push(parse_key(&entry.kid, entry.algorithm.as_deref(), &pem)?);
    }
    if !keys.iter().any(|key| key.kid == active_kid) {
        return Err(format!("auth_secrets.token_signing.active_kid '{active_kid}' does not exist in keys"));
    }
    Ok(TokenSigningRing { active_kid: active_kid.to_string(), keys })
}

/// 启动配置校验入口：真实解析 PKCS#8 私钥并校验与声明算法匹配。
pub(crate) fn validate_private_key(kid: &str, algorithm: Option<&str>, pem: &str) -> Result<(), String> {
    parse_key(kid, algorithm, pem).map(|_| ())
}

fn parse_es256_key(pem: &str) -> Result<p256::ecdsa::SigningKey, String> {
    let secret =
        <p256::SecretKey as p256::pkcs8::DecodePrivateKey>::from_pkcs8_pem(pem).map_err(|error| error.to_string())?;
    let bytes = secret.to_bytes();
    p256::ecdsa::SigningKey::from_slice(&bytes[..]).map_err(|error| error.to_string())
}

fn parse_eddsa_key(pem: &str) -> Result<ed25519_dalek::SigningKey, String> {
    <ed25519_dalek::SigningKey as ed25519_dalek::pkcs8::DecodePrivateKey>::from_pkcs8_pem(pem)
        .map_err(|error| error.to_string())
}

fn parse_key(kid: &str, requested_algorithm: Option<&str>, pem: &str) -> Result<TokenSigningKey, String> {
    let build_es = |key: p256::ecdsa::SigningKey| TokenSigningKey {
        kid: kid.to_string(),
        algorithm: TokenSigningAlgorithm::Es256,
        material: TokenSigningKeyMaterial::Es256(Box::new(key)),
    };
    let build_ed = |key: ed25519_dalek::SigningKey| TokenSigningKey {
        kid: kid.to_string(),
        algorithm: TokenSigningAlgorithm::EdDsa,
        material: TokenSigningKeyMaterial::EdDsa(Box::new(key)),
    };
    match requested_algorithm {
        Some("ES256") => parse_es256_key(pem)
            .map(build_es)
            .map_err(|_| format!("auth_secrets.token_signing.keys.{kid} is not a valid ES256 private key PEM")),
        Some("EdDSA") => parse_eddsa_key(pem)
            .map(build_ed)
            .map_err(|_| format!("auth_secrets.token_signing.keys.{kid} is not a valid EdDSA private key PEM")),
        Some(other) => Err(format!("auth_secrets.token_signing.keys.{kid} has unsupported algorithm '{other}'")),
        None => match parse_es256_key(pem) {
            Ok(key) => Ok(build_es(key)),
            Err(_) => match parse_eddsa_key(pem) {
                Ok(key) => Ok(build_ed(key)),
                Err(_) => Err(format!(
                    "auth_secrets.token_signing.keys.{kid} is not a valid ES256/EdDSA PKCS#8 private key PEM"
                )),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claims::ClaimsBuilder;
    use p256::pkcs8::{EncodePrivateKey as _, LineEnding};

    const SERVER_NAME: &str = "example.com";

    fn es256_pem(seed: u8) -> String {
        let secret = p256::SecretKey::from_slice(&[seed; 32]).unwrap();
        secret.to_pkcs8_pem(LineEnding::LF).unwrap().to_string()
    }

    fn eddsa_pem(seed: u8) -> String {
        let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
        ed25519_dalek::pkcs8::EncodePrivateKey::to_pkcs8_pem(&key, LineEnding::LF).unwrap().to_string()
    }

    fn build_ring(active_kid: &str, entries: &[(&str, Option<&str>, String)]) -> TokenSigningRing {
        let keys = entries.iter().map(|(kid, algorithm, pem)| parse_key(kid, *algorithm, pem).unwrap()).collect();
        TokenSigningRing { active_kid: active_kid.to_string(), keys }
    }

    fn claims(server_name: &str) -> Claims {
        let now = chrono::Utc::now().timestamp();
        ClaimsBuilder::new()
            .sub("@alice:example.com".to_string())
            .user_id("@alice:example.com".to_string())
            .is_admin(false)
            .exp(now + 600)
            .iat(now)
            .device_id(Some("DEV1".to_string()))
            .iss(server_name)
            .aud(server_name)
            .build()
            .unwrap()
    }

    fn decode_header(token: &str) -> serde_json::Value {
        let header_b64 = token.split('.').next().unwrap();
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header_b64).unwrap()).unwrap()
    }

    #[test]
    fn es256_roundtrip_marks_active_kid_and_algorithm_in_header() {
        let ring = build_ring("k1", &[("k1", Some("ES256"), es256_pem(1))]);
        let token = ring.encode_jwt(&claims(SERVER_NAME)).unwrap();
        let header = decode_header(&token);
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["kid"], "k1");
        let decoded = ring.decode_jwt(&token, SERVER_NAME).unwrap().unwrap();
        assert_eq!(decoded.user_id, "@alice:example.com");
    }

    #[test]
    fn eddsa_roundtrip_and_algorithm_is_inferred_when_omitted() {
        let ring = build_ring("ed-1", &[("ed-1", None, eddsa_pem(2))]);
        let token = ring.encode_jwt(&claims(SERVER_NAME)).unwrap();
        let header = decode_header(&token);
        assert_eq!(header["alg"], "EdDSA");
        assert_eq!(header["kid"], "ed-1");
        assert!(ring.decode_jwt(&token, SERVER_NAME).unwrap().is_some());
    }

    #[test]
    fn normal_rotation_accepts_old_kid_until_key_is_removed() {
        let token = build_ring("old", &[("old", None, es256_pem(3))]).encode_jwt(&claims(SERVER_NAME)).unwrap();
        let rotated = build_ring("new", &[("old", None, es256_pem(3)), ("new", None, eddsa_pem(4))]);
        assert!(rotated.decode_jwt(&token, SERVER_NAME).unwrap().is_some());

        let emergency = build_ring("new", &[("new", None, eddsa_pem(4))]);
        assert_eq!(
            emergency.decode_jwt(&token, SERVER_NAME).unwrap_err(),
            TokenSigningJwtError::Invalid,
            "移除旧 kid 后其签发 token 必须立即失效"
        );
    }

    #[test]
    fn expired_token_uses_shared_leeway_consistently() {
        let ring = build_ring("k1", &[("k1", None, es256_pem(8))]);
        let now = chrono::Utc::now().timestamp();
        let mut within_leeway = claims(SERVER_NAME);
        within_leeway.exp = now - (JWT_LEEWAY_SECS - 1);
        let token = ring.encode_jwt(&within_leeway).unwrap();
        assert!(ring.decode_jwt(&token, SERVER_NAME).unwrap().is_some(), "exp 在 leeway 内必须与 HS256 校验保持一致");

        let mut beyond_leeway = claims(SERVER_NAME);
        beyond_leeway.exp = now - JWT_LEEWAY_SECS - 1;
        let token = ring.encode_jwt(&beyond_leeway).unwrap();
        assert_eq!(ring.decode_jwt(&token, SERVER_NAME).unwrap_err(), TokenSigningJwtError::Expired);
    }

    #[test]
    fn invalid_kid_charset_is_rejected_by_resolver() {
        use crate::config::auth_secrets::SecretRef;
        let var = "TEST_TOKEN_SIGNING_INVALID_KID_KEY";
        std::env::set_var(var, es256_pem(9));
        let key_ref = SecretRef::from(format!("env:{var}").as_str());
        let entry = |kid: &str| SecretKeyEntry {
            kid: kid.to_string(),
            algorithm: Some("ES256".to_string()),
            key: key_ref.clone(),
        };
        let long_kid = "a".repeat(65);
        for bad_kid in ["bad kid", "kid/1", "kid:1", long_kid.as_str()] {
            let error = resolve_ring(bad_kid, &[entry(bad_kid)]).err().expect("invalid kid must be rejected");
            assert!(error.contains("[A-Za-z0-9._-]{1,64}"), "unexpected error: {error}");
        }
        assert!(resolve_ring("ok.kid-1_2", &[entry("ok.kid-1_2")]).is_ok());
        std::env::remove_var(var);
    }

    #[test]
    fn tampered_signature_and_unknown_kid_are_rejected() {
        let ring = build_ring("k1", &[("k1", None, es256_pem(5))]);
        let token = ring.encode_jwt(&claims(SERVER_NAME)).unwrap();
        let tampered = format!("{}x", &token[..token.len() - 1]);
        assert_eq!(ring.decode_jwt(&tampered, SERVER_NAME).unwrap_err(), TokenSigningJwtError::Invalid);

        let other = build_ring("other", &[("other", None, es256_pem(6))]);
        assert_eq!(other.decode_jwt(&token, SERVER_NAME).unwrap_err(), TokenSigningJwtError::Invalid);
    }

    #[test]
    fn hs256_and_non_jws_tokens_fall_back_as_none() {
        let ring = build_ring("k1", &[("k1", None, es256_pem(7))]);
        // 构造形如 HS256 的 JWS：alg 非 ES256/EdDSA 时返回 None，由原 HS256 路径处理。
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"@alice:example.com"}"#);
        let token = format!("{header}.{payload}.c2ln");
        assert!(ring.decode_jwt(&token, SERVER_NAME).unwrap().is_none());
        assert!(ring.decode_jwt("not-a-jwt", SERVER_NAME).unwrap().is_none());
    }

    #[test]
    fn expired_and_wrong_audience_tokens_are_rejected() {
        let ring = build_ring("k1", &[("k1", None, es256_pem(8))]);
        let valid = ring.encode_jwt(&claims(SERVER_NAME)).unwrap();
        assert_eq!(ring.decode_jwt(&valid, "other.example.com").unwrap_err(), TokenSigningJwtError::Invalid);

        let now = chrono::Utc::now().timestamp();
        let expired_claims = ClaimsBuilder::new()
            .sub("@alice:example.com".to_string())
            .user_id("@alice:example.com".to_string())
            .is_admin(false)
            .exp(now - 60)
            .iat(now - 600)
            .device_id(None)
            .iss(SERVER_NAME)
            .aud(SERVER_NAME)
            .build()
            .unwrap();
        let expired = ring.encode_jwt(&expired_claims).unwrap();
        assert_eq!(ring.decode_jwt(&expired, SERVER_NAME).unwrap_err(), TokenSigningJwtError::Expired);
    }

    #[test]
    fn parse_key_rejects_algorithm_mismatch_and_invalid_pem() {
        let error = parse_key("k1", Some("EdDSA"), &es256_pem(9)).err().unwrap();
        assert!(error.contains("not a valid EdDSA private key"), "{error}");
        let error = parse_key("k1", Some("RS256"), &es256_pem(9)).err().unwrap();
        assert!(error.contains("unsupported algorithm"), "{error}");
        let error =
            parse_key("k1", None, "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----").err().unwrap();
        assert!(error.contains("not a valid ES256/EdDSA"), "{error}");
    }
}
