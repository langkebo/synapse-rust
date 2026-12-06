//! `notifications` 表的读写、ack 以及房事件通知分发用例。

use super::*;

// reason: `insert_notification` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
#[allow(clippy::too_many_arguments)]
async fn insert_notification(
    pool: &sqlx::PgPool,
    user_id: &str,
    event_id: &str,
    room_id: &str,
    ts: i64,
    notification_type: &str,
    is_read: bool,
    created_ts: i64,
) -> i64 {
    // 2-R1：`notifications` 现在有指向 `users` / `rooms` 的外键，先补父行，
    // 否则裸插会以 23503 失败。两个 seed 都是 ON CONFLICT DO NOTHING，可重复调用。
    seed_user(pool, user_id, created_ts).await;
    seed_room(pool, room_id, created_ts).await;
    sqlx::query_scalar(
        "INSERT INTO notifications (user_id, event_id, room_id, ts, notification_type, is_read, created_ts) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(user_id)
    .bind(event_id)
    .bind(room_id)
    .bind(ts)
    .bind(notification_type)
    .bind(is_read)
    .bind(created_ts)
    .fetch_one(pool)
    .await
    .expect("failed to insert test notification")
}

// ── notifications tests ──────────────────────────────────────────────

#[tokio::test]
async fn test_get_notifications_returns_rows() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    cleanup_notifications(&pool, &user_id).await;

    insert_notification(&pool, &user_id, "$ev1", "!room1:test.com", now, "message", false, now).await;
    insert_notification(&pool, &user_id, "$ev2", "!room1:test.com", now + 1, "invite", false, now).await;

    let rows = storage
        .get_notifications(&user_id, &NotificationPageQuery::first(10))
        .await
        .expect("get_notifications should succeed");
    assert_eq!(rows.len(), 2, "should return both notifications");
    // Results ordered by ts DESC, so newest (ev2) first
    assert_eq!(rows[0].event_id.as_deref(), Some("$ev2"));

    cleanup_notifications(&pool, &user_id).await;
}

#[tokio::test]
async fn test_get_notifications_respects_limit() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    cleanup_notifications(&pool, &user_id).await;

    for i in 0..5 {
        insert_notification(&pool, &user_id, &format!("$ev{i}"), "!room1:test.com", now + i, "message", false, now)
            .await;
    }

    let rows = storage
        .get_notifications(&user_id, &NotificationPageQuery::first(3))
        .await
        .expect("get_notifications should succeed");
    assert_eq!(rows.len(), 3, "should respect limit");

    cleanup_notifications(&pool, &user_id).await;
}

#[tokio::test]
async fn test_get_notifications_empty_for_unknown_user() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@unknown");

    let rows = storage
        .get_notifications(&user_id, &NotificationPageQuery::first(10))
        .await
        .expect("get_notifications should succeed");
    assert!(rows.is_empty(), "unknown user should have no notifications");
}

/// `get_notifications` 的三个 `= ANY($n)` 过滤（`room_ids` / `event_types` / `senders`）
/// 在 2026-12-03 的宏化（D-113 / S1）里改成**按位置**传参，而三者都是 `Vec<String>`
/// ⇒ 绑错顺序照样编译、原有 3 条用例也照样全绿（它们从不设置过滤字段）。
///
/// 本条让三个过滤各自只命中**不同**的一行：若 `$5`/`$6` 互换，`event_types` 会拿
/// `m.room.member` 去比 `sender`、`senders` 会拿 `@alice` 去比 `event_type`，两次
/// 断言都会立刻失败。事件行用运行时 SQL 造（测试区语句不进 `.sqlx` 缓存，R9）。
#[tokio::test]
async fn test_get_notifications_filters_bind_in_position() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();
    cleanup_notifications(&pool, &user_id).await;

    // `events.event_id` 受 `ck_events_event_id_format` 约束：`$` + 43 个合法字符。
    let ev_a = format!("${}", "a".repeat(43));
    let ev_b = format!("${}", "b".repeat(43));
    for (event_id, room_id, sender, event_type, ts) in [
        (ev_a.as_str(), "!froom1:test.com", "@alice:test.com", "m.room.message", now),
        (ev_b.as_str(), "!froom2:test.com", "@bob:test.com", "m.room.member", now + 1),
    ] {
        seed_room(&pool, room_id, now).await;
        sqlx::query(
            "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts) \
             VALUES ($1, $2, $3, $4, '{}'::jsonb, $5)",
        )
        .bind(event_id)
        .bind(room_id)
        .bind(sender)
        .bind(event_type)
        .bind(ts)
        .execute(&*pool)
        .await
        .expect("seed event");
        insert_notification(&pool, &user_id, event_id, room_id, ts, "message", false, now).await;
    }

    let by_room =
        NotificationPageQuery { room_ids: vec!["!froom2:test.com".to_string()], ..NotificationPageQuery::first(10) };
    let rows = storage.get_notifications(&user_id, &by_room).await.expect("room filter query");
    assert_eq!(rows.len(), 1, "room_ids filter must match exactly the row in that room");
    assert_eq!(rows[0].event_id.as_deref(), Some(ev_b.as_str()));

    let by_type =
        NotificationPageQuery { event_types: vec!["m.room.member".to_string()], ..NotificationPageQuery::first(10) };
    let rows = storage.get_notifications(&user_id, &by_type).await.expect("type filter query");
    assert_eq!(rows.len(), 1, "event_types filter must match only the member event");
    assert_eq!(rows[0].event_id.as_deref(), Some(ev_b.as_str()));

    let by_sender =
        NotificationPageQuery { senders: vec!["@alice:test.com".to_string()], ..NotificationPageQuery::first(10) };
    let rows = storage.get_notifications(&user_id, &by_sender).await.expect("sender filter query");
    assert_eq!(rows.len(), 1, "senders filter must match only alice's event");
    assert_eq!(rows[0].event_id.as_deref(), Some(ev_a.as_str()));

    cleanup_notifications(&pool, &user_id).await;
}

