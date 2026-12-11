//! presence 订阅关系的 DB 测试（add/remove_subscription、get_subscriptions、get_subscribers）。
//!
//! 2026-12-11（CQ-04）：从 `presence/mod.rs` 拆出；夹具在 `test_support`，断言不变。

use super::test_support::{cleanup_presence_data, ensure_test_user, test_cache, test_pool};
use super::PresenceStorage;

// ================================================================
// add_subscription / remove_subscription
// ================================================================

#[tokio::test]
async fn test_add_subscription_subscribes() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let subscriber = format!("@pres_test_sub_a_{suffix}:localhost");
    let target = format!("@pres_test_sub_t_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &subscriber).await;
    ensure_test_user(&pool, &target).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.add_subscription(&subscriber, &target).await.expect("add_subscription should succeed");

    let subs = storage.get_subscriptions(&subscriber).await.expect("get_subscriptions should succeed");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0], target);

    let followers = storage.get_subscribers(&target).await.expect("get_subscribers should succeed");
    assert_eq!(followers.len(), 1);
    assert_eq!(followers[0], subscriber);

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_add_subscription_idempotent() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let subscriber = format!("@pres_test_idem_s_{suffix}:localhost");
    let target = format!("@pres_test_idem_t_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &subscriber).await;
    ensure_test_user(&pool, &target).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.add_subscription(&subscriber, &target).await.expect("first add_subscription");
    storage.add_subscription(&subscriber, &target).await.expect("second add_subscription should also succeed");

    let subs = storage.get_subscriptions(&subscriber).await.expect("get_subscriptions should succeed");
    assert_eq!(subs.len(), 1, "should only have one subscription");

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_remove_subscription_removes() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let subscriber = format!("@pres_test_rem_s_{suffix}:localhost");
    let target = format!("@pres_test_rem_t_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &subscriber).await;
    ensure_test_user(&pool, &target).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.add_subscription(&subscriber, &target).await.expect("add_subscription");
    storage.remove_subscription(&subscriber, &target).await.expect("remove_subscription should succeed");

    let subs = storage.get_subscriptions(&subscriber).await.expect("get_subscriptions should succeed");
    assert!(subs.is_empty(), "subscriptions should be empty after removal");

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_remove_subscription_idempotent() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let subscriber = format!("@pres_test_rem_ni_{suffix}:localhost");
    let target = format!("@pres_test_rem_nt_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &subscriber).await;
    ensure_test_user(&pool, &target).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    // Removing a non-existent subscription should succeed (no-op)
    let result = storage.remove_subscription(&subscriber, &target).await;
    assert!(result.is_ok(), "removing non-existent subscription should be ok");

    cleanup_presence_data(&pool, &suffix).await;
}

// ================================================================
// get_subscriptions
// ================================================================

#[tokio::test]
async fn test_get_subscriptions_returns_list() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let subscriber = format!("@pres_test_gsubs_s_{suffix}:localhost");
    let target_a = format!("@pres_test_gsubs_a_{suffix}:localhost");
    let target_b = format!("@pres_test_gsubs_b_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &subscriber).await;
    ensure_test_user(&pool, &target_a).await;
    ensure_test_user(&pool, &target_b).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.add_subscription(&subscriber, &target_a).await.expect("add sub a");
    storage.add_subscription(&subscriber, &target_b).await.expect("add sub b");

    let subs = storage.get_subscriptions(&subscriber).await.expect("get_subscriptions should succeed");
    assert_eq!(subs.len(), 2);
    assert!(subs.contains(&target_a));
    assert!(subs.contains(&target_b));

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_subscriptions_empty() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let subscriber = format!("@pres_test_gsubs_e_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &subscriber).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    let subs = storage.get_subscriptions(&subscriber).await.expect("get_subscriptions should succeed");
    assert!(subs.is_empty());

    cleanup_presence_data(&pool, &suffix).await;
}

// ================================================================
// get_subscribers
// ================================================================

#[tokio::test]
async fn test_get_subscribers_returns_list() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let target = format!("@pres_test_follow_t_{suffix}:localhost");
    let follower_a = format!("@pres_test_follow_a_{suffix}:localhost");
    let follower_b = format!("@pres_test_follow_b_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &target).await;
    ensure_test_user(&pool, &follower_a).await;
    ensure_test_user(&pool, &follower_b).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    storage.add_subscription(&follower_a, &target).await.expect("add sub a");
    storage.add_subscription(&follower_b, &target).await.expect("add sub b");

    let followers = storage.get_subscribers(&target).await.expect("get_subscribers should succeed");
    assert_eq!(followers.len(), 2);
    assert!(followers.contains(&follower_a));
    assert!(followers.contains(&follower_b));

    cleanup_presence_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_subscribers_empty() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let target = format!("@pres_test_follow_e_{suffix}:localhost");
    cleanup_presence_data(&pool, &suffix).await;
    ensure_test_user(&pool, &target).await;

    let storage = PresenceStorage::new(pool.clone(), test_cache());
    let followers = storage.get_subscribers(&target).await.expect("get_subscribers should succeed");
    assert!(followers.is_empty());

    cleanup_presence_data(&pool, &suffix).await;
}
