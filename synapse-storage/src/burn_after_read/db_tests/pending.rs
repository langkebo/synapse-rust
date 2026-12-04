use super::*;
use synapse_common::current_timestamp_millis;

// 4. Schedule a burn and retrieve pending burns.
#[tokio::test]
async fn test_schedule_and_get_pending_burns() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@pending_{suffix}:test.com");
    let room_id = format!("!pending_{suffix}:test.com");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();
    let delete_ts = now + 60_000;
    let event_id = format!("$event_pending_{suffix}");

    let row =
        storage.schedule_burn(&user_id, &room_id, &event_id, delete_ts).await.expect("schedule_burn should succeed");

    assert!(row.id > 0);
    assert_eq!(row.user_id, user_id);
    assert_eq!(row.room_id, room_id);
    assert_eq!(row.event_id, event_id);
    assert!(!row.is_processed);
    assert_eq!(row.delete_ts, delete_ts);

    let pending = storage.get_pending_burns(&user_id, &room_id).await.expect("get_pending_burns should succeed");

    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].event_id, event_id);
    assert!(!pending[0].is_processed);

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// 5. Cancel a burn marks it as processed so it no longer appears as pending.
#[tokio::test]
async fn test_cancel_burn_removes_from_pending() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@cancel_{suffix}:test.com");
    let room_id = format!("!cancel_{suffix}:test.com");
    let event_id = format!("$event_cancel_{suffix}");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();
    let delete_ts = now + 60_000;
    storage.schedule_burn(&user_id, &room_id, &event_id, delete_ts).await.expect("schedule_burn should succeed");

    storage.cancel_burn(&user_id, &room_id, &event_id).await.expect("cancel_burn should succeed");

    let pending = storage.get_pending_burns(&user_id, &room_id).await.expect("get_pending_burns should succeed");

    assert!(pending.is_empty(), "cancelled burns should not appear in pending list");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// B30：sweep 因失格取消的任务没有焚毁日志，但必须出现在 processed 列表里，
// 客户端才能拿到 `cancelled` 终态并立即清理本地副本；用户主动取消的行
// （登记状态仍是 `sent`）不能混进来冒充「已焚毁」。
#[tokio::test]
async fn get_processed_burns_includes_sweep_cancelled_rows_but_not_user_cancelled() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@proc_cancelled_{suffix}:test.com");
    let room_id = format!("!proc_cancelled_{suffix}:test.com");
    let cancelled_event = format!("$event_proc_cancelled_{suffix}");
    let user_cancelled_event = format!("$event_user_cancelled_{suffix}");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();
    let delete_ts = now + 60_000;

    // sweep 失格取消：登记行置 cancelled、pending 标 processed、不写日志。
    storage
        .register_burn_event(&cancelled_event, &room_id, "@sender:test.com", 60_000)
        .await
        .expect("register_burn_event should succeed");
    let row = storage
        .schedule_burn(&user_id, &room_id, &cancelled_event, delete_ts)
        .await
        .expect("schedule_burn should succeed");
    storage.mark_burn_processed(row.id).await.expect("mark_burn_processed should succeed");
    storage.set_burn_event_state(&cancelled_event, "cancelled").await.expect("set_burn_event_state should succeed");

    // 用户主动取消：pending 标 processed，登记状态仍是 sent。
    storage
        .register_burn_event(&user_cancelled_event, &room_id, "@sender:test.com", 60_000)
        .await
        .expect("register_burn_event should succeed");
    storage
        .schedule_burn(&user_id, &room_id, &user_cancelled_event, delete_ts)
        .await
        .expect("schedule_burn should succeed");
    storage.cancel_burn(&user_id, &room_id, &user_cancelled_event).await.expect("cancel_burn should succeed");

    let processed = storage
        .get_processed_burns(&user_id, &room_id, now - 3_600_000)
        .await
        .expect("get_processed_burns should succeed");

    assert!(
        processed.iter().any(|r| r.event_id == cancelled_event),
        "a sweep-cancelled row must stay visible so the client learns its terminal state"
    );
    assert!(
        !processed.iter().any(|r| r.event_id == user_cancelled_event),
        "a user-cancelled row must not be reported as burned"
    );

    sqlx::query("DELETE FROM burn_events WHERE event_id = ANY($1)")
        .bind(vec![cancelled_event, user_cancelled_event])
        .execute(pool.as_ref())
        .await
        .expect("test fixture: delete must succeed");
    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// 6. get_expired_burns returns only burns whose delete_ts has passed.
