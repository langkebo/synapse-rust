//! ARCH-04 event archive pipeline: export expired room events to cold storage,
//! verify the stored object, then delete the archived rows.
//!
//! The pipeline is disabled by default (`RetentionConfig::archive.enabled`).
//! When enabled, it runs before any retention deletion so an expired event is
//! only removed after a verified archive copy exists. Every attempt is tracked
//! by an `event_archive_manifests` row whose state machine is enforced by
//! [`synapse_storage::archive::EventArchiveStorage`].

use std::collections::HashSet;
use std::io::{Cursor, Write};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use synapse_common::config::{ArchiveConfig, RetentionConfig};
use synapse_common::current_timestamp_millis;
use synapse_common::metrics::MetricsCollector;
use synapse_storage::archive::{ArchiveEventRow, EventArchiveStorage};
use synapse_storage::retention::RetentionStorage;
use tracing::{info, warn};

/// Archive sink abstractions and the local-directory backend.
pub mod sink;

/// S3-compatible object storage backend for archive objects.
pub mod s3_sink;

mod metrics;
mod status;

use metrics::EventArchiveMetrics;
use status::{batch_limit, is_unique_violation};

pub use status::{ArchiveManifestCounts, ArchiveManifestPage, ArchiveStatus, VALID_MANIFEST_STATUSES};

/// Manifest row exposed by the admin archive endpoints.
pub use synapse_storage::archive::ArchiveManifest;

pub use sink::{ArchiveSink, ArchiveSinkHead, ArchiveSinkReceipt, LocalDirSink, UnavailableSink};

#[cfg(test)]
mod db_tests;

#[cfg(test)]
mod status_tests;

#[cfg(all(test, not(feature = "beacons")))]
mod retention_interop_tests;

/// On-disk archive object format stored in `event_archive_manifests.format`.
pub const ARCHIVE_FORMAT: &str = "ndjson.zst";

/// Compression level used for archived NDJSON objects.
const ARCHIVE_ZSTD_LEVEL: i32 = 3;

/// Errors returned by the event archive service and archive sinks.
#[derive(Debug)]
pub enum ArchiveError {
    /// Database / storage-layer failure.
    Storage(sqlx::Error),
    /// Archive sink (object storage) failure.
    Sink(String),
    /// Stored object verification failed.
    Verification(String),
    /// Serialization or compression failure.
    Codec(String),
    /// Invalid archive configuration or manifest state.
    Config(String),
    /// 本进程内已有一轮归档周期在执行。
    Busy,
}

impl std::fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Storage(error) => write!(f, "archive storage error: {error}"),
            Self::Sink(message) => write!(f, "archive sink error: {message}"),
            Self::Verification(message) => write!(f, "archive verification failed: {message}"),
            Self::Codec(message) => write!(f, "archive codec error: {message}"),
            Self::Config(message) => write!(f, "archive configuration error: {message}"),
            Self::Busy => write!(f, "archive cycle is already running"),
        }
    }
}

impl std::error::Error for ArchiveError {}

impl From<sqlx::Error> for ArchiveError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<serde_json::Error> for ArchiveError {
    fn from(error: serde_json::Error) -> Self {
        Self::Codec(format!("failed to serialize archive row: {error}"))
    }
}

/// Computes the retention cutoff shared by retention cleanup and ARCH-04 archive.
///
/// Both pipelines must use the exact same formula so the archive predicate and
/// the deletion predicate cover the same rows.
pub fn retention_cutoff_ts(now_ts: i64, max_lifetime: i64) -> i64 {
    now_ts.saturating_sub(max_lifetime)
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().fold(String::with_capacity(digest.len() * 2), |mut acc, byte| {
        use std::fmt::Write as _;
        let _unused = write!(acc, "{byte:02x}");
        acc
    })
}

/// Aggregate result of one [`EventArchiveService::archive_room`] call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveRoomOutcome {
    /// Room processed.
    pub room_id: String,
    /// True when the call only counted candidates.
    pub dry_run: bool,
    /// True when the room was skipped (no policy, active manifest, conflict).
    pub skipped: bool,
    /// Rows matching the archive predicate (exported or counted in dry-run).
    pub candidate_rows: u64,
    /// Rows written to the archive object.
    pub exported_rows: u64,
    /// Compressed object size written to the sink.
    pub exported_bytes: u64,
    /// Rows deleted after a verified export.
    pub deleted_rows: u64,
}

