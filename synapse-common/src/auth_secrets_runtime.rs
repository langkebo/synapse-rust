//! 后端专用 `auth_secrets` 的运行时密钥环。
//!
//! 启动校验（[`crate::config::auth_secrets::AuthSecretsConfig::validate`]）负责在
//! 配置加载阶段拒绝缺失/过短的引用；本模块在服务容器启动时把已校验的引用解析成
//! 内存密钥环，供邮箱验证 token HMAC 与可选密码 pepper 使用。密钥值不进入配置
//! 转储与日志，解析失败时服务拒绝启动。
//!
//! 兼容性：
//! - `email_token_hmac` 未配置时保持既有 `crypto::hash_token` 行为不变；
//!   配置后新哈希带 `v1:<kid>:<digest>` 前缀，校验同时接受旧的无前缀哈希以便滚动切换。
//! - `password_pepper` 默认关闭；启用后哈希带 `$tjg-pepper-v1$<kid>$` 前缀，
//!   旧的无前缀 Argon2 哈希仍可验证并在登录成功时自动重算为带 pepper 的哈希；
//!   `active_kid` 轮换后旧 `kid` 哈希继续验证，登录成功后自动重算为当前 `active_kid`。

use std::sync::{Mutex, OnceLock};

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

use crate::config::auth_secrets::{AuthSecretsConfig, SecretKeyEntry};
use crate::crypto::{encode_base64, hash_token, hmac_sha256, secure_compare};

mod token_signing;

pub use token_signing::{TokenSigningJwtError, JWT_LEEWAY_SECS};

/// 供启动配置校验调用的 `token_signing` 私钥解析与算法匹配校验。
pub(crate) fn validate_token_signing_private_key(kid: &str, algorithm: Option<&str>, pem: &str) -> Result<(), String> {
    token_signing::validate_private_key(kid, algorithm, pem)
}

/// 带 pepper 的密码哈希前缀。
const PASSWORD_PEPPER_HASH_PREFIX: &str = "$tjg-pepper-v1$";
/// 邮箱验证 token 哈希版本前缀。
const EMAIL_TOKEN_HASH_VERSION: &str = "v1";
const EMAIL_TOKEN_DOMAIN: &[u8] = b"tjg-email-token-v1\0";
const PASSWORD_PEPPER_DOMAIN: &[u8] = b"tjg-password-pepper-v1\0";

/// 已解析的单个密钥。
#[derive(Clone)]
struct KeyMaterial {
    kid: String,
    secret: Vec<u8>,
}

/// 已解析的密钥环（`active_kid` 必定存在于 `keys` 中）。
#[derive(Clone)]
struct KeyRing {
    active_kid: String,
    keys: Vec<KeyMaterial>,
}

impl KeyRing {
    fn active(&self) -> Option<&KeyMaterial> {
        self.keys.iter().find(|key| key.kid == self.active_kid)
    }

    fn key(&self, kid: &str) -> Option<&KeyMaterial> {
        self.keys.iter().find(|key| key.kid == kid)
    }
}

#[derive(Default)]
struct AuthSecretsRuntime {
    email_token_hmac: Option<KeyRing>,
    password_pepper: Option<KeyRing>,
    token_signing: Option<token_signing::TokenSigningRing>,
    /// 是否允许继续接受/签发 legacy HS256 共享密钥令牌。
    allow_legacy_hs256: bool,
    /// B-07：旧无前缀邮箱哈希最后可校验时间（Unix 秒）。
    legacy_email_hash_deadline_ts: Option<i64>,
}

static AUTH_SECRETS_RUNTIME: OnceLock<AuthSecretsRuntime> = OnceLock::new();

/// 启动配置校验阶段已解析的密钥值，供运行时初始化复用，避免同一 `SecretRef` 被解析两次。
#[derive(Default)]
pub(crate) struct ResolvedSecretValues {
    pub(crate) token_signing: Vec<(String, String)>,
    pub(crate) email_token_hmac: Vec<(String, String)>,
    pub(crate) password_pepper: Vec<(String, String)>,
}

static PREPARED_RUNTIME: OnceLock<Mutex<std::collections::HashMap<String, AuthSecretsRuntime>>> = OnceLock::new();

