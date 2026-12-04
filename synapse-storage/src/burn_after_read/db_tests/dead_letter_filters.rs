use super::*;
use synapse_common::current_timestamp_millis;

// B40：死信列表支持 `user_id` / `last_error` 子串过滤与 `id` 升序游标，
// 运维不必只靠会话过滤盲翻第一页。
#[tokio::test]
async fn list_dead_letter_burns_applies_filters_and_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_a = format!("@dead_filter_a_{suffix}:test.com");
    let user_b = format!("@dead_filter_b_{suffix}:test.com");
    let room_1 = format!("!dead_filter_1_{suffix}:test.com");
    let room_2 = format!("!dead_filter_2_{suffix}:test.com");

    cleanup_burn_pending(&pool, &user_a, &room_1).await;
    cleanup_burn_pending(&pool, &user_a, &room_2).await;
    cleanup_burn_pending(&pool, &user_b, &room_2).await;

    let now = current_timestamp_millis();
    let a1 = storage
        .schedule_burn(&user_a, &room_1, &format!("$dead_filter_a1_{suffix}"), now - 60_000)
        .await
        .expect("schedule_burn should succeed");
    let a2 = storage
        .schedule_burn(&user_a, &room_2, &format!("$dead_filter_a2_{suffix}"), now - 60_000)
        .await
        .expect("schedule_burn should succeed");
    let b1 = storage
        .schedule_burn(&user_b, &room_2, &format!("$dead_filter_b1_{suffix}"), now - 60_000)
        .await
        .expect("schedule_burn should succeed");

    // 错误串带 suffix，避免与其它用例留在库里的死信互相干扰。
    storage
        .increment_retry_count(&[a1.id], now, &format!("boom-alpha-{suffix}"))
        .await
        .expect("increment_retry_count should succeed");
    storage
        .increment_retry_count(&[a2.id], now, &format!("boom-beta-{suffix}"))
        .await
        .expect("increment_retry_count should succeed");
    storage
        .increment_retry_count(&[b1.id], now, &format!("boom-alpha-{suffix}"))
        .await
        .expect("increment_retry_count should succeed");
    storage.mark_dead_letter(&[a1.id, a2.id, b1.id]).await.expect("mark_dead_letter should succeed");

    let by_user = storage
        .list_dead_letter_burns(100, None, Some(&user_a), None, None)
        .await
        .expect("user-filtered list should succeed");
    let by_user_ids: Vec<i64> = by_user.iter().map(|r| r.id).collect();
    assert_eq!(by_user_ids, vec![a1.id, a2.id], "user filter must return only that user's dead letters in id order");

    let by_error = storage
        .list_dead_letter_burns(100, None, None, Some(&format!("boom-alpha-{suffix}")), None)
        .await
        .expect("error-filtered list should succeed");
    let by_error_ids: Vec<i64> = by_error.iter().map(|r| r.id).collect();
    assert!(by_error_ids.contains(&a1.id) && by_error_ids.contains(&b1.id));
    assert!(!by_error_ids.contains(&a2.id), "error filter must be a literal substring match on last_error");

    let combined = storage
        .list_dead_letter_burns(100, None, Some(&user_a), Some(&format!("boom-beta-{suffix}")), None)
        .await
        .expect("combined-filter list should succeed");
    assert_eq!(combined.iter().map(|r| r.id).collect::<Vec<_>>(), vec![a2.id]);

    let next_page = storage
        .list_dead_letter_burns(100, None, Some(&user_a), None, Some(a1.id))
        .await
        .expect("cursor list should succeed");
    assert_eq!(
        next_page.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![a2.id],
        "cursor must skip rows at or before after_id"
    );

    cleanup_burn_pending(&pool, &user_a, &room_1).await;
    cleanup_burn_pending(&pool, &user_a, &room_2).await;
    cleanup_burn_pending(&pool, &user_b, &room_2).await;
}

// B40：媒体死信同样支持发送者过滤与 `(created_at, event_id)` 复合游标；
// 同一毫秒登记的行靠 `event_id` 打破平局，游标才能稳定翻页。
#[tokio::test]
async fn list_media_dead_letters_applies_filters_and_composite_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_1 = format!("!media_filter_1_{suffix}:test.com");
    let room_2 = format!("!media_filter_2_{suffix}:test.com");
    let user_a = format!("@media_filter_a_{suffix}:test.com");
    let user_b = format!("@media_filter_b_{suffix}:test.com");
    let e1 = format!("$media_filter_a_{suffix}");
    let e2 = format!("$media_filter_b_{suffix}");
    let e3 = format!("$media_filter_c_{suffix}");

    storage.register_burn_event(&e1, &room_1, &user_a, 60_000).await.expect("register should succeed");
    storage.register_burn_event(&e2, &room_2, &user_a, 60_000).await.expect("register should succeed");
    storage.register_burn_event(&e3, &room_2, &user_b, 60_000).await.expect("register should succeed");
    for event_id in [&e1, &e2, &e3] {
        storage.set_burn_event_state(event_id, "media_purge_failed").await.expect("state should be accepted");
    }
    // 把登记时间对齐到同一毫秒，验证复合游标的 event_id 兜底排序。
    let registered_at = current_timestamp_millis();
    sqlx::query("UPDATE burn_events SET created_at = $2 WHERE event_id = ANY($1)")
        .bind(vec![e1.clone(), e2.clone(), e3.clone()])
        .bind(registered_at)
        .execute(pool.as_ref())
        .await
        .expect("test fixture: created_at update must succeed");

    let by_room = storage
        .list_dead_letter_media_events(100, Some(&room_2), None, None, None)
        .await
        .expect("room-filtered list should succeed");
    assert_eq!(by_room, vec![e2.clone(), e3.clone()], "same-millisecond rows are ordered by event_id");

    let by_user = storage
        .list_dead_letter_media_events(100, Some(&room_2), Some(&user_a), None, None)
        .await
        .expect("user-filtered list should succeed");
    assert_eq!(by_user, vec![e2.clone()], "sender filter must narrow media dead letters");

    let cursor = storage
        .list_dead_letter_media_events(100, Some(&room_2), None, Some(registered_at), Some(&e2))
        .await
        .expect("cursor list should succeed");
    assert_eq!(cursor, vec![e3.clone()], "composite cursor must skip the row at the cursor position");

    sqlx::query("DELETE FROM burn_events WHERE event_id = ANY($1)")
        .bind(vec![e1, e2, e3])
        .execute(pool.as_ref())
        .await
        .expect("test fixture: delete must succeed");
}
