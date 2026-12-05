//! STO-21：`beacon_locations -> beacon_info` 外键、级联删除与有界清理的 DB 用例。
//!
//! 单独成文件以守住 `beacon.rs` 的文件行数棘轮。

use std::sync::Arc;

use synapse_common::current_timestamp_millis;

type Pool = sqlx::PgPool;

async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<Pool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated test pool");
    let pool = isolated.pool();
    (isolated, pool)
}

fn sqlstate(err: &sqlx::Error) -> Option<String> {
    err.as_database_error().and_then(|db| db.code()).map(|code| code.into_owned())
}

async fn insert_beacon_info(pool: &Pool, event_id: &str, expires_at: Option<i64>) -> i64 {
    let now = current_timestamp_millis();
    sqlx::query_scalar(
        "INSERT INTO beacon_info (room_id, event_id, state_key, sender, timeout, is_live, asset_type, \
         created_ts, updated_ts, expires_at) \
         VALUES ('!sto21:localhost', $1, '@sto21:localhost', '@sto21:localhost', 3600000, TRUE, 'm.self', $2, $2, $3) \
         RETURNING id",
    )
    .bind(event_id)
    .bind(now)
    .bind(expires_at)
    .fetch_one(pool)
    .await
    .expect("insert beacon_info")
}

async fn insert_location(pool: &Pool, event_id: &str, beacon_info_id: &str) -> sqlx::Result<()> {
    let now = current_timestamp_millis();
    sqlx::query(
        "INSERT INTO beacon_locations (room_id, event_id, beacon_info_id, sender, uri, timestamp, created_ts) \
         VALUES ('!sto21:localhost', $1, $2, '@sto21:localhost', 'geo:1,2', $3, $3)",
    )
    .bind(event_id)
    .bind(beacon_info_id)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

async fn count_locations(pool: &Pool, beacon_info_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM beacon_locations WHERE beacon_info_id = $1")
        .bind(beacon_info_id)
        .fetch_one(pool)
        .await
        .expect("count beacon_locations")
}

#[tokio::test]
async fn beacon_location_rejects_unknown_beacon_info() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4();

    let err = insert_location(&pool, &format!("$sto21_orphan_{suffix}"), "missing-beacon-info")
        .await
        .expect_err("location for a nonexistent beacon_info must be rejected");

    assert_eq!(sqlstate(&err).as_deref(), Some("23503"), "expected foreign_key_violation, got: {err}");
}

#[tokio::test]
async fn deleting_beacon_info_cascades_locations() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4();
    let info_id = format!("$sto21_info_cascade_{suffix}");

    insert_beacon_info(&pool, &info_id, None).await;
    insert_location(&pool, &format!("$sto21_loc_cascade_{suffix}"), &info_id).await.expect("insert location");
    assert_eq!(count_locations(&pool, &info_id).await, 1);

    sqlx::query("DELETE FROM beacon_info WHERE event_id = $1")
        .bind(&info_id)
        .execute(&*pool)
        .await
        .expect("delete beacon_info");

    assert_eq!(count_locations(&pool, &info_id).await, 0, "locations must cascade with beacon_info");
}

#[tokio::test]
async fn cleanup_removes_only_expired_beacons_and_their_locations() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4();
    let storage = super::BeaconStorage::new(pool.clone());
    let now = current_timestamp_millis();

    let mut expired_ids = Vec::new();
    for i in 0..3 {
        let info_id = format!("$sto21_expired_{i}_{suffix}");
        insert_beacon_info(&pool, &info_id, Some(now - 60_000)).await;
        insert_location(&pool, &format!("$sto21_expired_loc_{i}_{suffix}"), &info_id).await.expect("insert location");
        expired_ids.push(info_id);
    }
    let live_id = format!("$sto21_live_{suffix}");
    insert_beacon_info(&pool, &live_id, Some(now + 60_000)).await;
    insert_location(&pool, &format!("$sto21_live_loc_{suffix}"), &live_id).await.expect("insert location");

    assert_eq!(storage.cleanup_expired_beacons().await.expect("cleanup"), 3);

    for info_id in &expired_ids {
        assert_eq!(count_locations(&pool, info_id).await, 0, "expired locations must disappear with their beacon");
    }
    assert_eq!(count_locations(&pool, &live_id).await, 1, "unexpired beacon and its location must survive");
}