/// D-68：`record_notification` 必须真的写进 `notifications`，并可从
/// `get_notifications` 读回（此前该表在生产路径上**没有任何写入者**，
/// 三个已注册端点恒为空）。
#[tokio::test]
async fn test_record_notification_inserts_a_readable_row() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    // 2-R1：`record_notification` 直接落 `notifications`，走不到 `insert_notification`
    // 里的 seed；先补 users / rooms 父行，否则触发 23503。
    seed_user(&pool, &user_id, now).await;
    seed_room(&pool, "!room1:test.com", now).await;

    storage
        .record_notification(&user_id, Some("$ev_record"), Some("!room1:test.com"), "message", now)
        .await
        .expect("record_notification must succeed");

    let rows = storage.get_notifications(&user_id, &NotificationPageQuery::first(10)).await.expect("get_notifications");
    assert_eq!(rows.len(), 1, "the recorded notification must be readable");
    assert_eq!(rows[0].event_id.as_deref(), Some("$ev_record"));
    assert_eq!(rows[0].room_id.as_deref(), Some("!room1:test.com"));
    assert_eq!(rows[0].notification_type.as_deref(), Some("message"));
    assert_eq!(rows[0].is_read, Some(false), "a freshly recorded notification is unread");
    assert_eq!(rows[0].ts, now);

    cleanup_notifications(&pool, &user_id).await;
}

/// 同一 event 在被 ack 之前重复触发（同一次推送的多次尝试）**不得**累积重复行；
/// ack 之后允许重新成为一条新通知。
#[tokio::test]
async fn test_record_notification_is_idempotent_until_acked() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    // 2-R1：同上，`record_notification` 前需补父行。
    seed_user(&pool, &user_id, now).await;
    seed_room(&pool, "!room1:test.com", now).await;

    for attempt in 0..3 {
        storage
            .record_notification(&user_id, Some("$ev_dup"), Some("!room1:test.com"), "message", now + attempt)
            .await
            .expect("record_notification must succeed");
    }
    let rows = storage.get_notifications(&user_id, &NotificationPageQuery::first(10)).await.expect("get_notifications");
    assert_eq!(rows.len(), 1, "repeated attempts for one unread event must not duplicate");

    storage.ack_notification(rows[0].id, &user_id, now + 10).await.expect("ack_notification");
    storage
        .record_notification(&user_id, Some("$ev_dup"), Some("!room1:test.com"), "message", now + 11)
        .await
        .expect("record_notification after ack must succeed");
    let rows = storage.get_notifications(&user_id, &NotificationPageQuery::first(10)).await.expect("get_notifications");
    assert_eq!(rows.len(), 2, "after ack the event may notify again");

    cleanup_notifications(&pool, &user_id).await;
}

