use std::io::Cursor;
use std::sync::Arc;

use sqlx::PgPool;
use synapse_common::config::{ArchiveBackend, ArchiveConfig, RetentionConfig, S3ArchiveConfig};
use synapse_common::current_timestamp_millis;
use synapse_common::metrics::MetricsCollector;
use synapse_storage::archive::EventArchiveStorage;
use synapse_storage::retention::RetentionStorage;

use super::super::db_tests::{ensure_room, event_ids, insert_event, manifests_for_room, test_pool};
use super::super::{sha256_hex, ArchiveSink, EventArchiveService};
use super::test_support::MockS3;

const MAX_LIFETIME_MS: i64 = 30_000;

fn unique_room(label: &str) -> String {
    format!("!arch_s3_{label}_{}:test.com", uuid::Uuid::new_v4().simple())
}

fn unique_event(label: &str) -> String {
    format!("$arch_s3_{label}_{}:test.com", uuid::Uuid::new_v4().simple())
}

async fn seed_room(pool: &PgPool, label: &str) -> (String, Vec<String>, String) {
    let room_id = unique_room(label);
    ensure_room(pool, &room_id, MAX_LIFETIME_MS).await;
    let now = current_timestamp_millis();
    let old1 = unique_event(&format!("{label}_old1"));
    let old2 = unique_event(&format!("{label}_old2"));
    let recent = unique_event(&format!("{label}_recent"));
    insert_event(pool, &old1, &room_id, now - 3_600_000).await;
    insert_event(pool, &old2, &room_id, now - 3_600_000).await;
    insert_event(pool, &recent, &room_id, now - 10_000).await;
    (room_id, vec![old1, old2], recent)
}

fn build_service(pool: &Arc<PgPool>, sink: Arc<dyn ArchiveSink>) -> EventArchiveService {
    let metrics = Arc::new(MetricsCollector::new());
    EventArchiveService::new(
        Arc::new(EventArchiveStorage::new(pool)),
        Arc::new(RetentionStorage::new(pool)),
        sink,
        &metrics,
    )
}

fn archive_config(s3: &S3ArchiveConfig) -> RetentionConfig {
    RetentionConfig {
        archive: ArchiveConfig {
            enabled: true,
            dry_run: false,
            http_trigger_enabled: false,
            batch_size: 10,
            local_dir: "unused-by-s3-sink".to_string(),
            max_rooms_per_cycle: 10,
            backend: ArchiveBackend::S3,
            s3: s3.clone(),
        },
        ..RetentionConfig::default()
    }
}

async fn assert_events_kept(pool: &PgPool, room_id: &str, old_events: &[String], recent: &str) {
    let remaining = event_ids(pool, room_id).await;
    assert_eq!(remaining.len(), old_events.len() + 1, "no archived events may be deleted on failure");
    assert!(remaining.contains(&recent.to_string()));
    for event_id in old_events {
        assert!(remaining.contains(event_id), "event {event_id} must remain");
    }
}

#[tokio::test]
async fn s3_pipeline_exports_verifies_and_finalizes_manifest() {
    let pool = test_pool().await;
    let (room_id, old_events, recent) = seed_room(&pool, "full").await;
    let mock = MockS3::start().await;
    let mut s3_config = mock.config();
    s3_config.prefix = "events/".to_string();
    let service = build_service(&pool, Arc::new(mock.sink(&s3_config)));
    let config = archive_config(&s3_config);

    let cycle = service.run_archive_cycle(&config).await.expect("archive cycle");
    assert_eq!(cycle.processed_rooms, 1);
    assert_eq!(cycle.exported_rows, 2);
    assert_eq!(cycle.deleted_rows, 2);
    assert_eq!(cycle.failed_rooms, 0, "archive cycle must succeed through S3 sink");
    assert_eq!(event_ids(&pool, &room_id).await, vec![recent.clone()]);

    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    let manifest = &manifests[0];
    assert_eq!(manifest.status, "deleted");
    assert_eq!(manifest.row_count, 2);
    assert!(manifest.bytes > 0);
    assert_eq!(manifest.checksum.len(), 64);

    let objects = mock.objects();
    assert_eq!(objects.len(), 1);
    let (object_path, bytes) = objects.iter().next().expect("stored object");
    assert!(object_path.starts_with("/test-bucket/events/"), "path={object_path}");
    assert!(object_path.ends_with(&format!("{}-{}.ndjson.zst", manifest.cutoff_ts, manifest.id)), "path={object_path}");
    assert_eq!(bytes.len() as i64, manifest.bytes);
    assert_eq!(sha256_hex(bytes), manifest.checksum);

    let decoded = zstd::stream::decode_all(Cursor::new(bytes)).expect("valid zstd object");
    let rows: Vec<serde_json::Value> = decoded
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).expect("valid ndjson row"))
        .collect();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["room_id"] == room_id.as_str()));
    let stored_ids: Vec<&str> = rows.iter().map(|row| row["event_id"].as_str().expect("event id")).collect();
    for event_id in &old_events {
        assert!(stored_ids.contains(&event_id.as_str()), "event {event_id} missing from archive object");
    }

    let methods: Vec<String> = mock.requests().into_iter().map(|request| request.method).collect();
    assert_eq!(methods.iter().filter(|method| method.as_str() == "PUT").count(), 1);
    assert_eq!(methods.iter().filter(|method| method.as_str() == "GET").count(), 1, "readback verification must GET");
    assert_eq!(
        methods.iter().filter(|method| method.as_str() == "DELETE").count(),
        0,
        "successful archive keeps object"
    );
    assert!(mock.aborted_uploads().is_empty());
}