#[tokio::test]
async fn test_get_expired_burns() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@expired_{suffix}:test.com");
    let room_id = format!("!expired_{suffix}:test.com");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();

    // Past: should be expired now
    let past_ts = now - 60_000;
    let event_past = format!("$event_past_{suffix}");
    storage.schedule_burn(&user_id, &room_id, &event_past, past_ts).await.expect("schedule past burn should succeed");

    // Future: should NOT be expired yet
    let future_ts = now + 3_600_000;
    let event_future = format!("$event_future_{suffix}");
    storage
        .schedule_burn(&user_id, &room_id, &event_future, future_ts)
        .await
        .expect("schedule future burn should succeed");

    let expired = storage.get_expired_burns(now, 10).await.expect("get_expired_burns should succeed");

    // Should only contain the past event (the future one may appear too
    // if other tests leave data, but at minimum the past one must be present)
    let has_past = expired.iter().any(|r| r.event_id == event_past);
    assert!(has_past, "past-delete_ts burn should be in expired list");

    // Future event should NOT appear for cutoff == now
    let has_future = expired.iter().any(|r| r.event_id == event_future);
    assert!(!has_future, "future-delete_ts burn should NOT be in expired list");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// 7. Mark a burn as processed by id.
#[tokio::test]
async fn test_mark_burn_processed_by_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@processed_{suffix}:test.com");
    let room_id = format!("!processed_{suffix}:test.com");
    let event_id = format!("$event_processed_{suffix}");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();
    let delete_ts = now + 60_000;
    let scheduled =
        storage.schedule_burn(&user_id, &room_id, &event_id, delete_ts).await.expect("schedule_burn should succeed");

    storage.mark_burn_processed(scheduled.id).await.expect("mark_burn_processed should succeed");

    // Should no longer appear in pending (is_processed = TRUE)
    let pending = storage.get_pending_burns(&user_id, &room_id).await.expect("get_pending_burns should succeed");

    assert!(pending.iter().all(|r| r.id != scheduled.id), "marked-as-processed burn should not appear in pending list");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// 8. Log a burned event and verify user stats.
#[tokio::test]
async fn test_log_burned_event_and_get_stats() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@logstats_{suffix}:test.com");
    let room_id = format!("!logstats_{suffix}:test.com");
    let event_id = format!("$event_log_{suffix}");

    cleanup_burn_log(&pool, &user_id).await;
    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();

    // Log a burned event
    storage.log_burned_event(&user_id, &room_id, &event_id, now).await.expect("log_burned_event should succeed");

    // Schedule a pending burn to produce non-zero total_pending
    storage
        .schedule_burn(&user_id, &room_id, &format!("$pending2_{suffix}"), now + 60_000)
        .await
        .expect("schedule burn should succeed");

    let stats = storage.get_user_stats(&user_id).await.expect("get_user_stats should succeed");

    assert!(stats.total_burned >= 1, "should have at least 1 burned event");
    assert!(stats.total_pending >= 1, "should have at least 1 pending burn");

    cleanup_burn_log(&pool, &user_id).await;
    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// 8b. Batch log is idempotent: re-logging the same (user_id, event_id) must not duplicate
// rows and must not error. This requires a UNIQUE index on (user_id, event_id) — without
// it PostgreSQL rejects the `ON CONFLICT (user_id, event_id) DO NOTHING` with 42P10.
#[tokio::test]
async fn test_log_burned_event_batch_is_idempotent_on_conflict_target() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@batchlog_{suffix}:test.com");
    let room_id = format!("!batchlog_{suffix}:test.com");
    let event_a = format!("$batch_a_{suffix}");
    let event_b = format!("$batch_b_{suffix}");

    cleanup_burn_log(&pool, &user_id).await;

    let now = current_timestamp_millis();
    let batch = vec![
        (user_id.clone(), room_id.clone(), event_a.clone(), now),
        (user_id.clone(), room_id.clone(), event_b.clone(), now),
    ];

    storage
        .log_burned_event_batch(&batch)
        .await
        .expect("batch insert must succeed — a missing (user_id, event_id) unique index makes it 42P10");

    // Replay the same batch: ON CONFLICT (user_id, event_id) DO NOTHING must swallow it.
    storage.log_burned_event_batch(&batch).await.expect("replayed batch must be a no-op, not an error");

    // Uses the existing storage API rather than a fresh query so the sqlx
    // dynamic/static ratchet is unaffected by this test.
    let stats = storage.get_user_stats(&user_id).await.expect("get_user_stats should succeed");
    assert_eq!(stats.total_burned, 2, "replaying the batch must not duplicate rows");

    cleanup_burn_log(&pool, &user_id).await;
}