/// `event_id` 缺失（服务端主动推送）时**不做**去重：两次通知各自成行，
/// 否则所有无 event 的推送都会被第一条吞掉。
#[tokio::test]
async fn test_record_notification_without_event_id_never_dedups() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    // 2-R1：本用例 room_id 为 None，只需 users 父行。
    seed_user(&pool, &user_id, now).await;

    storage.record_notification(&user_id, None, None, "message", now).await.expect("record_notification must succeed");
    storage
        .record_notification(&user_id, None, None, "message", now + 1)
        .await
        .expect("record_notification must succeed");

    let rows = storage.get_notifications(&user_id, &NotificationPageQuery::first(10)).await.expect("get_notifications");
    assert_eq!(rows.len(), 2, "notifications without an event_id must never be merged");

    cleanup_notifications(&pool, &user_id).await;
}

/// D16：事件落库后必须为房间内**本地 joined** 成员各写一条 `notifications`
/// 行，且与推送投递解耦——成员没有注册 pusher 也要有收件箱记录。
///
/// 同时验证三类抑制：发送者自己、远端成员（本服务器没有其收件箱）、
/// 非 joined 成员；以及 `m.mentions.user_ids` 命中时记为 `highlight`。
#[tokio::test]
async fn test_record_room_event_notifications_targets_local_joined_members() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let suffix = uuid::Uuid::new_v4().to_string();
    let room_id = format!("!d16_{suffix}:test.com");
    let sender = format!("@d16_sender_{suffix}:test.com");
    let alice = format!("@d16_alice_{suffix}:test.com");
    let bob = format!("@d16_bob_{suffix}:test.com");
    let remote = format!("@d16_remote_{suffix}:other.com");
    let left = format!("@d16_left_{suffix}:test.com");
    let now = current_timestamp_millis();

    seed_room(&pool, &room_id, now).await;
    for user_id in [&sender, &alice, &bob, &remote, &left] {
        seed_user(&pool, user_id, now).await;
    }
    for (user_id, membership) in
        [(&sender, "join"), (&alice, "join"), (&bob, "join"), (&remote, "join"), (&left, "leave")]
    {
        seed_membership(&pool, &room_id, user_id, membership, now).await;
    }

    let inserted = storage
        .record_room_event_notifications(
            &room_id,
            "$d16_event",
            &sender,
            std::slice::from_ref(&alice),
            false,
            now,
            "test.com",
            "",
        )
        .await
        .expect("recording notifications must succeed");
    assert_eq!(inserted, 2, "only the local joined non-sender members get a row");

    let alice_rows =
        storage.get_notifications(&alice, &NotificationPageQuery::first(10)).await.expect("get_notifications");
    assert_eq!(alice_rows.len(), 1);
    assert_eq!(alice_rows[0].notification_type.as_deref(), Some("highlight"), "a mentioned user gets a highlight");

    let bob_rows = storage.get_notifications(&bob, &NotificationPageQuery::first(10)).await.expect("get_notifications");
    assert_eq!(bob_rows.len(), 1);
    assert_eq!(bob_rows[0].notification_type.as_deref(), Some("message"));

    for skipped in [&sender, &remote, &left] {
        let rows = storage.get_notifications(skipped, &NotificationPageQuery::first(10)).await.expect("get");
        assert!(rows.is_empty(), "{skipped} must not receive a notification row");
    }

    // Re-delivery (a retried federation transaction) must not duplicate an
    // unread inbox entry for the same event.
    let again = storage
        .record_room_event_notifications(&room_id, "$d16_event", &sender, &[], false, now + 1, "test.com", "")
        .await
        .expect("recording notifications must succeed");
    assert_eq!(again, 0, "an unread row for the same event is not duplicated");

    // P2：正文高亮不再只认 `m.mentions`。收件人的 displayname 出现在正文里
    // （`.m.rule.contains_display_name`，默认规则、未持久化）时记 highlight；
    // 用户自定义关键字规则（kind='content' + highlight tweak）命中时同理。
    sqlx::query("UPDATE users SET displayname = 'Alice Wonder' WHERE user_id = $1")
        .bind(&alice)
        .execute(pool.as_ref())
        .await
        .expect("seed displayname");
    sqlx::query(
        "INSERT INTO push_rules (user_id, scope, kind, rule_id, pattern, actions, is_enabled, created_ts) \
         VALUES ($1, 'global', 'content', 'k8s', 'kubernetes', '[{\"set_tweak\":\"highlight\"}]'::jsonb, TRUE, $2)",
    )
    .bind(&bob)
    .bind(now)
    .execute(pool.as_ref())
    .await
    .expect("seed keyword highlight rule");

    let body_inserted = storage
        .record_room_event_notifications(
            &room_id,
            "$d16_event_body",
            &sender,
            &[],
            false,
            now,
            "test.com",
            "let us discuss Kubernetes, Alice Wonder",
        )
        .await
        .expect("recording notifications must succeed");
    assert_eq!(body_inserted, 2);

    let alice_body_rows =
        storage.get_notifications(&alice, &NotificationPageQuery::first(10)).await.expect("get_notifications");
    assert!(
        alice_body_rows.iter().any(|row| row.event_id.as_deref() == Some("$d16_event_body")
            && row.notification_type.as_deref() == Some("highlight")),
        "displayname in the body must highlight"
    );
    let bob_body_rows =
        storage.get_notifications(&bob, &NotificationPageQuery::first(10)).await.expect("get_notifications");
    assert!(
        bob_body_rows.iter().any(|row| row.event_id.as_deref() == Some("$d16_event_body")
            && row.notification_type.as_deref() == Some("highlight")),
        "a keyword content rule must highlight"
    );

    // P1：房间级静音规则在本服务器存为 `kind='room'` + `pattern=<room_id>`，
    // rule_id 由客户端自取。抑制判定必须按 pattern 命中，不能只看 rule_id。
    sqlx::query(
        "INSERT INTO push_rules (user_id, scope, kind, rule_id, pattern, actions, is_enabled, created_ts) \
         VALUES ($1, 'global', 'room', 'mute_this_room', $2, '[\"dont_notify\"]'::jsonb, TRUE, $3)",
    )
    .bind(&bob)
    .bind(&room_id)
    .bind(now)
    .execute(pool.as_ref())
    .await
    .expect("seed room mute rule");

    let muted = storage
        .record_room_event_notifications(&room_id, "$d16_event_muted", &sender, &[], false, now, "test.com", "")
        .await
        .expect("recording notifications must succeed");
    assert_eq!(muted, 1, "the muted member is suppressed; the un-muted member still gets a row");
}

