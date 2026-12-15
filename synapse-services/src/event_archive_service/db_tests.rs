use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use sqlx::PgPool;
use synapse_common::config::{ArchiveConfig, RetentionConfig};
use synapse_common::current_timestamp_millis;
use synapse_common::metrics::MetricsCollector;
use synapse_storage::archive::{ArchiveEventRow, ArchiveManifest, EventArchiveStorage};
use synapse_storage::retention::RetentionStorage;

use super::sink::{ArchiveSink, ArchiveSinkHead, ArchiveSinkReceipt, LocalDirSink};
use super::ARCHIVE_FORMAT;
use super::{retention_cutoff_ts, sha256_hex, ArchiveCycleSummary, ArchiveError, EventArchiveService};

const MAX_LIFETIME_MS: i64 = 1_800_000;

fn unique_room(label: &str) -> String {
    format!("!arch_{label}_{}:test.com", uuid::Uuid::new_v4().simple())
}
fn unique_event(label: &str) -> String {
    format!("$arch_{label}_{}:test.com", uuid::Uuid::new_v4().simple())
}

fn archive_cfg(enabled: bool, dry_run: bool, batch_size: usize) -> ArchiveConfig {
    ArchiveConfig {
        enabled,
        dry_run,
        batch_size,
        local_dir: "unused-by-explicit-sink".to_string(),
        max_rooms_per_cycle: 10,
        ..ArchiveConfig::default()
    }
}
fn cycle_config(archive: ArchiveConfig) -> RetentionConfig {
    RetentionConfig { archive, ..RetentionConfig::default() }
}

pub(super) async fn test_pool() -> Arc<PgPool> {
    crate::test_utils::prepare_isolated_test_pool().await.expect("prepare isolated test pool")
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

pub(super) async fn ensure_room(pool: &PgPool, room_id: &str, max_lifetime: i64) {
    sqlx::query("INSERT INTO rooms (room_id, creator, created_ts) VALUES ($1, $2, $3)")
        .bind(room_id)
        .bind("test_creator")
        .bind(current_timestamp_millis())
        .execute(pool)
        .await
        .expect("insert test room");
    sqlx::query(
        r#"INSERT INTO room_retention_policies (
               room_id, max_lifetime, min_lifetime, is_expire_on_clients, is_server_default, created_ts, updated_ts
           ) VALUES ($1, $2, 0, FALSE, FALSE, $3, $3)
           ON CONFLICT (room_id) DO UPDATE SET max_lifetime = EXCLUDED.max_lifetime"#,
    )
    .bind(room_id)
    .bind(max_lifetime)
    .bind(current_timestamp_millis())
    .execute(pool)
    .await
    .expect("insert room retention policy");
}

pub(super) async fn insert_event(pool: &PgPool, event_id: &str, room_id: &str, ts: i64) {
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts)
           VALUES ($1, $2, '@sender:test.com', 'm.room.message', '{"body":"old"}'::jsonb, $3)"#,
    )
    .bind(event_id)
    .bind(room_id)
    .bind(ts)
    .execute(pool)
    .await
    .expect("insert test event");
}

async fn event_count(pool: &PgPool, room_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE room_id = $1")
        .bind(room_id)
        .fetch_one(pool)
        .await
        .expect("count events")
}
pub(super) async fn event_ids(pool: &PgPool, room_id: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT event_id FROM events WHERE room_id = $1 ORDER BY event_id")
        .bind(room_id)
        .fetch_all(pool)
        .await
        .expect("list event ids")
}

pub(super) async fn manifests_for_room(pool: &PgPool, room_id: &str) -> Vec<ArchiveManifest> {
    sqlx::query_as::<_, ArchiveManifest>(
        r#"SELECT id, room_id, cutoff_ts, object_key, format, row_count, bytes, checksum,
                  status, started_ts, completed_ts, error_message
           FROM event_archive_manifests WHERE room_id = $1 ORDER BY id"#,
    )
    .bind(room_id)
    .fetch_all(pool)
    .await
    .expect("list archive manifests")
}