/// Aggregate result of one [`EventArchiveService::run_archive_cycle`] pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveCycleSummary {
    /// True when the cycle only counted candidates.
    pub dry_run: bool,
    /// Rooms attempted in this cycle (including failed ones).
    pub processed_rooms: usize,
    /// Rows exported across all rooms.
    pub exported_rows: u64,
    /// Compressed bytes exported across all rooms.
    pub exported_bytes: u64,
    /// Rows deleted across all rooms.
    pub deleted_rows: u64,
    /// Rooms whose archive attempt failed.
    pub failed_rooms: usize,
}

/// Application service that archives expired events before retention deletes them.
pub struct EventArchiveService {
    storage: Arc<EventArchiveStorage>,
    retention_storage: Arc<RetentionStorage>,
    sink: Arc<dyn ArchiveSink>,
    metrics: EventArchiveMetrics,
    /// 进程内互斥：定时任务与 HTTP 触发不允许并发执行同一轮归档。
    cycle_lock: tokio::sync::Mutex<()>,
}

impl EventArchiveService {
    /// Creates the archive service over the given storage handles and sink.
    pub fn new(
        storage: Arc<EventArchiveStorage>,
        retention_storage: Arc<RetentionStorage>,
        sink: Arc<dyn ArchiveSink>,
        metrics: &Arc<MetricsCollector>,
    ) -> Self {
        Self {
            storage,
            retention_storage,
            sink,
            metrics: EventArchiveMetrics::new(metrics),
            cycle_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Runs one archive cycle over rooms that have retention policies.
    ///
    /// The pipeline is a no-op when `config.archive.enabled` is false. In
    /// non-dry-run mode pending manifests are resumed first (all statuses are
    /// idempotent and fail closed), then up to `max_rooms_per_cycle` new rooms
    /// are started. Per-room failures are logged and counted without aborting
    /// the rest of the cycle; global listing errors are returned.
    pub async fn run_archive_cycle(&self, config: &RetentionConfig) -> Result<ArchiveCycleSummary, ArchiveError> {
        let archive = &config.archive;
        let mut summary = ArchiveCycleSummary { dry_run: archive.dry_run, ..ArchiveCycleSummary::default() };
        if !archive.enabled {
            return Ok(summary);
        }
        let _cycle_guard = self.cycle_lock.try_lock().map_err(|_| ArchiveError::Busy)?;
        let cycle_started = std::time::Instant::now();
        let batch_limit = batch_limit(archive)?;
        let now_ts = current_timestamp_millis();
        let pending_limit = i64::try_from(archive.max_rooms_per_cycle.max(1))
            .map_err(|_| ArchiveError::Config("archive.max_rooms_per_cycle is too large".to_string()))?;

        let pending = self.storage.pending_manifests(pending_limit).await?;
        let oldest_started_ts = pending.first().map(|manifest| manifest.started_ts);
        let mut pending_remaining = pending.len();
        let mut processed_rooms = HashSet::new();

        if !archive.dry_run {
            for manifest in pending {
                if summary.processed_rooms >= archive.max_rooms_per_cycle.max(1) {
                    break;
                }
                if !processed_rooms.insert(manifest.room_id.clone()) {
                    continue;
                }
                summary.processed_rooms += 1;
                pending_remaining = pending_remaining.saturating_sub(1);
                match self.resume_manifest(&manifest, batch_limit, now_ts).await {
                    Ok(outcome) => {
                        summary.exported_rows += outcome.exported_rows;
                        summary.exported_bytes += outcome.exported_bytes;
                        summary.deleted_rows += outcome.deleted_rows;
                    }
                    Err(error) => {
                        summary.failed_rooms += 1;
                        warn!(
                            room_id = %manifest.room_id,
                            manifest_id = manifest.id,
                            status = %manifest.status,
                            error = %error,
                            "ARCH-04 archive resume failed"
                        );
                    }
                }
            }
        }

        let policies = self.retention_storage.get_rooms_with_policies().await?;
        let mut new_rooms = 0usize;
        for policy in policies {
            if policy.max_lifetime.is_none() {
                continue;
            }
            if new_rooms >= archive.max_rooms_per_cycle {
                break;
            }
            if !processed_rooms.insert(policy.room_id.clone()) {
                continue;
            }
            new_rooms += 1;
            summary.processed_rooms += 1;
            match self.archive_room(&policy.room_id, archive, now_ts).await {
                Ok(outcome) => {
                    summary.exported_rows += outcome.exported_rows;
                    summary.exported_bytes += outcome.exported_bytes;
                    summary.deleted_rows += outcome.deleted_rows;
                }
                Err(error) => {
                    summary.failed_rooms += 1;
                    warn!(room_id = %policy.room_id, error = %error, "ARCH-04 archive room failed");
                }
            }
        }

        let lag_seconds = oldest_started_ts.map_or(0.0, |started| {
            let lag_ms = now_ts.saturating_sub(started).max(0);
            (lag_ms as f64) / 1000.0
        });
        let duration_ms = cycle_started.elapsed().as_secs_f64() * 1000.0;
        self.metrics.observe_cycle(&summary, pending_remaining, lag_seconds, duration_ms);
        Ok(summary)
    }

    /// Archives (or dry-run counts) one room.
    ///
    /// With `dry_run = true` this only reads candidate rows; no manifest,
    /// object, or deletion is written. A room with an active manifest is left
    /// for the pending-resume path instead of starting a second export.
    pub async fn archive_room(
        &self,
        room_id: &str,
        config: &ArchiveConfig,
        now_ts: i64,
    ) -> Result<ArchiveRoomOutcome, ArchiveError> {
        let batch_limit = batch_limit(config)?;
        let policy = self.retention_storage.get_effective_policy(room_id).await?;
        let Some(max_lifetime) = policy.max_lifetime else {
            return Ok(ArchiveRoomOutcome {
                room_id: room_id.to_string(),
                dry_run: config.dry_run,
                skipped: true,
                ..ArchiveRoomOutcome::default()
            });
        };
        let cutoff_ts = retention_cutoff_ts(now_ts, max_lifetime);

        if config.dry_run {
            let (candidate_rows, estimated_bytes) = self.count_candidates(room_id, cutoff_ts, batch_limit).await?;
            info!(
                room_id = %room_id,
                cutoff_ts,
                candidate_rows,
                estimated_bytes,
                "ARCH-04 archive dry run: candidates counted, nothing written"
            );
            return Ok(ArchiveRoomOutcome {
                room_id: room_id.to_string(),
                dry_run: true,
                skipped: false,
                candidate_rows,
                exported_rows: 0,
                exported_bytes: 0,
                deleted_rows: 0,
            });
        }

        if let Some(active) = self.storage.active_manifest_for_room(room_id).await? {
            warn!(
                room_id = %room_id,
                manifest_id = active.id,
                status = %active.status,
                "ARCH-04 room already has an active manifest; skipping new export"
            );
            return Ok(ArchiveRoomOutcome {
                room_id: room_id.to_string(),
                dry_run: false,
                skipped: true,
                ..ArchiveRoomOutcome::default()
            });
        }

        let placeholder_key = format!("{room_id}/pending-{}.ndjson.zst", uuid::Uuid::new_v4().simple());
        let manifest =
            match self.storage.start_manifest(room_id, cutoff_ts, &placeholder_key, ARCHIVE_FORMAT, now_ts).await {
                Ok(manifest) => manifest,
                Err(error) if is_unique_violation(&error) => {
                    warn!(
                        room_id = %room_id,
                        "ARCH-04 active manifest conflict via unique index; skipping new export"
                    );
                    return Ok(ArchiveRoomOutcome {
                        room_id: room_id.to_string(),
                        dry_run: false,
                        skipped: true,
                        ..ArchiveRoomOutcome::default()
                    });
                }
                Err(error) => return Err(error.into()),
            };

        let object_key = format!("{room_id}/{cutoff_ts}-{}.ndjson.zst", manifest.id);
        if let Err(error) = self.storage.set_object_key(manifest.id, &object_key).await {
            self.fail_manifest(manifest.id, &error.to_string()).await;
            return Err(error.into());
        }
        let manifest = ArchiveManifest { object_key, ..manifest };
        self.export_verify_delete(&manifest, batch_limit, now_ts).await
    }

    async fn resume_manifest(
        &self,
        manifest: &ArchiveManifest,
        batch_limit: i64,
        now_ts: i64,
    ) -> Result<ArchiveRoomOutcome, ArchiveError> {
        match manifest.status.as_str() {
            "exporting" => self.export_verify_delete(manifest, batch_limit, now_ts).await,
            "exported" => {
                let verify_result = if manifest.row_count > 0 {
                    self.verify_stored_object(
                        &manifest.object_key,
                        manifest.bytes,
                        &manifest.checksum,
                        manifest.row_count.max(0) as u64,
                    )
                    .await
                } else {
                    Ok(())
                };
                if let Err(error) = verify_result {
                    self.fail_manifest(manifest.id, &error.to_string()).await;
                    return Err(error);
                }
                self.delete_and_finalize(manifest, now_ts).await
            }
            "deleting" => self.delete_and_finalize(manifest, now_ts).await,
            other => {
                let error =
                    ArchiveError::Config(format!("unexpected pending manifest status {other} for id={}", manifest.id));
                self.fail_manifest(manifest.id, &error.to_string()).await;
                Err(error)
            }
        }
    }

    async fn export_verify_delete(
        &self,
        manifest: &ArchiveManifest,
        batch_limit: i64,
        now_ts: i64,
    ) -> Result<ArchiveRoomOutcome, ArchiveError> {
        let result = self.export_verify_delete_inner(manifest, batch_limit, now_ts).await;
        if let Err(error) = result {
            self.fail_manifest(manifest.id, &error.to_string()).await;
            Err(error)
        } else {
            result
        }
    }

    async fn export_verify_delete_inner(
        &self,
        manifest: &ArchiveManifest,
        batch_limit: i64,
        now_ts: i64,
    ) -> Result<ArchiveRoomOutcome, ArchiveError> {
        let (row_count, body) = self.export_rows(&manifest.room_id, manifest.cutoff_ts, batch_limit).await?;
        let mut checksum = String::new();
        let mut bytes: i64 = 0;

        if let Some(body) = body {
            bytes = body.len() as i64;
            checksum = sha256_hex(&body);
            let receipt = self.sink.put(&manifest.object_key, &body).await?;
            let verification = if receipt.bytes != bytes || receipt.sha256 != checksum {
                Err(ArchiveError::Verification(format!(
                    "sink receipt mismatch for {}: expected bytes={bytes} sha256={checksum}, got bytes={} sha256={}",
                    manifest.object_key, receipt.bytes, receipt.sha256
                )))
            } else {
                self.verify_stored_object(&manifest.object_key, bytes, &checksum, row_count).await
            };
            if let Err(error) = verification {
                if let Err(delete_error) = self.sink.delete(&manifest.object_key).await {
                    warn!(object_key = %manifest.object_key, error = %delete_error, "ARCH-04 failed to remove residual archive object");
                }
                return Err(error);
            }
        }

        self.storage.mark_exported(manifest.id, row_count as i64, bytes, &checksum, now_ts).await?;
        self.delete_and_finalize_with(manifest, row_count, bytes, now_ts).await
    }

    async fn delete_and_finalize(
        &self,
        manifest: &ArchiveManifest,
        now_ts: i64,
    ) -> Result<ArchiveRoomOutcome, ArchiveError> {
        let result =
            self.delete_and_finalize_with(manifest, manifest.row_count.max(0) as u64, manifest.bytes, now_ts).await;
        if let Err(error) = result {
            self.fail_manifest(manifest.id, &error.to_string()).await;
            Err(error)
        } else {
            result
        }
    }

    async fn delete_and_finalize_with(
        &self,
        manifest: &ArchiveManifest,
        row_count: u64,
        bytes: i64,
        now_ts: i64,
    ) -> Result<ArchiveRoomOutcome, ArchiveError> {
        if manifest.status != "deleting" {
            self.storage.mark_deleting(manifest.id).await?;
        }
        let deleted = self.storage.delete_archived_events_before(&manifest.room_id, manifest.cutoff_ts).await?;
        self.storage.mark_deleted(manifest.id, now_ts).await?;
        Ok(ArchiveRoomOutcome {
            room_id: manifest.room_id.clone(),
            dry_run: false,
            skipped: false,
            candidate_rows: row_count,
            exported_rows: row_count,
            exported_bytes: u64::try_from(bytes).unwrap_or(0),
            deleted_rows: u64::try_from(deleted).unwrap_or(0),
        })
    }

    async fn export_rows(
        &self,
        room_id: &str,
        cutoff_ts: i64,
        batch_limit: i64,
    ) -> Result<(u64, Option<Vec<u8>>), ArchiveError> {
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), ARCHIVE_ZSTD_LEVEL)
            .map_err(|error| ArchiveError::Codec(format!("failed to create zstd encoder: {error}")))?;
        let mut row_count: u64 = 0;
        let mut cursor_ts = i64::MIN;
        let mut cursor_id = String::new();

        loop {
            let batch =
                self.storage.fetch_archive_batch(room_id, cutoff_ts, cursor_ts, &cursor_id, batch_limit).await?;
            let Some(last) = batch.last() else {
                break;
            };
            let next_ts = last.origin_server_ts;
            let next_id = last.event_id.clone();
            let fetched = batch.len();
            for row in &batch {
                let mut line = serde_json::to_vec(row)?;
                line.push(b'\n');
                encoder
                    .write_all(&line)
                    .map_err(|error| ArchiveError::Codec(format!("failed to write archive row: {error}")))?;
                row_count += 1;
            }
            cursor_ts = next_ts;
            cursor_id = next_id;
            if (fetched as i64) < batch_limit {
                break;
            }
        }

        if row_count == 0 {
            return Ok((0, None));
        }
        let body =
            encoder.finish().map_err(|error| ArchiveError::Codec(format!("failed to finish zstd archive: {error}")))?;
        Ok((row_count, Some(body)))
    }

