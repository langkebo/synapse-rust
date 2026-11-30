//! `moderation_tests.rs` 的尾部用例（friend DM sync 钩子分派）。
//!
//! 2026-11-21 继续外置：父文件受 `check_file_size_ratchet.py` 冻结。

// 父模块提供 `build_membership_service` / `seed_moderation_fixture` 与录制钩子类型；
// 仅在 `friends` feature 下有用，故同样条件编译，避免 feature 关闭时成为未使用导入。
#[cfg(feature = "friends")]
use super::*;

#[cfg(feature = "friends")]
#[tokio::test]
async fn admin_moderation_dispatches_friend_dm_sync() {
    let (svc, user_store) = build_membership_service();
    let hook = Arc::new(RecordingFriendDmSync::default());
    svc.install_friend_dm_sync(
        &(hook.clone() as Arc<dyn crate::room::membership::friend_dm_sync::FriendDmMembershipSync>),
    );

    let room_id = "!hook-admin:test.localhost";
    let target = "@hooktarget:test.localhost";
    let admin = "@admin:test.localhost";
    seed_moderation_fixture(&svc, &user_store, room_id, target, admin).await;

    svc.admin_ban_user_membership(room_id, target, admin, Some("admin ban")).await.expect("admin ban");
    svc.admin_unban_user_membership(room_id, target, admin).await.expect("admin unban");
    svc.admin_kick_user_membership(room_id, target, admin, Some("admin kick")).await.expect("admin kick");

    assert_eq!(
        hook.calls(),
        vec![
            RecordedSync {
                room_id: room_id.to_string(),
                user_id: target.to_string(),
                state: "banned",
                changed_by: Some(admin.to_string()),
                reason: Some("admin ban".to_string()),
            },
            RecordedSync {
                room_id: room_id.to_string(),
                user_id: target.to_string(),
                state: "unbanned",
                changed_by: Some(admin.to_string()),
                reason: None,
            },
            RecordedSync {
                room_id: room_id.to_string(),
                user_id: target.to_string(),
                state: "kicked",
                changed_by: Some(admin.to_string()),
                reason: Some("admin kick".to_string()),
            },
        ]
    );
}

#[cfg(feature = "friends")]
#[tokio::test]
async fn moderation_survives_absent_or_failing_hook() {
    // No hook installed: moderation must be a no-op for the mirror, not an error.
    let (svc, user_store) = build_membership_service();
    let room_id = "!hook-absent:test.localhost";
    let target = "@hookabsent:test.localhost";
    let actor = "@mod:test.localhost";
    seed_moderation_fixture(&svc, &user_store, room_id, target, actor).await;
    svc.ban_user(room_id, target, actor, None).await.expect("ban without hook");

    // Failing hook: the moderation write already happened, so the error is swallowed.
    let (svc, user_store) = build_membership_service();
    let hook = Arc::new(RecordingFriendDmSync { fail: true, ..Default::default() });
    svc.install_friend_dm_sync(
        &(hook.clone() as Arc<dyn crate::room::membership::friend_dm_sync::FriendDmMembershipSync>),
    );
    let room_id = "!hook-failing:test.localhost";
    let target = "@hookfailing:test.localhost";
    seed_moderation_fixture(&svc, &user_store, room_id, target, actor).await;
    svc.admin_ban_user_membership(room_id, target, actor, None).await.expect("admin ban with failing hook");

    assert_eq!(hook.calls().len(), 1, "the failing hook must still have been invoked");
    let member =
        svc.member_storage.get_room_member(room_id, target).await.expect("get_room_member").expect("member present");
    assert_eq!(member.membership, "ban", "moderation must persist despite hook failure");
}
