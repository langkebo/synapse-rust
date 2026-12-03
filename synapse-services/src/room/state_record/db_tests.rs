//! State-record DB tests (extracted from `state_record.rs` to satisfy the file-size ratchet).

use super::*;
use std::sync::Arc;
use synapse_storage::event::{CreateEventParams, EventStorage};
use synapse_storage::room::RoomStorage;

/// A real-baseline isolated schema (AGENTS R9), or `None` when no test
/// database is configured (mirrors the other `synapse-services` DB tests).
pub(super) async fn test_pool() -> Option<Arc<sqlx::PgPool>> {
    match crate::test_utils::prepare_isolated_test_pool().await {
        Ok(pool) => Some(pool),
        Err(error) => {
            eprintln!("Skipping state-record test, test database unavailable: {error}");
            None
        }
    }
}

pub(super) fn state_params(
    room_id: &str,
    event_id: &str,
    sender: &str,
    event_type: &str,
    state_key: &str,
    content: serde_json::Value,
    ts: i64,
) -> CreateEventParams {
    CreateEventParams {
        event_id: event_id.to_string(),
        room_id: room_id.to_string(),
        user_id: sender.to_string(),
        event_type: event_type.to_string(),
        content,
        state_key: Some(state_key.to_string()),
        origin_server_ts: ts,
        redacts: None,
    }
}

pub(super) fn message_params(room_id: &str, event_id: &str, sender: &str, ts: i64) -> CreateEventParams {
    CreateEventParams {
        event_id: event_id.to_string(),
        room_id: room_id.to_string(),
        user_id: sender.to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "msgtype": "m.text", "body": event_id }),
        state_key: None,
        origin_server_ts: ts,
        redacts: None,
    }
}

