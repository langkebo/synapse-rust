use super::models::*;
use super::storage::DeviceKeyStoreApi;
use crate::cross_signing::storage::CrossSigningStorage;
use crate::crypto::CryptoError;
use crate::signed_json::validate_ed25519_signature;
use crate::signed_json::verify_device_keys_signature;
use crate::signed_json::verify_one_time_key_signature;
use crate::signed_json::verify_signed_json;
use chrono::Utc;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use synapse_cache::CacheManager;
use synapse_common::current_timestamp_millis;
use synapse_common::map_database;
use synapse_common::ApiError;
use synapse_common::MatrixErrorCode;
use synapse_storage::DehydratedDeviceStorage;

mod helpers;

use helpers::{is_local_user_id, one_time_key_algorithm};

/// Maximum number of one-time keys a single device may hold per algorithm.
///
/// Mirrors Synapse's `MAX_ONE_TIME_KEYS_PER_ALGORITHM_PER_DEVICE` (PR #20162).
const MAX_ONE_TIME_KEYS_PER_ALGORITHM_PER_DEVICE: i64 = 500;

#[derive(Clone)]
/// The `DeviceKeyService` type.
pub struct DeviceKeyService {
    storage: Arc<dyn DeviceKeyStoreApi>,
    cross_signing_storage: Option<Arc<CrossSigningStorage>>,
    dehydrated_device_storage: Option<DehydratedDeviceStorage>,
    cache: Arc<CacheManager>,
}

/// Narrow capability used by the auth layer when a device row is deleted.
///
/// Defined here rather than in `synapse-services` so `DeviceKeyService` can
/// implement it without the e2ee crate depending on the service layer. The auth
/// service holds it as an optional late-bound dependency; tests and
/// pre-wiring builds leave it unset, so deletion keeps working unchanged.
#[async_trait::async_trait]
pub trait DeviceKeyPurger: Send + Sync {
    /// Remove every key stored for a deleted device.
    async fn purge_device_keys(&self, user_id: &str, device_id: &str) -> Result<(), ApiError>;
    /// Remove every key stored for all devices of a deleted/deactivated user.
    async fn purge_all_device_keys(&self, user_id: &str) -> Result<(), ApiError>;
}

#[async_trait::async_trait]
impl DeviceKeyPurger for DeviceKeyService {
    async fn purge_device_keys(&self, user_id: &str, device_id: &str) -> Result<(), ApiError> {
        DeviceKeyService::purge_device_keys(self, user_id, device_id).await
    }

    async fn purge_all_device_keys(&self, user_id: &str) -> Result<(), ApiError> {
        DeviceKeyService::purge_all_device_keys(self, user_id).await
    }
}

/// Implementation of [`DeviceKeyService`] methods.
impl DeviceKeyService {
    /// See [`new`].
    pub fn new(storage: Arc<dyn DeviceKeyStoreApi>, cache: Arc<CacheManager>) -> Self {
        Self { storage, cross_signing_storage: None, dehydrated_device_storage: None, cache }
    }

    /// See [`with_cross_signing_storage`].
    pub fn with_cross_signing_storage(mut self, storage: Arc<CrossSigningStorage>) -> Self {
        self.cross_signing_storage = Some(storage);
        self
    }

    /// See [`with_dehydrated_device_storage`].
    pub fn with_dehydrated_device_storage(mut self, storage: DehydratedDeviceStorage) -> Self {
        self.dehydrated_device_storage = Some(storage);
        self
    }

    /// See [`query_keys`].
    pub async fn query_keys(&self, request: KeyQueryRequest) -> Result<KeyQueryResponse, ApiError> {
        self.query_keys_internal(request, None).await
    }

    /// See [`query_keys_for_federation`].
    pub async fn query_keys_for_federation(
        &self,
        request: KeyQueryRequest,
        local_server_name: &str,
    ) -> Result<KeyQueryResponse, ApiError> {
        self.query_keys_internal(request, Some(local_server_name)).await
    }

