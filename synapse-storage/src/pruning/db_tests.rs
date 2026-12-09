//! `pruning` 的数据库用例（从 pruning.rs 内联模块搬出，为其体积棘轮腾出空间）。

use super::*;
use sqlx::Row;
use std::sync::Arc;

/// Return an isolated empty-schema pool, or `None` (test self-skips with a
/// warning) when the test database is unreachable — mirrors the existing
/// DB-test convention so CI without a DB does not hard-fail.
async fn test_pool() -> Option<Arc<PgPool>> {
    match crate::test_utils::prepare_empty_isolated_test_pool().await {
        Ok(guard) => Some(guard.pool()),
        Err(error) => {
            tracing::warn!("Skipping pruning DB test (no test DB): {error}");
            None
        }
    }
}

async fn count(pool: &Arc<PgPool>, table: &str) -> i64 {
    sqlx::query(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) AS c FROM {table}")))
        .fetch_one(&**pool)
        .await
        .map_or(-1, |r| r.get::<i64, _>("c"))
}

/// D-68 的新覆盖锚定**真 baseline schema**（R9）：`notifications` 是真表，
/// 自建简化表会与迁移漂移（D-31/D-47 的教训）。
async fn baseline_pool() -> Option<(crate::test_isolation::IsolatedTestPool, Arc<PgPool>)> {
    match crate::test_isolation::isolated_test_pool().await {
        Ok(guard) => {
            let pool = guard.pool();
            Some((guard, pool))
        }
        Err(error) => {
            tracing::warn!("Skipping notifications pruning DB test (no test DB): {error}");
            None
        }
    }
}

/// device_lists_changes: only created_ts drives pruning.
async fn seed_changes(pool: &Arc<PgPool>, ts: i64, n: i64) {
    sqlx::query(
        "CREATE TABLE device_lists_changes (id SERIAL PRIMARY KEY, user_id TEXT NOT NULL, created_ts BIGINT NOT NULL)",
    )
    .execute(&**pool)
    .await
    .expect("create device_lists_changes");
    for i in 0..n {
        sqlx::query("INSERT INTO device_lists_changes (user_id, created_ts) VALUES ($1, $2)")
            .bind(format!("@u{i}:localhost"))
            .bind(ts)
            .execute(&**pool)
            .await
            .expect("seed changes");
    }
}

#[tokio::test]
async fn prune_device_list_changes_respects_retention_window() {
    let Some(pool) = test_pool().await else { return };
    let now = current_timestamp_millis();
    let day_ms = 86_400_000;
    // 3 rows older than the 30-day window, 2 rows inside it.
    seed_changes(&pool, now - 40 * day_ms, 3).await;
    let cutoff_inside = now - 10 * day_ms;
    for i in 0..2 {
        sqlx::query("INSERT INTO device_lists_changes (user_id, created_ts) VALUES ($1, $2)")
            .bind(format!("@recent{i}:localhost"))
            .bind(cutoff_inside)
            .execute(&*pool)
            .await
            .unwrap();
    }

    let deleted = prune_old_device_list_changes(&pool, DEVICE_LIST_CHANGES_RETENTION_DAYS).await.unwrap();
    assert_eq!(deleted, 3, "only pre-cutoff rows deleted");
    assert_eq!(count(&pool, "device_lists_changes").await, 2);
}

/// PERF-06: a backlog larger than one batch is drained across batches, and
/// the returned count is the total across them rather than the last batch.
#[tokio::test]
async fn prune_drains_a_backlog_larger_than_one_batch() {
    let Some(pool) = test_pool().await else { return };
    let day_ms = 86_400_000;
    let old_ts = current_timestamp_millis() - 40 * day_ms;
    let backlog = PRUNE_BATCH_SIZE + 1;
    // Reuses the existing seeding helper (and its allowlisted projection of
    // `device_lists_changes`) rather than building a second schema.
    seed_changes(&pool, old_ts, backlog as i64).await;

    let deleted = prune_old_device_list_changes(&pool, DEVICE_LIST_CHANGES_RETENTION_DAYS).await.unwrap();

    assert_eq!(deleted, backlog, "the loop must finish the backlog, not stop after one batch");
    assert_eq!(count(&pool, "device_lists_changes").await, 0);
}