#[tokio::test]
async fn cleanup_deletes_in_bounded_batches() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4();
    let storage = super::BeaconStorage::new(pool.clone());
    let now = current_timestamp_millis();

    // 每个 DELETE 语句实际删除的行数写进日志表：用于确认清理是分批而非一条全删。
    sqlx::raw_sql(
        r#"
        CREATE TABLE sto21_delete_batches (batch_no BIGSERIAL PRIMARY KEY, row_count BIGINT NOT NULL);
        CREATE FUNCTION sto21_log_batch() RETURNS TRIGGER LANGUAGE plpgsql AS $$
        DECLARE
            deleted BIGINT;
        BEGIN
            SELECT COUNT(*) INTO deleted FROM deleted_beacons;
            INSERT INTO sto21_delete_batches (row_count) VALUES (deleted);
            RETURN NULL;
        END $$;
        CREATE TRIGGER sto21_batch_log
            AFTER DELETE ON beacon_info
            REFERENCING OLD TABLE AS deleted_beacons
            FOR EACH STATEMENT EXECUTE FUNCTION sto21_log_batch();
        "#,
    )
    .execute(&*pool)
    .await
    .expect("install batch logging trigger");

    let expired = 2_500;
    sqlx::query(
        "INSERT INTO beacon_info (room_id, event_id, state_key, sender, timeout, is_live, asset_type, \
         created_ts, updated_ts, expires_at) \
         SELECT '!sto21:localhost', '$sto21_batch_' || g || '_' || $1, '@sto21:localhost', '@sto21:localhost', \
                3600000, TRUE, 'm.self', $2, $2, $3 \
         FROM generate_series(1, $4) AS g",
    )
    .bind(suffix.to_string())
    .bind(now)
    .bind(now - 60_000)
    .bind(expired as i64)
    .execute(&*pool)
    .await
    .expect("bulk insert expired beacons");

    assert_eq!(storage.cleanup_expired_beacons().await.expect("cleanup"), expired as u64);

    let batches: Vec<i64> = sqlx::query_scalar("SELECT row_count FROM sto21_delete_batches ORDER BY batch_no")
        .fetch_all(&*pool)
        .await
        .expect("read batch log");
    assert!(batches.len() >= 3, "2500 rows must take at least 3 batches, got {batches:?}");
    assert!(batches.iter().all(|&n| n <= 1000), "every batch must stay within the 1000-row bound, got {batches:?}");
}

#[tokio::test]
async fn orphan_cleanup_script_validates_fk_after_repair() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4();

    // 复现“历史库”形态：外键缺失期间写入孤儿行，再以 NOT VALID 补回外键。
    sqlx::raw_sql("ALTER TABLE beacon_locations DROP CONSTRAINT fk_beacon_locations_info;")
        .execute(&*pool)
        .await
        .expect("drop fk to simulate historical data");
    insert_location(&pool, &format!("$sto21_legacy_orphan_{suffix}"), "legacy-missing-info")
        .await
        .expect("legacy orphan insert");
    sqlx::raw_sql(
        "ALTER TABLE beacon_locations ADD CONSTRAINT fk_beacon_locations_info \
         FOREIGN KEY (beacon_info_id) REFERENCES beacon_info(event_id) ON DELETE CASCADE NOT VALID;",
    )
    .execute(&*pool)
    .await
    .expect("re-add fk as NOT VALID");

    sqlx::raw_sql(include_str!("../../../scripts/migration/cleanup_beacon_orphans.sql"))
        .execute(&*pool)
        .await
        .expect("orphan cleanup script must repair and validate");

    let validated: bool = sqlx::query_scalar(
        "SELECT convalidated FROM pg_constraint WHERE conname = 'fk_beacon_locations_info' \
         AND conrelid = 'beacon_locations'::regclass",
    )
    .fetch_one(&*pool)
    .await
    .expect("read constraint state");
    assert!(validated, "cleanup script must leave the foreign key validated");

    let orphans: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM beacon_locations WHERE beacon_info_id = 'legacy-missing-info'")
            .fetch_one(&*pool)
            .await
            .expect("count orphans");
    assert_eq!(orphans, 0);
}