#[derive(Default)]
struct FakeSink {
    objects: Mutex<HashMap<String, Vec<u8>>>,
    puts: AtomicUsize,
    gets: AtomicUsize,
    fail_put_substring: Mutex<Option<String>>,
    tamper_get: AtomicBool,
}

impl FakeSink {
    fn fail_puts_containing(&self, substring: &str) {
        *self.fail_put_substring.lock().expect("lock fail_put_substring") = Some(substring.to_string());
    }

    fn clear_put_failures(&self) {
        *self.fail_put_substring.lock().expect("lock fail_put_substring") = None;
    }

    fn insert_object(&self, key: &str, body: &[u8]) {
        self.objects.lock().expect("lock objects").insert(key.to_string(), body.to_vec());
    }
}

#[async_trait]
impl ArchiveSink for FakeSink {
    async fn put(&self, key: &str, body: &[u8]) -> Result<ArchiveSinkReceipt, ArchiveError> {
        self.puts.fetch_add(1, Ordering::SeqCst);
        let fail = self.fail_put_substring.lock().expect("lock fail_put_substring").clone();
        if fail.is_some_and(|substring| key.contains(&substring)) {
            return Err(ArchiveError::Sink("injected put failure".to_string()));
        }
        self.insert_object(key, body);
        Ok(ArchiveSinkReceipt { bytes: body.len() as i64, sha256: sha256_hex(body) })
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>, ArchiveError> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        let mut data = self
            .objects
            .lock()
            .expect("lock objects")
            .get(key)
            .cloned()
            .ok_or_else(|| ArchiveError::Sink(format!("missing object {key}")))?;
        if self.tamper_get.load(Ordering::SeqCst) {
            if let Some(last) = data.last_mut() {
                *last ^= 0xFF;
            }
        }
        Ok(data)
    }

    async fn delete(&self, key: &str) -> Result<(), ArchiveError> {
        self.objects.lock().expect("lock objects").remove(key);
        Ok(())
    }

    async fn head(&self, key: &str) -> Result<Option<ArchiveSinkHead>, ArchiveError> {
        Ok(self.objects.lock().expect("lock objects").get(key).map(|data| ArchiveSinkHead { bytes: data.len() as i64 }))
    }
}

fn decode_archive_rows(body: &[u8]) -> Vec<ArchiveEventRow> {
    let decoded = zstd::stream::decode_all(Cursor::new(body)).expect("valid zstd object");
    decoded
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice::<ArchiveEventRow>(line).expect("valid ndjson row"))
        .collect()
}

fn archive_row(event_id: &str, room_id: &str, ts: i64) -> ArchiveEventRow {
    ArchiveEventRow {
        event_id: event_id.to_string(),
        room_id: room_id.to_string(),
        sender: "@sender:test.com".to_string(),
        event_type: "m.room.message".to_string(),
        state_key: None,
        content: serde_json::json!({"body": "old"}),
        origin_server_ts: ts,
        unsigned: None,
        redacts: None,
        is_redacted: None,
        redacted_at: None,
        redacted_by: None,
    }
}

fn encode_rows(rows: &[ArchiveEventRow]) -> Vec<u8> {
    let mut ndjson = Vec::new();
    for row in rows {
        ndjson.extend_from_slice(&serde_json::to_vec(row).expect("serialize archive row"));
        ndjson.push(b'\n');
    }
    zstd::stream::encode_all(Cursor::new(ndjson), 3).expect("encode zstd")
}

#[test]
fn retention_cutoff_saturates_at_i64_min() {
    assert_eq!(retention_cutoff_ts(10, 3), 7);
    assert_eq!(retention_cutoff_ts(i64::MIN, 1), i64::MIN);
}

