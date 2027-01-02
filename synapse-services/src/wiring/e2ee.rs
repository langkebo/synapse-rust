//! E2EE assembly — device keys, cross-signing, megolm, backup, to-device.
//!
//! ARCH-07/08 (2026-08-10): The `to_device_storage` field is "backing
//! storage" — it is constructed here, injected into `to_device_service` and
//! `SyncService`/`SlidingSyncService`, and also stored on the struct. The
//! stored copy is not accessed via the container after construction.

use std::sync::Arc;

use synapse_cache::CacheManager;
use synapse_e2ee::backup::KeyBackupService;
use synapse_e2ee::cross_signing::CrossSigningService;
use synapse_e2ee::crypto::key_at_rest::KeyAtRest;
use synapse_e2ee::device_keys::DeviceKeyService;
use synapse_e2ee::device_keys::DeviceKeyStoreApi;
use synapse_e2ee::key_request::KeyRequestService;
use synapse_e2ee::megolm::MegolmProvider;
use synapse_e2ee::ssss::SecretStorageService;
use synapse_e2ee::to_device::ToDeviceService;
use synapse_storage::UserStore;

/// The `E2eeServices` struct.
#[derive(Clone)]
pub struct E2eeServices {
    /// The `device_keys_service` field.
    pub device_keys_service: DeviceKeyService,
    /// The `key_request_service` field.
    pub key_request_service: KeyRequestService,
    /// The `megolm_service` field.
    pub megolm_service: MegolmProvider,
    /// The `cross_signing_service` field.
    pub cross_signing_service: CrossSigningService,
    /// The `ssss_service` field.
    pub ssss_service: SecretStorageService,
    /// The `backup_service` field.
    pub backup_service: KeyBackupService,
    /// The `dehydrated_device_service` field.
    pub dehydrated_device_service: crate::dehydrated_device_service::DehydratedDeviceService,
    /// The `to_device_service` field.
    pub to_device_service: ToDeviceService,
    /// The `to_device_storage` field.
    pub to_device_storage: synapse_e2ee::to_device::ToDeviceStorage,
    /// Key Transparency service (Top 10 #5); `None` when disabled in config.
    pub key_transparency_service: Option<synapse_e2ee::key_transparency_service::KeyTransparencyService>,
    /// Sealed sender delivery state (Top 10 #8); `None` when disabled in config.
    pub sealed_sender_service: Option<Arc<synapse_e2ee::sealed_sender_service::SealedSenderService>>,
    /// PQ hybrid device key state (Top 10 #6); `None` when disabled in config.
    pub pq_hybrid_service: Option<Arc<synapse_e2ee::pq_hybrid_service::PqHybridService>>,
    /// AI agent capability/provenance state (Top 10 #10); `None` when disabled in config.
    pub agent_service: Option<Arc<synapse_e2ee::agent_service::AgentService>>,
}

