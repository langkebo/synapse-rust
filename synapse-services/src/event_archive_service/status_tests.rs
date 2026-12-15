use std::sync::Arc;

use sqlx::PgPool;
use synapse_common::config::{ArchiveBackend, ArchiveConfig, RetentionConfig};
use synapse_common::current_timestamp_millis;
use synapse_common::metrics::MetricsCollector;
use synapse_storage::archive::EventArchiveStorage;
use synapse_storage::retention::RetentionStorage;

use super::sink::UnavailableSink;
use super::{ArchiveError, EventArchiveService};

fn unique_room(label: &str) -> String {
    format!("!arch_status_{label}_{}:test.com", uuid::Uuid::new_v4().simple())
}

fn archive_cfg(enabled: bool, dry_run: bool, http_trigger_enabled: bool, backend: ArchiveBackend) -> ArchiveConfig {
    ArchiveConfig {
        enabled,
        dry_run,
        http_trigger_enabled,
        backend,
        batch_size: 10,
        local_dir: "unused-by-status-tests".to_string(),
        max_rooms_per_cycle: 10,
        ..ArchiveConfig::default()
    }
}

fn cycle_config(archive: ArchiveConfig) -> RetentionConfig {
    RetentionConfig { archive, ..RetentionConfig::default() }
}

fn build_service(pool: &Arc<PgPool>) -> EventArchiveService {
    let metrics = Arc::new(MetricsCollector::new());
    EventArchiveService::new(
        Arc::new(EventArchiveStorage::new(pool)),
        Arc::new(RetentionStorage::new(pool)),
        Arc::new(UnavailableSink::new("status tests never touch sink")),
        &metrics,
    )
}

#[tokio::test]
async fn status_reports_config_and_manifest_aggregates() {
    let pool = super::db_tests::test_pool().await;
    let service = build_service(&pool);
    let storage = EventArchiveStorage::new(&pool);
    let now = current_timestamp_millis();

    // 空表：计数全为 0，空闲时 lag 为 0。
    let empty = service.status(&archive_cfg(true, false, true, ArchiveBackend::Local)).await.expect("empty status");
    assert!(empty.enabled);
    assert!(!empty.dry_run);
    assert!(empty.http_trigger_enabled);
    assert_eq!(empty.backend, "local");
    assert_eq!(empty.pending_manifests, 0);
    assert_eq!(empty.failed_manifests, 0);
    assert_eq!(empty.lag_seconds, 0.0);
    assert_eq!(empty.manifest_counts.exporting, 0);
    assert_eq!(empty.manifest_counts.deleted, 0);

    // 非终态 manifest：exporting / exported / deleting 计入 pending；
    // failed / deleted 不进 pending 也不影响 lag。
    storage.start_manifest(&unique_room("exp"), 1_000, "k1", "ndjson.zst", now - 10_000).await.unwrap();
    let exported =
        storage.start_manifest(&unique_room("exported"), 2_000, "k2", "ndjson.zst", now - 20_000).await.unwrap();
    storage.mark_exported(exported.id, 1, 10, "s2", now - 19_000).await.unwrap();
    let deleting =
        storage.start_manifest(&unique_room("deleting"), 3_000, "k3", "ndjson.zst", now - 5_000).await.unwrap();
    storage.mark_exported(deleting.id, 1, 10, "s3", now - 4_000).await.unwrap();
    storage.mark_deleting(deleting.id).await.unwrap();
    let failed = storage.start_manifest(&unique_room("failed"), 4_000, "k4", "ndjson.zst", now - 30_000).await.unwrap();
    storage.mark_failed(failed.id, "boom").await.unwrap();
    let deleted =
        storage.start_manifest(&unique_room("deleted"), 5_000, "k5", "ndjson.zst", now - 40_000).await.unwrap();
    storage.mark_exported(deleted.id, 1, 10, "s5", now - 39_000).await.unwrap();
    storage.mark_deleting(deleted.id).await.unwrap();
    storage.mark_deleted(deleted.id, now - 38_000).await.unwrap();

    let status = service.status(&archive_cfg(true, true, false, ArchiveBackend::S3)).await.expect("status");
    assert!(status.enabled);
    assert!(status.dry_run);
    assert!(!status.http_trigger_enabled);
    assert_eq!(status.backend, "s3");
    assert_eq!(status.pending_manifests, 3, "exporting + exported + deleting");
    assert_eq!(status.failed_manifests, 1);
    assert_eq!(status.manifest_counts.exporting + status.manifest_counts.exported + status.manifest_counts.deleting, 3);
    assert_eq!(status.manifest_counts.exporting, 1);
    assert_eq!(status.manifest_counts.exported, 1);
    assert_eq!(status.manifest_counts.deleting, 1);
    assert_eq!(status.manifest_counts.deleted, 1);
    assert_eq!(status.manifest_counts.failed, 1);
    assert!(status.lag_seconds >= 9.0, "oldest active manifest is ~10s old, got {}", status.lag_seconds);
    assert!(status.lag_seconds < 120.0, "lag must not count terminal manifests, got {}", status.lag_seconds);
}