fn config_fingerprint(config: &AuthSecretsConfig) -> Result<String, String> {
    serde_json::to_string(config).map_err(|error| format!("failed to fingerprint auth_secrets config: {error}"))
}

/// 配置校验通过后缓存已构建好的运行时；容器初始化时按配置指纹取用，不重复解析密钥。
pub(crate) fn prepare_runtime_from_validated(
    config: &AuthSecretsConfig,
    resolved: &ResolvedSecretValues,
) -> Result<(), String> {
    let runtime = build_runtime_from_resolved(config, resolved)?;
    let fingerprint = config_fingerprint(config)?;
    let mut slot = PREPARED_RUNTIME
        .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
        .lock()
        .map_err(|_| "auth_secrets prepared runtime lock poisoned".to_string())?;
    slot.insert(fingerprint, runtime);
    Ok(())
}

fn runtime() -> Option<&'static AuthSecretsRuntime> {
    AUTH_SECRETS_RUNTIME.get()
}

fn email_token_ring() -> Option<&'static KeyRing> {
    runtime().and_then(|runtime| runtime.email_token_hmac.as_ref())
}

fn password_pepper_ring() -> Option<&'static KeyRing> {
    runtime().and_then(|runtime| runtime.password_pepper.as_ref())
}

/// 解析 `auth_secrets` 配置并初始化进程内密钥环。
///
/// 应由服务容器在启动阶段调用；重复调用保留首次初始化结果。解析失败会返回
/// 错误，调用方应拒绝启动。
pub fn initialize_from_config(config: &AuthSecretsConfig) -> Result<(), String> {
    if AUTH_SECRETS_RUNTIME.get().is_some() {
        tracing::debug!("auth_secrets runtime already initialized; keeping first initialization");
        return Ok(());
    }
    let fingerprint = config_fingerprint(config)?;
    let prepared = PREPARED_RUNTIME.get().and_then(|slot| match slot.lock() {
        Ok(mut guard) => guard.remove(&fingerprint),
        Err(error) => {
            tracing::warn!(%error, "prepared auth secrets runtime lock poisoned; rebuilding from config");
            None
        }
    });
    let runtime = match prepared {
        Some(runtime) => runtime,
        None => build_runtime(config)?,
    };
    if AUTH_SECRETS_RUNTIME.set(runtime).is_err() {
        tracing::debug!("auth_secrets runtime already initialized; keeping first initialization");
    }
    Ok(())
}

fn build_runtime_from_resolved(
    config: &AuthSecretsConfig,
    resolved: &ResolvedSecretValues,
) -> Result<AuthSecretsRuntime, String> {
    let email_token_hmac = match &config.email_token_hmac {
        Some(ring) => Some(resolve_ring_from_values(
            &ring.active_kid,
            &ring.keys,
            &resolved.email_token_hmac,
            "email_token_hmac",
        )?),
        None => None,
    };
    let password_pepper = match &config.password_pepper {
        Some(pepper) if pepper.enabled => {
            let active_kid = pepper
                .active_kid
                .as_deref()
                .ok_or_else(|| "auth_secrets.password_pepper.active_kid must not be empty".to_string())?;
            let keys = pepper
                .keys
                .as_deref()
                .ok_or_else(|| "auth_secrets.password_pepper.keys must not be empty".to_string())?;
            Some(resolve_ring_from_values(active_kid, keys, &resolved.password_pepper, "password_pepper")?)
        }
        _ => None,
    };
    let token_signing = match &config.token_signing {
        Some(ring) => {
            Some(token_signing::resolve_ring_from_values(&ring.active_kid, &ring.keys, &resolved.token_signing)?)
        }
        None => None,
    };
    let legacy_email_hash_deadline_ts = config
        .legacy_email_hash_valid_until
        .as_deref()
        .map(crate::config::auth_secrets::parse_email_hash_deadline)
        .transpose()?;
    if email_token_hmac.is_some() && legacy_email_hash_deadline_ts.is_none() {
        return Err(
            "auth_secrets.legacy_email_hash_valid_until is required when email_token_hmac is configured".to_string()
        );
    }
    let allow_legacy_hs256 = token_signing.is_none() || config.allow_legacy_hs256;
    Ok(AuthSecretsRuntime {
        email_token_hmac,
        password_pepper,
        token_signing,
        allow_legacy_hs256,
        legacy_email_hash_deadline_ts,
    })
}