#[tokio::test]
async fn disabled_archive_cycle_has_no_side_effects() {
    let pool = test_pool().await;
    let sink = Arc::new(FakeSink::default());
    let service = build_service(&pool, sink.clone());
    let room_id = unique_room("disabled");
    ensure_room(&pool, &room_id, MAX_LIFETIME_MS).await;
    insert_event(&pool, &unique_event("old"), &room_id, current_timestamp_millis() - 7_200_000).await;

    let config = cycle_config(archive_cfg(false, false, 10));
    let summary = service.run_archive_cycle(&config).await.expect("disabled cycle");
    assert_eq!(summary, ArchiveCycleSummary::default());
    assert_eq!(event_count(&pool, &room_id).await, 1, "disabled archive must not delete events");
    assert!(manifests_for_room(&pool, &room_id).await.is_empty());
    assert_eq!(sink.puts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn dry_run_counts_candidates_and_writes_nothing() {
    let pool = test_pool().await;
    let sink = Arc::new(FakeSink::default());
    let service = build_service(&pool, sink.clone());
    let room_id = unique_room("dryrun");
    ensure_room(&pool, &room_id, 1_000).await;
    insert_event(&pool, &unique_event("old1"), &room_id, 1_000).await;
    insert_event(&pool, &unique_event("old2"), &room_id, 2_000).await;
    insert_event(&pool, &unique_event("recent"), &room_id, 9_999_500).await;

    let config = archive_cfg(true, true, 10);
    let outcome = service.archive_room(&room_id, &config, 10_000_000).await.expect("dry run");
    assert!(outcome.dry_run);
    assert!(!outcome.skipped);
    assert_eq!(outcome.candidate_rows, 2);
    assert_eq!(outcome.exported_rows, 0);
    assert_eq!(outcome.deleted_rows, 0);
    assert_eq!(event_count(&pool, &room_id).await, 3);
    assert!(manifests_for_room(&pool, &room_id).await.is_empty());
    assert_eq!(sink.puts.load(Ordering::SeqCst), 0);

    let no_policy_room = unique_room("nopolicy");
    let skipped = service.archive_room(&no_policy_room, &config, 10_000_000).await.expect("skipped");
    assert!(skipped.skipped);

    let invalid = service.archive_room(&room_id, &archive_cfg(true, true, 0), 10_000_000).await;
    assert!(matches!(invalid, Err(ArchiveError::Config(_))));
}

#[tokio::test]
async fn export_verify_delete_with_local_sink_is_idempotent() {
    let pool = test_pool().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let sink = Arc::new(LocalDirSink::new(dir.path()));
    let service = build_service(&pool, sink.clone());
    let room_id = unique_room("success");
    ensure_room(&pool, &room_id, 1_000).await;
    let old1 = unique_event("old1");
    let old2 = unique_event("old2");
    let old3 = unique_event("old3");
    let recent = unique_event("recent");
    insert_event(&pool, &old1, &room_id, 1_000).await;
    insert_event(&pool, &old2, &room_id, 2_000).await;
    insert_event(&pool, &old3, &room_id, 2_000).await;
    insert_event(&pool, &recent, &room_id, 9_999_500).await;

    let config = archive_cfg(true, false, 2);
    let now = 10_000_000;
    let outcome = service.archive_room(&room_id, &config, now).await.expect("archive room");
    assert!(!outcome.skipped);
    assert_eq!(outcome.candidate_rows, 3);
    assert_eq!(outcome.exported_rows, 3);
    assert_eq!(outcome.deleted_rows, 3);
    assert!(outcome.exported_bytes > 0);
    assert_eq!(event_ids(&pool, &room_id).await, vec![recent.clone()]);

    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    let manifest = &manifests[0];
    assert_eq!(manifest.status, "deleted");
    assert_eq!(manifest.row_count, 3);
    assert_eq!(manifest.bytes as u64, outcome.exported_bytes);
    assert_eq!(manifest.checksum.len(), 64);
    assert_eq!(manifest.completed_ts, Some(now));
    assert_eq!(manifest.format, "ndjson.zst");
    let cutoff = retention_cutoff_ts(now, 1_000);
    assert_eq!(manifest.object_key, format!("{room_id}/{cutoff}-{}.ndjson.zst", manifest.id));

    let body = sink.get(&manifest.object_key).await.expect("stored object");
    assert_eq!(body.len() as i64, manifest.bytes);
    assert_eq!(sha256_hex(&body), manifest.checksum);
    let rows = decode_archive_rows(&body);
    let mut archived_ids: Vec<String> = rows.iter().map(|row| row.event_id.clone()).collect();
    archived_ids.sort();
    let mut expected_ids = vec![old1, old2, old3];
    expected_ids.sort();
    assert_eq!(archived_ids, expected_ids);
    assert!(rows.iter().all(|row| row.room_id == room_id));

    // Re-running on the same room has zero candidates: no object is created,
    // and the manifest still transitions to `deleted` (no dangling active row).
    let second = service.archive_room(&room_id, &config, now).await.expect("second run");
    assert_eq!(second.candidate_rows, 0);
    assert_eq!(second.exported_rows, 0);
    assert_eq!(second.deleted_rows, 0);
    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 2);
    assert_eq!(manifests[1].status, "deleted");
    assert_eq!(manifests[1].row_count, 0);
    assert_eq!(manifests[1].bytes, 0);
    assert_eq!(manifests[1].checksum, "");
    assert!(sink.get(&manifests[1].object_key).await.is_err(), "zero-row export must not create an object");
    let stored_files = std::fs::read_dir(dir.path().join(&room_id)).expect("room dir").count();
    assert_eq!(stored_files, 1, "idempotent rerun must not leave extra objects or temp files");
    assert_eq!(event_ids(&pool, &room_id).await, vec![recent]);
}

#[tokio::test]
async fn sink_failure_marks_failed_without_deleting_and_retry_succeeds() {
    let pool = test_pool().await;
    let sink = Arc::new(FakeSink::default());
    let service = build_service(&pool, sink.clone());
    let room_id = unique_room("putfail");
    ensure_room(&pool, &room_id, 1_000).await;
    let old1 = unique_event("old1");
    let old2 = unique_event("old2");
    insert_event(&pool, &old1, &room_id, 1_000).await;
    insert_event(&pool, &old2, &room_id, 2_000).await;
    sink.fail_puts_containing(&room_id);

    let config = archive_cfg(true, false, 10);
    let now = 10_000_000;
    let result = service.archive_room(&room_id, &config, now).await;
    assert!(matches!(result, Err(ArchiveError::Sink(_))), "expected injected sink failure");
    assert_eq!(event_count(&pool, &room_id).await, 2, "failed export must not delete events");
    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0].status, "failed");
    assert!(manifests[0].error_message.as_deref().is_some_and(|msg| msg.contains("injected put failure")));
    let pending = EventArchiveStorage::new(&pool).pending_manifests(10).await.expect("pending manifests");
    assert!(pending.is_empty(), "failed manifest must release the active slot");

    sink.clear_put_failures();
    let outcome = service.archive_room(&room_id, &config, now).await.expect("retry archive");
    assert_eq!(outcome.exported_rows, 2);
    assert_eq!(outcome.deleted_rows, 2);
    assert_eq!(event_count(&pool, &room_id).await, 0);
    let statuses: Vec<String> =
        manifests_for_room(&pool, &room_id).await.into_iter().map(|manifest| manifest.status).collect();
    assert_eq!(statuses, vec!["failed".to_string(), "deleted".to_string()]);
}

