//! 计数漂移回归：聚合根晚建 / 缺失时，`room_summaries` 的三个计数必须与子表一致。
//!
//! 2026-12-13 从 `members.rs` 拆出（该文件已触 600 行上限）。

use super::*;

/// 子表先于聚合根存在时，`ensure_summary` 的初值必须从子表派生，而不是硬编码 0。
///
/// 修复前的复现路径：投影里已有 1 join + 1 invite，根物化时写 0/0/0，随后把那条
/// invite 改成 join 时 `invited_member_count` 被减成 -1，撞
/// `ck_room_summaries_member_count_nonneg` —— 房间从此任何人都 join 不进来（500）。
#[tokio::test]
async fn test_ensure_summary_derives_counts_from_existing_members() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_drift_{suffix}:localhost");
    let joined = format!("@rs_drift_j_{suffix}:localhost");
    let invited = format!("@rs_drift_i_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &joined).await;
    ensure_test_user(&pool, &invited).await;

    // 只写子表，不建聚合根 —— 联邦房间经 RoomStorage::create_room 创建时就是这种形态。
    for (user_id, membership) in [(&joined, "join"), (&invited, "invite")] {
        sqlx::query(
            "INSERT INTO room_summary_members (room_id, user_id, membership, updated_ts, created_ts) VALUES ($1, $2, $3, 0, 0)",
        )
        .bind(&room_id)
        .bind(user_id)
        .bind(membership)
        .execute(&*pool)
        .await
        .unwrap();
    }

    let storage = RoomSummaryStorage::new(&pool);
    storage.ensure_summary(&room_id).await.unwrap();

    let summary = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(summary.member_count, Some(2));
    assert_eq!(summary.joined_member_count, Some(1));
    assert_eq!(summary.invited_member_count, Some(1));

    // 修复前这一步会返回 check 约束错误：invited_member_count 从 0 减到 -1。
    storage
        .update_member(
            &room_id,
            &invited,
            UpdateSummaryMemberRequest {
                display_name: None,
                avatar_url: None,
                membership: Some("join".to_string()),
                is_hero: None,
                last_active_ts: None,
            },
        )
        .await
        .unwrap();

    let summary = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(summary.member_count, Some(2));
    assert_eq!(summary.joined_member_count, Some(2));
    assert_eq!(summary.invited_member_count, Some(0));

    cleanup_summary_data(&pool, &suffix).await;
}

/// `add_member_in_tx` 在聚合根缺失时必须于本事务内补根：否则这次 delta 影响 0 行，
/// 子表多一行而计数不动，根晚些被物化时又按 0 起算。
#[tokio::test]
async fn test_add_member_in_tx_creates_missing_summary_root() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_txroot_{suffix}:localhost");
    let user_id = format!("@rs_txroot_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    assert!(storage.get_summary(&room_id).await.unwrap().is_none());

    // 生产调用形态：同一事务里先写权威成员行（`trg_sync_member_count` 此时因为
    // 聚合根还不存在而影响 0 行），再写投影。计数只能由 `add_member_in_tx` 补。
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO room_memberships (room_id, user_id, membership, joined_ts) VALUES ($1, $2, 'invite', 0)")
        .bind(&room_id)
        .bind(&user_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    storage
        .add_member_in_tx(
            CreateSummaryMemberRequest {
                room_id: room_id.clone(),
                user_id: user_id.clone(),
                display_name: None,
                avatar_url: None,
                membership: "invite".to_string(),
                is_hero: Some(false),
                last_active_ts: None,
            },
            &mut tx,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let summary = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(summary.member_count, Some(1));
    assert_eq!(summary.joined_member_count, Some(0));
    assert_eq!(summary.invited_member_count, Some(1));

    // invite -> join：修复前 invited_member_count 会从 0 变 -1。
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE room_memberships SET membership = 'join', joined_ts = 1 WHERE room_id = $1 AND user_id = $2")
        .bind(&room_id)
        .bind(&user_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    storage
        .add_member_in_tx(
            CreateSummaryMemberRequest {
                room_id: room_id.clone(),
                user_id: user_id.clone(),
                display_name: None,
                avatar_url: None,
                membership: "join".to_string(),
                is_hero: Some(false),
                last_active_ts: None,
            },
            &mut tx,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let summary = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(summary.member_count, Some(1));
    assert_eq!(summary.joined_member_count, Some(1));
    assert_eq!(summary.invited_member_count, Some(0));

    cleanup_summary_data(&pool, &suffix).await;
}

/// 聚合根已存在时，`room_memberships` 的写入已经由 `trg_sync_member_count` 记进
/// `room_summaries`；`add_member_in_tx` 不得再累加一次（同一次落库只记一次）。
#[tokio::test]
async fn test_add_member_in_tx_does_not_double_count_membership_trigger() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_txdup_{suffix}:localhost");
    let user_id = format!("@rs_txdup_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage.ensure_summary(&room_id).await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO room_memberships (room_id, user_id, membership, joined_ts) VALUES ($1, $2, 'join', 1)")
        .bind(&room_id)
        .bind(&user_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    storage
        .add_member_in_tx(
            CreateSummaryMemberRequest {
                room_id: room_id.clone(),
                user_id: user_id.clone(),
                display_name: None,
                avatar_url: None,
                membership: "join".to_string(),
                is_hero: Some(false),
                last_active_ts: None,
            },
            &mut tx,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let summary = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(summary.member_count, Some(1));
    assert_eq!(summary.joined_member_count, Some(1));

    cleanup_summary_data(&pool, &suffix).await;
}
