//! 启动期的 worker HTTP replication secret 校验。
//!
//! 从 `src/server/mod.rs` 抽出（RD-10），使策略可单测而不必进入 bootstrap 路径。

/// Startup gate for the worker HTTP replication secret.
///
/// `validate_replication_http_secret` returns `Ok` unless the surface is mounted
/// (`worker.enabled && worker.replication.http.enabled`). Published placeholder
/// values are rejected in **every** build mode (W-1); only the minimum-length
/// requirement is release-only, because dev/test configs legitimately use short
/// but unpublished fixtures.
///
/// Kept as a named helper rather than inlined in the bootstrap path so the
/// policy is unit-testable.
pub(crate) fn worker_replication_secret_check(
    worker: &synapse_common::config::worker::WorkerConfig,
) -> Result<(), String> {
    synapse_common::config::worker::validate_replication_http_secret(worker, !cfg!(debug_assertions))
}