#[tokio::test]
async fn verification_failure_does_not_delete_events() {
    let pool = test_pool().await;
    let sink = Arc::new(FakeSink::default());
    let service = build_service(&pool, sink.clone());
    let room_id = unique_room("verifyfail");
    ensure_room(&pool, &room_id, 1_000).await;
    insert_event(&pool, &unique_event("old1"), &room_id, 1_000).await;
    insert_event(&pool, &unique_event("old2"), &room_id, 2_000).await;
    sink.tamper_get.store(true, Ordering::SeqCst);

    let config = archive_cfg(true, false, 10);
    let now = 10_000_000;
    let result = service.archive_room(&room_id, &config, now).await;
    assert!(matches!(result, Err(ArchiveError::Verification(_))), "tampered read must fail verification");
    assert_eq!(event_count(&pool, &room_id).await, 2, "verification failure must fail closed");
    assert!(sink.gets.load(Ordering::SeqCst) >= 1);
    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0].status, "failed");
    assert!(manifests[0].completed_ts.is_none());

    sink.tamper_get.store(false, Ordering::SeqCst);
    let outcome = service.archive_room(&room_id, &config, now).await.expect("retry after verification failure");
    assert_eq!(outcome.deleted_rows, 2);
    assert_eq!(event_count(&pool, &room_id).await, 0);
}

