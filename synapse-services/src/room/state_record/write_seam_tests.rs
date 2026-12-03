//! State-record write-seam fold tests (split from `db_tests.rs` for the file-size ratchet).

use super::db_tests::{
    build_forked_room, create_room, derived_topic_id, message_params, messaging_service, record, state_params,
    test_pool, topic_id,
};
use super::*;
use synapse_storage::event::EventStorage;
use synapse_storage::room::RoomStorage;

/// A later state event on an unforked room is folded into the existing record,
/// so the record cannot go stale.
#[tokio::test]
async fn later_state_events_are_folded_into_the_record() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let storage = EventStorage::new(&pool, "example.com".to_string());
    let room_storage = RoomStorage { pool: pool.clone() };
    let state_groups = StateGroupStorage::new(&pool);
    let room_id = format!("!folded_{}:example.com", uuid::Uuid::new_v4());
    create_room(&room_storage, &room_id).await;

    let (topic_a, topic_b) = build_forked_room(&storage, &room_id).await;
    let cache = ResolutionCache::new();
    let record = record(&storage, &room_storage, &state_groups, &cache);
    record.after_state_event(&room_id, &topic_b, "m.room.topic", "").await.expect("resolve the fork");
    assert_eq!(topic_id(&storage, &room_id).await, Some(topic_a.clone()));

    // Merge the branches with a message (no state maintenance runs for it) so a
    // single tip remains, then write a topic that extends that tip.
    let now = current_timestamp_millis();
    let merge = "$merge:example.com";
    storage
        .create_event_with_graph(
            message_params(&room_id, merge, "@alice:example.com", now + 20),
            &[topic_a, topic_b],
            &[],
            4,
            None,
        )
        .await
        .expect("merge");
    assert_eq!(storage.get_forward_extremities_in_room(&room_id, 64).await.expect("tips"), vec![merge.to_string()]);

    let topic_c = "$topic_c:example.com";
    storage
        .create_event_with_graph(
            state_params(
                &room_id,
                topic_c,
                "@alice:example.com",
                "m.room.topic",
                "",
                serde_json::json!({ "topic": "branch-c" }),
                now + 21,
            ),
            &[merge.to_string()],
            &[],
            5,
            None,
        )
        .await
        .expect("topic c");
    record.after_state_event(room_id.as_str(), topic_c, "m.room.topic", "").await.expect("fold forward");

    assert_eq!(
        topic_id(&storage, &room_id).await,
        Some(topic_c.to_string()),
        "the record must reflect the newest state event"
    );
    let state = storage.get_state_events(&room_id).await.expect("state");
    assert!(state.iter().any(|event| event.event_type.as_deref() == Some("m.room.create")));
    assert!(state.iter().any(|event| event.event_type.as_deref() == Some("m.room.member")));
}

/// **The wiring test**: writing a forked state event through the service seam
/// (`MessagingService::create_event_with_graph`) must maintain the record, so
/// the read path serves the resolved state without anyone calling
/// [`StateRecord`] by hand.
///
/// This is the evidence the plan demands for every MSC4297 item — "implemented
/// but never called" is this repo's documented failure mode (plan §4.1).
#[tokio::test]
async fn the_service_write_seam_maintains_the_record() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let room_id = format!("!seam_{}:example.com", uuid::Uuid::new_v4());
    let room_storage = RoomStorage { pool: pool.clone() };
    create_room(&room_storage, &room_id).await;
    let service = messaging_service(&pool);

    let now = current_timestamp_millis();
    let create = "$create:example.com";
    let alice_join = "$alice_join:example.com";
    let topic_a = "$topic_a:example.com";
    let topic_b = "$topic_b:example.com";

    service
        .create_event_with_graph(
            state_params(
                &room_id,
                create,
                "@alice:example.com",
                "m.room.create",
                "",
                serde_json::json!({ "creator": "@alice:example.com", "room_version": "12" }),
                now,
            ),
            &[],
            &[],
            1,
            None,
        )
        .await
        .expect("create");
    service
        .create_event_with_graph(
            state_params(
                &room_id,
                alice_join,
                "@alice:example.com",
                "m.room.member",
                "@alice:example.com",
                serde_json::json!({ "membership": "join" }),
                now + 1,
            ),
            &[create.to_string()],
            &[create.to_string()],
            2,
            None,
        )
        .await
        .expect("join");
    service
        .create_event_with_graph(
            state_params(
                &room_id,
                topic_a,
                "@alice:example.com",
                "m.room.topic",
                "",
                serde_json::json!({ "topic": "branch-a" }),
                now + 2,
            ),
            &[alice_join.to_string()],
            &[create.to_string(), alice_join.to_string()],
            3,
            None,
        )
        .await
        .expect("topic a");
    // The fork: a second, newer topic on a sibling branch, written through the
    // same seam. The maintenance runs inside `create_event_with_graph`.
    service
        .create_event_with_graph(
            state_params(
                &room_id,
                topic_b,
                "@mallory:example.com",
                "m.room.topic",
                "",
                serde_json::json!({ "topic": "branch-b" }),
                now + 10,
            ),
            &[alice_join.to_string()],
            &[create.to_string()],
            3,
            None,
        )
        .await
        .expect("topic b");

    let storage = EventStorage::new(&pool, "example.com".to_string());
    assert!(
        !StateGroupStorage::new(&pool).get_room_state_groups(&room_id, 1).await.expect("groups").is_empty(),
        "writing the forking state event through the service must create the record"
    );
    assert_eq!(
        topic_id(&storage, &room_id).await,
        Some(topic_a.to_string()),
        "and the read path must serve the branch the auth rules authorise"
    );
}