    async fn query_keys_internal(
        &self,
        request: KeyQueryRequest,
        local_server_name: Option<&str>,
    ) -> Result<KeyQueryResponse, ApiError> {
        let mut device_keys = serde_json::Map::new();
        let failures = serde_json::Map::new();

        if let Some(query_map) = request.device_keys.as_object() {
            for (user_id, device_ids) in query_map {
                if let Some(server_name) = local_server_name {
                    if !is_local_user_id(user_id, server_name) {
                        continue;
                    }
                }

                let device_ids: Vec<String> = if let Some(arr) = device_ids.as_array() {
                    let ids: Vec<String> = arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect();
                    if ids.is_empty() {
                        vec!["*".to_string()]
                    } else {
                        ids
                    }
                } else {
                    vec!["*".to_string()]
                };

                let cache_key = format!("device_keys_bulk:{user_id}");
                let cached_user_keys: Option<serde_json::Map<String, Value>> =
                    match self.cache.get::<serde_json::Map<String, Value>>(&cache_key).await {
                        Ok(Some(cached)) => {
                            let filtered: serde_json::Map<String, Value> = if device_ids.contains(&"*".to_string()) {
                                cached
                            } else {
                                cached.into_iter().filter(|(k, _)| device_ids.contains(k)).collect()
                            };
                            if filtered.is_empty() {
                                None
                            } else {
                                Some(filtered)
                            }
                        }
                        _ => None,
                    };

                let mut user_keys = if let Some(cached) = cached_user_keys {
                    cached
                } else {
                    let keys = if device_ids.contains(&"*".to_string()) {
                        self.storage.get_all_device_keys(user_id).await?
                    } else {
                        self.storage.get_device_keys(user_id, device_ids.as_slice()).await?
                    };

                    let mut fetched = serde_json::Map::new();
                    Self::populate_user_keys(&mut fetched, keys);

                    if !fetched.is_empty() {
                        if let Err(e) = self.cache.set(&cache_key, &fetched, 300).await {
                            ::tracing::warn!(
                                user_id = %user_id,
                                cache_key = %cache_key,
                                error = %e,
                                "Failed to cache device key query result"
                            );
                        }
                    }
                    fetched
                };

                // MSC3814 — merge the user's dehydrated device into the keys
                // response so that senders can discover it and address
                // to-device messages to it. We never cache this branch since
                // the dehydrated device can be rotated independently of the
                // regular device key set.
                if let Some(dh_storage) = &self.dehydrated_device_storage {
                    if let Ok(Some(record)) = dh_storage.get_by_user(user_id).await {
                        let include = device_ids.is_empty()
                            || device_ids.contains(&"*".to_string())
                            || device_ids.iter().any(|d| d == &record.device_id);
                        if include {
                            if let Some(device_keys) = record
                                .device_data
                                .as_object()
                                .and_then(|obj| obj.get("device_keys"))
                                .filter(|v| v.is_object())
                            {
                                user_keys.insert(record.device_id.clone(), device_keys.clone());
                            }
                        }
                    }
                }

                device_keys.insert(user_id.clone(), serde_json::Value::Object(user_keys));
            }
        }

        let mut master_keys = serde_json::Map::new();
        let mut self_signing_keys = serde_json::Map::new();
        let mut user_signing_keys = serde_json::Map::new();

        if let Some(cs_storage) = &self.cross_signing_storage {
            let user_ids: Vec<String> = device_keys.keys().cloned().collect();
            if !user_ids.is_empty() {
                // A storage failure must not degrade into an empty cross-signing
                // section: clients treat "no CS keys returned" as "peer never
                // uploaded any" and stop trusting a verified identity (CODE-10).
                let cs_keys_by_user = cs_storage.get_cross_signing_keys_batch(&user_ids).await?;
                for (user_id, keys) in cs_keys_by_user {
                    for key in keys {
                        let key_value = key.key_json.clone().unwrap_or_else(|| {
                            serde_json::json!({
                                "user_id": key.user_id,
                                "usage": key.usage,
                                "keys": { format!("ed25519:{}", key.public_key): key.public_key },
                                "signatures": key.signatures,
                            })
                        });

                        match key.key_type.as_str() {
                            "master" => {
                                master_keys.insert(user_id.clone(), key_value);
                            }
                            "self_signing" => {
                                self_signing_keys.insert(user_id.clone(), key_value);
                            }
                            "user_signing" => {
                                user_signing_keys.insert(user_id.clone(), key_value);
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        Ok(KeyQueryResponse {
            device_keys: serde_json::Value::Object(device_keys),
            master_keys: serde_json::Value::Object(master_keys),
            self_signing_keys: serde_json::Value::Object(self_signing_keys),
            user_signing_keys: serde_json::Value::Object(user_signing_keys),
            failures: serde_json::Value::Object(failures),
        })
    }

    /// See [`upload_keys`].
    pub async fn upload_keys(
        &self,
        request: KeyUploadRequest,
        auth_user_id: &str,
        auth_device_id: &str,
    ) -> Result<KeyUploadResponse, ApiError> {
        let mut one_time_key_counts = serde_json::Map::new();
        let mut record_target: Option<(String, String)> = None;

        if let Some(ref device_keys) = request.device_keys {
            let user_id = device_keys.user_id.clone();
            let device_id = device_keys.device_id.clone();
            record_target = Some((user_id.clone(), device_id.clone()));

            let device_keys_value =
                serde_json::to_value(device_keys).map_err(map_database!("Failed to serialize device keys"))?;

            let has_keys = device_keys.keys.as_object().is_some_and(|k| !k.is_empty());

            // D4：只要有设备密钥就必须验签，缺 `signatures` 一律拒绝。
            // `verify_device_keys_signature` 在 signatures 缺失或为空时返回 Ok(false)，
            // 但旧代码用 `has_signatures` 做了前置条件，导致「不带签名」的 device_keys
            // 完全跳过验签并落库分发（fail-open，MITM 可冒充任意设备）。
            // 空 `device_keys:{}`（仅上传 OTK 的常见形态）不算 has_keys，仍然放行。
            if has_keys {
                match verify_device_keys_signature(&device_keys_value) {
                    Ok(true) => {}
                    Ok(false) | Err(_) => {
                        // E2EE-05: 验签失败的设备密钥不得存储分发（MITM 风险）
                        ::tracing::warn!(
                            target: "e2ee",
                            user_id = %user_id,
                            device_id = %device_id,
                            "Device key signature verification failed; rejecting upload"
                        );
                        return Err(ApiError::bad_request("Invalid device key signature".to_string()));
                    }
                }
            }

            if let Some(keys) = device_keys.keys.as_object() {
                for (key_id, public_key) in keys {
                    let key = DeviceKey {
                        user_id: user_id.clone(),
                        device_id: device_id.clone(),
                        display_name: None,
                        algorithm: if key_id.contains("curve25519") {
                            "curve25519".to_string()
                        } else {
                            "ed25519".to_string()
                        },
                        key_id: key_id.clone(),
                        public_key: public_key.as_str().unwrap_or_default().to_string(),
                        signatures: serde_json::to_value(&device_keys.signatures).unwrap_or(serde_json::json!({})),
                        created_ts: Utc::now(),
                        updated_ts: Utc::now(),
                    };

                    self.storage.create_device_key(&key).await?;

                    let cache_key = format!("device_keys:{user_id}:{device_id}");
                    if let Err(e) = self.cache.set(&cache_key, &key, 300).await {
                        ::tracing::warn!(
                            user_id = %user_id,
                            device_id = %device_id,
                            cache_key = %cache_key,
                            error = %e,
                            "Failed to cache uploaded device key"
                        );
                    }
                }
            }
        }

        if let Some(ref one_time_keys) = request.one_time_keys {
            let (user_id, device_id) = if let Some(ref dk) = request.device_keys {
                (dk.user_id.clone(), dk.device_id.clone())
            } else {
                (auth_user_id.to_string(), auth_device_id.to_string())
            };

            if record_target.is_none() && !user_id.is_empty() && !device_id.is_empty() {
                record_target = Some((user_id.clone(), device_id.clone()));
            }

            let device_ed25519_key =
                self.storage.get_device_key(&user_id, &device_id, "ed25519").await?.map(|k| k.public_key);

            if let Some(keys) = one_time_keys.as_object() {
                // Enforce a per-device, per-algorithm cap of 500 one-time keys
                // (upstream parity with Synapse PR #20162). Count the incoming
                // keys by algorithm, add what the device already holds, and
                // reject the whole upload — without persisting anything — if any
                // algorithm would exceed the limit.
                let mut new_counts: HashMap<&str, i64> = HashMap::new();
                for (key_id, key_data) in keys {
                    *new_counts.entry(one_time_key_algorithm(key_id, key_data)).or_insert(0) += 1;
                }
                if !user_id.is_empty() && !device_id.is_empty() {
                    let existing = self.storage.get_one_time_keys_count_by_algorithm(&user_id, &device_id).await?;
                    for (algorithm, new_count) in new_counts {
                        let total = existing.get(algorithm).copied().unwrap_or(0) + new_count;
                        if total > MAX_ONE_TIME_KEYS_PER_ALGORITHM_PER_DEVICE {
                            return Err(ApiError::bad_request(format!(
                                "Uploading {new_count} more {algorithm} one-time keys would leave the device holding {total}, over the limit of {MAX_ONE_TIME_KEYS_PER_ALGORITHM_PER_DEVICE}"
                            ))
                            .with_code(MatrixErrorCode::TooLarge));
                        }
                    }
                }

                for (key_id, key_data) in keys {
                    let algorithm = one_time_key_algorithm(key_id, key_data).to_string();
                    let (public_key, signatures) = if key_data.is_string() {
                        (key_data.as_str().unwrap_or_default().to_string(), serde_json::json!({}))
                    } else {
                        let pk = key_data["key"].as_str().unwrap_or_default().to_string();
                        let sigs = key_data.get("signatures").cloned().unwrap_or(serde_json::json!({}));
                        (pk, sigs)
                    };

                    if algorithm == "signed_curve25519" {
                        if let Some(ref ed25519_pk) = device_ed25519_key {
                            match verify_one_time_key_signature(
                                &user_id, &device_id, &algorithm, key_id, key_data, ed25519_pk,
                            ) {
                                Ok(true) => {}
                                // E2EE-05: 签名无效/缺失的 OTK 不得存储
                                Ok(false) => {
                                    tracing::warn!(
                                        "Invalid signature on one-time key {} for user {} device {}; rejecting upload",
                                        key_id,
                                        user_id,
                                        device_id
                                    );
                                    return Err(ApiError::bad_request("Invalid one-time key signature".to_string()));
                                }
                                Err(CryptoError::SignatureVerificationFailed) => {
                                    tracing::warn!(
                                        "Missing or malformed signature on one-time key {} for user {} device {}; rejecting upload",
                                        key_id, user_id, device_id
                                    );
                                    return Err(ApiError::bad_request("Invalid one-time key signature".to_string()));
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        "Signature verification error on one-time key {}: {}; rejecting upload",
                                        key_id,
                                        e
                                    );
                                    return Err(ApiError::bad_request("Invalid one-time key signature".to_string()));
                                }
                            }
                        } else {
                            // E-01: A `signed_curve25519` one-time key MUST be
                            // signature-verified against the device's
                            // `ed25519` key. If the device has no ed25519
                            // key we cannot establish the trust chain, so
                            // refuse the upload rather than persisting an
                            // unverifiable OTK that a MITM could later
                            // substitute.
                            return Err(ApiError::bad_request(format!(
                                "Cannot store signed_curve25519 one-time key for device {user_id}/{device_id} without ed25519 device key"
                            )));
                        }
                    }

                    let key = DeviceKey {
                        user_id: user_id.clone(),
                        device_id: device_id.clone(),
                        display_name: None,
                        algorithm,
                        key_id: key_id.clone(),
                        public_key,
                        signatures,
                        created_ts: Utc::now(),
                        updated_ts: Utc::now(),
                    };

                    self.storage.create_device_key(&key).await?;
                }
            }

            if !user_id.is_empty() {
                let counts = self.storage.get_one_time_keys_count_by_algorithm(&user_id, &device_id).await?;
                for (algo, count) in counts {
                    one_time_key_counts.insert(algo, serde_json::Value::Number(count.into()));
                }
            }
        }

        if let Some(ref fallback_keys) = request.fallback_keys {
            let (user_id, device_id) = if let Some(ref dk) = request.device_keys {
                (dk.user_id.clone(), dk.device_id.clone())
            } else {
                (auth_user_id.to_string(), auth_device_id.to_string())
            };

            if !user_id.is_empty() && !device_id.is_empty() {
                if let Some(keys) = fallback_keys.as_object() {
                    self.storage.delete_fallback_keys(&user_id, &device_id).await?;

                    let device_ed25519_key =
                        self.storage.get_device_key(&user_id, &device_id, "ed25519").await?.map(|k| k.public_key);

                    for (key_id, key_data) in keys {
                        let (algorithm, public_key, signatures) = if key_data.is_string() {
                            (
                                "curve25519".to_string(),
                                key_data.as_str().unwrap_or_default().to_string(),
                                serde_json::json!({}),
                            )
                        } else {
                            let algo = key_id.split(':').next().unwrap_or("signed_curve25519");
                            let pk = key_data["key"].as_str().unwrap_or_default().to_string();
                            let sigs = key_data.get("signatures").cloned().unwrap_or(serde_json::json!({}));
                            (algo.to_string(), pk, sigs)
                        };

                        if algorithm == "signed_curve25519" {
                            if let Some(ref ed25519_pk) = device_ed25519_key {
                                match verify_one_time_key_signature(
                                    &user_id, &device_id, &algorithm, key_id, key_data, ed25519_pk,
                                ) {
                                    Ok(true) => {}
                                    // E2EE-05: 签名无效/缺失的回退密钥不得存储
                                    Ok(false) => {
                                        tracing::warn!(
                                            "Invalid signature on fallback key {} for user {} device {}; rejecting upload",
                                            key_id, user_id, device_id
                                        );
                                        return Err(ApiError::bad_request(
                                            "Invalid fallback key signature".to_string(),
                                        ));
                                    }
                                    Err(CryptoError::SignatureVerificationFailed) => {
                                        tracing::warn!(
                                            "Missing or malformed signature on fallback key {} for user {} device {}; rejecting upload",
                                            key_id, user_id, device_id
                                        );
                                        return Err(ApiError::bad_request(
                                            "Invalid fallback key signature".to_string(),
                                        ));
                                    }
                                    Err(e) => {
                                        tracing::warn!(
                                            "Signature verification error on fallback key {}: {}; rejecting upload",
                                            key_id,
                                            e
                                        );
                                        return Err(ApiError::bad_request(
                                            "Invalid fallback key signature".to_string(),
                                        ));
                                    }
                                }
                            } else {
                                // E-01: same rule as one-time keys — a
                                // `signed_curve25519` fallback key without
                                // an ed25519 device key is unverifiable and
                                // must be refused, not silently stored.
                                return Err(ApiError::bad_request(format!(
                                    "Cannot store signed_curve25519 fallback key for device {user_id}/{device_id} without ed25519 device key"
                                )));
                            }
                        }

                        let key = DeviceKey {
                            user_id: user_id.clone(),
                            device_id: device_id.clone(),
                            display_name: None,
                            algorithm,
                            key_id: key_id.clone(),
                            public_key,
                            signatures,
                            created_ts: Utc::now(),
                            updated_ts: Utc::now(),
                        };

                        self.storage.create_fallback_key(&key).await?;
                    }

                    if record_target.is_none() {
                        record_target = Some((user_id.clone(), device_id.clone()));
                    }
                }
            }
        }

        if let Some((user_id, device_id)) = record_target {
            let cache_key = format!("device_keys_bulk:{user_id}");
            self.cache.delete(&cache_key).await;

            let single_cache_key = format!("device_keys:{user_id}:{device_id}");
            self.cache.delete(&single_cache_key).await;

            // A dropped device-list change means peers never learn about this device (D-07),
            // so fail the upload and let the client retry rather than reporting success.
            self.storage.record_device_list_change(&user_id, Some(&device_id), "changed").await?;
        }

        if one_time_key_counts.is_empty() {
            let counts = self.storage.get_one_time_keys_count_by_algorithm(auth_user_id, auth_device_id).await?;
            for (algo, count) in counts {
                one_time_key_counts.insert(algo, serde_json::Value::Number(count.into()));
            }
        }

        Ok(KeyUploadResponse { one_time_key_counts: serde_json::Value::Object(one_time_key_counts) })
    }

    /// See [`claim_keys`].
    ///
    /// Instrumentation: `e2ee_handshake_duration_seconds` times the client
    /// key-claim round trip — the step that establishes Olm sessions between
    /// devices — around [`claim_keys_internal`].
    pub async fn claim_keys(&self, request: KeyClaimRequest) -> Result<KeyClaimResponse, ApiError> {
        let started = std::time::Instant::now();
        let result = self.claim_keys_internal(request, None).await;
        if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
            metrics.record_e2ee_handshake(started.elapsed().as_secs_f64());
        }
        result
    }

    /// See [`claim_keys_for_federation`].
    pub async fn claim_keys_for_federation(
        &self,
        request: KeyClaimRequest,
        local_server_name: &str,
    ) -> Result<KeyClaimResponse, ApiError> {
        self.claim_keys_internal(request, Some(local_server_name)).await
    }

    async fn claim_keys_internal(
        &self,
        request: KeyClaimRequest,
        local_server_name: Option<&str>,
    ) -> Result<KeyClaimResponse, ApiError> {
        let mut one_time_keys = serde_json::Map::new();
        let failures = serde_json::Map::new();

        if let Some(claim_map) = request.one_time_keys.as_object() {
            for (user_id, device_keys) in claim_map {
                if let Some(server_name) = local_server_name {
                    if !is_local_user_id(user_id, server_name) {
                        continue;
                    }
                }

                let mut user_keys = serde_json::Map::new();

                if let Some(keys) = device_keys.as_object() {
                    for (device_id, algorithm) in keys {
                        if let Some(algo_str) = algorithm.as_str() {
                            if let Some(key) = self.storage.claim_one_time_key(user_id, device_id, algo_str).await? {
                                let key_data = serde_json::json!({
                                    "key": key.public_key,
                                    "signatures": key.signatures,
                                });
                                let key_id = if key.key_id.starts_with(&format!("{algo_str}:")) {
                                    key.key_id.clone()
                                } else {
                                    format!("{}:{}", algo_str, key.key_id)
                                };
                                user_keys.insert(
                                    device_id.clone(),
                                    serde_json::json!({
                                        key_id: key_data
                                    }),
                                );

                                if let Ok(remaining) = self.storage.get_one_time_keys_count(user_id, device_id).await {
                                    if remaining < 5 {
                                        tracing::warn!(
                                            "OTK stock low for {}:{} — {} remaining",
                                            user_id,
                                            device_id,
                                            remaining
                                        );
                                    }
                                }
                                continue;
                            }

                            // MSC3814 — fall back to the dehydrated device's
                            // one-time / fallback key pool when the regular
                            // device storage has nothing for this device.
                            if let Some(dh_storage) = &self.dehydrated_device_storage {
                                if let Ok(Some((key_id, payload))) =
                                    dh_storage.claim_one_time_key(user_id, device_id, algo_str).await
                                {
                                    user_keys.insert(device_id.clone(), serde_json::json!({ key_id: payload }));
                                }
                            }
                        }
                    }
                }

                one_time_keys.insert(user_id.clone(), serde_json::Value::Object(user_keys));
            }
        }

        Ok(KeyClaimResponse {
            one_time_keys: serde_json::Value::Object(one_time_keys),
            failures: serde_json::Value::Object(failures),
        })
    }

    /// Remove every key stored for a device.
    ///
    /// 设备被删除时**不重复记录** device-list change：设备存储（delete_device /
    /// delete_devices）已经写过 `deleted` 条目，这里再写一次只会让对端看到两条重复变更。
    /// 但密钥行本身必须删掉 —— `device_keys` 没有指向 `devices` 的外键，
    /// 剩下的行会让已删除设备继续出现在 `/keys/query` 里、继续能被 `/keys/claim` 取用，
    /// 于是对端仍能与它建立 Olm 会话（B-4 的幽灵设备）。
    ///
    /// ⚠️ 缓存要清**两类**：`device_keys:{user}:{device}` 与
    /// `device_keys_bulk:{user}`（`/keys/query` 的整用户结果，TTL 300s）。
    /// 只清单设备键时，删完设备后 5 分钟内查询仍会从 bulk 缓存里把它返回 ——
    /// 行删了、缓存还在，等于没删。
    pub async fn purge_device_keys(&self, user_id: &str, device_id: &str) -> Result<(), ApiError> {
        self.storage.delete_device_keys(user_id, device_id).await?;
        self.cache.delete(&format!("device_keys:{user_id}:{device_id}")).await;
        self.cache.delete(&format!("device_keys_bulk:{user_id}")).await;
        Ok(())
    }

    /// Remove the keys of every device owned by `user_id`, without recording
    /// device-list changes (see [`Self::purge_device_keys`]).
    pub async fn purge_all_device_keys(&self, user_id: &str) -> Result<(), ApiError> {
        for device_id in self.storage.list_device_ids(user_id).await? {
            self.purge_device_keys(user_id, &device_id).await?;
        }
        // 没有任何 device key 时 bulk 缓存也可能还挂着上次的空/旧结果
        self.cache.delete(&format!("device_keys_bulk:{user_id}")).await;
        Ok(())
    }

    /// See [`get_key_changes`].
    pub async fn get_key_changes(
        &self,
        from: &str,
        to: &str,
        current_user_id: &str,
    ) -> Result<(Vec<String>, Vec<String>), ApiError> {
        let from_ts = from.parse::<i64>().unwrap_or(0);
        let to_ts = to.parse::<i64>().unwrap_or(current_timestamp_millis());

        self.storage.get_key_changes_with_left(from_ts, to_ts, current_user_id).await
    }

    /// See [`upload_signatures`].
    pub async fn upload_signatures(
        &self,
        user_id: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, ApiError> {
        let mut failures = serde_json::Map::new();

        // Matrix spec：请求体**直接就是**签名映射（`{userId: {keyId: {signingUser: sig}}}`），
        // 规范里没有外层包装。曾经的"兼容 `{"signatures": {...}}`"分支已删除（R-05 #1）——
        // 消费者取证为零：SDK 侧的 body 由 rust-crypto 的 `SignatureUploadRequest` 直接
        // 给出裸映射，后端自己的单测与集成测试也都发裸映射；且对裸映射输入行为**等价**
        // （裸映射不含顶层 `signatures` 键，故原 `unwrap_or(body)` 本就取整个 body）。
        //
        // 显式类型校验（替代此前的静默落空）：请求体必须是 JSON 对象。旧写法用
        // `if let Some(sig_map) = body.as_object() { ... }`，非对象输入（字符串/数组/null）
        // 会**静默跳过**并返回 200 `{"failures":{}}`，把客户端的格式错误伪装成“无失败”，
        // 掩盖调用方 bug。规范要求 body 为对象，故这里按 400 `M_BAD_JSON` 显式拒绝。
        let sig_map = body
            .as_object()
            .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object of signatures"))?;

        for (target_user_id, user_sigs) in sig_map {
            let Some(user_sig_map) = user_sigs.as_object() else {
                continue;
            };
            for (target_key_id, sig_data) in user_sig_map {
                let Some(sig_obj) = sig_data.as_object() else {
                    continue;
                };

                // Matrix 规范形态：`sig_data` 是被签名的密钥对象（device key / cross-signing
                // key），签名位于其 `signatures` 字段。历史裸映射形态（`sig_data` 本身即
                // `{signingUser: {keyId: sig}}`）继续兼容，但缺少可验签对象时只能做结构校验。
                let signed_object = sig_obj.get("signatures").filter(|value| value.is_object()).map(|_| sig_data);
                let signing_map = signed_object
                    .and_then(|object| object.get("signatures"))
                    .and_then(Value::as_object)
                    .unwrap_or(sig_obj);

                for (signing_user_id, signing_key_sigs) in signing_map {
                    // E2EE-06: 只允许已认证用户上传以自己名义的签名，
                    // 防止攻击者伪造他人的交叉签名关系
                    if signing_user_id != user_id {
                        tracing::warn!(
                            target: "e2ee",
                            auth_user = %user_id,
                            signing_user = %signing_user_id,
                            target_user = %target_user_id,
                            target_key = %target_key_id,
                            "Rejecting signature uploaded on behalf of another user"
                        );
                        Self::record_signature_failure(
                            &mut failures,
                            target_user_id,
                            target_key_id,
                            "M_FORBIDDEN",
                            "Cannot upload signatures on behalf of other users",
                        );
                        continue;
                    }

                    let Some(key_sigs) = signing_key_sigs.as_object() else {
                        continue;
                    };
                    for (signing_key_id, signature_value) in key_sigs {
                        let Some(signature) = signature_value.as_str() else {
                            Self::record_signature_failure(
                                &mut failures,
                                target_user_id,
                                target_key_id,
                                "M_BAD_JSON",
                                "Signature must be a string",
                            );
                            continue;
                        };

                        // MED-20: 签名必须可验证（规范形态）或至少符合 well-known 结构且
                        // key_id 归属于签名用户（裸映射形态）。非法签名直接拒绝，不落库。
                        if let Err(reason) = self
                            .verify_uploaded_signature(signed_object, signing_user_id, signing_key_id, signature)
                            .await
                        {
                            tracing::warn!(
                                target: "e2ee",
                                signing_user = %signing_user_id,
                                signing_key = %signing_key_id,
                                target_key = %target_key_id,
                                reason = %reason,
                                "Rejecting invalid signature"
                            );
                            Self::record_signature_failure(
                                &mut failures,
                                target_user_id,
                                target_key_id,
                                "M_FORBIDDEN",
                                &reason,
                            );
                            continue;
                        }

                        if let Err(e) = self
                            .storage
                            .store_signature(target_user_id, target_key_id, signing_user_id, signing_key_id, signature)
                            .await
                        {
                            tracing::error!(
                                "Failed to store signature for {target_key_id} (signed by {signing_key_id}): {e}"
                            );
                            Self::record_signature_failure(
                                &mut failures,
                                target_user_id,
                                target_key_id,
                                "M_UNKNOWN",
                                "Failed to store signature",
                            );
                        }
                    }
                }
            }
        }

        Ok(serde_json::json!({
            "failures": failures
        }))
    }

    /// Record a per-target failure entry in the `/keys/signatures/upload` response.
    fn record_signature_failure(
        failures: &mut serde_json::Map<String, Value>,
        target_user_id: &str,
        target_key_id: &str,
        errcode: &str,
        error: &str,
    ) {
        let entry = failures.entry(target_user_id.to_string()).or_insert_with(|| serde_json::json!({}));
        if let Some(map) = entry.as_object_mut() {
            map.insert(target_key_id.to_string(), serde_json::json!({ "errcode": errcode, "error": error }));
        }
    }

    /// Verify one uploaded signature.
    ///
    /// When the request carries the signed key object (spec shape), the signature
    /// is cryptographically verified with the resolved Ed25519 public key. For the
    /// legacy signature-only shape no signed object exists, so this falls back to
    /// well-known structure checks plus `key_id` ownership (the key must belong to
    /// the signing user in the device-key or cross-signing stores).
    async fn verify_uploaded_signature(
        &self,
        signed_object: Option<&Value>,
        signing_user_id: &str,
        signing_key_id: &str,
        signature: &str,
    ) -> Result<(), String> {
        let (algorithm, key_suffix) = signing_key_id
            .split_once(':')
            .ok_or_else(|| "signing key id must be of the form <algorithm>:<key>".to_string())?;
        if algorithm != "ed25519" {
            return Err(format!("unsupported signing algorithm '{algorithm}'"));
        }
        if key_suffix.is_empty() {
            return Err("signing key id is empty".to_string());
        }
        validate_ed25519_signature(signature).map_err(|_| "signature is not a valid ed25519 signature".to_string())?;

        let public_key = self.resolve_signing_public_key(signed_object, signing_user_id, signing_key_id).await;

        match signed_object {
            Some(object) => {
                let public_key = public_key.ok_or_else(|| "signing key is unknown".to_string())?;
                let verified = verify_signed_json(signing_user_id, signing_key_id, &public_key, signature, object)
                    .map_err(|e| format!("signature verification failed: {e}"))?;
                if !verified {
                    return Err("signature verification failed".to_string());
                }
            }
            None => {
                // 无可验签对象时至少要求 key_id 归属于签名用户。
                if public_key.is_none() {
                    return Err("signing key is unknown".to_string());
                }
            }
        }

        Ok(())
    }

    /// Resolve the Ed25519 public key for `signing_key_id` from, in order: the
    /// signed object's own `keys` map, the device-key store, and the stored
    /// cross-signing keys.
    async fn resolve_signing_public_key(
        &self,
        signed_object: Option<&Value>,
        signing_user_id: &str,
        signing_key_id: &str,
    ) -> Option<String> {
        if let Some(embedded) = signed_object
            .and_then(|object| object.get("keys"))
            .and_then(|keys| keys.get(signing_key_id))
            .and_then(Value::as_str)
        {
            if !embedded.is_empty() {
                return Some(embedded.to_string());
            }
        }

        let (_, key_suffix) = signing_key_id.split_once(':')?;

        if let Ok(Some(key)) = self.storage.get_device_key(signing_user_id, key_suffix, "ed25519").await {
            if !key.public_key.is_empty() {
                return Some(key.public_key);
            }
        }

        if let Some(cross_signing_storage) = &self.cross_signing_storage {
            if let Ok(keys) = cross_signing_storage.get_cross_signing_keys(signing_user_id).await {
                for key in keys {
                    let embedded = key
                        .key_json
                        .as_ref()
                        .and_then(|json| json.get("keys"))
                        .and_then(|keys| keys.get(signing_key_id))
                        .and_then(Value::as_str);
                    if let Some(public_key) = embedded {
                        return Some(public_key.to_string());
                    }
                    if key.public_key == key_suffix {
                        return Some(key.public_key);
                    }
                }
            }
        }

        None
    }

    fn populate_user_keys(target: &mut serde_json::Map<String, Value>, keys: Vec<DeviceKey>) {
        for key in keys {
            // Only device identity keys (ed25519, curve25519) belong in the
            // device_keys `keys` map.  OTK algorithms like signed_curve25519
            // must be excluded — they are returned separately via
            // one_time_key_counts / one_time_keys, not in device_keys.
            if key.algorithm != "ed25519" && key.algorithm != "curve25519" {
                continue;
            }

            let entry = target.entry(key.device_id.clone()).or_insert_with(|| {
                serde_json::json!({
                    "algorithms": ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
                    "device_id": key.device_id,
                    "keys": serde_json::Map::<String, Value>::new(),
                    "signatures": key.signatures.clone(),
                    "user_id": key.user_id,
                })
            });

            if let Some(obj) = entry.as_object_mut() {
                if let Some(keys_map) = obj.get_mut("keys").and_then(|v| v.as_object_mut()) {
                    let prefix = &key.algorithm;
                    let key_name = if key.key_id.starts_with(&format!("{prefix}:")) {
                        key.key_id.clone()
                    } else {
                        format!("{}:{}", prefix, key.key_id)
                    };
                    keys_map.insert(key_name, Value::String(key.public_key.clone()));
                }
                obj.insert("signatures".to_string(), key.signatures);
            }
        }
    }
}

#[cfg(test)]
mod tests;