#[tokio::test]
async fn single_room_failure_is_isolated_in_cycle() {
    let pool = test_pool().await;
    let sink = Arc::new(FakeSink::default());
    let service = build_service(&pool, sink.clone());
    let fail_room = unique_room("a_fail");
    let ok_room = unique_room("b_ok");
    let now = current_timestamp_millis();
    for room_id in [&fail_room, &ok_room] {
        ensure_room(&pool, room_id, MAX_LIFETIME_MS).await;
        insert_event(&pool, &unique_event("old"), room_id, now - 7_200_000).await;
        insert_event(&pool, &unique_event("recent"), room_id, now - 60_000).await;
    }
    sink.fail_puts_containing(&fail_room);

    let config = cycle_config(archive_cfg(true, false, 10));
    let summary = service.run_archive_cycle(&config).await.expect("cycle");
    assert_eq!(summary.processed_rooms, 2);
    assert_eq!(summary.failed_rooms, 1);
    assert_eq!(summary.exported_rows, 1);
    assert_eq!(summary.deleted_rows, 1);
    assert!(summary.exported_bytes > 0);

    assert_eq!(event_count(&pool, &fail_room).await, 2, "failed room keeps all events");
    let failed_manifests = manifests_for_room(&pool, &fail_room).await;
    assert_eq!(failed_manifests.len(), 1);
    assert_eq!(failed_manifests[0].status, "failed");
    assert_eq!(event_count(&pool, &ok_room).await, 1, "healthy room is archived and pruned");
    let ok_manifests = manifests_for_room(&pool, &ok_room).await;
    assert_eq!(ok_manifests.len(), 1);
    assert_eq!(ok_manifests[0].status, "deleted");
}

#[tokio::test]
async fn resume_exporting_manifest_reexports_and_overwrites_partial_object() {
    let pool = test_pool().await;
    let sink = Arc::new(FakeSink::default());
    let service = build_service(&pool, sink.clone());
    let storage = EventArchiveStorage::new(&pool);
    let room_id = unique_room("resume_exp");
    let now = current_timestamp_millis();
    let cutoff = now - MAX_LIFETIME_MS;
    ensure_room(&pool, &room_id, MAX_LIFETIME_MS).await;
    for idx in 0..3 {
        insert_event(&pool, &unique_event(&format!("old{idx}")), &room_id, now - 7_200_000 + idx).await;
    }
    let recent = unique_event("recent");
    insert_event(&pool, &recent, &room_id, now - 60_000).await;

    let key = format!("{room_id}/{cutoff}-interrupted.ndjson.zst");
    sink.insert_object(&key, b"partial interrupted upload");
    let manifest =
        storage.start_manifest(&room_id, cutoff, &key, ARCHIVE_FORMAT, now - 5_000).await.expect("start manifest");
    assert_eq!(manifest.status, "exporting");

    let config = cycle_config(archive_cfg(true, false, 2));
    let summary = service.run_archive_cycle(&config).await.expect("resume cycle");
    assert_eq!(summary.processed_rooms, 1);
    assert_eq!(summary.failed_rooms, 0);
    assert_eq!(summary.exported_rows, 3);
    assert_eq!(summary.deleted_rows, 3);
    assert_eq!(event_ids(&pool, &room_id).await, vec![recent]);

    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0].status, "deleted");
    assert_eq!(manifests[0].row_count, 3);
    let body = sink.get(&key).await.expect("overwritten object");
    assert_eq!(body.len() as i64, manifests[0].bytes);
    assert_eq!(sha256_hex(&body), manifests[0].checksum);
    assert_eq!(decode_archive_rows(&body).len(), 3, "resume must not duplicate rows from the partial object");
}