#[tokio::test]
async fn s3_put_5xx_failure_keeps_events_and_fails_manifest() {
    let pool = test_pool().await;
    let (room_id, old_events, recent) = seed_room(&pool, "put5xx").await;
    let mock = MockS3::start().await;
    let mut s3_config = mock.config();
    s3_config.max_retries = 2;
    mock.fail_next_puts(&[503, 503, 503]);
    let service = build_service(&pool, Arc::new(mock.sink(&s3_config)));
    let config = archive_config(&s3_config);

    let cycle = service.run_archive_cycle(&config).await.expect("archive cycle");
    assert_eq!(cycle.failed_rooms, 1);
    assert_eq!(cycle.exported_rows, 0);
    assert_eq!(cycle.deleted_rows, 0);
    assert_events_kept(&pool, &room_id, &old_events, &recent).await;

    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0].status, "failed");
    assert!(manifests[0].error_message.as_deref().is_some_and(|message| !message.is_empty()));
    assert_eq!(mock.requests_matching("PUT").len(), 3);
    assert!(mock.objects().is_empty());
    assert!(mock.requests_matching("GET").is_empty(), "failed PUT must not advance to verification");
}

#[tokio::test]
async fn s3_put_timeout_keeps_events_and_fails_manifest() {
    let pool = test_pool().await;
    let (room_id, old_events, recent) = seed_room(&pool, "timeout").await;
    let mock = MockS3::start().await;
    let mut s3_config = mock.config();
    s3_config.request_timeout_secs = 1;
    s3_config.max_retries = 0;
    mock.set_put_delay_ms(1_500);
    let service = build_service(&pool, Arc::new(mock.sink(&s3_config)));
    let config = archive_config(&s3_config);

    let cycle = service.run_archive_cycle(&config).await.expect("archive cycle");
    assert_eq!(cycle.failed_rooms, 1);
    assert_eq!(cycle.deleted_rows, 0);
    assert_events_kept(&pool, &room_id, &old_events, &recent).await;

    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0].status, "failed");
    assert_eq!(mock.requests_matching("PUT").len(), 1);
    assert!(mock.requests_matching("GET").is_empty());
}

#[tokio::test]
async fn s3_tampered_get_fails_verification_and_cleans_residual_object() {
    let pool = test_pool().await;
    let (room_id, old_events, recent) = seed_room(&pool, "tamper").await;
    let mock = MockS3::start().await;
    mock.set_tamper_get(true);
    let s3_config = mock.config();
    let service = build_service(&pool, Arc::new(mock.sink(&s3_config)));
    let config = archive_config(&s3_config);

    let cycle = service.run_archive_cycle(&config).await.expect("archive cycle");
    assert_eq!(cycle.failed_rooms, 1);
    assert_eq!(cycle.deleted_rows, 0);
    assert_events_kept(&pool, &room_id, &old_events, &recent).await;

    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0].status, "failed");
    let message = manifests[0].error_message.as_deref().unwrap_or_default();
    assert!(message.contains("mismatch"), "unexpected verification error: {message}");
    assert_eq!(mock.requests_matching("DELETE").len(), 1, "residual object must be cleaned up");
    assert!(mock.objects().is_empty());
}

#[tokio::test]
async fn s3_cleanup_delete_failure_keeps_events_and_manifest_failed() {
    let pool = test_pool().await;
    let (room_id, old_events, recent) = seed_room(&pool, "delfail").await;
    let mock = MockS3::start().await;
    mock.set_tamper_get(true);
    let mut s3_config = mock.config();
    s3_config.max_retries = 1;
    mock.fail_next_deletes(&[500, 500]);
    let service = build_service(&pool, Arc::new(mock.sink(&s3_config)));
    let config = archive_config(&s3_config);

    let cycle = service.run_archive_cycle(&config).await.expect("archive cycle");
    assert_eq!(cycle.failed_rooms, 1);
    assert_eq!(cycle.deleted_rows, 0);
    assert_events_kept(&pool, &room_id, &old_events, &recent).await;

    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0].status, "failed");
    let message = manifests[0].error_message.as_deref().unwrap_or_default();
    assert!(message.contains("mismatch"), "original verification error must be preserved: {message}");
    assert_eq!(mock.requests_matching("DELETE").len(), 2, "cleanup delete retried before giving up");
    assert_eq!(mock.objects().len(), 1, "residual object remains after failed cleanup delete");
}