impl E2eeServices {
    /// Build the E2EE wiring.
    ///
    /// Fallible because of the server-side megolm at-rest key: with neither
    /// `server.megolm_encryption_key_path` nor `server.macaroon_secret_key`
    /// configured there is nothing to protect stored sessions with, and that must
    /// stop startup with the operator-facing message from [`resolve_at_rest_key`].
    /// It used to be `-> Self` with a scoped `#[allow(clippy::panic)]` pending
    /// exactly this change (gate-integrity sweep, §1.6 of the follow-up doc).
    #[allow(clippy::too_many_arguments)] // 每个 E2EE 可选面独立传引用，避免为加一个配置段重组全部调用点
    pub fn new(
        pool: &Arc<sqlx::PgPool>,
        cache: &Arc<CacheManager>,
        user_storage: &Arc<dyn UserStore>,
        server: &synapse_common::config::ServerConfig,
        key_transparency: &synapse_common::config::KeyTransparencyConfig,
        sealed_sender: &synapse_common::config::SealedSenderConfig,
        pq_hybrid: &synapse_common::config::PqHybridConfig,
        agent: &synapse_common::config::AgentConfig,
    ) -> Result<Self, String> {
        let key_transparency_service = key_transparency.signing_key_bytes()?.map(|seed| {
            synapse_e2ee::key_transparency_service::KeyTransparencyService::new(
                pool,
                key_transparency.log_id.clone(),
                seed,
            )
        });
        sealed_sender.validate()?;
        let sealed_sender_service = if sealed_sender.enabled {
            let token_ttl_ms = match i64::try_from(sealed_sender.token_ttl_secs) {
                Ok(secs) => secs
                    .checked_mul(1_000)
                    .ok_or_else(|| "sealed_sender.token_ttl_secs overflows milliseconds".to_string())?,
                Err(_) => return Err("sealed_sender.token_ttl_secs overflows milliseconds".to_string()),
            };
            let token_window_ms = match i64::try_from(sealed_sender.token_window_secs) {
                Ok(secs) => secs
                    .checked_mul(1_000)
                    .ok_or_else(|| "sealed_sender.token_window_secs overflows milliseconds".to_string())?,
                Err(_) => return Err("sealed_sender.token_window_secs overflows milliseconds".to_string()),
            };
            let limits = synapse_e2ee::sealed_sender_service::SealedSenderLimits {
                token_ttl_ms,
                token_max_uses: sealed_sender.token_max_uses,
                tokens_per_window: sealed_sender.tokens_per_window,
                token_window_ms,
                max_pending_per_recipient: sealed_sender.max_pending_per_recipient,
                max_delivery_logs: sealed_sender.max_delivery_logs,
                max_abuse_reports: sealed_sender.max_abuse_reports,
            };
            let service = synapse_e2ee::sealed_sender_service::SealedSenderService::new(limits)
                .map_err(|error| format!("sealed_sender configuration rejected: {error}"))?;
            Some(Arc::new(service))
        } else {
            None
        };
        let pq_hybrid_service =
            pq_hybrid.enabled.then(|| Arc::new(synapse_e2ee::pq_hybrid_service::PqHybridService::new()));
        let agent_service = agent.enabled.then(|| Arc::new(synapse_e2ee::agent_service::AgentService::new()));
        let device_key_storage = synapse_e2ee::device_keys::DeviceKeyStorage::new(pool);
        let device_key_storage_arc: Arc<dyn DeviceKeyStoreApi> = match &key_transparency_service {
            Some(service) => Arc::new(synapse_e2ee::key_transparency_device_store::KeyTransparencyDeviceStore::new(
                Arc::new(device_key_storage),
                service.clone(),
            )),
            None => Arc::new(device_key_storage),
        };
        let cross_signing_storage = synapse_e2ee::cross_signing::CrossSigningStorage::new(pool);
        let cross_signing_storage_arc = Arc::new(cross_signing_storage.clone());
        let dehydrated_device_storage = synapse_storage::DehydratedDeviceStorage::new(pool);
        let dehydrated_device_storage_arc: Arc<dyn synapse_storage::dehydrated_device::DehydratedDeviceStoreApi> =
            Arc::new(dehydrated_device_storage.clone());

        let device_keys_service = DeviceKeyService::new(device_key_storage_arc.clone(), cache.clone())
            .with_cross_signing_storage(cross_signing_storage_arc)
            .with_dehydrated_device_storage(dehydrated_device_storage);

        // Propagated, not panicked: the message names the two config keys and is
        // surfaced by the composition root as a startup error.
        let at_rest_key =
            resolve_at_rest_key(server.megolm_encryption_key_path.as_deref(), server.macaroon_secret_key.as_deref())?;
        let at_rest = KeyAtRest::new(at_rest_key);
        // The same key protects both the server-side session store (`session_key`,
        // S-10) and the shared-key archive (`megolm_session_keys`, S-9).
        let megolm_storage = synapse_e2ee::megolm::MegolmSessionStorage::new(pool, at_rest.clone());
        let megolm_service = MegolmProvider::from_env(megolm_storage, cache.clone(), at_rest);

        let key_request_storage = synapse_e2ee::key_request::KeyRequestStorage::new(pool.as_ref());
        let key_request_service = KeyRequestService::new(key_request_storage);

        let dehydrated_device_service =
            crate::dehydrated_device_service::DehydratedDeviceService::new(dehydrated_device_storage_arc);

        let dehydrated_device_provider: Arc<dyn synapse_common::traits::DehydratedDeviceProvider> =
            Arc::new(dehydrated_device_service.clone());

        let cross_signing_service = CrossSigningService::new(cross_signing_storage)
            .with_device_keys_storage(device_key_storage_arc.clone())
            .with_dehydrated_device_service(dehydrated_device_provider.clone());

        let ssss_storage = synapse_e2ee::ssss::SecretStorage::new(pool);
        let ssss_service = synapse_e2ee::ssss::SecretStorageService::new(ssss_storage)
            .with_dehydrated_device_service(dehydrated_device_provider);

        let key_backup_storage = synapse_e2ee::backup::KeyBackupStorage::new(pool);
        let backup_service = KeyBackupService::new(&key_backup_storage).with_device_key_storage(device_key_storage_arc);

        let to_device_storage = synapse_e2ee::to_device::ToDeviceStorage::new(pool);
        let to_device_service = ToDeviceService::new(std::sync::Arc::new(to_device_storage.clone())
            as std::sync::Arc<dyn synapse_e2ee::to_device::ToDeviceStorageApi>)
        .with_user_storage(user_storage.clone());

        Ok(Self {
            device_keys_service,
            key_request_service,
            megolm_service,
            cross_signing_service,
            ssss_service,
            backup_service,
            dehydrated_device_service,
            to_device_service,
            to_device_storage,
            key_transparency_service,
            sealed_sender_service,
            pq_hybrid_service,
            agent_service,
        })
    }
}