#[tokio::test]
async fn manifest_and_list_manifests_paginate_and_clamp_limit() {
    let pool = super::db_tests::test_pool().await;
    let service = build_service(&pool);
    let storage = EventArchiveStorage::new(&pool);
    let room1 = unique_room("page1");
    let room2 = unique_room("page2");
    let room3 = unique_room("page3");

    let m1 = storage.start_manifest(&room1, 1_000, "k1", "ndjson.zst", 100).await.unwrap();
    let m2 = storage.start_manifest(&room2, 2_000, "k2", "ndjson.zst", 200).await.unwrap();
    storage.mark_failed(m2.id, "boom").await.unwrap();
    let m3 = storage.start_manifest(&room3, 3_000, "k3", "ndjson.zst", 300).await.unwrap();

    let found = service.manifest(m2.id).await.expect("manifest lookup").expect("manifest exists");
    assert_eq!(found.id, m2.id);
    assert_eq!(found.status, "failed");
    assert!(service.manifest(i64::MAX).await.expect("manifest lookup").is_none());

    // 首页：id DESC，total 不受游标影响，满页时给出下一页游标。
    let first = service.list_manifests(None, None, None, 2).await.expect("first page");
    assert_eq!(first.manifests.iter().map(|row| row.id).collect::<Vec<_>>(), vec![m3.id, m2.id]);
    assert_eq!(first.total, 3);
    assert_eq!(first.next_batch, Some(m2.id.to_string()));

    // 次页从首页最后一条继续，不足一页时 next_batch 为 None。
    let second = service.list_manifests(None, None, Some(m2.id), 2).await.expect("second page");
    assert_eq!(second.manifests.iter().map(|row| row.id).collect::<Vec<_>>(), vec![m1.id]);
    assert_eq!(second.total, 3);
    assert_eq!(second.next_batch, None);

    // 过滤：房间 + 状态，total 跟随过滤条件。
    let by_room = service.list_manifests(Some(&room2), None, None, 50).await.expect("by room");
    assert_eq!(by_room.manifests.iter().map(|row| row.id).collect::<Vec<_>>(), vec![m2.id]);
    assert_eq!(by_room.total, 1);
    let by_status = service.list_manifests(None, Some("failed"), None, 50).await.expect("by status");
    assert_eq!(by_status.manifests.iter().map(|row| row.id).collect::<Vec<_>>(), vec![m2.id]);
    assert_eq!(by_status.total, 1);

    // limit 收敛：0 被夹到 1，满页仍提供游标。
    let clamped = service.list_manifests(None, None, None, 0).await.expect("clamped limit");
    assert_eq!(clamped.manifests.len(), 1);
    assert_eq!(clamped.manifests[0].id, m3.id);
    assert_eq!(clamped.total, 3);
    assert_eq!(clamped.next_batch, Some(m3.id.to_string()));
}

#[tokio::test]
async fn run_archive_cycle_rejects_reentry_while_lock_is_held() {
    let pool = super::db_tests::test_pool().await;
    let service = build_service(&pool);

    let guard = service.cycle_lock.lock().await;
    // 持锁期间：已启用配置必须 fail closed 返回 Busy。
    let enabled = cycle_config(archive_cfg(true, true, false, ArchiveBackend::Local));
    let busy = service.run_archive_cycle(&enabled).await;
    assert!(matches!(busy, Err(ArchiveError::Busy)), "concurrent cycle must be rejected");
    assert!(busy.unwrap_err().to_string().contains("already running"));

    // 未启用配置仍是纯 no-op，不参与互斥，直接返回默认摘要。
    let disabled = cycle_config(archive_cfg(false, true, false, ArchiveBackend::Local));
    let summary = service.run_archive_cycle(&disabled).await.expect("disabled cycle ignores lock");
    assert!(summary.dry_run);
    assert_eq!(summary.processed_rooms, 0);
    assert_eq!(summary.exported_rows, 0);
    assert_eq!(summary.deleted_rows, 0);
    assert_eq!(summary.failed_rooms, 0);

    // 释放锁后同一配置可正常进入。
    drop(guard);
    let summary = service.run_archive_cycle(&enabled).await.expect("cycle after lock release");
    assert!(summary.dry_run);
    assert_eq!(summary.processed_rooms, 0);
}