fn build_runtime(config: &AuthSecretsConfig) -> Result<AuthSecretsRuntime, String> {
    let mut resolved = ResolvedSecretValues::default();
    if let Some(ring) = &config.email_token_hmac {
        resolved.email_token_hmac = resolve_entries("email_token_hmac", &ring.keys)?;
    }
    if let Some(pepper) = &config.password_pepper {
        if pepper.enabled {
            let keys = pepper
                .keys
                .as_deref()
                .ok_or_else(|| "auth_secrets.password_pepper.keys must not be empty".to_string())?;
            resolved.password_pepper = resolve_entries("password_pepper", keys)?;
        }
    }
    if let Some(ring) = &config.token_signing {
        resolved.token_signing = resolve_entries("token_signing", &ring.keys)?;
    }
    build_runtime_from_resolved(config, &resolved)
}

fn resolve_entries(purpose: &str, entries: &[SecretKeyEntry]) -> Result<Vec<(String, String)>, String> {
    entries
        .iter()
        .map(|entry| {
            entry
                .key
                .resolve()
                .map(|value| (entry.kid.clone(), value))
                .map_err(|error| format!("auth_secrets.{purpose}.keys.{}: {error}", entry.kid))
        })
        .collect()
}

#[cfg(test)]
fn resolve_ring(active_kid: &str, entries: &[SecretKeyEntry], purpose: &str) -> Result<KeyRing, String> {
    resolve_ring_with(active_kid, entries, purpose, |entry| entry.key.resolve())
}

fn resolve_ring_from_values(
    active_kid: &str,
    entries: &[SecretKeyEntry],
    values: &[(String, String)],
    purpose: &str,
) -> Result<KeyRing, String> {
    resolve_ring_with(active_kid, entries, purpose, |entry| lookup_resolved_key(values, &entry.kid))
}

pub(crate) fn lookup_resolved_key(values: &[(String, String)], kid: &str) -> Result<String, String> {
    values
        .iter()
        .find(|(entry_kid, _)| entry_kid == kid)
        .map(|(_, value)| value.clone())
        .ok_or_else(|| format!("resolved key for '{kid}' is missing"))
}

fn resolve_ring_with<F>(
    active_kid: &str,
    entries: &[SecretKeyEntry],
    purpose: &str,
    mut resolve: F,
) -> Result<KeyRing, String>
where
    F: FnMut(&SecretKeyEntry) -> Result<String, String>,
{
    if active_kid.trim().is_empty() {
        return Err(format!("auth_secrets.{purpose}.active_kid must not be empty"));
    }
    if !crate::config::auth_secrets::is_valid_kid(active_kid) {
        return Err(format!("auth_secrets.{purpose}.active_kid '{}' must match [A-Za-z0-9._-]{{1,64}}", active_kid));
    }
    if entries.is_empty() {
        return Err(format!("auth_secrets.{purpose}.keys must not be empty"));
    }
    let mut keys = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.kid.trim().is_empty() {
            return Err(format!("auth_secrets.{purpose}.keys contains an empty kid"));
        }
        if !crate::config::auth_secrets::is_valid_kid(&entry.kid) {
            return Err(format!("auth_secrets.{purpose}.keys.{} must match [A-Za-z0-9._-]{{1,64}}", entry.kid));
        }
        if keys.iter().any(|key: &KeyMaterial| key.kid == entry.kid) {
            return Err(format!("auth_secrets.{purpose}.keys contains duplicate kid '{}'", entry.kid));
        }
        let value = resolve(entry).map_err(|error| format!("auth_secrets.{purpose}.keys.{}: {error}", entry.kid))?;
        if value.len() < 32 {
            return Err(format!(
                "auth_secrets.{purpose}.keys.{} is too short: secrets must be at least 32 bytes",
                entry.kid
            ));
        }
        keys.push(KeyMaterial { kid: entry.kid.clone(), secret: value.into_bytes() });
    }
    if !keys.iter().any(|key| key.kid == active_kid) {
        return Err(format!("auth_secrets.{purpose}.active_kid '{active_kid}' does not exist in keys"));
    }
    Ok(KeyRing { active_kid: active_kid.to_string(), keys })
}

