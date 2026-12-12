#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! STICKY-LAZY-01（上游 #20376）：MSC4354 置顶事件在 `/sync` 上的两条硬约束。
//!
//! 1. `lazy_load_members` 下，置顶事件的 **sender** 必须进本房间的 `state` —— 置顶不骑
//!    timeline，作者不会被「timeline 发送者」那条白名单规则带出来，客户端只看到置顶、拼不出
//!    作者。用例构造的正是**只有并回成员事件才能看到作者**的形态：增量同步（`state` 是
//!    delta，本就不含该成员）、timeline 未裁剪（走白名单分支而非「重建形态」）、且该 sender
//!    在窗口内既没发消息也没改成员。
//! 2. 每房间置顶条数上限 100（上游把 MSC4354 扩展的 `limit` 做成按房间生效，缺省即硬上限）。
//!
//! 夹具走**生产路径**（真 `RoomService` 建房 / 邀请 / join / 发消息、真 `EventStorage` 落库），
//! 只把 `sticky_event_storage` 显式注入 `SyncService`——`SyncService::new` 恒为 `None`，
//! 用它会让本文件恒空通过。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use sqlx::{Pool, Postgres};
use synapse_common::current_timestamp_millis;
use synapse_e2ee::device_keys::DeviceKeyStorage;
use synapse_e2ee::key_rotation::KeyRotationStorage;
use synapse_e2ee::to_device::ToDeviceStorage;
use synapse_rust::cache::{CacheConfig, CacheManager};
use synapse_rust::common::config::PerformanceConfig;
use synapse_rust::common::metrics::MetricsCollector;
use synapse_rust::common::Validator;
use synapse_services::room::service::{CreateRoomConfig, RoomService};
use synapse_services::room::summary::RoomSummaryService;
use synapse_services::sync_service::{SyncService, SyncServiceDeps};
use synapse_storage::device::DeviceStorage;
use synapse_storage::event::EventStorage;
use synapse_storage::membership::RoomMemberStorage;
use synapse_storage::presence::PresenceStorage;
use synapse_storage::room::RoomStorage;
use synapse_storage::room_summary::RoomSummaryStorage;
use synapse_storage::sticky_event::StickyEventStorage;
use synapse_storage::user::{UserStorage, UserStore};
use synapse_storage::{AccountDataStorage, CreateFilterRequest, FilterStorage, RoomAccountDataStorage};

/// 远端 origin：房级置顶行的 owner key（裸服务器名，不是 `@user:server`），对房间内所有成员可见。
const REMOTE_ORIGIN: &str = "remote.example";

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn unique_id() -> u64 {
    TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
}

async fn create_test_user(pool: &Pool<Postgres>, user_id: &str, username: &str) {
    sqlx::query(
        r#"
        INSERT INTO users (user_id, username, created_ts)
        VALUES ($1, $2, $3)
        ON CONFLICT (user_id) DO NOTHING
        "#,
    )
    .bind(user_id)
    .bind(username)
    .bind(current_timestamp_millis())
    .execute(pool)
    .await
    .expect("创建测试用户失败");
}

fn create_room_service(
    pool: &Arc<Pool<Postgres>>,
    room_storage: Arc<RoomStorage>,
    member_storage: Arc<RoomMemberStorage>,
    event_storage: Arc<EventStorage>,
    user_storage: Arc<dyn UserStore>,
) -> RoomService {
    let room_summary_storage = Arc::new(RoomSummaryStorage::new(pool));
    let room_summary_service =
        Arc::new(RoomSummaryService::new(room_summary_storage, event_storage.clone(), Some(member_storage.clone())));
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let invite_policy_gate = Arc::new(synapse_services::invite_blocklist_service::InviteBlocklistService::new(
        Arc::new(synapse_storage::invite_blocklist::InviteBlocklistStorage::new(pool.clone())),
        Arc::new(AccountDataStorage::new(pool)),
    ));

    RoomService::new(synapse_services::room::service::RoomServiceConfig {
        room_storage,
        member_storage,
        event_reader: Some(event_storage.clone()),
        event_writer: Some(event_storage),
        room_tag_storage: Arc::new(synapse_storage::room_tag::RoomTagStorage::new(pool.clone())),
        user_storage,
        room_auth: Arc::new(synapse_services::auth::AuthService::new(
            pool,
            cache.clone(),
            Arc::new(MetricsCollector::new()),
            &synapse_rust::common::config::SecurityConfig::default(),
            "localhost",
        )),
        room_summary_service,
        validator: Arc::new(Validator::default()),
        server_name: "localhost".to_string(),
        worker: Default::default(),
        task_queue: None,
        relations_storage: Arc::new(synapse_storage::relations::RelationsStorage::new(pool)),
        event_broadcaster: Some(Arc::new(synapse_federation::event_broadcaster::EventBroadcaster::new(
            "localhost".to_string(),
        ))),
        app_service_manager: None,
        key_rotation_manager: None,
        federation_client: None,
        beacon_service: None,
        sticky_event_storage: Arc::new(StickyEventStorage::new(pool.clone())),
        cache,
        key_rotation_storage: None,
        db_pool: None,
        device_list_storage: Some(Arc::new(DeviceStorage::new(pool))),
        policy_service: None,
        invite_policy_gate,
        event_admission_gate: Arc::new(synapse_services::test_mocks::FakeEventAdmissionGate::new()),
    })
    .expect("RoomService::new")
}

