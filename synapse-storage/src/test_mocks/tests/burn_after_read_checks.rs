//! `InMemoryBurnAfterReadStore` 行为用例（feature = "burn-after-read"）。

use super::*;
use crate::test_mocks::tests::burn_after_read::InMemoryBurnAfterReadStore;
#[cfg(feature = "burn-after-read")]
#[tokio::test]
async fn burn_after_read_settings_round_trip() {
    let store = InMemoryBurnAfterReadStore::new();
    let result = store.get_settings("@alice:example.com", "!room:example.com").await.unwrap();
    assert!(result.is_none());

    let row = store.set_settings("@alice:example.com", "!room:example.com", true, 60_000).await.unwrap();
    assert!(row.is_enabled);
    assert_eq!(row.burn_after_ms, 60_000);

    let fetched = store.get_settings("@alice:example.com", "!room:example.com").await.unwrap().unwrap();
    assert!(fetched.is_enabled);
}

#[cfg(feature = "burn-after-read")]
#[tokio::test]
async fn burn_after_read_room_settings_are_shared_across_members() {
    // D17: the switch is room-level. Alice enables it; Bob, who never wrote a
    // row of his own, must observe the same enabled state.
    let store = InMemoryBurnAfterReadStore::new();
    store.set_settings("@alice:example.com", "!room:example.com", true, 30_000).await.unwrap();

    assert!(store.get_settings("@bob:example.com", "!room:example.com").await.unwrap().is_none());

    let room = store.get_room_settings("!room:example.com").await.unwrap().expect("room settings");
    assert!(room.is_enabled);
    assert_eq!(room.burn_after_ms, 30_000);
    assert_eq!(room.user_id, "@alice:example.com");

    assert!(store.get_room_settings("!other:example.com").await.unwrap().is_none());
}

#[cfg(feature = "burn-after-read")]
#[tokio::test]
async fn burn_after_read_schedule_and_expire() {
    let store = InMemoryBurnAfterReadStore::new();
    let now = current_timestamp_millis();

    store.schedule_burn("@alice:example.com", "!room:example.com", "$ev1", now + 60_000).await.unwrap();
    store.schedule_burn("@alice:example.com", "!room:example.com", "$ev2", now - 60_000).await.unwrap();
    store.schedule_burn("@alice:example.com", "!room:example.com", "$ev3", now - 30_000).await.unwrap();

    let pending = store.get_pending_burns("@alice:example.com", "!room:example.com").await.unwrap();
    assert_eq!(pending.len(), 3);

    let expired = store.get_expired_burns(now, 10).await.unwrap();
    assert_eq!(expired.len(), 2);

    // B26: the batch size comes from the caller, not a hardcoded constant.
    let limited = store.get_expired_burns(now, 1).await.unwrap();
    assert_eq!(limited.len(), 1, "get_expired_burns must honour the caller-supplied limit");
}

#[cfg(feature = "burn-after-read")]
#[tokio::test]
async fn burn_after_read_cancel_removes_from_pending() {
    let store = InMemoryBurnAfterReadStore::new();
    let now = current_timestamp_millis();

    store.schedule_burn("@alice:example.com", "!room:example.com", "$ev1", now + 60_000).await.unwrap();

    store.cancel_burn("@alice:example.com", "!room:example.com", "$ev1").await.unwrap();

    let pending = store.get_pending_burns("@alice:example.com", "!room:example.com").await.unwrap();
    assert!(pending.is_empty());
}

#[cfg(feature = "burn-after-read")]
#[tokio::test]
async fn burn_after_read_user_default() {
    let store = InMemoryBurnAfterReadStore::new();
    let result = store.get_user_default("@alice:example.com").await.unwrap();
    assert!(result.is_none());

    store.set_user_default("@alice:example.com", 30_000).await.unwrap();

    let fetched = store.get_user_default("@alice:example.com").await.unwrap().unwrap();
    assert_eq!(fetched.default_burn_ms, 30_000);
}
