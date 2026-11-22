//! `actions_tests.rs` 的尾部用例（leave+forget 的投影删除）。
//!
//! 2026-11-21 继续外置：父文件受 `check_file_size_ratchet.py` 冻结。

use super::*;

/// The leave+forget path runs in a single transaction; the projection
/// delete must ride along with it.
#[tokio::test]
async fn leave_and_forget_removes_room_summary_projection() {
    let svc = build_service(Arc::new(InMemoryKeyRotationStorage::new())).await;
    svc.room_summary_service.add_member(summary_member_request(ROOM_ID, USER_ID, "join")).await.unwrap();

    svc.leave_and_forget(ROOM_ID, USER_ID).await.unwrap();

    let members = svc.room_summary_service.get_members(ROOM_ID).await.unwrap();
    assert!(
        members.iter().all(|m| m.user_id != USER_ID),
        "leave+forget must delete the summary projection, got: {members:?}"
    );
}
