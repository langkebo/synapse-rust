//! `federation.signing_key` 的接线与一致性校验。
//!
//! 该配置过去只在 `/_matrix/key/v2/server` 的响应构造里被读取，PDU 签名走的是
//! 密钥管理器（密钥来自 `federation_signing_keys` 表或 `server.signing_key_path`），
//! 于是"配了签名密钥"看起来生效、实际出站 PDU 仍用另一把密钥，对端拿公开的
//! verify key 验不过，事件被静默丢弃。现在静态种子交给密钥管理器，两条路径
//! 共用同一把密钥。

use super::KeyRotationManager;
use base64::Engine;
use synapse_common::ApiError;

/// `federation.signing_key` 配置的静态签名种子。
#[derive(Debug, Clone)]
pub(in crate::key_rotation) struct StaticSigningKey {
    pub(in crate::key_rotation) key_id: String,
    pub(in crate::key_rotation) secret_key: String,
}

impl KeyRotationManager {
    /// 把 `federation.signing_key` 作为当前签名密钥的种子。
    ///
    /// `key_id` 缺省时用 `ed25519:1`，与配置默认值保持一致。种子统一规范成无
    /// padding 的 base64 —— `sign_json` 用 `STANDARD_NO_PAD` 解码，Synapse 风格的
    /// `…=` 种子会在这里静默失败（签名报 `Invalid padding`）。
    pub fn with_static_signing_key(mut self, key_id: Option<String>, secret_key: String) -> Self {
        let key_id = key_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| "ed25519:1".to_string());
        // 非法种子原样保留，由 `validate_static_signing_key` 给出可读的错误。
        let secret_key = normalize_seed(&secret_key).unwrap_or(secret_key);
        self.static_signing_key = Some(StaticSigningKey { key_id, secret_key });
        self
    }

    /// 校验配置的静态种子可用，且与 `server.signing_key_path` 指向的密钥文件一致。
    ///
    /// 返回 `Err` 表示配置自相矛盾（两把不同的密钥），调用方应让启动失败：
    /// 否则对外公开的 verify key 与签名用的密钥会不一致，联邦事件会被对端丢弃。
    pub fn validate_static_signing_key(&self) -> Result<(), String> {
        let Some(static_key) = &self.static_signing_key else {
            return Ok(());
        };
        public_key_from_seed(&static_key.secret_key)
            .map_err(|e| format!("federation.signing_key is not a valid ed25519 seed: {e}"))?;

        let Some(path) = &self.signing_key_path else {
            return Ok(());
        };
        validate_signing_key_file(path, &static_key.secret_key)
    }

    /// 用配置的静态种子初始化当前密钥。
    ///
    /// 种子即当前密钥：先放进内存，保证 PDU 签名与 `/_matrix/key/v2/server` 用的是
    /// 同一把密钥。落库是尽力而为 —— 没有主密钥且未显式允许明文时按安全策略拒绝
    /// 持久化，此时密钥只存在于内存中（与配置来源的生命周期一致）。
    pub(super) async fn load_static_signing_key(&self, static_key: &StaticSigningKey) -> Result<(), ApiError> {
        let signing_key = self.build_signing_key(&static_key.secret_key, &static_key.key_id).await?;
        *self.current_key.write().await = Some(signing_key.clone());

        match Self::resolve_stored_secret_key(
            &self.master_key,
            self.allow_plaintext_signing_keys,
            &static_key.secret_key,
        ) {
            Ok(stored_secret_key) => {
                if let Err(e) = self.persist_signing_key(&signing_key, &stored_secret_key).await {
                    tracing::warn!("Failed to persist configured federation signing key: {}", e);
                }
            }
            Err(e) => tracing::warn!("Configured federation signing key is kept in memory only: {}", e),
        }

        if let Err(e) = self.export_signing_key_to_file(&signing_key).await {
            tracing::warn!("Failed to export signing key to file: {}", e);
        }

        Ok(())
    }
}