async fn seed_room(pool: &sqlx::PgPool, room_id: &str, now: i64) {
    sqlx::query(
        "INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts) \
         VALUES ($1, '12', false, '@d16_creator:test.com', $2) ON CONFLICT (room_id) DO NOTHING",
    )
    .bind(room_id)
    .bind(now)
    .execute(pool)
    .await
    .expect("seed room");
}

async fn seed_user(pool: &sqlx::PgPool, user_id: &str, now: i64) {
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $1, $2) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(now)
    .execute(pool)
    .await
    .expect("seed user");
}

async fn seed_membership(pool: &sqlx::PgPool, room_id: &str, user_id: &str, membership: &str, now: i64) {
    sqlx::query(
        "INSERT INTO room_memberships (room_id, user_id, membership, joined_ts) \
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(room_id)
    .bind(user_id)
    .bind(membership)
    .bind(now)
    .execute(pool)
    .await
    .expect("seed room_memberships");
}

#[tokio::test]
async fn test_ack_notification_marks_read_and_returns_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    cleanup_notifications(&pool, &user_id).await;

    let nid = insert_notification(&pool, &user_id, "$ev_ack", "!room1:test.com", now, "message", false, now).await;

    let result = storage.ack_notification(nid, &user_id, now + 1000).await.expect("ack_notification should succeed");
    assert!(result.is_some(), "should return the acknowledged notification id");
    assert_eq!(result.unwrap(), nid);

    cleanup_notifications(&pool, &user_id).await;
}

#[tokio::test]
async fn test_ack_notification_returns_none_for_wrong_user() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let other_user = unique_user_id("@other");
    let now = current_timestamp_millis();

    cleanup_notifications(&pool, &user_id).await;
    cleanup_notifications(&pool, &other_user).await;

    let nid = insert_notification(&pool, &user_id, "$ev_wrong", "!room1:test.com", now, "message", false, now).await;

    let result = storage.ack_notification(nid, &other_user, now + 1000).await.expect("ack_notification should succeed");
    assert!(result.is_none(), "other user should not be able to ack this notification");

    cleanup_notifications(&pool, &user_id).await;
    cleanup_notifications(&pool, &other_user).await;
}

#[tokio::test]
async fn test_ack_notification_returns_none_for_nonexistent_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");

    let result = storage
        .ack_notification(99999999, &user_id, current_timestamp_millis())
        .await
        .expect("ack_notification should succeed");
    assert!(result.is_none(), "non-existent notification id should return None");
}