/// Decide which server-side megolm at-rest key to use.
///
/// Matrix does **not** require a homeserver to hold megolm keys: Megolm is a
/// client-side ratchet, the server stores `m.room.encrypted` as opaque
/// ciphertext, and key-backup blobs are encrypted client-side. Upstream Synapse
/// likewise starts with no megolm key configured. So an **unset** path must not be
/// fatal — only a path the operator *did* configure and that is unusable is a real
/// misconfiguration (and stays fail-closed).
///
/// - `Some(non-empty)` -> load it; any read/decode/length problem is an error.
/// - `None` / empty / whitespace -> derive a stable key from
///   `server.macaroon_secret_key` (domain-separated SHA-256) and warn. Rotating
///   that secret therefore makes already-stored server-side megolm rows
///   undecryptable, which is why an explicit key is the documented way to
///   decouple the two.
/// - `None` and no macaroon secret -> error: *something* must protect the store.
fn resolve_at_rest_key(
    megolm_encryption_key_path: Option<&str>,
    macaroon_secret_key: Option<&str>,
) -> Result<[u8; 32], String> {
    match megolm_encryption_key_path.map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => {
            let loaded = if path.starts_with("env:")
                || path.starts_with("file:")
                || path.starts_with("kms:")
                || path.starts_with("hsm:")
            {
                // 支持从 KMS/HSM/env/file 引用解析 32 字节密钥（base64 明文），
                // 让密钥托管与部署文件解耦；解析失败保持 fail-closed。
                synapse_common::config::auth_secrets::SecretRef::from(path)
                    .resolve()
                    .and_then(|secret| KeyAtRest::decode_plaintext_base64(&secret).map_err(|error| error.message))
            } else {
                KeyAtRest::load_plaintext(path).map_err(|error| error.message)
            };
            loaded.map_err(|error| {
                format!(
                    "server.megolm_encryption_key_path is configured ({path}) but unusable: {error}. \
                     Refusing to start rather than protecting server-side megolm sessions with a key \
                     the operator did not intend."
                )
            })
        }
        None => {
            let secret = macaroon_secret_key.map(str::trim).filter(|secret| !secret.is_empty()).ok_or_else(|| {
                "neither server.megolm_encryption_key_path nor server.macaroon_secret_key is \
                     configured; one of them is required to protect server-side megolm sessions at rest"
                    .to_string()
            })?;
            tracing::warn!(
                "server.megolm_encryption_key_path is not configured: deriving the server-side megolm \
                 at-rest key from server.macaroon_secret_key. Server-side megolm storage is optional \
                 (Matrix keeps Megolm on the client); set an explicit path to decouple it from \
                 macaroon-secret rotation."
            );
            Ok(derive_at_rest_key(secret))
        }
    }
}

/// Derive a stable at-rest key from an existing server secret.
///
/// Domain-separated SHA-256 is deliberately enough: the input is already a
/// high-entropy server secret, and the output protects only the optional
/// server-side megolm store (never user-facing cryptography).
fn derive_at_rest_key(secret: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"synapse-rust/megolm-at-rest/v1\0");
    hasher.update(secret.as_bytes());
    hasher.finalize().into()
}

#[cfg(test)]
mod at_rest_key_tests {
    use super::*;

    #[test]
    fn unset_path_derives_from_the_macaroon_secret() {
        let derived = resolve_at_rest_key(None, Some("macaroon-secret")).expect("should derive");
        assert_eq!(derived, derive_at_rest_key("macaroon-secret"));
        assert_ne!(derived, [0u8; 32]);
    }

    #[test]
    fn empty_or_blank_path_counts_as_unset() {
        for path in ["", "   "] {
            let derived = resolve_at_rest_key(Some(path), Some("macaroon-secret")).expect("should derive");
            assert_eq!(derived, derive_at_rest_key("macaroon-secret"), "path {path:?} must count as unset");
        }
    }

    #[test]
    fn explicitly_configured_but_unreadable_path_is_an_error() {
        let error = resolve_at_rest_key(Some("/nonexistent/megolm.key"), Some("macaroon-secret"))
            .expect_err("an explicitly configured, unreadable path must stay fail-closed");
        assert!(error.contains("megolm_encryption_key_path is configured"), "{error}");
    }

    #[test]
    fn no_path_and_no_macaroon_secret_is_an_error() {
        let error = resolve_at_rest_key(None, None).expect_err("something must protect the store");
        assert!(error.contains("neither"), "{error}");
    }

    #[test]
    fn derivation_is_domain_separated() {
        assert_ne!(derive_at_rest_key("a"), derive_at_rest_key("b"));
    }

    #[test]
    fn env_reference_resolves_base64_key() {
        use base64::Engine as _;
        let key = [0x2a_u8; 32];
        let encoded = base64::engine::general_purpose::STANDARD.encode(key);
        let var = "SYNAPSE_TEST_MEGOLM_AT_REST_ENV_REF";
        std::env::set_var(var, encoded);
        let loaded = resolve_at_rest_key(Some(&format!("env:{var}")), None).expect("env ref should resolve");
        std::env::remove_var(var);
        assert_eq!(loaded, key);
    }

    #[test]
    fn invalid_reference_stays_fail_closed() {
        let error = resolve_at_rest_key(Some("env:SYNAPSE_TEST_MEGOLM_AT_REST_MISSING"), None)
            .expect_err("missing env ref must fail closed");
        assert!(error.contains("megolm_encryption_key_path is configured"), "{error}");
    }
}
