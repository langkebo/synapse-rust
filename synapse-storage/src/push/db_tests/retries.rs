//! ERR-03：`push_delivery_retries` 的入队 / 认领语义。

use super::*;
use crate::push::store_api::NewPushDeliveryRetry;
use crate::push::PushStorage;
use serde_json::json;

fn payload() -> serde_json::Value {
    json!({
        "notification": {"event_id": "$evt:test.com", "room_id": "!room:test.com"},
        "devices": [{"app_id": "com.example.app", "pushkey": "key_1"}],
    })
}

async fn enqueue(storage: &PushStorage, user_id: &str, due_in_ms: i64, retry_count: i32) {
    let body = payload();
    let next_retry_ts = synapse_common::current_timestamp_millis() + due_in_ms;
    storage
        .enqueue_push_delivery_retry(&NewPushDeliveryRetry {
            user_id,
            device_id: "DEV_1",
            url: "https://push.example.com/_matrix/push/v1/notify",
            payload: &body,
            retry_count,
            next_retry_ts,
            last_error: Some("boom"),
        })
        .await
        .expect("enqueue retry row");
}

#[tokio::test]
async fn claim_takes_only_due_rows_and_removes_them() {
    let (_guard, pool) = test_pool().await;
    let storage = PushStorage::new(pool.clone());
    let user_id = unique_user_id("due");

    enqueue(&storage, &user_id, -1_000, 0).await; // 已到期
    enqueue(&storage, &user_id, 3_600_000, 1).await; // 一小时后

    let now = synapse_common::current_timestamp_millis();
    let claimed = storage.claim_due_push_delivery_retries(10, now).await.expect("claim");

    assert_eq!(claimed.len(), 1, "只有到期行应被认领");
    assert_eq!(claimed[0].user_id, user_id);
    assert_eq!(claimed[0].device_id, "DEV_1");
    assert_eq!(claimed[0].url, "https://push.example.com/_matrix/push/v1/notify");
    assert_eq!(claimed[0].retry_count, 0);
    // 重投必须补发"同一条通知"，所以整包要能原样取回。
    assert_eq!(claimed[0].payload, payload());

    // 认领即删除：再跑一轮不应重复返回同一行。
    let again = storage.claim_due_push_delivery_retries(10, now).await.expect("claim again");
    assert!(again.is_empty(), "已认领的行不能再次出现");

    // 未到期的那行还在，时间推到一小时后才会出现。
    let later = storage.claim_due_push_delivery_retries(10, now + 7_200_000).await.expect("claim later");
    assert_eq!(later.len(), 1);
    assert_eq!(later[0].retry_count, 1);
}

#[tokio::test]
async fn claim_orders_by_due_time_and_honours_the_limit() {
    let (_guard, pool) = test_pool().await;
    let storage = PushStorage::new(pool.clone());
    let user_id = unique_user_id("limit");
    let now = synapse_common::current_timestamp_millis();

    // 三条都已到期，但到期时间不同：先入队更晚到期的，再入队更早的。
    enqueue(&storage, &user_id, -1_000, 2).await;
    enqueue(&storage, &user_id, -3_000, 0).await;
    enqueue(&storage, &user_id, -2_000, 1).await;

    let first = storage.claim_due_push_delivery_retries(2, now).await.expect("claim 2");
    assert_eq!(first.len(), 2, "limit 必须生效");
    // `next_retry_ts` 升序：最早到期的排前面。
    assert_eq!(first[0].retry_count, 0);
    assert_eq!(first[1].retry_count, 1);

    let rest = storage.claim_due_push_delivery_retries(10, now).await.expect("claim rest");
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].retry_count, 2);
}