// 10. Full round-trip: settings -> schedule -> get pending -> mark processed -> log -> stats.
#[tokio::test]
async fn test_full_round_trip() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@roundtrip_{suffix}:test.com");
    let room_id = format!("!roundtrip_{suffix}:test.com");
    let event_id = format!("$event_rt_{suffix}");

    // Cleanup start
    cleanup_burn_settings(&pool, &user_id, &room_id).await;
    cleanup_burn_pending(&pool, &user_id, &room_id).await;
    cleanup_burn_log(&pool, &user_id).await;
    cleanup_burn_user_defaults(&pool, &user_id).await;

    // Step 1: Set user default
    storage.set_user_default(&user_id, 60_000).await.expect("set_user_default should succeed");

    // Step 2: Enable burn-after-read for the room
    let settings = storage.set_settings(&user_id, &room_id, true, 60_000).await.expect("set_settings should succeed");
    assert!(settings.is_enabled);

    // Step 3: Schedule a burn for the event
    let now = current_timestamp_millis();
    let delete_ts = now + 30_000;
    let scheduled =
        storage.schedule_burn(&user_id, &room_id, &event_id, delete_ts).await.expect("schedule_burn should succeed");
    assert!(!scheduled.is_processed);

    // Step 4: Verify it appears in pending burns
    let pending = storage.get_pending_burns(&user_id, &room_id).await.expect("get_pending_burns should succeed");
    assert!(pending.iter().any(|r| r.event_id == event_id));

    // Step 5: Mark as processed
    storage.mark_burn_processed(scheduled.id).await.expect("mark_burn_processed should succeed");

    // Step 6: Log the burned event
    let burned_ts = current_timestamp_millis();
    storage.log_burned_event(&user_id, &room_id, &event_id, burned_ts).await.expect("log_burned_event should succeed");

    // Step 7: Verify stats reflect the burned event
    let stats = storage.get_user_stats(&user_id).await.expect("get_user_stats should succeed");
    assert!(stats.total_burned >= 1, "total_burned should be >= 1");

    // Cleanup end
    cleanup_burn_settings(&pool, &user_id, &room_id).await;
    cleanup_burn_pending(&pool, &user_id, &room_id).await;
    cleanup_burn_log(&pool, &user_id).await;
    cleanup_burn_user_defaults(&pool, &user_id).await;
}

// 11. Multiple pending burns with mixed expiration times.
#[tokio::test]
async fn test_batch_cleanup_expired() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@batch_{suffix}:test.com");
    let room_id = format!("!batch_{suffix}:test.com");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();

    // Schedule 3 burns: 2 expired, 1 not yet
    for i in 0..3 {
        let delete_ts = if i < 2 { now - 60_000 } else { now + 3_600_000 };
        let event_id = format!("$event_batch_{suffix}_{i}");
        storage.schedule_burn(&user_id, &room_id, &event_id, delete_ts).await.expect("schedule_burn should succeed");
    }

    let expired = storage.get_expired_burns(now, 10).await.expect("get_expired_burns should succeed");

    // At least the 2 past-delete_ts burns should show up
    let past_count = expired.iter().filter(|r| r.user_id == user_id && r.room_id == room_id).count();
    assert!(past_count >= 2, "should find at least 2 expired burns for this user/room");

    // Mark all expired as processed
    for row in &expired {
        if row.user_id == user_id && row.room_id == room_id {
            storage.mark_burn_processed(row.id).await.expect("mark_burn_processed should succeed");
        }
    }

    // After marking, pending should only contain the future burn
    let remaining = storage.get_pending_burns(&user_id, &room_id).await.expect("get_pending_burns should succeed");

    let has_future = remaining.iter().any(|r| r.event_id.contains(&format!("{suffix}_2")));
    assert!(has_future || remaining.len() == 1, "only the future burn should remain in pending");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// B31：管理端手动重放死信行——清 dead-letter、清零重试预算、立即到期，