/// **A4**：没有分叉、也没有记录的房间，第一次写状态事件时**播种**出记录。
///
/// 修复前这条必然红：`copy_forward` 在"无记录"分支直接 `Ok(())`，于是从未分叉的房间
/// 永远没有 state group，读路径永远走 `DISTINCT ON … origin_server_ts DESC`。
///
/// 用例故意让**第二条** topic 的 `origin_server_ts` **更旧**（DAG 上是后继）：
/// - 时间戳推导会选第一条（`ts` 更新）；
/// - 记录（copy-forward）会选第二条（DAG 顺序）；
/// ⇒ 读路径取到哪一条，直接证明"记录已经接管、推导不再被读"。
#[tokio::test]
async fn first_state_write_seeds_a_record_for_an_unforked_room() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let storage = EventStorage::new(&pool, "example.com".to_string());
    let room_storage = RoomStorage { pool: pool.clone() };
    let state_groups = StateGroupStorage::new(&pool);
    let room_id = format!("!seed_{}:example.com", uuid::Uuid::new_v4());
    create_room(&room_storage, &room_id).await;

    let now = current_timestamp_millis();
    let create = "$seed_create:example.com";
    let alice_join = "$seed_alice_join:example.com";
    let topic_1 = "$seed_topic_1:example.com";

    storage
        .create_event_with_graph(
            state_params(
                &room_id,
                create,
                "@alice:example.com",
                "m.room.create",
                "",
                serde_json::json!({ "creator": "@alice:example.com", "room_version": "12" }),
                now,
            ),
            &[],
            &[],
            1,
            None,
        )
        .await
        .expect("create");
    storage
        .create_event_with_graph(
            state_params(
                &room_id,
                alice_join,
                "@alice:example.com",
                "m.room.member",
                "@alice:example.com",
                serde_json::json!({ "membership": "join" }),
                now + 1,
            ),
            &[create.to_string()],
            &[create.to_string()],
            2,
            None,
        )
        .await
        .expect("alice join");
    storage
        .create_event_with_graph(
            state_params(
                &room_id,
                topic_1,
                "@alice:example.com",
                "m.room.topic",
                "",
                serde_json::json!({ "topic": "first" }),
                now + 2,
            ),
            &[alice_join.to_string()],
            &[create.to_string(), alice_join.to_string()],
            3,
            None,
        )
        .await
        .expect("topic 1");

    assert!(
        state_groups.get_room_state_groups(&room_id, 1).await.expect("groups").is_empty(),
        "前提：这条房间路径没有分叉，写状态事件之前也没有任何记录"
    );
    assert_eq!(
        derived_topic_id(&storage, &room_id).await,
        Some(topic_1.to_string()),
        "播种前读路径没有记录可用（A1 失败关闭），推导给出的仍是这条 topic"
    );

    record(&storage, &room_storage, &state_groups, &ResolutionCache::new())
        .after_state_event(&room_id, topic_1, "m.room.topic", "")
        .await
        .expect("the first state write must seed the record");

    let groups = state_groups.get_room_state_groups(&room_id, 10).await.expect("groups");
    assert_eq!(groups.len(), 1, "首个状态写必须正好播种出一条记录，实得 {} 条", groups.len());
    assert_eq!(
        state_groups.get_state_group_for_event(topic_1).await.expect("binding"),
        Some(groups[0].id),
        "触发写入的事件必须绑定到播种出的记录"
    );
    let entries = state_groups.get_state_at_group(groups[0].id).await.expect("entries");
    let has = |ty: &str, key: &str, eid: &str| {
        entries.iter().any(|e| e.event_type == ty && e.state_key == key && e.event_id == eid)
    };
    assert!(has("m.room.create", "", create), "记录里必须有 create");
    assert!(has("m.room.member", "@alice:example.com", alice_join), "记录里必须有成员事件");
    assert!(has("m.room.topic", "", topic_1), "记录里必须有刚写入的 topic");

    // 第二条 topic：DAG 上是 topic_1 的后继，但 origin_server_ts **更旧**。
    let topic_2 = "$seed_topic_2:example.com";
    storage
        .create_event_with_graph(
            state_params(
                &room_id,
                topic_2,
                "@alice:example.com",
                "m.room.topic",
                "",
                serde_json::json!({ "topic": "second-but-older-timestamp" }),
                now, // 比 topic_1 的 now+2 更旧
            ),
            &[topic_1.to_string()],
            &[create.to_string(), alice_join.to_string()],
            4,
            None,
        )
        .await
        .expect("topic 2");

    record(&storage, &room_storage, &state_groups, &ResolutionCache::new())
        .after_state_event(&room_id, topic_2, "m.room.topic", "")
        .await
        .expect("the second state write must fold forward");

    let groups = state_groups.get_room_state_groups(&room_id, 10).await.expect("groups");
    assert_eq!(groups.len(), 2, "第二次写状态事件应新增一条记录（不是重新播种）");
    assert_eq!(
        topic_id(&storage, &room_id).await,
        Some(topic_2.to_string()),
        "读路径必须返回 DAG 上更晚的那条 topic —— 时间戳更旧也一样。\
         若仍返回 `{}`，说明读路径还在走时间戳推导（A4 未生效）",
        topic_1
    );

    // A1 判据 ②（可变异自证）：同一次写入之后，推导**仍然**指向 topic_1，而记录
    // 指向 topic_2。两条路径给出相反答案 ⇒ 上面的断言确实来自记录，而不是
    // 因为推导恰好也选中了 topic_2。删掉记录读路径（或让读路径回落到推导），
    // 这条对照就会失败。
    assert_eq!(
        derived_topic_id(&storage, &room_id).await,
        Some(topic_1.to_string()),
        "推导必须仍按发送方时钟选 topic_1；记录与推导在此分歧，结论只能来自记录"
    );
}