#[tokio::test]
async fn resume_exported_manifest_verifies_then_deletes() {
    let pool = test_pool().await;
    let sink = Arc::new(FakeSink::default());
    let service = build_service(&pool, sink.clone());
    let storage = EventArchiveStorage::new(&pool);
    let room_id = unique_room("resume_done");
    let now = current_timestamp_millis();
    let cutoff = now - MAX_LIFETIME_MS;
    ensure_room(&pool, &room_id, MAX_LIFETIME_MS).await;
    let old1 = unique_event("old1");
    let old2 = unique_event("old2");
    let recent = unique_event("recent");
    insert_event(&pool, &old1, &room_id, now - 7_200_000).await;
    insert_event(&pool, &old2, &room_id, now - 7_200_000 + 1).await;
    insert_event(&pool, &recent, &room_id, now - 60_000).await;

    let rows = vec![archive_row(&old1, &room_id, now - 7_200_000), archive_row(&old2, &room_id, now - 7_200_000 + 1)];
    let mut rows = rows;
    rows.sort_by(|a, b| a.origin_server_ts.cmp(&b.origin_server_ts).then(a.event_id.cmp(&b.event_id)));
    let body = encode_rows(&rows);
    let key = format!("{room_id}/{cutoff}-ready.ndjson.zst");
    sink.insert_object(&key, &body);
    let manifest =
        storage.start_manifest(&room_id, cutoff, &key, ARCHIVE_FORMAT, now - 5_000).await.expect("start manifest");
    storage
        .mark_exported(manifest.id, 2, body.len() as i64, &sha256_hex(&body), now - 4_000)
        .await
        .expect("mark exported");

    let config = cycle_config(archive_cfg(true, false, 10));
    let summary = service.run_archive_cycle(&config).await.expect("resume exported cycle");
    assert_eq!(summary.processed_rooms, 1);
    assert_eq!(summary.failed_rooms, 0);
    assert_eq!(summary.exported_rows, 2);
    assert_eq!(summary.deleted_rows, 2);
    assert_eq!(event_ids(&pool, &room_id).await, vec![recent]);
    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests[0].status, "deleted");
    assert!(manifests[0].completed_ts.is_some());
    assert_eq!(sink.get(&key).await.expect("object kept"), body);
}