// ── 邮箱验证 token HMAC ─────────────────────────────────────────────────

fn email_token_digest(key: &[u8], token: &str) -> String {
    let mut input = Vec::with_capacity(EMAIL_TOKEN_DOMAIN.len() + token.len());
    input.extend_from_slice(EMAIL_TOKEN_DOMAIN);
    input.extend_from_slice(token.as_bytes());
    encode_base64(hmac_sha256(key, input))
}

fn digest_with_ring(ring: Option<&KeyRing>, token: &str) -> String {
    match ring.and_then(KeyRing::active) {
        Some(active) => format!(
            "{EMAIL_TOKEN_HASH_VERSION}:{}:{}",
            encode_base64(active.kid.as_bytes()),
            email_token_digest(&active.secret, token)
        ),
        None => hash_token(token),
    }
}

fn legacy_email_hash_allowed_for(runtime: Option<&AuthSecretsRuntime>, now_secs: i64) -> bool {
    match runtime.and_then(|runtime| runtime.legacy_email_hash_deadline_ts) {
        Some(deadline) => now_secs <= deadline,
        None => true,
    }
}

fn legacy_email_hash_allowed() -> bool {
    legacy_email_hash_allowed_for(runtime(), chrono::Utc::now().timestamp())
}

fn candidates_with_ring(ring: Option<&KeyRing>, token: &str) -> Vec<String> {
    candidates_with_ring_policy(ring, token, legacy_email_hash_allowed())
}

fn candidates_with_ring_policy(ring: Option<&KeyRing>, token: &str, legacy_allowed: bool) -> Vec<String> {
    match ring {
        Some(ring) if !ring.keys.is_empty() => {
            let mut candidates: Vec<String> = ring
                .keys
                .iter()
                .map(|key| {
                    format!(
                        "{EMAIL_TOKEN_HASH_VERSION}:{}:{}",
                        encode_base64(key.kid.as_bytes()),
                        email_token_digest(&key.secret, token)
                    )
                })
                .collect();
            // 兼容配置启用前签发的短时邮件 token（无前缀 legacy 哈希）；
            // 超过迁移截止时间后不再生成/查询 legacy 形态。
            if legacy_allowed {
                candidates.push(hash_token(token));
            }
            candidates
        }
        _ => vec![hash_token(token)],
    }
}

fn decode_kid(kid_encoded: &str) -> Option<String> {
    let bytes = match URL_SAFE_NO_PAD.decode(kid_encoded) {
        Ok(bytes) => bytes,
        Err(_) => return None,
    };
    let Ok(kid) = String::from_utf8(bytes) else {
        return None;
    };
    Some(kid)
}

fn parse_email_token_hash(stored: &str) -> Option<(String, &str)> {
    let rest = stored.strip_prefix("v1:")?;
    let (kid_encoded, digest) = rest.split_once(':')?;
    if digest.is_empty() {
        return None;
    }
    let kid = decode_kid(kid_encoded)?;
    Some((kid, digest))
}

fn verify_with_ring(ring: Option<&KeyRing>, token: &str, stored: &str) -> bool {
    verify_with_ring_policy(ring, token, stored, legacy_email_hash_allowed())
}

fn verify_with_ring_policy(ring: Option<&KeyRing>, token: &str, stored: &str, legacy_allowed: bool) -> bool {
    if let Some((kid, digest)) = parse_email_token_hash(stored) {
        let Some(key) = ring.and_then(|ring| ring.key(&kid)) else {
            return false;
        };
        return secure_compare(&email_token_digest(&key.secret, token), digest);
    }
    // 无前缀哈希沿用既有 `hash_token` 语义（未配置或滚动切换期间）；
    // 已配置密钥环且超过迁移截止时间后拒绝 legacy 无前缀哈希。
    if ring.is_some() && !legacy_allowed {
        return false;
    }
    secure_compare(&hash_token(token), stored)
}

/// 计算邮箱验证 token 的落库哈希（配置 `email_token_hmac` 后按 `active_kid` 计算）。
pub fn email_token_hash(token: &str) -> String {
    digest_with_ring(email_token_ring(), token)
}