// 让下一轮 sweep 能重新解析原作者；同时只处理未进入终态的行。
#[tokio::test]
async fn requeue_dead_letter_burns_restores_rows_to_the_sweep() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@requeue_{suffix}:test.com");
    let room_id = format!("!requeue_{suffix}:test.com");
    let event_id = format!("$event_requeue_{suffix}");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();
    let row =
        storage.schedule_burn(&user_id, &room_id, &event_id, now - 60_000).await.expect("schedule_burn should succeed");
    // 先制造非零重试计数与 dead-letter 状态。
    storage
        .increment_retry_count(&[row.id], now, "injected failure")
        .await
        .expect("increment_retry_count should succeed");
    storage.mark_dead_letter(&[row.id]).await.expect("mark_dead_letter should succeed");

    let before = storage.get_expired_burns(now, 100).await.expect("get_expired_burns should succeed");
    assert!(!before.iter().any(|r| r.id == row.id), "dead-letter rows must be invisible to the sweep");

    let replayed = storage.requeue_dead_letter_burns(now, 10).await.expect("requeue_dead_letter_burns should succeed");
    assert_eq!(replayed, 1, "the dead-letter row is requeued exactly once");

    let after = storage.get_expired_burns(now, 100).await.expect("get_expired_burns should succeed");
    let restored = after.iter().find(|r| r.id == row.id).expect("the requeued row must be visible to the sweep again");
    assert!(!restored.is_dead_letter, "replay must clear the dead-letter mark");
    assert_eq!(restored.retry_count, 0, "replay must reset the retry budget");
    assert!(
        restored.last_error.as_deref().unwrap_or_default().contains("[manual replay]"),
        "the replay must be recorded in last_error, got {:?}",
        restored.last_error
    );

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// B32：`total_pending` 只统计仍可推进的行——被诊断为死信后必须从「待焚毁」
// 数字里消失，否则用户会看到一个永不减少的计数。
#[tokio::test]
async fn dead_letter_rows_are_excluded_from_total_pending() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@stats_dead_{suffix}:test.com");
    let room_id = format!("!stats_dead_{suffix}:test.com");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();
    let row = storage
        .schedule_burn(&user_id, &room_id, &format!("$event_stats_dead_{suffix}"), now - 60_000)
        .await
        .expect("schedule_burn should succeed");

    let before = storage.get_user_stats(&user_id).await.expect("get_user_stats should succeed");
    assert_eq!(before.total_pending, 1, "a live pending row counts as pending");

    storage.mark_dead_letter(&[row.id]).await.expect("mark_dead_letter should succeed");

    let after = storage.get_user_stats(&user_id).await.expect("get_user_stats should succeed");
    assert_eq!(after.total_pending, 0, "a dead-letter row must not keep inflating `total_pending`");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// B36：死信行不能被 sweep 看到，但必须能被运维列出（否则永不 redact 且不可见）。
#[tokio::test]
async fn list_dead_letter_burns_exposes_only_unprocessed_dead_letters() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@list_dead_{suffix}:test.com");
    let room_id = format!("!list_dead_{suffix}:test.com");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();
    let dead = storage
        .schedule_burn(&user_id, &room_id, &format!("$event_list_dead_a_{suffix}"), now - 60_000)
        .await
        .expect("schedule_burn should succeed");
    let finalized = storage
        .schedule_burn(&user_id, &room_id, &format!("$event_list_dead_b_{suffix}"), now - 60_000)
        .await
        .expect("schedule_burn should succeed");
    let live = storage
        .schedule_burn(&user_id, &room_id, &format!("$event_list_dead_c_{suffix}"), now - 60_000)
        .await
        .expect("schedule_burn should succeed");

    storage.mark_dead_letter(&[dead.id, finalized.id]).await.expect("mark_dead_letter should succeed");
    storage.mark_burn_processed(finalized.id).await.expect("mark_burn_processed should succeed");

    let listed = storage
        .list_dead_letter_burns(100, None, None, None, None)
        .await
        .expect("list_dead_letter_burns should succeed");
    let ids: Vec<i64> = listed.iter().map(|r| r.id).collect();
    assert!(ids.contains(&dead.id), "the open dead-letter row must be visible to operators");
    assert!(!ids.contains(&finalized.id), "a finalized row is terminal and not a replay candidate");
    assert!(!ids.contains(&live.id), "a healthy pending row is not a dead letter");

    let scoped = storage
        .list_dead_letter_burns(100, Some(&room_id), None, None, None)
        .await
        .expect("room-scoped list should succeed");
    assert!(scoped.iter().any(|r| r.id == dead.id), "the room filter must still surface dead letters from that room");
    let other_room = storage
        .list_dead_letter_burns(100, Some("!some_other_room:test.com"), None, None, None)
        .await
        .expect("room-scoped list should succeed");
    assert!(!other_room.iter().any(|r| r.id == dead.id), "the room filter must exclude dead letters from other rooms");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// B36：媒体清理死信（`burn_events.state = 'media_purge_failed'`）同样需要