#[tokio::test]
async fn resume_exported_manifest_with_missing_object_fails_closed() {
    let pool = test_pool().await;
    let sink = Arc::new(FakeSink::default());
    let service = build_service(&pool, sink.clone());
    let storage = EventArchiveStorage::new(&pool);
    let room_id = unique_room("resume_missing");
    let now = current_timestamp_millis();
    let cutoff = now - MAX_LIFETIME_MS;
    ensure_room(&pool, &room_id, MAX_LIFETIME_MS).await;
    insert_event(&pool, &unique_event("old"), &room_id, now - 7_200_000).await;

    let key = format!("{room_id}/{cutoff}-missing.ndjson.zst");
    let manifest =
        storage.start_manifest(&room_id, cutoff, &key, ARCHIVE_FORMAT, now - 5_000).await.expect("start manifest");
    storage.mark_exported(manifest.id, 1, 10, "deadbeef", now - 4_000).await.expect("mark exported");

    let config = cycle_config(archive_cfg(true, false, 10));
    let summary = service.run_archive_cycle(&config).await.expect("resume exported cycle");
    assert_eq!(summary.processed_rooms, 1);
    assert_eq!(summary.failed_rooms, 1);
    assert_eq!(summary.deleted_rows, 0);
    assert_eq!(event_count(&pool, &room_id).await, 1, "events survive a failed verification");
    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests[0].status, "failed");
    assert!(manifests[0].error_message.as_deref().is_some_and(|msg| msg.contains("missing object")));
}

#[tokio::test]
async fn resume_deleting_manifest_finishes_delete_without_reverify() {
    let pool = test_pool().await;
    let sink = Arc::new(FakeSink::default());
    let service = build_service(&pool, sink.clone());
    let storage = EventArchiveStorage::new(&pool);
    let room_id = unique_room("resume_del");
    let now = current_timestamp_millis();
    let cutoff = now - MAX_LIFETIME_MS;
    ensure_room(&pool, &room_id, MAX_LIFETIME_MS).await;
    let old1 = unique_event("old1");
    let old2 = unique_event("old2");
    let recent = unique_event("recent");
    insert_event(&pool, &old1, &room_id, now - 7_200_000).await;
    insert_event(&pool, &old2, &room_id, now - 7_200_000 + 1).await;
    insert_event(&pool, &recent, &room_id, now - 60_000).await;

    let key = format!("{room_id}/{cutoff}-deleting.ndjson.zst");
    let manifest =
        storage.start_manifest(&room_id, cutoff, &key, ARCHIVE_FORMAT, now - 5_000).await.expect("start manifest");
    storage.mark_exported(manifest.id, 2, 128, "previously-verified", now - 4_000).await.expect("mark exported");
    storage.mark_deleting(manifest.id).await.expect("mark deleting");

    let config = cycle_config(archive_cfg(true, false, 10));
    let summary = service.run_archive_cycle(&config).await.expect("resume deleting cycle");
    assert_eq!(summary.processed_rooms, 1);
    assert_eq!(summary.failed_rooms, 0);
    assert_eq!(summary.deleted_rows, 2);
    assert_eq!(event_ids(&pool, &room_id).await, vec![recent]);
    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests[0].status, "deleted");
    assert_eq!(sink.gets.load(Ordering::SeqCst), 0, "deleting resume must not re-download the object");
}

#[tokio::test]
async fn active_manifest_skips_new_export() {
    let pool = test_pool().await;
    let sink = Arc::new(FakeSink::default());
    let service = build_service(&pool, sink.clone());
    let storage = EventArchiveStorage::new(&pool);
    let room_id = unique_room("active");
    let now = 10_000_000;
    ensure_room(&pool, &room_id, 1_000).await;
    insert_event(&pool, &unique_event("old"), &room_id, 1_000).await;
    let cutoff = retention_cutoff_ts(now, 1_000);
    let key = format!("{room_id}/{cutoff}-active.ndjson.zst");
    storage.start_manifest(&room_id, cutoff, &key, ARCHIVE_FORMAT, now - 1_000).await.expect("start active");

    let config = archive_cfg(true, false, 10);
    let outcome = service.archive_room(&room_id, &config, now).await.expect("archive skips active");
    assert!(outcome.skipped);
    assert_eq!(outcome.exported_rows, 0);
    assert_eq!(outcome.deleted_rows, 0);
    assert_eq!(event_count(&pool, &room_id).await, 1);
    let manifests = manifests_for_room(&pool, &room_id).await;
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0].status, "exporting");
    assert_eq!(sink.puts.load(Ordering::SeqCst), 0);
}