/// 返回可用于按 `token` 查询落库记录的全部候选哈希（含轮换中的旧 kid 与 legacy 形态）。
pub fn email_token_hash_candidates(token: &str) -> Vec<String> {
    candidates_with_ring(email_token_ring(), token)
}

/// 恒定时间校验提交的邮箱验证 token 与落库哈希是否匹配。
pub fn verify_email_token_hash(token: &str, stored_hash: &str) -> bool {
    verify_with_ring(email_token_ring(), token, stored_hash)
}

// ── 可选密码 pepper ─────────────────────────────────────────────────────

fn pepper_input_with_key(key: &[u8], password: &str) -> String {
    let mut input = Vec::with_capacity(PASSWORD_PEPPER_DOMAIN.len() + password.len());
    input.extend_from_slice(PASSWORD_PEPPER_DOMAIN);
    input.extend_from_slice(password.as_bytes());
    encode_base64(hmac_sha256(key, input))
}

fn prepare_hash_with_ring(ring: Option<&KeyRing>, password: &str) -> Result<(String, String), String> {
    match ring {
        Some(ring) => {
            let active =
                ring.active().ok_or_else(|| "auth_secrets.password_pepper active_kid is missing".to_string())?;
            let prefix = format!("{PASSWORD_PEPPER_HASH_PREFIX}{}$", encode_base64(active.kid.as_bytes()));
            Ok((pepper_input_with_key(&active.secret, password), prefix))
        }
        None => Ok((password.to_string(), String::new())),
    }
}

/// 为 Argon2 哈希准备输入密码与落库前缀；未启用 pepper 时前缀为空、输入原样返回。
pub(crate) fn prepare_password_for_hash(password: &str) -> Result<(String, String), String> {
    prepare_hash_with_ring(password_pepper_ring(), password)
}

fn split_pepper_hash_with_prefix(password_hash: &str) -> Option<(String, &str)> {
    let rest = password_hash.strip_prefix(PASSWORD_PEPPER_HASH_PREFIX)?;
    let (kid_encoded, inner) = rest.split_once('$')?;
    if !inner.starts_with("$argon2") {
        return None;
    }
    let kid = decode_kid(kid_encoded)?;
    Some((kid, inner))
}

/// 计算带可选 pepper 的 Argon2 密码哈希。
///
/// password-hash 0.6：盐不再由调用方传入（`SaltString` 已删除）。`hash_password`
/// 自己取 16 字节随机盐（`getrandom` feature，argon2 0.6 默认启用），生成的 PHC
/// 串格式与 0.5 一致 —— 这点由 KAT
/// `password_hash_produced_before_the_upgrade_still_verifies` 反向钉住。
pub(crate) fn hash_password_with_argon2(argon2: &Argon2<'_>, password: &str) -> Result<String, String> {
    let (prepared_password, pepper_prefix) = prepare_password_for_hash(password)?;
    let mut hash = argon2.hash_password(prepared_password.as_bytes()).map_err(|e| e.to_string())?.to_string();
    hash.insert_str(0, &pepper_prefix);
    Ok(hash)
}

/// 校验带可选 pepper 的 Argon2 密码哈希；未知 `kid` 或未配置 pepper 时返回 `Ok(false)`。
pub(crate) fn verify_password_with_argon2(password: &str, password_hash: &str) -> Result<bool, String> {
    let (prepared_password, inner_hash) = match split_pepper_hash_with_prefix(password_hash) {
        Some((kid, inner_hash)) => match pepper_input_for_kid(&kid, password) {
            Some(input) => (input, inner_hash),
            None => return Ok(false),
        },
        None => (password.to_string(), password_hash),
    };
    let parsed_hash = PasswordHash::new(inner_hash).map_err(|e| e.to_string())?;
    Ok(Argon2::default().verify_password(prepared_password.as_bytes(), &parsed_hash).is_ok())
}

/// 判断落库密码哈希是否带 pepper 前缀。
pub(crate) fn is_pepper_protected(password_hash: &str) -> bool {
    split_pepper_hash_with_prefix(password_hash).is_some()
}