/// 一份真实房间状态 + 一个**带 sticky storage** 的 `SyncService`。
struct Fixture {
    pool: Arc<Pool<Postgres>>,
    user_id: String,
    room_id: String,
    sync_service: SyncService,
    room_service: RoomService,
}

impl Fixture {
    async fn build() -> Self {
        let pool = crate::require_test_pool().await;
        let id = unique_id();
        let user_id = format!("@stickylazy_{id}:localhost");
        create_test_user(&pool, &user_id, &format!("stickylazy_{id}")).await;

        let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
        let member_storage = Arc::new(RoomMemberStorage::new(&pool, "localhost"));
        let event_storage = Arc::new(EventStorage::new(&pool, "localhost".to_string()));
        let user_storage: Arc<dyn UserStore> = Arc::new(UserStorage::new(&pool, cache.clone()));
        let room_service = create_room_service(
            &pool,
            Arc::new(RoomStorage::new(&pool)),
            member_storage.clone(),
            event_storage.clone(),
            user_storage,
        );

        let sync_service = SyncService::from_deps(SyncServiceDeps {
            presence_storage: Arc::new(PresenceStorage::new(pool.clone(), cache.clone())),
            member_storage,
            event_reader: event_storage,
            room_account_data_storage: Arc::new(RoomAccountDataStorage::new(&pool)),
            account_data_storage: Arc::new(AccountDataStorage::new(&pool)),
            filter_storage: Arc::new(FilterStorage::new(&pool)),
            device_storage: Arc::new(DeviceStorage::new(&pool)),
            device_key_storage: Arc::new(DeviceKeyStorage::new(&pool)),
            key_rotation_storage: KeyRotationStorage::new(pool.clone()),
            to_device_storage: ToDeviceStorage::new(&pool),
            metrics: Arc::new(MetricsCollector::new()),
            performance: PerformanceConfig::default(),
            cache,
            event_notifier: None,
            sticky_event_storage: Some(Arc::new(StickyEventStorage::new(pool.clone()))),
            push_storage: None,
            msc4210_enabled: true,
            msc4075_enabled: false,
        });

        let config = CreateRoomConfig { name: Some(format!("Sticky lazy {id}")), ..Default::default() };
        let room = room_service.lifecycle.create_room(&user_id, config).await.unwrap();
        let room_id = room["room_id"].as_str().unwrap().to_string();

        Self { pool, user_id, room_id, sync_service, room_service }
    }

    /// 按生产路径加成员（invite → join），返回其 user_id。
    async fn add_member(&self, suffix: &str) -> String {
        let user_id = format!("@stickylazy_peer_{suffix}:localhost");
        create_test_user(&self.pool, &user_id, &format!("stickylazy_peer_{suffix}")).await;
        self.room_service.membership.invite_user(&self.room_id, &self.user_id, &user_id, None).await.expect("邀请失败");
        self.room_service.membership.join_room(&self.room_id, &user_id).await.expect("入房失败");
        user_id
    }

    /// 以**指定用户**身份发一条消息，返回 `event_id`。
    async fn send_as(&self, sender: &str, body: &str) -> String {
        let content = json!({ "msgtype": "m.text", "body": body });
        let event = self
            .room_service
            .messaging
            .send_message(&self.room_id, sender, "m.room.message", &content)
            .await
            .expect("发消息失败");
        event["event_id"].as_str().expect("send_message 必须返回 event_id").to_string()
    }

    async fn sync_from(&self, filter_id: Option<&str>, since: Option<&str>) -> Value {
        self.sync_service
            .sync(&self.user_id, None, 0, false, "online", filter_id, since, false, false)
            .await
            .expect("/sync 失败")
    }

