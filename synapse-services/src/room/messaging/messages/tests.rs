use super::*;
use crate::room::messaging::service::{MessagingService, MessagingServiceConfig};
use crate::room::summary::RoomSummaryService;
use std::sync::Arc;
use synapse_cache::{CacheConfig, CacheManager};
use synapse_storage::test_mocks::{
    InMemoryEventStore, InMemoryMemberStore, InMemoryRelationsStore, InMemoryRoomStore, InMemoryRoomSummaryStore,
};

/// Build a minimal MessagingService backed by in-memory stores.
// reason: 测试装配辅助按 async 约定保留，调用点统一 .await；函数体无异步操作
#[allow(clippy::unused_async)]
async fn make_service() -> MessagingService {
    let event_store = Arc::new(InMemoryEventStore::new());
    let room_summary_service = Arc::new(RoomSummaryService {
        storage: Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader: event_store.clone(),
        member_storage: Some(Arc::new(InMemoryMemberStore::new())),
    });
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    MessagingService::new(MessagingServiceConfig {
        event_reader: event_store.clone(),
        event_writer: event_store,
        room_storage: Arc::new(InMemoryRoomStore::new()),
        member_storage: Arc::new(InMemoryMemberStore::new()),
        server_name: "test.example.com".to_string(),
        beacon_service: None,
        relations_storage: Arc::new(InMemoryRelationsStore::new()),
        event_broadcaster: None,
        app_service_manager: None,
        key_rotation_manager: None,
        room_summary_service,
        cache,
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    })
}

// -------------------------------------------------------------------------
// send_message — requires real DB pool (begin() → live connection).
// Covered by integration tests. Here we verify the membership guard path.
// -------------------------------------------------------------------------

#[tokio::test]
async fn send_message_rejects_non_member() {
    let svc = make_service().await;
    let result = svc.send_message("!room:ex.com", "@alice:ex.com", "m.room.message", &json!({"body": "hi"})).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().to_lowercase().contains("not a member"), "expected forbidden error, got: {err}");
}

// -------------------------------------------------------------------------
// send_message_with_txn — requires real DB pool (begin() → live connection).
// Covered by integration tests. Here we verify the membership guard path.
// -------------------------------------------------------------------------

#[tokio::test]
async fn send_message_with_txn_rejects_non_member() {
    let svc = make_service().await;
    let result = svc
        .send_message_with_txn("!room:ex.com", "@alice:ex.com", "m.room.message", &json!({"body": "hi"}), "txn1")
        .await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().to_lowercase().contains("not a member"), "expected forbidden error, got: {err}");
}

// -------------------------------------------------------------------------
// get_room_messages — requires real DB pool for get_max_origin_server_ts_for_room.
// Covered by integration tests. Here we verify the membership guard path.
// -------------------------------------------------------------------------

#[tokio::test]
async fn get_room_messages_rejects_non_member_of_private_room() {
    let svc = make_service().await;
    let result = svc.get_room_messages("!room:ex.com", "@alice:ex.com", None, 20, "b").await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().to_lowercase().contains("not a member"), "expected forbidden error, got: {err}");
}

// -------------------------------------------------------------------------
// ephemeral events
// -------------------------------------------------------------------------