fn pepper_input_for_kid_with_ring(ring: Option<&KeyRing>, kid: &str, password: &str) -> Option<String> {
    let key = ring?.key(kid)?;
    Some(pepper_input_with_key(&key.secret, password))
}

/// 使用哈希中记录的 `kid` 派生校验输入；密钥环未配置或 `kid` 未知时返回 `None`（fail-closed）。
pub(crate) fn pepper_input_for_kid(kid: &str, password: &str) -> Option<String> {
    pepper_input_for_kid_with_ring(password_pepper_ring(), kid, password)
}

fn is_argon2_password_hash_with_hash(password_hash: &str) -> bool {
    password_hash.starts_with("$argon2") || split_pepper_hash_with_prefix(password_hash).is_some()
}

/// 判断落库密码哈希是否为现代 Argon2 形态（含 pepper 前缀）。
pub fn is_argon2_password_hash(password_hash: &str) -> bool {
    is_argon2_password_hash_with_hash(password_hash)
}

fn needs_pepper_rehash_with_ring(ring: Option<&KeyRing>, password_hash: &str) -> bool {
    let Some(ring) = ring else {
        return false;
    };
    match split_pepper_hash_with_prefix(password_hash) {
        Some((kid, _)) => kid != ring.active_kid,
        None => password_hash.starts_with("$argon2"),
    }
}

/// 登录成功后是否需要按当前 pepper 配置重算密码哈希。
pub fn password_hash_needs_pepper_rehash(password_hash: &str) -> bool {
    needs_pepper_rehash_with_ring(password_pepper_ring(), password_hash)
}

// ── 非对称 token_signing 密钥环 ─────────────────────────────────────────

fn token_signing_ring() -> Option<&'static token_signing::TokenSigningRing> {
    runtime().and_then(|runtime| runtime.token_signing.as_ref())
}

/// `auth_secrets.token_signing` 是否已配置并加载到运行时密钥环。
pub fn token_signing_enabled() -> bool {
    token_signing_ring().is_some()
}

/// 当前签发新 JWT 使用的 `active_kid`；未配置 `token_signing` 时返回 `None`。
pub fn token_signing_active_kid() -> Option<String> {
    token_signing_ring().map(|ring| ring.active_kid().to_string())
}

fn legacy_hs256_allowed_for(runtime: Option<&AuthSecretsRuntime>) -> bool {
    match runtime {
        // 运行时尚未初始化（例如纯单元测试）时保持既有 HS256 行为。
        None => true,
        Some(runtime) => runtime.allow_legacy_hs256,
    }
}

/// 是否允许 legacy HS256 共享密钥签发/校验。
///
/// 配置 `token_signing` 后默认返回 `false`，仅当显式 `allow_legacy_hs256: true`
/// 时为滚动迁移窗口返回 `true`。
pub fn legacy_hs256_allowed() -> bool {
    legacy_hs256_allowed_for(runtime())
}

/// 当前密钥环中所有已配置 `kid`，用于区分正常轮换与应急轮换。
pub fn token_signing_configured_kids() -> Vec<String> {
    match token_signing_ring() {
        Some(ring) => ring.configured_kids(),
        None => Vec::new(),
    }
}

/// 使用当前 `active_kid` 私钥签发 access token JWT；未配置时返回 `Ok(None)`，
/// 由调用方沿用既有 HS256 路径。
pub fn encode_token_signing_jwt(claims: &crate::claims::Claims) -> Result<Option<String>, String> {
    match token_signing_ring() {
        Some(ring) => ring.encode_jwt(claims).map(Some),
        None => Ok(None),
    }
}

/// 校验并解码 `token_signing` 签发的 JWT。
///
/// 返回 `Ok(None)` 表示非 ES256/EdDSA 形态（例如未启用前签发的 HS256 token），
/// 调用方应继续走既有 HS256 校验；`Err` 表示 token_signing 形态但校验失败。
pub fn decode_token_signing_jwt(
    token: &str,
    server_name: &str,
) -> Result<Option<crate::claims::Claims>, TokenSigningJwtError> {
    let Some(ring) = token_signing_ring() else {
        return Ok(None);
    };
    ring.decode_jwt(token, server_name)
}

#[cfg(test)]
mod tests;
