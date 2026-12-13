//! 行为守卫：`NotifyingEventWriter` 必须在事件写成功后**真的唤醒 sync 等待者**。
//!
//! ## 这个守卫要抓的失败模式
//!
//! `EventWriter` 是超宽 trait，两个装饰器各有近 20 个方法，实现几乎都是
//! `self.inner.xxx(...)` 的一行转发。危险在于：**转发写了，但漏了 `after_commit`**。
//!
//! 这种漏改的完整闭环是：
//!
//! 1. 编译**通过**（方法实现了，签名匹配）；
//! 2. 单元测试**通过**（`EventWriter` 契约本身没被违反）；
//! 3. 线上表现为「消息写进库了，但 long-polling 的客户端不返回」——
//!    用户要手动刷新才看到新消息。
//!
//! 同类守卫 `event_writer_impl_coverage_tests` 只比对**方法名集合**，
//! 对「方法体里少了一行」完全无能为力（实测：删掉 `after_commit` 调用后它仍全绿）。
//! 本文件补上行为维度的断言。
//!
//! ## 为什么不需要数据库
//!
//! * `EventNotifier` 的本地唤醒走 `DashMap<String, Arc<Notify>>`——无 Redis 时纯内存；
//! * `slots_for(user, rooms)` 取出 `Arc<Notify>`（sync 长轮询就是这么订阅的）；
//! * 内层 writer 用 `InMemoryEventStore`，它的 `pool()` 是惰性 pool，不连真库。
//!
//! 因此本文件三个用例**不依赖 `TEST_DATABASE_URL`**，在纯单元车道就能跑。
//!
//! ## ⚠️ `notify_waiters` 的语义（这里踩过坑）
//!
//! `EventNotifier::notify_room` 内部调 `Notify::notify_waiters()`，
//! 它**只唤醒调用那一刻已注册的等待者**，且**不保存 permit**（与 `notify_one` 不同）。
//!
//! 所以**不能**写成「先 `create_event`，再 `slot.notified().await`」——
//! 那时已无等待者，会得到「没被唤醒」的**假红**。正确做法见 [`woken_by`]：
//! 先让等待者真正挂到 `Notify` 上，再触发。
//!
//! ## 红证明
//!
//! 把 `synapse-services/src/notifying_event_writer/impls.rs::create_event` 里的
//! `if autocommit { self.after_commit(...).await; }` 整块删掉，
//! `room_slot_woken_after_create_event` 必须失败（"没被唤醒"）；恢复后转绿。

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use synapse_services::event_notifier::EventNotifier;
use synapse_services::notifying_event_writer::NotifyingEventWriter;
use synapse_storage::event::{CreateEventParams, EventWriter};
use synapse_storage::test_mocks::InMemoryEventStore;

/// 等待唤醒的上限。唤醒本身是同步的（`notify_waiters` 立刻放行），
/// 这里只是给「本不该被唤醒」的用例一个明确的判负窗口。
const WAKE_TIMEOUT: Duration = Duration::from_secs(2);

fn params(room_id: &str, event_type: &str, state_key: Option<&str>) -> CreateEventParams {
    CreateEventParams {
        event_id: format!("$probe_{}:example.com", uuid::Uuid::new_v4().simple()),
        room_id: room_id.to_string(),
        user_id: "@probe:example.com".to_string(),
        event_type: event_type.to_string(),
        content: json!({"body": "probe"}),
        state_key: state_key.map(|s| s.to_string()),
        origin_server_ts: 1_700_000_000_000,
        redacts: None,
    }
}

/// 装饰器 + 可观察的两个 slot。顺序与 `slots_for` 一致：`[user, room]`。
fn fixture(
    room_id: &str,
    user_id: &str,
) -> (Arc<NotifyingEventWriter>, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
    let notifier = EventNotifier::new();
    let slots = notifier.slots_for(user_id, &[room_id.to_string()]);
    let user_slot = slots[0].clone();
    let room_slot = slots[1].clone();

    let inner: Arc<dyn EventWriter> = Arc::new(InMemoryEventStore::new());
    let writer = Arc::new(NotifyingEventWriter::new(inner, notifier));
    (writer, room_slot, user_slot)
}

/// 执行 `trigger`，返回 `slot` 是否在期间被唤醒。
///
/// 等待者跑在独立 task 里，先把「已就位」信号发出、再真正 `await`；
/// 主任务收到信号并 `yield` 一次后才执行 `trigger`，确保触发时等待者已注册。
async fn woken_by<F, Fut>(slot: Arc<tokio::sync::Notify>, trigger: F) -> bool
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let waiter = tokio::spawn(async move {
        let _ = started_tx.send(());
        tokio::time::timeout(WAKE_TIMEOUT, slot.notified()).await.is_ok()
    });

    started_rx.await.expect("等待者应先报告就位");
    // `send()` 返回后等待者还要几步才真正悬挂在 `Notify` 上；让出调度收敛这个窗口。
    tokio::task::yield_now().await;

    trigger().await;
    waiter.await.expect("等待者任务不应 panic")
}

/// 核心断言：`create_event` 成功后，**房间 slot 必须被唤醒**。
///
/// 这是「装饰器漏写 `after_commit`」的直接可观测后果。
#[tokio::test]
async fn room_slot_woken_after_create_event() {
    let room_id = "!probe:example.com";
    let (writer, room_slot, _user_slot) = fixture(room_id, "@probe:example.com");

    let woken = woken_by(room_slot, || {
        let writer = Arc::clone(&writer);
        async move {
            writer
                .create_event(params(room_id, "m.room.message", None), None)
                .await
                .expect("内存存储的 create_event 不应失败");
        }
    })
    .await;

    assert!(
        woken,
        "create_event 后房间 slot 没被唤醒 —— 装饰器漏了 after_commit/publish，\n\
         线上表现是 long-polling 的 sync 客户端不返回、用户要手动刷新才看到消息"
    );
}

/// `m.room.member` 事件还必须唤醒**被邀请者本人的** user slot。
///
/// 被邀请的人还没 join 房间，不订阅房间 slot；只发房间唤醒的话，
/// 他的邀请会一直躺着直到轮询超时。
#[tokio::test]
async fn invite_wakes_target_user_slot() {
    let room_id = "!probe_invite:example.com";
    let invitee = "@invitee:example.com";
    let (writer, _room_slot, user_slot) = fixture(room_id, invitee);

    let woken = woken_by(user_slot, || {
        let writer = Arc::clone(&writer);
        async move {
            writer
                .create_event(params(room_id, "m.room.member", Some(invitee)), None)
                .await
                .expect("内存存储的 create_event 不应失败");
        }
    })
    .await;

    assert!(woken, "被邀请者的 user slot 没被唤醒 —— 邀请会拖到长轮询超时才可见");
}

/// 反面对照：普通消息**不应**唤醒某个无关用户。
///
/// 没有这条，上面两条可能被「无脑对所有 slot 发唤醒」蒙混过关。
#[tokio::test]
async fn plain_message_does_not_wake_unrelated_user() {
    let room_id = "!probe_plain:example.com";
    let unrelated = "@bystander:example.com";
    let (writer, _room_slot, user_slot) = fixture(room_id, unrelated);

    let woken = woken_by(user_slot, || {
        let writer = Arc::clone(&writer);
        async move {
            writer
                .create_event(params(room_id, "m.room.message", None), None)
                .await
                .expect("内存存储的 create_event 不应失败");
        }
    })
    .await;

    assert!(!woken, "普通 m.room.message 唤醒了无关用户的 slot —— 会让该用户所有 sync 连接空转");
}
