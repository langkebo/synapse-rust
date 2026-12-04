use super::*;
use synapse_common::current_timestamp_millis;

// 12. get_processed_burns only reports rows that were actually burned.
#[tokio::test]
async fn test_get_processed_burns_requires_a_burn_log_entry() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@procvis_{suffix}:test.com");
    let room_id = format!("!procvis_{suffix}:test.com");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
    cleanup_burn_log(&pool, &user_id).await;

    let now = current_timestamp_millis();

    // Burned: logged and marked processed → must be reported.
    let burned_event = format!("$burned_{suffix}");
    let burned = storage
        .schedule_burn(&user_id, &room_id, &burned_event, now - 1_000)
        .await
        .expect("schedule_burn should succeed");
    storage.log_burned_event(&user_id, &room_id, &burned_event, now).await.expect("log_burned_event should succeed");
    storage.mark_burn_processed(burned.id).await.expect("mark_burn_processed should succeed");

    // Cancelled: `cancel_burn` also sets is_processed, but with no log entry.
    let cancelled_event = format!("$cancelled_{suffix}");
    storage
        .schedule_burn(&user_id, &room_id, &cancelled_event, now - 1_000)
        .await
        .expect("schedule_burn should succeed");
    storage.cancel_burn(&user_id, &room_id, &cancelled_event).await.expect("cancel_burn should succeed");

    // Fallen out of the retention window → filtered by min_delete_ts.
    let old_event = format!("$old_{suffix}");
    let old = storage
        .schedule_burn(&user_id, &room_id, &old_event, now - 60_000)
        .await
        .expect("schedule_burn should succeed");
    storage.log_burned_event(&user_id, &room_id, &old_event, now).await.expect("log_burned_event should succeed");
    storage.mark_burn_processed(old.id).await.expect("mark_burn_processed should succeed");

    let rows =
        storage.get_processed_burns(&user_id, &room_id, now - 5_000).await.expect("get_processed_burns should succeed");

    let events: Vec<&str> = rows.iter().map(|r| r.event_id.as_str()).collect();
    assert_eq!(events, vec![burned_event.as_str()], "only the logged, non-cancelled, in-window row is reported");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
    cleanup_burn_log(&pool, &user_id).await;
}

// 13. purge_processed_burns deletes only processed/dead-letter rows past the cutoff.
#[tokio::test]
async fn test_purge_processed_burns_respects_cutoff_and_state() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@purgeproc_{suffix}:test.com");
    let room_id = format!("!purgeproc_{suffix}:test.com");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();
    let cutoff = now - 30_000;

    let expired_processed = storage
        .schedule_burn(&user_id, &room_id, &format!("$ep_{suffix}"), now - 60_000)
        .await
        .expect("schedule_burn should succeed");
    let fresh_processed = storage
        .schedule_burn(&user_id, &room_id, &format!("$fp_{suffix}"), now - 1_000)
        .await
        .expect("schedule_burn should succeed");
    let expired_unprocessed = storage
        .schedule_burn(&user_id, &room_id, &format!("$eu_{suffix}"), now - 60_000)
        .await
        .expect("schedule_burn should succeed");

    storage.mark_burn_processed(expired_processed.id).await.expect("mark should succeed");
    storage.mark_burn_processed(fresh_processed.id).await.expect("mark should succeed");

    let purged = storage.purge_processed_burns(cutoff).await.expect("purge_processed_burns should succeed");
    assert_eq!(purged, 1, "only the processed row older than the cutoff is purged");

    let remaining: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM burn_after_read_pending WHERE user_id = $1 ORDER BY id")
            .bind(&user_id)
            .fetch_all(&*pool)
            .await
            .expect("select remaining rows");
    assert_eq!(
        remaining,
        vec![fresh_processed.id, expired_unprocessed.id],
        "fresh processed and unprocessed rows must survive"
    );

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// 14. purge_burn_log deletes only log rows older than the cutoff.
#[tokio::test]
async fn test_purge_burn_log_respects_cutoff() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@purgelog_{suffix}:test.com");
    let room_id = format!("!purgelog_{suffix}:test.com");

    cleanup_burn_log(&pool, &user_id).await;

    let now = current_timestamp_millis();
    storage
        .log_burned_event(&user_id, &room_id, &format!("$old_{suffix}"), now - 90_000)
        .await
        .expect("log old event should succeed");
    storage
        .log_burned_event(&user_id, &room_id, &format!("$new_{suffix}"), now)
        .await
        .expect("log new event should succeed");

    let purged = storage.purge_burn_log(now - 60_000).await.expect("purge_burn_log should succeed");
    assert_eq!(purged, 1, "only the log row older than the cutoff is purged");

    let remaining: Vec<String> = sqlx::query_scalar("SELECT event_id FROM burn_after_read_log WHERE user_id = $1")
        .bind(&user_id)
        .fetch_all(&*pool)
        .await
        .expect("select remaining log rows");
    assert_eq!(remaining, vec![format!("$new_{suffix}")]);

    cleanup_burn_log(&pool, &user_id).await;
}