#[tokio::test]
async fn get_ephemeral_events_for_client_returns_empty_for_no_ephemeral() {
    let svc = make_service().await;
    let result = svc.get_ephemeral_events_for_client("!room:ex.com", 10).await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn set_typing_ephemeral_event_succeeds() {
    let svc = make_service().await;
    let result =
        svc.set_typing_ephemeral_event("!room:ex.com", "@alice:ex.com", &["@alice:ex.com".to_string()], 5000).await;
    assert!(result.is_ok(), "set_typing should not fail: {:?}", result);
}

#[tokio::test]
async fn clear_typing_ephemeral_event_succeeds() {
    let svc = make_service().await;
    let result = svc.clear_typing_ephemeral_event("!room:ex.com", "@alice:ex.com").await;
    assert!(result.is_ok(), "clear_typing should not fail: {:?}", result);
}

#[test]
fn next_event_ts_propagates_db_error() {
    let result = super::next_event_ts(1_000, Err(sqlx::Error::RowNotFound));
    assert!(result.is_err(), "DB 读取失败必须传播，不得退化为 0");
}

#[test]
fn next_event_ts_is_monotonic() {
    assert_eq!(super::next_event_ts(1_000, Ok(500)).expect("ok"), 1_000);
}

#[test]
fn next_event_ts_advances_past_max() {
    assert_eq!(super::next_event_ts(100, Ok(500)).expect("ok"), 501);
}

/// B9：`send_message_with_txn` 先提交事件、后写 `room_event_txn_dedup` 去重标记。
///
/// 标记写失败时事件已存在但去重表无记录 ⇒ 客户端重试会再建一条可见重复事件。
/// 修复后：标记失败必须先 soft-fail 刚创建的事件，再返回错误。
mod txn_dedup_compensation_tests {
    use crate::container::ServiceContainer;
    use std::sync::Arc;
    use synapse_cache::{CacheConfig, CacheManager};
    use synapse_common::current_timestamp_millis;

    /// 与 A1 的关系：本用例只关心去重补偿，与状态决议无关，夹具因此用裸 SQL 造房间
    /// （没有任何事件）。A1 之后 `persist_event` 构造 `auth_events` 时读当前状态是
    /// fail-closed 的：没有 `state_groups` 记录的房间会让事件**根本写不进去**，断言就
    /// 撞在 `Failed to send message` 上而不是目标路径。夹具因此给房间建一条**空的状态
    /// 记录** —— 无状态事件 ⇒ 空状态，正是夹具的本意。
    #[tokio::test]
    async fn dedup_marker_failure_soft_fails_the_created_event() {
        let pool = match crate::test_utils::prepare_isolated_test_pool().await {
            Ok(pool) => pool,
            Err(error) => {
                eprintln!("Skipping txn dedup compensation test, test database unavailable: {error}");
                return;
            }
        };
        let container = ServiceContainer::new_test_with_pool_and_cache(
            pool.clone(),
            Arc::new(CacheManager::new(&CacheConfig::default())),
        )
        .await;

        let room_id = "!txndedup:example.com";
        let user_id = "@txndedup:example.com";
        let now = current_timestamp_millis();
        // 三个夹具插入合并成一条 data-modifying CTE：SQLx 棘轮会把 #[cfg(test)]
        // 内联模块里的动态调用也计入，合并可少增 2 处（见基线文件的同类登记）。
        sqlx::query(
            r#"WITH r AS (
                   INSERT INTO rooms (room_id, creator, join_rules, room_version, is_public, history_visibility, created_ts, last_activity_ts)
                   VALUES ($1, $2, 'invite', '10', false, 'joined', $3, $3) ON CONFLICT (room_id) DO NOTHING
               ), u AS (
                   INSERT INTO users (user_id, username, created_ts) VALUES ($2, 'txndedup', $3)
                   ON CONFLICT (user_id) DO NOTHING
               ), m AS (
                   INSERT INTO room_memberships (room_id, user_id, membership) VALUES ($1, $2, 'join')
                   ON CONFLICT (room_id, user_id) DO NOTHING
               )
               SELECT 1"#,
        )
        .bind(room_id)
        .bind(user_id)
        .bind(now)
        .execute(&*pool)
        .await
        .expect("insert room/user/membership fixtures");

        // 空的状态记录：没有条目，读当前状态得到空集而不是 fail-closed。
        // 记录的锚事件受 `state_groups.event_id` 外键约束，必须是真实事件；`m.room.create`
        // 不在全文检索触发器的类型清单里，不会往 `event_search` 写行。
        let anchor_event_id = "$txndedup_create:example.com";
        synapse_storage::event::EventStorage::new(&pool, "example.com".to_string())
            .create_event_with_graph(
                synapse_storage::event::CreateEventParams {
                    event_id: anchor_event_id.to_string(),
                    room_id: room_id.to_string(),
                    user_id: user_id.to_string(),
                    event_type: "m.room.create".to_string(),
                    content: serde_json::json!({ "creator": user_id, "room_version": "12" }),
                    state_key: Some(String::new()),
                    origin_server_ts: now,
                    redacts: None,
                },
                &[],
                &[],
                1,
                None,
            )
            .await
            .expect("insert the anchor event for the state record");
        synapse_storage::state_groups::StateGroupStorage::new(&pool)
            .create_state_group(room_id, anchor_event_id, &format!("empty_{room_id}"), now)
            .await
            .expect("seed an empty state record for the fixture room");

        // 注入：只让**标记写入**失败，查重读取仍可用（否则会在 lookup 阶段就返回，
        // 根本走不到"事件已提交、标记未写"的目标路径）。
        // CHECK (false) NOT VALID 对既有行不校验、对**新插入行**强制校验 ⇒ INSERT 必失败。
        sqlx::query("ALTER TABLE room_event_txn_dedup ADD CONSTRAINT injected_fail_insert CHECK (false) NOT VALID")
            .execute(&*pool)
            .await
            .expect("inject dedup insert failure");

        let result = container
            .rooms
            .room_service
            .messaging()
            .send_message_with_txn(room_id, user_id, "m.room.message", &serde_json::json!({"body": "hi"}), "txn-1")
            .await;
        let err = result.expect_err("去重标记写入失败必须返回错误");
        assert!(
            err.to_string().contains("record txn dedup marker"),
            "必须是去重标记写入失败这条路径（事件已提交），实际错误 = {err}"
        );
        // 只数被发送的那条消息：夹具的锚事件（`m.room.create`）本来就不是 soft-fail。
        let visible: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events
             WHERE room_id = $1 AND sender = $2 AND event_type = 'm.room.message' AND soft_failed = FALSE",
        )
        .bind(room_id)
        .bind(user_id)
        .fetch_one(&*pool)
        .await
        .expect("count visible events");
        assert_eq!(visible, 0, "去重标记失败后，刚创建的事件必须 soft-fail；否则客户端重试会产生可见重复事件");
    }
}
