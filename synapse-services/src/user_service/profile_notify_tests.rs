//! `update_profile` 通知共享房间成员的用例。
//!
//! 单独成文件是为了让父模块 `user_service.rs` 保持在体积棘轮上限内。

use std::time::Duration;

use super::*;
use synapse_storage::test_mocks::{FakeUserStore, InMemoryMemberStore};

#[tokio::test]
async fn update_profile_notifies_shared_room_members() {
    let user_storage: Arc<dyn UserStore> = Arc::new(FakeUserStore::new());
    let member_store = Arc::new(InMemoryMemberStore::new());

    // Seed: alice and bob in room1; alice and carol in room2; dave in room3 (not shared)
    member_store.add_member("!room1:test", "@alice:example.com", "join", None).await.unwrap();
    member_store.add_member("!room1:test", "@bob:example.com", "join", None).await.unwrap();
    member_store.add_member("!room2:test", "@alice:example.com", "join", None).await.unwrap();
    member_store.add_member("!room2:test", "@carol:example.com", "join", None).await.unwrap();
    member_store.add_member("!room3:test", "@dave:example.com", "join", None).await.unwrap();

    // 先注册 waiter 再更新 profile：Notify::notify_waiters 不保存许可，必须提前 enable。
    let notifier = EventNotifier::new();
    let bob_slot = notifier.slots_for("@bob:example.com", &[]).remove(0);
    let carol_slot = notifier.slots_for("@carol:example.com", &[]).remove(0);
    let dave_slot = notifier.slots_for("@dave:example.com", &[]).remove(0);
    let alice_slot = notifier.slots_for("@alice:example.com", &[]).remove(0);
    let mut bob_wait = Box::pin(bob_slot.notified());
    let mut carol_wait = Box::pin(carol_slot.notified());
    let mut dave_wait = Box::pin(dave_slot.notified());
    let mut alice_wait = Box::pin(alice_slot.notified());
    bob_wait.as_mut().enable();
    carol_wait.as_mut().enable();
    dave_wait.as_mut().enable();
    alice_wait.as_mut().enable();

    let svc = UserService::new(user_storage);
    svc.set_member_storage(member_store.clone());
    svc.set_event_notifier(notifier);

    let result = svc.update_profile("@alice:example.com", Some("Alice Updated"), None).await;
    assert!(result.is_ok(), "profile update should succeed: {:?}", result);

    // 同房间其他成员必须被唤醒，以便 sliding sync 拉取 profile_updates 扩展。
    assert!(
        tokio::time::timeout(Duration::from_millis(200), bob_wait.as_mut()).await.is_ok(),
        "bob should be notified"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(200), carol_wait.as_mut()).await.is_ok(),
        "carol should be notified"
    );
    // 非共享房间用户与本人不应收到通知。
    assert!(
        tokio::time::timeout(Duration::from_millis(50), dave_wait.as_mut()).await.is_err(),
        "dave should not be notified"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), alice_wait.as_mut()).await.is_err(),
        "alice should not be notified for her own profile update"
    );
}