/// The room's DAG: a v12 create, `@alice`'s join, then two conflicting
/// `m.room.topic` events on sibling branches. Branch B is authored by a
/// non-member **and** is newer by `origin_server_ts`, so the timestamp
/// derivation and the auth rules disagree about the winner.
pub(super) async fn build_forked_room(storage: &EventStorage, room_id: &str) -> (String, String) {
    let now = current_timestamp_millis();
    let create = "$create:example.com";
    let alice_join = "$alice_join:example.com";
    let topic_a = "$topic_a:example.com";
    let topic_b = "$topic_b:example.com";

    storage
        .create_event_with_graph(
            state_params(
                room_id,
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
                room_id,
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
                room_id,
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
    storage
        .create_event_with_graph(
            state_params(
                room_id,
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

    (topic_a.to_string(), topic_b.to_string())
}

pub(super) async fn create_room(room_storage: &RoomStorage, room_id: &str) {
    room_storage.create_room(room_id, "@alice:example.com", "invite", "12", false).await.expect("room row");
}

pub(super) fn record<'a>(
    storage: &'a EventStorage,
    room_storage: &'a RoomStorage,
    state_groups: &'a StateGroupStorage,
    resolution_cache: &'a ResolutionCache,
) -> StateRecord<'a> {
    StateRecord { event_reader: storage, room_storage, state_groups, resolution_cache }
}

/// A `MessagingService` wired to real, DB-backed storages — so the **service
/// seam** can be exercised, not just [`StateRecord`] directly.
pub(super) fn messaging_service(pool: &Arc<sqlx::PgPool>) -> crate::room::messaging::service::MessagingService {
    use crate::room::messaging::service::MessagingServiceConfig;
    use crate::room::summary::RoomSummaryService;
    use synapse_cache::{CacheConfig, CacheManager};
    use synapse_storage::event::{EventReader, EventWriter};
    use synapse_storage::test_mocks::{InMemoryMemberStore, InMemoryRelationsStore, InMemoryRoomSummaryStore};

    let storage = Arc::new(EventStorage::new(pool, "example.com".to_string()));
    let event_reader: Arc<dyn EventReader> = storage.clone();
    let event_writer: Arc<dyn EventWriter> = storage;
    crate::room::messaging::service::MessagingService::new(MessagingServiceConfig {
        event_reader: event_reader.clone(),
        event_writer,
        room_storage: Arc::new(RoomStorage { pool: pool.clone() }),
        member_storage: Arc::new(InMemoryMemberStore::new()),
        server_name: "example.com".to_string(),
        beacon_service: None,
        relations_storage: Arc::new(InMemoryRelationsStore::new()),
        event_broadcaster: None,
        app_service_manager: None,
        key_rotation_manager: None,
        room_summary_service: Arc::new(RoomSummaryService {
            storage: Arc::new(InMemoryRoomSummaryStore::new()),
            event_reader,
            member_storage: Some(Arc::new(InMemoryMemberStore::new())),
        }),
        cache: Arc::new(CacheManager::new(&CacheConfig::default())),
        resolution_cache: ResolutionCache::new(),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    })
}

pub(super) async fn topic_id(storage: &EventStorage, room_id: &str) -> Option<String> {
    storage.get_state_event(room_id, "m.room.topic", "").await.expect("read topic").map(|event| event.event_id)
}

/// The topic according to the raw event-log derivation — what the read path
/// answered before the record existed (and what `SYNAPSE_ALLOW_STATE_TS_FALLBACK`
/// restores). Used to show *why* the DAG order and the sender clock disagree.
pub(super) async fn derived_topic_id(storage: &EventStorage, room_id: &str) -> Option<String> {
    storage
        .derive_state_from_event_log(room_id)
        .await
        .expect("derive")
        .into_iter()
        .find(|event| event.event_type.as_deref() == Some("m.room.topic") && event.state_key.as_deref() == Some(""))
        .map(|event| event.event_id)
}

/// M-5: 决议**结果缓存**。键覆盖全部输入（房间版本 + 状态集合投影 + 已加载事件集合），
/// 因此：同一冲突集合第二次必须命中且**返回同一状态图**；输入变化必须 MISS。
///
/// 这条用例同时是"缓存没有被静默旁路"的证明 —— 只断言结果相等是不够的，
/// 没命中的缓存同样会返回正确结果。
#[tokio::test]
pub(super) async fn resolution_cache_hits_on_the_same_fork_and_misses_when_inputs_change() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let storage = EventStorage::new(&pool, "example.com".to_string());
    let room_storage = RoomStorage { pool: pool.clone() };
    let room_id = format!("!rescache_{}:example.com", uuid::Uuid::new_v4());
    create_room(&room_storage, &room_id).await;

    let (topic_a, topic_b) = build_forked_room(&storage, &room_id).await;

    let cache = ResolutionCache::new();
    let mut walker = StateWalker::new(&storage, "12", &cache);
    let set_a = walker.state_at(&topic_a).await.expect("state at branch A");
    let set_b = walker.state_at(&topic_b).await.expect("state at branch B");

    let first = walker.resolve(&[set_a.clone(), set_b.clone()]).await.expect("first resolve");
    assert_eq!(cache.counts(), (0, 1), "首次决议必须是 MISS");

    let second = walker.resolve(&[set_a.clone(), set_b.clone()]).await.expect("second resolve");
    assert_eq!(cache.counts(), (1, 1), "同一冲突集合第二次必须命中缓存（否则这个缓存等于不存在）");
    assert_eq!(first, second, "HIT 与 MISS 必须返回同一状态图：键漏一个输入就会返回错误状态");

    // 分支遍历顺序不是输入语义：交换状态集合顺序后必须仍然命中。
    let reordered = walker.resolve(&[set_b.clone(), set_a.clone()]).await.expect("reordered resolve");
    assert_eq!(cache.counts(), (2, 1), "状态集合顺序不应造成 MISS（键按排序归一）");
    assert_eq!(first, reordered, "交换顺序不得改变结果");

    // 输入集合本身变化 ⇒ 必须 MISS（键覆盖状态集合投影）。
    walker.resolve(std::slice::from_ref(&set_a)).await.expect("single set");
    assert_eq!(cache.counts(), (2, 2), "只传一个状态集合是不同输入，必须 MISS");
}

/// M-5（跨请求共享）：两次**各自新建**的 walk（模拟两个请求）共用同一个
/// [`ResolutionCache`]，第二次的同一冲突集合必须命中第一次写入的条目 —— 证明缓存
/// 的生命周期不再被单次 walk（单次请求）限制。
#[tokio::test]
pub(super) async fn resolution_cache_is_shared_across_walks() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let storage = EventStorage::new(&pool, "example.com".to_string());
    let room_storage = RoomStorage { pool: pool.clone() };
    let room_id = format!("!rescache_shared_{}:example.com", uuid::Uuid::new_v4());
    create_room(&room_storage, &room_id).await;

    let (topic_a, topic_b) = build_forked_room(&storage, &room_id).await;

    let cache = ResolutionCache::new();

    // 请求 1：一次 walk 决议该分叉。
    let mut first_walk = StateWalker::new(&storage, "12", &cache);
    let set_a = first_walk.state_at(&topic_a).await.expect("state at branch A");
    let set_b = first_walk.state_at(&topic_b).await.expect("state at branch B");
    let first = first_walk.resolve(&[set_a, set_b]).await.expect("first request resolve");
    assert_eq!(cache.counts(), (0, 1), "请求 1 首次决议必须是 MISS");

    // 请求 2：**新建** walk（请求边界），输入相同 ⇒ 必须命中请求 1 写入的条目。
    let mut second_walk = StateWalker::new(&storage, "12", &cache);
    let set_a = second_walk.state_at(&topic_a).await.expect("state at branch A");
    let set_b = second_walk.state_at(&topic_b).await.expect("state at branch B");
    let second = second_walk.resolve(&[set_a, set_b]).await.expect("second request resolve");
    assert_eq!(cache.counts(), (1, 1), "跨请求的同一冲突集合必须命中共享缓存（否则缓存仍被单次 walk 限制）");
    assert_eq!(first, second, "跨请求 HIT 必须返回与 MISS 相同的状态图");
}