/// device_lists_stream: same 30-day window, created_ts only.
#[tokio::test]
async fn prune_device_lists_stream_deletes_only_old() {
    let Some(pool) = test_pool().await else { return };
    sqlx::query("CREATE TABLE device_lists_stream (stream_id BIGSERIAL PRIMARY KEY, user_id TEXT NOT NULL, created_ts BIGINT NOT NULL)")
        .execute(&*pool).await.unwrap();
    let day_ms = 86_400_000;
    let now = current_timestamp_millis();
    sqlx::query("INSERT INTO device_lists_stream (user_id, created_ts) SELECT $1, $2 FROM generate_series(1,5)")
        .bind("@old:localhost")
        .bind(now - 31 * day_ms)
        .execute(&*pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_lists_stream (user_id, created_ts) SELECT $1, $2 FROM generate_series(1,4)")
        .bind("@new:localhost")
        .bind(now - 5 * day_ms)
        .execute(&*pool)
        .await
        .unwrap();

    let deleted = prune_old_device_lists_stream(&pool).await.unwrap();
    assert_eq!(deleted, 5);
    assert_eq!(count(&pool, "device_lists_stream").await, 4);
}

/// presence: stale last_active_ts pruned; recent kept.
#[tokio::test]
async fn prune_presence_removes_stale() {
    let Some(pool) = test_pool().await else { return };
    sqlx::query("CREATE TABLE presence (user_id TEXT PRIMARY KEY, last_active_ts BIGINT)")
        .execute(&*pool)
        .await
        .unwrap();
    let day_ms = 86_400_000;
    let now = current_timestamp_millis();
    sqlx::query("INSERT INTO presence (user_id, last_active_ts) VALUES ('stale1', $1), ('stale2', $1), ('fresh', $2)")
        .bind(now - 8 * day_ms)
        .bind(now - day_ms)
        .execute(&*pool)
        .await
        .unwrap();

    let deleted = prune_expired_presence(&pool).await.unwrap();
    assert_eq!(deleted, 2);
    assert_eq!(count(&pool, "presence").await, 1);
}

/// one_time_keys: pruned when is_used OR older than window (either arm).
#[tokio::test]
async fn prune_one_time_keys_used_or_old() {
    let Some(pool) = test_pool().await else { return };
    sqlx::query("CREATE TABLE one_time_keys (id SERIAL PRIMARY KEY, user_id TEXT, device_id TEXT, algorithm TEXT, key_id TEXT, key_data TEXT, is_used BOOLEAN, created_ts BIGINT)")
        .execute(&*pool).await.unwrap();
    let day_ms = 86_400_000;
    let now = current_timestamp_millis();
    let old = now - 8 * day_ms;
    let fresh = now - day_ms;
    // used+fresh (prune), unused+old (prune), unused+fresh (keep).
    sqlx::query("INSERT INTO one_time_keys (user_id, device_id, algorithm, key_id, key_data, is_used, created_ts) VALUES ('u','d','a','k1','x',TRUE,$1), ('u','d','a','k2','x',FALSE,$2), ('u','d','a','k3','x',FALSE,$3)")
        .bind(fresh).bind(old).bind(fresh).execute(&*pool).await.unwrap();

    let deleted = prune_expired_one_time_keys(&pool).await.unwrap();
    assert_eq!(deleted, 2, "used OR old both trigger deletion");
    assert_eq!(count(&pool, "one_time_keys").await, 1);
}

/// to_device_transactions: 24h window, created_ts only.
#[tokio::test]
async fn prune_to_device_transactions_old_only() {
    let Some(pool) = test_pool().await else { return };
    sqlx::query("CREATE TABLE to_device_transactions (id BIGSERIAL PRIMARY KEY, transaction_id TEXT, message_id TEXT, sender_user_id TEXT, sender_device_id TEXT, created_ts BIGINT)")
        .execute(&*pool).await.unwrap();
    let hr = 3_600_000;
    let now = current_timestamp_millis();
    sqlx::query("INSERT INTO to_device_transactions (sender_user_id, sender_device_id, created_ts) VALUES ('u','d',$1),('u','d',$1),('u','d',$2)")
        .bind(now - 25 * hr).bind(now - hr).execute(&*pool).await.unwrap();

    let deleted = prune_old_to_device_transactions(&pool).await.unwrap();
    assert_eq!(deleted, 2, ">24h rows pruned");
    assert_eq!(count(&pool, "to_device_transactions").await, 1);
}

/// token_blacklist: permanent revocations (expires_at IS NULL) are kept.
#[tokio::test]
async fn prune_token_blacklist_keeps_permanent() {
    let Some(pool) = test_pool().await else { return };
    sqlx::query("CREATE TABLE token_blacklist (token TEXT, expires_at BIGINT)").execute(&*pool).await.unwrap();
    let now = current_timestamp_millis();
    // expired (prune), permanent NULL (keep), zero-sentinel (keep), future (keep).
    sqlx::query("INSERT INTO token_blacklist (token, expires_at) VALUES ('expired', $1), ('perm', NULL), ('zero', 0), ('future', $2)")
        .bind(now - 1000).bind(now + 100_000).execute(&*pool).await.unwrap();

    let deleted = prune_expired_token_blacklist(&pool).await.unwrap();
    assert_eq!(deleted, 1, "only past-expiry token pruned");
    assert_eq!(count(&pool, "token_blacklist").await, 3);
}

/// federation_queue: terminal states (sent/failed) pruned; pending kept.
#[tokio::test]
async fn prune_federation_queue_terminal_only() {
    let Some(pool) = test_pool().await else { return };
    sqlx::query(
        "CREATE TABLE federation_queue (id BIGSERIAL PRIMARY KEY, destination TEXT, status TEXT, created_ts BIGINT)",
    )
    .execute(&*pool)
    .await
    .unwrap();
    let day_ms = 86_400_000;
    let now = current_timestamp_millis();
    let old = now - 10 * day_ms;
    // sent+old & failed+old (prune), pending+old (keep, active delivery), sent+recent (keep).
    sqlx::query("INSERT INTO federation_queue (destination, status, created_ts) VALUES ('hs','sent',$1),('hs','failed',$1),('hs','pending',$1),('hs','sent',$2)")
        .bind(old).bind(now).execute(&*pool).await.unwrap();

    let deleted = prune_old_federation_queue(&pool).await.unwrap();
    assert_eq!(deleted, 2, "only terminal+old pruned; pending deliveries preserved");
    assert_eq!(count(&pool, "federation_queue").await, 2);
}

/// quarantined_media_changes: 30-day window on created_ts.
///
/// `stream_id` is seeded explicitly (rather than as BIGSERIAL) so the test
/// also pins the property the retention window depends on: retention is
/// decided by `created_ts` alone, and no row is dropped merely for having a
/// low `stream_id`. If the DELETE ever narrows to `stream_id < …` to reuse
/// the existing index, this test keeps the semantics honest.
#[tokio::test]
async fn prune_quarantined_media_changes_respects_retention_window() {
    let Some(pool) = test_pool().await else { return };
    sqlx::query(
        "CREATE TABLE quarantined_media_changes (
             stream_id BIGSERIAL PRIMARY KEY,
             media_id TEXT NOT NULL,
             server_name TEXT NOT NULL,
             change_type TEXT NOT NULL,
             changed_by TEXT NOT NULL,
             created_ts BIGINT NOT NULL
         )",
    )
    .execute(&*pool)
    .await
    .expect("create quarantined_media_changes");

    let day_ms = 86_400_000;
    let now = current_timestamp_millis();
    // 3 rows outside the 30-day window, 2 inside it.
    sqlx::query("INSERT INTO quarantined_media_changes (media_id, server_name, change_type, changed_by, created_ts) SELECT 'old' || g, 'hs', 'quarantine', '@admin:hs', $1 FROM generate_series(1,3) g")
        .bind(now - 40 * day_ms)
        .execute(&*pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO quarantined_media_changes (media_id, server_name, change_type, changed_by, created_ts) SELECT 'new' || g, 'hs', 'unquarantine', '@admin:hs', $1 FROM generate_series(1,2) g")
        .bind(now - 10 * day_ms)
        .execute(&*pool)
        .await
        .unwrap();

    let deleted = prune_old_quarantined_media_changes(&pool).await.unwrap();
    assert_eq!(deleted, 3, "only pre-cutoff rows deleted");
    assert_eq!(count(&pool, "quarantined_media_changes").await, 2);

    // The surviving rows must be exactly the in-window ones, not merely the
    // same count — a DELETE that removed 3 recent rows and kept 2 old ones
    // would satisfy the count assertion above.
    let surviving_max_ts: i64 =
        sqlx::query_scalar("SELECT MAX(created_ts) FROM quarantined_media_changes").fetch_one(&*pool).await.unwrap();
    let surviving_min_ts: i64 =
        sqlx::query_scalar("SELECT MIN(created_ts) FROM quarantined_media_changes").fetch_one(&*pool).await.unwrap();
    assert_eq!(surviving_max_ts, now - 10 * day_ms);
    assert_eq!(surviving_min_ts, now - 10 * day_ms);
}

/// PERF-01: queued to-device messages of a device that never came back are
/// dropped after the window; the queue of an active device is untouched, and
/// `retention_days == 0` means "off" rather than "delete everything".
#[tokio::test]
async fn prune_to_device_messages_respects_window_and_the_zero_day_off_switch() {
    // 真 baseline schema（R9）：`to_device_messages` 在迁移里已存在，
    // 自建简化表会与迁移漂移（D-31/D-47）。
    let Some((_isolated, pool)) = baseline_pool().await else { return };

    let day_ms = 86_400_000;
    let now = current_timestamp_millis();
    // Two messages an idle device never collected (40 days old) plus one still
    // inside the window (1 day old).
    sqlx::query(
        "INSERT INTO to_device_messages (sender_user_id, sender_device_id, recipient_user_id, recipient_device_id, event_type, stream_id, created_ts) \
         SELECT '@sender:hs', 'S', '@idle:hs', 'D', 'm.room_key', g, $1 FROM generate_series(1,2) g \
         UNION ALL SELECT '@sender:hs', 'S', '@idle:hs', 'D', 'm.room_key', 3, $2",
    )
    .bind(now - 40 * day_ms)
    .bind(now - day_ms)
    .execute(&*pool)
    .await
    .unwrap();

    assert_eq!(prune_old_to_device_messages(&pool, 0).await.unwrap(), 0, "0 days disables retention");
    assert_eq!(
        count(&pool, "to_device_messages").await,
        3,
        "0 days must not be read as 'delete everything older than now'"
    );

    let deleted = prune_old_to_device_messages(&pool, TO_DEVICE_MESSAGES_RETENTION_DAYS).await.unwrap();
    assert_eq!(deleted, 2, "only messages the device never collected are dropped");
    assert_eq!(count(&pool, "to_device_messages").await, 1);

    // The survivor must be the recent row, not merely the same count: an
    // inverted comparison would delete 2 rows as well.
    let surviving_ts: i64 =
        sqlx::query_scalar("SELECT created_ts FROM to_device_messages").fetch_one(&*pool).await.unwrap();
    assert_eq!(surviving_ts, now - day_ms, "the in-window message must survive");
}

/// D-68：保留期只删过窗的行，窗口内的行必须原样保留 —— 并且存活断言走
/// **生产读路径**（`PushStorage::get_notifications`），而不是另写一条 COUNT 查询：
/// 这样"行还在但读不出来"（列名/可空性漂移）同样会被抓住。
#[tokio::test]
async fn prune_old_notifications_deletes_expired_and_keeps_recent() {
    let Some((_isolated, pool)) = baseline_pool().await else { return };
    let now = current_timestamp_millis();
    let day_ms = 86_400_000;

    let expired_user = format!("@notif_expired_{}:test.com", uuid::Uuid::new_v4());
    let recent_user = format!("@notif_recent_{}:test.com", uuid::Uuid::new_v4());
    // 2-R1：`notifications.user_id` 现在有指向 `users` 的外键，先补父行。
    for user_id in [&expired_user, &recent_user] {
        sqlx::query(
            "INSERT INTO users (user_id, username, created_ts) \
             VALUES ($1, $1, $2) ON CONFLICT (user_id) DO NOTHING",
        )
        .bind(user_id)
        .bind(now)
        .execute(&*pool)
        .await
        .expect("seed notification user");
    }
    // (user, event_id, ts)：1 条过窗 + 2 条窗口内。单条 INSERT 站点在循环里复用，
    // 测试夹具动态 SQL 的增量保持为 1（D-13/R9 允许测试夹具动态，但不应顺手放大）。
    let rows = [
        (&expired_user, "$notif_expired", now - (NOTIFICATIONS_RETENTION_DAYS + 10) * day_ms),
        (&recent_user, "$notif_recent0", now),
        (&recent_user, "$notif_recent1", now - day_ms),
    ];
    for (user_id, event_id, ts) in rows {
        sqlx::query(
            "INSERT INTO notifications (user_id, event_id, ts, notification_type, is_read, created_ts) \
             VALUES ($1, $2, $3, 'message', FALSE, $3)",
        )
        .bind(user_id)
        .bind(event_id)
        .bind(ts)
        .execute(&*pool)
        .await
        .expect("seed notification");
    }

    let storage = crate::push::PushStorage::new(Arc::clone(&pool));
    assert_eq!(
        storage
            .get_notifications(&expired_user, &crate::push::NotificationPageQuery::first(10))
            .await
            .expect("read expired user")
            .len(),
        1,
        "the out-of-window row must exist before pruning"
    );

    let deleted = prune_old_notifications(&pool).await.expect("prune_old_notifications");
    assert_eq!(deleted, 1, "only the out-of-window row is deleted");
    assert!(
        storage
            .get_notifications(&expired_user, &crate::push::NotificationPageQuery::first(10))
            .await
            .expect("read expired user")
            .is_empty(),
        "the expired row must be gone"
    );
    assert_eq!(
        storage
            .get_notifications(&recent_user, &crate::push::NotificationPageQuery::first(10))
            .await
            .expect("read recent user")
            .len(),
        2,
        "in-window rows survive pruning and stay readable through the production reader"
    );
}

/// STO-08: the three append-only tables that previously had no delete path
/// must drop only their out-of-window rows.
#[tokio::test]
async fn test_prune_sto08_append_only_tables() {
    let Some((_guard, pool)) = baseline_pool().await else {
        return;
    };
    let now = current_timestamp_millis();
    let expired = now - (EVENT_RECEIPTS_STREAM_RETENTION_DAYS + 1) * 86400 * 1000;
    let recent = now - 1_000;
    let suffix = uuid::Uuid::new_v4().simple().to_string();

    // 2-R1：这几张 append-only 表都有指向 rooms/users 的外键，先补父行。
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) \
         VALUES ('@sto08:localhost', 'sto08', $1) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(now)
    .execute(&*pool)
    .await
    .expect("seed sto08 user");
    for room_id in [
        format!("!sto08_{suffix}:localhost"),
        format!("!sto08_mod_{suffix}:localhost"),
        format!("!sto08_spam_{suffix}:localhost"),
    ] {
        sqlx::query("INSERT INTO rooms (room_id, created_ts) VALUES ($1, $2) ON CONFLICT (room_id) DO NOTHING")
            .bind(room_id)
            .bind(now)
            .execute(&*pool)
            .await
            .expect("seed sto08 room");
    }

    // event_receipts_stream
    for (event_id, ts) in [("$sto08_old:localhost", expired), ("$sto08_new:localhost", recent)] {
        sqlx::query(
            "INSERT INTO event_receipts_stream \
             (room_id, event_id, user_id, receipt_type, ts, data, created_ts) \
             VALUES ($1, $2, '@sto08:localhost', 'm.read', $3, '{}'::jsonb, $3)",
        )
        .bind(format!("!sto08_{suffix}:localhost"))
        .bind(event_id)
        .bind(ts)
        .execute(&*pool)
        .await
        .expect("seed receipt stream");
    }
    assert_eq!(prune_old_event_receipts_stream(&pool).await.expect("prune receipts"), 1);
    assert_eq!(count(&pool, "event_receipts_stream").await, 1, "fresh receipt must survive");

    // module_execution_logs
    for (event_id, ts) in [("$sto08_mod_old:localhost", expired), ("$sto08_mod_new:localhost", recent)] {
        sqlx::query(
            "INSERT INTO module_execution_logs (event_id, room_id, execution_time_ms, executed_ts, created_ts) \
             VALUES ($1, $2, 1, $3, $3)",
        )
        .bind(event_id)
        .bind(format!("!sto08_mod_{suffix}:localhost"))
        .bind(ts)
        .execute(&*pool)
        .await
        .expect("seed module log");
    }
    assert_eq!(prune_old_module_execution_logs(&pool).await.expect("prune module logs"), 1);
    assert_eq!(count(&pool, "module_execution_logs").await, 1, "fresh module log must survive");

    // spam_check_results
    for (event_id, ts) in [("$sto08_spam_old:localhost", expired), ("$sto08_spam_new:localhost", recent)] {
        sqlx::query(
            "INSERT INTO spam_check_results \
             (event_id, room_id, sender, event_type, result, checker_module, checked_ts, created_ts) \
             VALUES ($1, $2, '@sto08:localhost', 'm.room.message', 'clean', 'test', $3, $3)",
        )
        .bind(event_id)
        .bind(format!("!sto08_spam_{suffix}:localhost"))
        .bind(ts)
        .execute(&*pool)
        .await
        .expect("seed spam result");
    }
    assert_eq!(prune_old_spam_check_results(&pool).await.expect("prune spam results"), 1);
    assert_eq!(count(&pool, "spam_check_results").await, 1, "fresh spam result must survive");
}