    async fn count_candidates(
        &self,
        room_id: &str,
        cutoff_ts: i64,
        batch_limit: i64,
    ) -> Result<(u64, u64), ArchiveError> {
        let mut row_count: u64 = 0;
        let mut estimated_bytes: u64 = 0;
        let mut cursor_ts = i64::MIN;
        let mut cursor_id = String::new();
        loop {
            let batch =
                self.storage.fetch_archive_batch(room_id, cutoff_ts, cursor_ts, &cursor_id, batch_limit).await?;
            let Some(last) = batch.last() else {
                break;
            };
            let next_ts = last.origin_server_ts;
            let next_id = last.event_id.clone();
            let fetched = batch.len();
            for row in &batch {
                let line = serde_json::to_vec(row)?;
                row_count += 1;
                estimated_bytes += (line.len() as u64) + 1;
            }
            cursor_ts = next_ts;
            cursor_id = next_id;
            if (fetched as i64) < batch_limit {
                break;
            }
        }
        Ok((row_count, estimated_bytes))
    }

    async fn verify_stored_object(
        &self,
        object_key: &str,
        expected_bytes: i64,
        expected_checksum: &str,
        expected_rows: u64,
    ) -> Result<(), ArchiveError> {
        let data = self.sink.get(object_key).await?;
        if data.len() as i64 != expected_bytes {
            return Err(ArchiveError::Verification(format!(
                "object {object_key} size mismatch: expected {expected_bytes}, got {}",
                data.len()
            )));
        }
        let actual_checksum = sha256_hex(&data);
        if actual_checksum != expected_checksum {
            return Err(ArchiveError::Verification(format!(
                "object {object_key} sha256 mismatch: expected {expected_checksum}, got {actual_checksum}"
            )));
        }
        let decompressed = zstd::stream::decode_all(Cursor::new(data.as_slice()))
            .map_err(|error| ArchiveError::Verification(format!("object {object_key} is not valid zstd: {error}")))?;
        let mut rows: u64 = 0;
        for line in decompressed.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
            serde_json::from_slice::<ArchiveEventRow>(line).map_err(|error| {
                ArchiveError::Verification(format!("object {object_key} has invalid NDJSON row: {error}"))
            })?;
            rows += 1;
        }
        if rows != expected_rows {
            return Err(ArchiveError::Verification(format!(
                "object {object_key} row count mismatch: expected {expected_rows}, got {rows}"
            )));
        }
        Ok(())
    }

    async fn fail_manifest(&self, id: i64, reason: &str) {
        if let Err(error) = self.storage.mark_failed(id, reason).await {
            warn!(manifest_id = id, error = %error, "ARCH-04 failed to mark manifest as failed");
        }
    }
}