/// A fork is resolved with v2.1: the **authorised** branch wins even though the
/// rejected one is newer, and the read path then serves the record.
///
/// `serial(state_ts_fallback)`：本用例断言"无记录 ⇒ 当前状态读必须失败"，
/// 而 `txn_dedup_compensation_tests` 会临时设置 `SYNAPSE_ALLOW_STATE_TS_FALLBACK`
/// （进程级环境变量）。两条用例必须互斥，否则开关期间本断言会被"推导回退"答出来。
#[tokio::test]
#[serial_test::serial(state_ts_fallback)]
pub(super) async fn forked_state_is_resolved_and_served() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let storage = EventStorage::new(&pool, "example.com".to_string());
    let room_storage = RoomStorage { pool: pool.clone() };
    let state_groups = StateGroupStorage::new(&pool);
    let room_id = format!("!resolved_{}:example.com", uuid::Uuid::new_v4());
    create_room(&room_storage, &room_id).await;

    let (topic_a, topic_b) = build_forked_room(&storage, &room_id).await;

    // Before the record exists the read path fails closed (A1), so the only
    // thing that can answer is the explicit derivation — which picks the
    // branch the auth rules reject. This is the behaviour the wiring replaces.
    assert!(
        storage.get_state_event(&room_id, "m.room.topic", "").await.is_err(),
        "no record ⇒ the current-state read must fail closed"
    );
    assert_eq!(
        derived_topic_id(&storage, &room_id).await,
        Some(topic_b.clone()),
        "no record ⇒ the derivation still prefers the newer sender clock"
    );

    assert_eq!(
        storage.get_forward_extremities_in_room(&room_id, 64).await.expect("extremities").len(),
        2,
        "the two topic branches are the forward extremities"
    );

    record(&storage, &room_storage, &state_groups, &ResolutionCache::new())
        .after_state_event(&room_id, &topic_b, "m.room.topic", "")
        .await
        .expect("maintaining the record must succeed");

    assert!(
        !state_groups.get_room_state_groups(&room_id, 1).await.expect("groups").is_empty(),
        "resolving a fork must create a state record"
    );
    assert_eq!(
        topic_id(&storage, &room_id).await,
        Some(topic_a.clone()),
        "the record must serve the authorised branch, not the newer timestamp"
    );

    // The record is the whole current state, not only the conflicted key.
    let state = storage.get_state_events(&room_id).await.expect("state");
    let types: Vec<&str> = state.iter().filter_map(|event| event.event_type.as_deref()).collect();
    assert!(types.contains(&"m.room.create"), "unconflicted keys must survive: {types:?}");
    assert!(types.contains(&"m.room.member"), "unconflicted keys must survive: {types:?}");
}
