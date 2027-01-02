// ROUND2-ISSUE-1: test code may use unwrap/expect/unwrap_err/panic per Rust testing idiom.
// Production lib code is still held to the strict clippy lint config in [lints.clippy].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
// B-3.1-b-3: synapse-e2ee fully documented + deny(missing_docs).
// ratchet baseline is tracked in scripts/check_missing_docs_ratchet.sh;
// this crate is now at zero missing-doc warnings under `cargo doc`.
#![deny(missing_docs)]
// ⑧ `let _ =` 治理：本 crate 开启双 lint。`let_underscore_drop` 现为 rustc lint，
// 不带 clippy:: 前缀（旧写法会报 renamed）。
#![warn(clippy::let_underscore_must_use, let_underscore_drop)]
// 测试代码里的「刻意丢弃」（临时文件清理、一次性 one-time key 生成等）属正常测试
// 写法，仅在非 test 的生产代码面强制；置于 warn 之后以覆盖它。
#![cfg_attr(test, allow(clippy::let_underscore_must_use, let_underscore_drop))]
//! End-to-end encryption for the synapse-rust Matrix homeserver.
//!
//! Implements Matrix E2EE: Olm (double ratchet) account/session management,
//! Megolm (group ratchet) outbound sessions, server-side encrypted key
//! backup, SSSS secret storage, and cross-signing keys (MSC1756).
//! Interactive device verification (`m.key.verification.*`, SAS / QR-code per
//! MSC2246/MSC3326) is a **client-to-client** to-device flow: device private
//! keys never leave the client and the homeserver only relays the events.
//! Public surface is split into per-feature modules
//! (e.g. `olm`, `megolm`, `backup`, `ssss`); consumers normally reach
//! them through the high-level `*Service` types re-exported below.

/// The `agent_capability` module.
pub mod agent_capability;
/// Shared in-memory agent capability/provenance service (Top 10 #10 route wiring).
pub mod agent_service;
/// The `backup` module.
pub mod backup;
/// The `cross_signing` module.
pub mod cross_signing;
/// The `crypto` module.
pub mod crypto;
/// The `device_keys` module.
pub mod device_keys;
/// The `end_side_assistant` module (Top 10 #10 end-side assistant runtime).
pub mod end_side_assistant;
/// The `key_request` module.
pub mod key_request;
/// The `key_rotation` module.
pub mod key_rotation;
/// The `key_transparency` module.
pub mod key_transparency;
/// The `key_transparency_device_store` module.
pub mod key_transparency_device_store;
/// The `key_transparency_monitor` module.
pub mod key_transparency_monitor;
/// The `key_transparency_service` module.
pub mod key_transparency_service;
/// The `megolm` module.
pub mod megolm;
/// The `mls_over_matrix` module (Top 10 #7 MLS-over-Matrix interop PoC).
pub mod mls_over_matrix;
/// The `olm` module.
pub mod olm;
/// The `pq_hybrid` module (Top 10 #6 post-quantum hybrid PoC).
pub mod pq_hybrid;
/// Shared in-memory PQ hybrid device key service (Top 10 #6 route wiring).
pub mod pq_hybrid_service;
/// The `sealed_sender` module (Top 10 #8 sealed sender / relay token PoC).
pub mod sealed_sender;
/// Shared in-memory sealed sender service state (Top 10 #8 route wiring).
pub mod sealed_sender_service;
/// The `signature` module.
/// The `signed_json` module.
pub mod signed_json;
/// The `ssss` module.
pub mod ssss;
#[cfg(any(test, feature = "test-utils"))]
/// The `test_mocks` module.
pub mod test_mocks;
/// The `to_device` module.
pub mod to_device;
/// The `vodozemac_megolm` module.
pub mod vodozemac_megolm;

// 跨客户端互操作测试（Phase 3）。所有 case 需 `E2EE_INTEROP=1` 显式启用，
// 不会拖慢默认 `cargo test` 速度；本地 Element 互操作通过
// `.github/workflows/e2ee-interop.yml` 跑。
#[cfg(test)]
mod vodozemac_interop_tests;

// Explicit exports for backup module
pub use backup::models::{
    BackupKeyInfo, BackupKeyUploadRequest, BackupUploadRequest, BackupUploadResponse, BackupVerificationResponse,
    BackupVersion, BatchRecoveryRequest, BatchRecoveryResponse, KeyBackup, RecoveryProgress, RecoveryResponse,
};
pub use backup::service::KeyBackupService;

// Explicit exports to avoid ambiguous glob re-exports
pub use cross_signing::models::CrossSigningKey;
pub use cross_signing::models::CrossSigningKeys;
pub use cross_signing::models::DeviceKeyVerificationResult;
pub use cross_signing::models::VerifiedDevicesMap;
pub use cross_signing::service::CrossSigningService;
pub use cross_signing::storage::CrossSigningStorage;
pub use device_keys::models::*;
pub use device_keys::service::DeviceKeyService;
pub use key_request::{KeyRequestInfo, KeyRequestService};
pub use megolm::models::{EncryptedEvent, MegolmSession};
pub use megolm::service::MegolmProvider;
pub use olm::models::*;
pub use olm::OlmService;
pub use ssss::SecretStorage;
pub use ssss::SecretStorageService;