/// 比较 `server.signing_key_path` 里的密钥与配置的静态种子。
///
/// 文件按 Synapse 惯例是 `ed25519 <key_id> <seed>` 一行；文件不存在视为首次启动
/// （由 `load_or_create_key` 写入），不算错误。
pub(super) fn validate_signing_key_file(path: &str, config_seed: &str) -> Result<(), String> {
    let config_public = public_key_from_seed(config_seed)
        .map_err(|e| format!("federation.signing_key is not a valid ed25519 seed: {e}"))?;

    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("cannot read server.signing_key_path {path}: {e}")),
    };

    let file_seed = parse_signing_key_file(&content)
        .ok_or_else(|| format!("server.signing_key_path {path} does not hold an `ed25519 <key_id> <seed>` line"))?;
    let file_public = public_key_from_seed(&file_seed)
        .map_err(|e| format!("server.signing_key_path {path} holds an invalid ed25519 seed: {e}"))?;

    if file_public != config_public {
        return Err(format!(
            "federation.signing_key and server.signing_key_path ({path}) hold different keys; \
             the key published at /_matrix/key/v2/server would not match outbound PDU signatures. \
             Remove one of the two settings or make them point at the same key."
        ));
    }

    Ok(())
}

fn parse_signing_key_file(content: &str) -> Option<String> {
    let mut parts = content.split_whitespace();
    if parts.next()? != "ed25519" {
        return None;
    }
    parts.next()?;
    parts.next().map(str::to_string)
}

/// 由 ed25519 种子（base64，带或不带 padding）派生 base64 公钥。
pub(in crate::key_rotation) fn public_key_from_seed(seed: &str) -> Result<String, String> {
    let bytes = decode_seed(seed)?;
    let verifying_key = ed25519_dalek::SigningKey::from_bytes(&bytes).verifying_key();
    Ok(base64::engine::general_purpose::STANDARD_NO_PAD.encode(verifying_key.as_bytes()))
}

fn normalize_seed(seed: &str) -> Result<String, String> {
    Ok(base64::engine::general_purpose::STANDARD_NO_PAD.encode(decode_seed(seed)?))
}

fn decode_seed(seed: &str) -> Result<[u8; 32], String> {
    base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(seed.trim().trim_end_matches('='))
        .map_err(|e| format!("base64 decode failed: {e}"))?
        .try_into()
        .map_err(|bytes: Vec<u8>| format!("expected a 32-byte seed, got {} bytes", bytes.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: &str = "vaHKerAFvTHAL9lAGI81AoxPGihV/Xj27u6hvUp63as=";

    fn key_file(tag: &str, content: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "synapse-signing-key-{tag}-{}-{}.key",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::write(&path, content).expect("write temp signing key");
        path
    }

    #[test]
    fn matching_key_file_is_accepted() {
        let path = key_file("match", &format!("ed25519 1 {SEED}\n"));
        let result = validate_signing_key_file(path.to_str().expect("utf8 path"), SEED);
        let _ = std::fs::remove_file(&path);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn different_key_file_is_rejected() {
        let other = base64::engine::general_purpose::STANDARD_NO_PAD.encode([7u8; 32]);
        let path = key_file("mismatch", &format!("ed25519 1 {other}\n"));
        let result = validate_signing_key_file(path.to_str().expect("utf8 path"), SEED);
        let _ = std::fs::remove_file(&path);
        let err = result.expect_err("two different signing keys must fail startup");
        assert!(err.contains("different keys"), "{err}");
    }

    #[test]
    fn missing_key_file_is_not_an_error() {
        let path = std::env::temp_dir().join("synapse-signing-key-does-not-exist.key");
        let _ = std::fs::remove_file(&path);
        assert!(validate_signing_key_file(path.to_str().expect("utf8 path"), SEED).is_ok());
    }

    #[test]
    fn padded_and_unpadded_seeds_derive_the_same_public_key() {
        let unpadded = SEED.trim_end_matches('=');
        assert_eq!(
            public_key_from_seed(SEED).expect("padded seed"),
            public_key_from_seed(unpadded).expect("unpadded seed")
        );
    }

    #[test]
    fn seeds_are_normalized_to_unpadded_base64() {
        // `sign_json` 只接受无 padding 的 base64，带 `=` 的种子会让签名静默失败。
        assert_eq!(normalize_seed(SEED).expect("padded seed"), SEED.trim_end_matches('='));
    }

    #[test]
    fn invalid_seed_is_rejected() {
        assert!(public_key_from_seed("not-a-base64-seed!").is_err());
        assert!(public_key_from_seed("c2hvcnQ").is_err());
    }
}
