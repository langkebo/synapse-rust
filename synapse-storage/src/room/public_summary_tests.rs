//! P0-5：公开目录读取摘要投影（room_summaries）的用例。
//!
//! 单独成文件是为了让 `db_tests.rs` 保持在体积棘轮上限内。

use crate::room::{RoomStorage, RoomTypeFilter};
use crate::test_isolation::isolated_test_pool;

/// 公开目录读取摘要投影（room_summaries）的实时名称/简介/加入规则，
/// 不能返回 rooms 表建房间时写入的陈旧值。
#[tokio::test]
async fn test_get_public_rooms_paginated_prefers_live_summary_fields() {
    let isolated = isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    let storage = RoomStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!pubsummary_{suffix}:example.com");
    storage.create_room(&room_id, "@c:example.com", "invite", "10", true).await.unwrap();
    sqlx::query("UPDATE rooms SET name = $2, topic = $3, join_rules = 'invite' WHERE room_id = $1")
        .bind(&room_id)
        .bind("旧空间名称")
        .bind("旧空间简介")
        .execute(&*pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO room_summaries (room_id, name, topic, join_rules, is_space, room_type, member_count, created_ts, updated_ts) \
         VALUES ($1, $2, $3, 'public', TRUE, 'm.space', 2, 0, 0)",
    )
    .bind(&room_id)
    .bind("新空间名称")
    .bind("新空间简介")
    .execute(&*pool)
    .await
    .unwrap();

    let rooms = storage
        .get_public_rooms_paginated(50, None, None, &RoomTypeFilter::default())
        .await
        .expect("get_public_rooms_paginated should succeed");
    let room = rooms.iter().find(|r| r.room_id == room_id).expect("public room should be listed");
    assert_eq!(room.name.as_deref(), Some("新空间名称"));
    assert_eq!(room.topic.as_deref(), Some("新空间简介"));
    assert_eq!(room.join_rule, "public");
    assert_eq!(room.member_count, 2);

    let _ = sqlx::query("DELETE FROM room_summaries WHERE room_id = $1").bind(&room_id).execute(&*pool).await;
    let _ = storage.delete_room(&room_id).await;
}
