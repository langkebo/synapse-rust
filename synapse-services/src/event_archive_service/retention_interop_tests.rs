use std::sync::Arc;

use sqlx::PgPool;
use synapse_common::config::{ArchiveConfig, RetentionConfig};
use synapse_common::current_timestamp_millis;
use synapse_common::metrics::MetricsCollector;
use synapse_storage::archive::EventArchiveStorage;
use synapse_storage::audit::AuditEventStorage;
use synapse_storage::media::chunked_upload::ChunkedUploadStorage;
use synapse_storage::retention::RetentionStorage;

use super::db_tests::{ensure_room, event_ids, insert_event, manifests_for_room, test_pool};
use super::sink::LocalDirSink;
use super::EventArchiveService;
use crate::retention_service::RetentionService;

const MAX_LIFETIME_MS: i64 = 30_000;

fn unique_room(label: &str) -> String {
    format!("!arch_int_{label}_{}:test.com", uuid::Uuid::new_v4().simple())
}

fn unique_event(label: &str) -> String {
    format!("$arch_int_{label}_{}:test.com", uuid::Uuid::new_v4().simple())
}

fn config(enabled: bool, local_dir: &std::path::Path) -> RetentionConfig {
    RetentionConfig {
        archive: ArchiveConfig {
            enabled,
            dry_run: false,
            batch_size: 10,
            local_dir: local_dir.to_string_lossy().into_owned(),
            max_rooms_per_cycle: 10,
            ..ArchiveConfig::default()
        },
        ..RetentionConfig::default()
    }
}

struct Services {
    archive: EventArchiveService,
    retention: RetentionService,
}

fn build_services(pool: &Arc<PgPool>, local_dir: &std::path::Path) -> Services {
    let metrics = Arc::new(MetricsCollector::new());
    let retention_storage = Arc::new(RetentionStorage::new(pool));
    let archive = EventArchiveService::new(
        Arc::new(EventArchiveStorage::new(pool)),
        retention_storage.clone(),
        Arc::new(LocalDirSink::new(local_dir)),
        &metrics,
    );
    let retention = RetentionService::new(
        retention_storage,
        Arc::new(ChunkedUploadStorage::new(pool)),
        &metrics,
        Arc::new(AuditEventStorage::new(pool)),
    );
    Services { archive, retention }
}

#[tokio::test]
async fn archive_enabled_cycle_skips_retention_event_deletion_and_does_not_double_delete() {
    let pool = test_pool().await;
    let room_id = unique_room("double");
    ensure_room(&pool, &room_id, MAX_LIFETIME_MS).await;
    let now = current_timestamp_millis();
    let old1 = unique_event("old1");
    let old2 = unique_event("old2");
    let recent = unique_event("recent");
    insert_event(&pool, &old1, &room_id, now - 3_600_000).await;
    insert_event(&pool, &old2, &room_id, now - 3_600_000).await;
    insert_event(&pool, &recent, &room_id, now - 10_000).await;

    let dir = tempfile::tempdir().expect("tempdir");
    let services = build_services(&pool, dir.path());
    let config = config(true, dir.path());

    let cycle = services.archive.run_archive_cycle(&config).await.expect("archive cycle");
    assert_eq!(cycle.processed_rooms, 1);
    assert_eq!(cycle.exported_rows, 2);
    assert_eq!(cycle.deleted_rows, 2);
    assert_eq!(cycle.failed_rooms, 0);
    assert_eq!(event_ids(&pool, &room_id).await, vec![recent.clone()]);

    let lifecycle = services.retention.run_data_lifecycle_cycle_no_beacons(&config).await;
    assert_eq!(lifecycle.expired_events_deleted, 0, "retention must not delete events while archive is enabled");
    assert_eq!(lifecycle.failed_tasks, 0);
    assert_eq!(event_ids(&pool, &room_id).await, vec![recent]);

    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1, "lifecycle must not create archive manifests");
    assert_eq!(manifests[0].status, "deleted");
    assert_eq!(manifests[0].row_count, 2);
}

#[tokio::test]
async fn archive_enabled_retention_does_not_direct_delete_unarchived_rooms() {
    let pool = test_pool().await;
    let room_id = unique_room("unarchived");
    ensure_room(&pool, &room_id, MAX_LIFETIME_MS).await;
    let old = unique_event("old");
    insert_event(&pool, &old, &room_id, current_timestamp_millis() - 3_600_000).await;

    let dir = tempfile::tempdir().expect("tempdir");
    let services = build_services(&pool, dir.path());
    let config = config(true, dir.path());

    let first_lifecycle = services.retention.run_data_lifecycle_cycle_no_beacons(&config).await;
    assert_eq!(first_lifecycle.expired_events_deleted, 0);
    assert_eq!(first_lifecycle.failed_tasks, 0);
    assert_eq!(event_ids(&pool, &room_id).await, vec![old.clone()]);
    assert!(manifests_for_room(&pool, &room_id).await.is_empty());

    let cycle = services.archive.run_archive_cycle(&config).await.expect("archive cycle");
    assert_eq!(cycle.deleted_rows, 1);
    assert!(event_ids(&pool, &room_id).await.is_empty());
    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0].status, "deleted");

    let second_lifecycle = services.retention.run_data_lifecycle_cycle_no_beacons(&config).await;
    assert_eq!(second_lifecycle.expired_events_deleted, 0);
    assert_eq!(manifests_for_room(&pool, &room_id).await.len(), 1);
}

#[tokio::test]
async fn archive_disabled_retention_cleanup_behavior_is_unchanged() {
    let pool = test_pool().await;
    let room_id = unique_room("disabled");
    ensure_room(&pool, &room_id, MAX_LIFETIME_MS).await;
    insert_event(&pool, &unique_event("old"), &room_id, current_timestamp_millis() - 3_600_000).await;

    let dir = tempfile::tempdir().expect("tempdir");
    let services = build_services(&pool, dir.path());
    let config = config(false, dir.path());

    let lifecycle = services.retention.run_data_lifecycle_cycle_no_beacons(&config).await;
    assert_eq!(lifecycle.expired_events_deleted, 1);
    assert_eq!(lifecycle.failed_tasks, 0);
    assert!(event_ids(&pool, &room_id).await.is_empty());
    assert!(manifests_for_room(&pool, &room_id).await.is_empty());
}