// 列表 + 重放出口；重放把它改回 `redacted`，交给下一轮媒体扫描重试。
#[tokio::test]
async fn media_dead_letters_can_be_listed_and_replayed() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!media_dead_{suffix}:test.com");
    let stuck = format!("$event_media_dead_a_{suffix}");
    let healthy = format!("$event_media_dead_b_{suffix}");

    storage.register_burn_event(&stuck, &room_id, "@alice:test.com", 60_000).await.expect("register should succeed");
    storage.register_burn_event(&healthy, &room_id, "@alice:test.com", 60_000).await.expect("register should succeed");
    storage.set_burn_event_state(&stuck, "media_purge_failed").await.expect("state should be accepted");
    storage.set_burn_event_state(&healthy, "redacted").await.expect("state should be accepted");

    let listed = storage.list_dead_letter_media_events(100, None, None, None, None).await.expect("list should succeed");
    assert!(listed.contains(&stuck), "the stuck media event must be visible to operators");
    assert!(!listed.contains(&healthy), "a healthy event is not a media dead letter");

    let scoped = storage
        .list_dead_letter_media_events(100, Some(&room_id), None, None, None)
        .await
        .expect("room-scoped list should succeed");
    assert!(scoped.contains(&stuck), "the room filter must surface dead letters from that room");
    let other_room = storage
        .list_dead_letter_media_events(100, Some("!some_other_room:test.com"), None, None, None)
        .await
        .expect("room-scoped list should succeed");
    assert!(!other_room.contains(&stuck), "the room filter must exclude other rooms");

    let replayed = storage.requeue_dead_letter_media_events(100).await.expect("requeue should succeed");
    assert_eq!(replayed, 1, "exactly one media dead letter is replayed");

    let after = storage.get_burn_event(&stuck).await.expect("get_burn_event should succeed");
    assert_eq!(
        after.expect("the row still exists").state,
        "redacted",
        "replay must return the event to the media-scan state"
    );
    let remaining =
        storage.list_dead_letter_media_events(100, None, None, None, None).await.expect("list should succeed");
    assert!(!remaining.contains(&stuck), "a replayed event must leave the dead-letter list");

    sqlx::query("DELETE FROM burn_events WHERE event_id = ANY($1)")
        .bind(vec![stuck, healthy])
        .execute(pool.as_ref())
        .await
        .expect("test fixture: delete must succeed");
}
#[tokio::test]
async fn requeue_dead_letter_skips_finalized_rows() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@requeue_done_{suffix}:test.com");
    let room_id = format!("!requeue_done_{suffix}:test.com");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();
    let row = storage
        .schedule_burn(&user_id, &room_id, &format!("$event_requeue_done_{suffix}"), now - 60_000)
        .await
        .expect("schedule_burn should succeed");
    storage.mark_dead_letter(&[row.id]).await.expect("mark_dead_letter should succeed");
    storage.mark_burn_processed(row.id).await.expect("mark_burn_processed should succeed");

    let replayed = storage.requeue_dead_letter_burns(now, 10).await.expect("requeue_dead_letter_burns should succeed");
    assert_eq!(replayed, 0, "a finalized row must not be replayed");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}

// B31：重放同样受 `limit` 约束，避免一次把整张死信表刷回扫描面。
#[tokio::test]
async fn requeue_dead_letter_respects_the_limit() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@requeue_limit_{suffix}:test.com");
    let room_id = format!("!requeue_limit_{suffix}:test.com");

    cleanup_burn_pending(&pool, &user_id, &room_id).await;

    let now = current_timestamp_millis();
    let mut ids = Vec::new();
    for i in 0..2 {
        let row = storage
            .schedule_burn(&user_id, &room_id, &format!("$event_requeue_limit_{suffix}_{i}"), now - 60_000)
            .await
            .expect("schedule_burn should succeed");
        ids.push(row.id);
    }
    storage.mark_dead_letter(&ids).await.expect("mark_dead_letter should succeed");

    let replayed = storage.requeue_dead_letter_burns(now, 1).await.expect("requeue_dead_letter_burns should succeed");
    assert_eq!(replayed, 1, "only the requested number of dead-letter rows is requeued");

    let expired = storage.get_expired_burns(now, 100).await.expect("get_expired_burns should succeed");
    assert_eq!(
        expired.iter().filter(|r| ids.contains(&r.id)).count(),
        1,
        "exactly one row returns to the sweep surface"
    );

    cleanup_burn_pending(&pool, &user_id, &room_id).await;
}
