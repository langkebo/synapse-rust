//! The `synapse-rust` root crate: main binary entry point, route handlers,
//! service wiring, and the re-export surface for the synapse-rust homeserver.
//! Aggregates all sibling crates (cache, common, e2ee, federation, services,
//! storage) into a single deployable homeserver binary.

// ROUND2-ISSUE-1: test code may use unwrap/expect/unwrap_err/panic per Rust testing idiom.
// Production lib code is still held to the strict clippy lint config in [lints.clippy].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
// B-3.1-b-7: synapse-rust root fully documented + deny(missing_docs).
// ratchet baseline tracked in scripts/check_missing_docs_ratchet.sh;
// this crate is now at zero missing-doc warnings under `cargo doc`.
#![deny(missing_docs)]
// ⑧ `let _ =` 治理：逐 crate 开启。`let_underscore_drop` 为 rustc lint，不能带 clippy:: 前缀。
#![warn(clippy::let_underscore_must_use, let_underscore_drop)]
#![cfg_attr(test, allow(clippy::let_underscore_must_use, let_underscore_drop))]

/// The `cache` module.
pub use synapse_cache as cache;
pub use synapse_services::auth;
/// Offline command-line entry points (`--validate-topology`, W-B).
pub mod cli;
/// The `common` module.
pub mod common;
/// The `e2ee` module.
pub mod e2ee;
/// The `server` module.
pub mod server;

/// The `tasks` module.
pub mod tasks;
/// Test-build-only schema-cleanup exit hook (B'). See the module docs.
///
/// The implementation is the shared `synapse-common/tests-support/` file — one
/// copy for all five test builds, not one per crate.
#[cfg(test)]
#[path = "../synapse-common/tests-support/exit_hook_impl.rs"]
mod test_exit_hook;
/// The `worker` module.
pub mod worker;

// Explicit root re-exports (replacing the former per-module wildcard globs).
// Only the items consumed through the crate root (`synapse_rust::Foo`) are
// re-exported here; everything else is reached path-qualified
// (e.g. `synapse_rust::cache::CacheManager`).
pub use common::{config, error, metrics, ApiError, PresenceState};
pub use e2ee::backup::KeyBackupService;
pub use e2ee::device_keys::DeviceKeyService;
pub use e2ee::megolm::{EncryptedEvent, MegolmSession};
pub use server::SynapseServer;
pub use synapse_common::{map_database, map_internal};
pub use synapse_e2ee::cross_signing;
pub use synapse_storage::presence::PresenceStorage;
pub use tasks::ScheduledTasks;