    /// 存一个请求懒加载的 filter，返回 filter_id。
    async fn store_lazy_filter(&self) -> String {
        let filter_id = format!("sticky-lazy-{}", unique_id());
        FilterStorage::new(&self.pool)
            .create_filter(CreateFilterRequest {
                user_id: self.user_id.clone(),
                filter_id: filter_id.clone(),
                content: json!({ "room": { "state": { "lazy_load_members": true } } }),
            })
            .await
            .expect("写 filter 失败");
        filter_id
    }
}

/// 房间段（`rooms.join[room_id]`）。
fn join_room<'a>(response: &'a Value, room_id: &str) -> &'a Value {
    &response["rooms"]["join"][room_id]
}

/// `state.events` 里出现过的 `(type, state_key)`。
fn state_entries(room: &Value, key: &str) -> Vec<(String, String)> {
    room[key]["events"]
        .as_array()
        .unwrap_or_else(|| panic!("{key}.events 不是数组：{room}"))
        .iter()
        .map(|event| {
            (
                event["type"].as_str().unwrap_or_default().to_string(),
                event["state_key"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// STICKY-LAZY-01 ①：懒加载下，置顶作者的成员事件必须出现在 `state` 里。
///
/// 形态是关键：**增量**同步（`state` 是 delta，本就不含该成员）+ timeline 未裁剪（走白名单
/// 分支）+ 该作者在窗口内既没发消息也没改成员 —— 只有「把置顶 sender 并回 state 并放行白名单」
/// 才能让客户端拿到作者。
#[tokio::test]
async fn lazy_load_members_include_the_sender_of_a_sticky_event() {
    let fixture = Fixture::build().await;
    let puppeteer = fixture.add_member("author").await;
    // 置顶指向该作者的一条消息：sender 即该作者。
    let pinned_event_id = fixture.send_as(&puppeteer, "pinned by a remote peer").await;

    // 锚点：初始同步拿 since 令牌（此后的增量窗口里只剩房主自己的活动）。
    let initial = fixture.sync_from(None, None).await;
    let since = initial["next_batch"].as_str().expect("next_batch 必须是字符串").to_string();

    // 远端置顶以房级行落库（owner key 是裸 origin），房主可见。
    StickyEventStorage::new(fixture.pool.clone())
        .set_is_sticky_event(&fixture.room_id, REMOTE_ORIGIN, &pinned_event_id, "m.room.message", true, None)
        .await
        .expect("写置顶失败");

    // 窗口内只有房主的一条消息：房间因此入选，且 timeline 不裁剪（`limited` 为假）。
    fixture.send_as(&fixture.user_id, "own activity after the anchor").await;

    let filter_id = fixture.store_lazy_filter().await;
    let response = fixture.sync_from(Some(&filter_id), Some(&since)).await;
    let room = join_room(&response, &fixture.room_id);
    assert_eq!(room["timeline"]["limited"], json!(false), "本用例要求 timeline 未裁剪（走白名单分支）");

    let sticky = room["sticky_events"].as_array().expect("置顶房间必须带 sticky_events");
    assert_eq!(sticky.len(), 1);
    assert_eq!(sticky[0]["event_id"], json!(pinned_event_id));

    let entries = state_entries(room, "state");
    assert!(
        entries.contains(&("m.room.member".to_string(), puppeteer.clone())),
        "懒加载必须放行置顶作者的成员事件，实际 state.events = {entries:?}"
    );

    // 反向对照：没有 `lazy_load_members` 时不加这条（此处 state 是 delta，故空）。
    let plain = fixture.sync_from(None, Some(&since)).await;
    assert!(
        state_entries(join_room(&plain, &fixture.room_id), "state")
            .iter()
            .all(|(event_type, state_key)| !(event_type == "m.room.member" && state_key == &puppeteer)),
        "非懒加载请求不应被并入置顶作者"
    );
}

/// STICKY-LAZY-01 ②：每房间置顶条数上限 100。
#[tokio::test]
async fn sticky_events_are_capped_per_room() {
    let fixture = Fixture::build().await;
    let storage = StickyEventStorage::new(fixture.pool.clone());
    // 101 个不同的 `event_type`：`DISTINCT ON (event_type)` 会全部留下，正好越过上限 1 条。
    for index in 0..101 {
        storage
            .set_is_sticky_event(
                &fixture.room_id,
                REMOTE_ORIGIN,
                &format!("$pinned_{index}:remote.example"),
                &format!("m.room.pinned_{index}"),
                true,
                None,
            )
            .await
            .expect("写置顶失败");
    }

    let response = fixture.sync_from(None, None).await;
    let room = join_room(&response, &fixture.room_id);
    let sticky = room["sticky_events"].as_array().expect("置顶房间必须带 sticky_events");
    assert_eq!(sticky.len(), 100, "每房间置顶条数上限是 100（上游缺省即硬上限）");
}