// 15. B24: terminal registry rows are purged regardless of media bookkeeping;
// only `redacted` waits until its media rows are gone.
#[tokio::test]
async fn test_purge_burn_events_clears_terminal_rows_and_media_bookkeeping() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let now = current_timestamp_millis();
    let old = now - 60_000;
    let room_id = format!("!purgeev_{suffix}:test.com");

    let cases = [
        ("sent", "sent", true),
        ("cancelled", "cancelled", true),
        ("media_purged", "media_purged", true),
        ("redacted_media", "redacted", true),
        ("redacted_plain", "redacted", false),
    ];
    for (label, state, with_media) in cases {
        let event_id = format!("$purge_{label}_{suffix}");
        sqlx::query(
            "INSERT INTO burn_events (event_id, room_id, sender, ttl_ms, state, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&event_id)
        .bind(&room_id)
        .bind("@purge:test.com")
        .bind(30_000_i64)
        .bind(state)
        .bind(old)
        .execute(&*pool)
        .await
        .expect("insert burn event");
        if with_media {
            sqlx::query(
                "INSERT INTO burn_event_media (event_id, media_url, uploader, created_at)
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(&event_id)
            .bind(format!("mxc://test/{label}_{suffix}"))
            .bind("@purge:test.com")
            .bind(old)
            .execute(&*pool)
            .await
            .expect("insert burn media");
        }
    }

    let purged = storage.purge_burn_events(old + 1, 100).await.expect("purge_burn_events should succeed");
    assert_eq!(purged, 4, "sent/cancelled/media_purged/redacted-without-media are purged");

    let remaining_events: Vec<String> = sqlx::query_scalar("SELECT event_id FROM burn_events WHERE room_id = $1")
        .bind(&room_id)
        .fetch_all(&*pool)
        .await
        .expect("select remaining burn events");
    assert_eq!(remaining_events, vec![format!("$purge_redacted_media_{suffix}")]);

    let remaining_media: Vec<String> =
        sqlx::query_scalar("SELECT event_id FROM burn_event_media WHERE media_url LIKE $1")
            .bind(format!("%{suffix}"))
            .fetch_all(&*pool)
            .await
            .expect("select remaining burn media");
    assert_eq!(
        remaining_media,
        vec![format!("$purge_redacted_media_{suffix}")],
        "media bookkeeping of purged rows is removed; the redacted row keeps its own"
    );

    // Once the media purge pass has deleted the rows, the registry row is released too.
    storage.delete_burn_media(&format!("$purge_redacted_media_{suffix}")).await.expect("delete media should succeed");
    let purged = storage.purge_burn_events(old + 1, 100).await.expect("second purge should succeed");
    assert_eq!(purged, 1, "redacted row is purged after its media bookkeeping is gone");
}
