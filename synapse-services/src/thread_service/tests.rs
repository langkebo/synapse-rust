//! `thread_service.rs` 的单元测试（从原文件拆出，满足文件行数棘轮）。

use std::sync::Arc;
use synapse_common::error::ApiError;

#[test]
fn test_create_thread_request() {
    let request = super::CreateThreadRequest {
        room_id: "!room:example.com".to_string(),
        root_event_id: "$event:example.com".to_string(),
    };
    assert_eq!(request.room_id, "!room:example.com");
    assert_eq!(request.root_event_id, "$event:example.com");
}

#[test]
fn test_create_reply_request() {
    let request = super::CreateReplyRequest {
        room_id: "!room:example.com".to_string(),
        thread_id: "$thread:example.com".to_string(),
        content: serde_json::json!({"msgtype": "m.text", "body": "Reply"}),
        in_reply_to_event_id: Some("$prev:example.com".to_string()),
        origin_server_ts: 1234567890,
    };
    assert_eq!(request.thread_id, "$thread:example.com");
    assert!(request.in_reply_to_event_id.is_some());
}

#[test]
fn test_get_thread_request() {
    let request = super::GetThreadRequest {
        room_id: "!room:example.com".to_string(),
        thread_id: "$thread:example.com".to_string(),
        include_replies: true,
        reply_limit: Some(100),
    };
    assert!(request.include_replies);
    assert_eq!(request.reply_limit, Some(100));
}

#[test]
fn test_list_threads_request() {
    let request = super::ListThreadsRequest {
        room_id: "!room:example.com".to_string(),
        limit: Some(50),
        from: Some("batch_token".to_string()),
        participated_by: Some("@alice:example.com".to_string()),
    };
    assert_eq!(request.limit, Some(50));
    assert_eq!(request.participated_by.as_deref(), Some("@alice:example.com"));
}

#[test]
fn test_subscribe_request() {
    let request = super::SubscribeRequest {
        room_id: "!room:example.com".to_string(),
        thread_id: "$thread:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        notification_level: "all".to_string(),
    };
    assert_eq!(request.notification_level, "all");
}

#[test]
fn test_mark_read_request() {
    let request = super::MarkReadRequest {
        room_id: "!room:example.com".to_string(),
        thread_id: "$thread:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        event_id: "$event:example.com".to_string(),
        origin_server_ts: 1234567890,
    };
    assert_eq!(request.user_id, "@user:example.com");
}

#[test]
fn test_thread_list_response_serialization() {
    let response = super::ThreadListResponse { threads: vec![], next_batch: Some("token".to_string()), total: 0 };
    let json = serde_json::to_string(&response).unwrap();
    assert!(json.contains("threads"));
    assert!(json.contains("total"));
}

#[test]
fn test_unread_threads_response() {
    let response = super::UnreadThreadsResponse { threads: vec![], total_unread: 5, total_threads: 10 };
    assert_eq!(response.total_unread, 5);
    assert_eq!(response.total_threads, 10);
}

#[test]
fn test_notification_levels() {
    let valid_levels = ["all", "mentions", "none"];
    for level in valid_levels {
        assert!(matches!(level, "all" | "mentions" | "none"));
    }
}

#[test]
fn test_thread_root_structure() {
    let root = synapse_storage::thread::ThreadRoot {
        id: 1,
        room_id: "!room:example.com".to_string(),
        thread_id: Some("$thread:example.com".to_string()),
        root_event_id: "$root:example.com".to_string(),
        sender: "@user:example.com".to_string(),
        reply_count: Some(5),
        last_reply_event_id: Some("$last:example.com".to_string()),
        last_reply_sender: Some("@replier:example.com".to_string()),
        last_reply_ts: Some(1234567890),
        participants: Some(serde_json::json!(["@user:example.com"])),
        is_fetched: false,
        created_ts: 1234567800,
        updated_ts: Some(1234567890),
    };
    assert_eq!(root.reply_count, Some(5));
    assert!(!root.is_fetched);
}

#[test]
fn test_thread_reply_structure() {
    let reply = synapse_storage::thread::ThreadReply {
        id: 1,
        room_id: "!room:example.com".to_string(),
        thread_id: "$thread:example.com".to_string(),
        event_id: "$reply:example.com".to_string(),
        root_event_id: "$root:example.com".to_string(),
        sender: "@user:example.com".to_string(),
        in_reply_to_event_id: Some("$prev:example.com".to_string()),
        content: serde_json::json!({"msgtype": "m.text"}),
        origin_server_ts: 1234567890,
        is_redacted: false,
        is_edited: false,
        redaction_reason: None,
        created_ts: 1234567890,
    };
    assert!(!reply.is_redacted);
    assert!(!reply.is_edited);
}

#[test]
fn test_thread_subscription_structure() {
    let subscription = synapse_storage::thread::ThreadSubscription {
        id: 1,
        room_id: "!room:example.com".to_string(),
        thread_id: "$thread:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        notification_level: "all".to_string(),
        is_muted: false,
        is_pinned: false,
        subscribed_ts: 1234567890,
        updated_ts: 1234567890,
    };
    assert_eq!(subscription.notification_level, "all");
    assert!(!subscription.is_muted);
}

#[test]
fn test_thread_read_receipt_structure() {
    let receipt = synapse_storage::thread::ThreadReadReceipt {
        id: 1,
        room_id: "!room:example.com".to_string(),
        thread_id: "$thread:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        last_read_event_id: Some("$event:example.com".to_string()),
        last_read_ts: 1234567890,
        unread_count: 3,
        updated_ts: 1234567890,
    };
    assert_eq!(receipt.unread_count, 3);
}

// -- P1 #19634: frozen event behaviour (service layer) --
//
// The `ThreadService::freeze_thread` / `unfreeze_thread` operations must
// actually gate `add_reply` and `subscribe`: a frozen thread rejects new
// replies and new subscriptions, and unfreezing restores both. These are
// behavioural contracts that pure-structure tests above do not cover, and
// they break silently if the storage layer's freeze flag does not
// propagate onto `ThreadRoot.is_fetched` (the field the service reads).

/// 单元测试用的最小事件端口：根永远存在，回复 id 由计数器定稿。
struct StubThreadEvents {
    next_reply: std::sync::atomic::AtomicU64,
}

impl StubThreadEvents {
    fn new() -> Self {
        Self { next_reply: std::sync::atomic::AtomicU64::new(0) }
    }
}

#[async_trait::async_trait]
impl super::ThreadEventPort for StubThreadEvents {
    async fn ensure_canonical_root(&self, _room_id: &str, _root_event_id: &str) -> Result<(), ApiError> {
        Ok(())
    }

    /// 固定时间戳：单测只关心"索引里有没有这条回复"与字段抄得对不对，
    /// 时间戳取值由集成用例（真库）钉。
    async fn canonical_event_origin_server_ts(&self, _room_id: &str, _event_id: &str) -> Result<Option<i64>, ApiError> {
        Ok(Some(1_700_000_000_000))
    }

    async fn send_thread_reply(
        &self,
        _room_id: &str,
        _sender: &str,
        root_event_id: &str,
        content: serde_json::Value,
        _origin_server_ts: i64,
    ) -> Result<super::CanonicalThreadEvent, ApiError> {
        let n = self.next_reply.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut content = content;
        if let Some(obj) = content.as_object_mut() {
            obj.insert(
                "m.relates_to".to_string(),
                serde_json::json!({ "rel_type": "m.thread", "event_id": root_event_id }),
            );
        }
        Ok(super::CanonicalThreadEvent { event_id: format!("$stub_reply_{n}:example.com"), content })
    }
}

fn make_service_with_thread() -> (super::ThreadService, String, String) {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime for thread service test");
    let storage: Arc<dyn synapse_storage::thread::ThreadStoreApi> =
        Arc::new(synapse_storage::test_mocks::InMemoryThreadStore::new());
    let events: Arc<dyn super::ThreadEventPort> = Arc::new(StubThreadEvents::new());
    let service = super::ThreadService::new(storage, events);

    let room_id = "!room:example.com".to_string();
    let request =
        super::CreateThreadRequest { room_id: room_id.clone(), root_event_id: "$root:example.com".to_string() };
    let root = rt.block_on(service.create_thread("@creator:example.com", request)).expect("create thread");
    let thread_id = root.thread_id.expect("thread_id assigned at creation");
    (service, room_id, thread_id)
}

fn make_reply_request(room_id: &str, thread_id: &str) -> super::CreateReplyRequest {
    super::CreateReplyRequest {
        room_id: room_id.to_string(),
        thread_id: thread_id.to_string(),
        content: serde_json::json!({"msgtype": "m.text", "body": "reply"}),
        in_reply_to_event_id: None,
        origin_server_ts: 1_700_000_000_000,
    }
}

#[test]
fn freeze_thread_blocks_new_replies() {
    let (service, room_id, thread_id) = make_service_with_thread();
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");

    rt.block_on(service.freeze_thread(&room_id, &thread_id)).expect("freeze should succeed");

    let err = rt
        .block_on(service.add_reply("@replier:example.com", make_reply_request(&room_id, &thread_id)))
        .expect_err("add_reply must be rejected on a frozen thread");
    assert!(
        err.is_bad_request(),
        "expected BadRequest from add_reply on frozen thread, got kind={:?} message={}",
        err.kind,
        err.message
    );
}

#[test]
fn unfreeze_thread_restores_replies() {
    let (service, room_id, thread_id) = make_service_with_thread();
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");

    rt.block_on(service.freeze_thread(&room_id, &thread_id)).expect("freeze should succeed");
    rt.block_on(service.unfreeze_thread(&room_id, &thread_id)).expect("unfreeze should succeed");

    let reply = rt
        .block_on(service.add_reply("@replier:example.com", make_reply_request(&room_id, &thread_id)))
        .expect("add_reply must succeed after unfreeze");
    assert_eq!(reply.thread_id, thread_id);
}

#[test]
fn freeze_thread_blocks_new_subscriptions() {
    let (service, room_id, thread_id) = make_service_with_thread();
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");

    rt.block_on(service.freeze_thread(&room_id, &thread_id)).expect("freeze should succeed");

    let err = rt
        .block_on(service.subscribe(super::SubscribeRequest {
            room_id,
            thread_id,
            user_id: "@subscriber:example.com".to_string(),
            notification_level: "all".to_string(),
        }))
        .expect_err("subscribe must be rejected on a frozen thread");
    assert!(
        err.is_bad_request(),
        "expected BadRequest from subscribe on frozen thread, got kind={:?} message={}",
        err.kind,
        err.message
    );
}

#[test]
fn unfreeze_thread_restores_subscriptions() {
    let (service, room_id, thread_id) = make_service_with_thread();
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");

    rt.block_on(service.freeze_thread(&room_id, &thread_id)).expect("freeze should succeed");
    rt.block_on(service.unfreeze_thread(&room_id, &thread_id)).expect("unfreeze should succeed");

    let sub = rt
        .block_on(service.subscribe(super::SubscribeRequest {
            room_id,
            thread_id,
            user_id: "@subscriber:example.com".to_string(),
            notification_level: "all".to_string(),
        }))
        .expect("subscribe must succeed after unfreeze");
    assert_eq!(sub.notification_level, "all");
}

// -- MSC4155/MSC4156: get_subscribed_threads pagination --

fn make_paginated_service() -> (super::ThreadService, Arc<synapse_storage::test_mocks::InMemoryThreadStore>) {
    let store = Arc::new(synapse_storage::test_mocks::InMemoryThreadStore::new());
    let storage: Arc<dyn synapse_storage::thread::ThreadStoreApi> = store.clone();
    let events: Arc<dyn super::ThreadEventPort> = Arc::new(StubThreadEvents::new());
    let service = super::ThreadService::new(storage, events);
    (service, store)
}

/// Seed `count` subscriptions directly into the mock store.
/// Thread IDs are predictable: `"$t00"`, `"$t01"`, ... `"$t{count-1:02}"`.
/// The mock's `create_thread_root` also seeds the thread summary automatically.
async fn seed_subscriptions(store: &synapse_storage::test_mocks::InMemoryThreadStore, count: usize) {
    use synapse_storage::ThreadStoreApi;
    for i in 0..count {
        let tid = format!("$t{i:02}");
        let root = synapse_storage::thread::CreateThreadRootParams {
            room_id: "!room:example.com".to_string(),
            root_event_id: format!("{tid}:root"),
            sender: "@alice:example.com".to_string(),
            thread_id: Some(tid.clone()),
        };
        store.create_thread_root(root).await.expect("create thread root");
        store.subscribe_to_thread("!room:example.com", &tid, "@alice:example.com", "all").await.expect("subscribe");
    }
}

#[tokio::test]
async fn get_subscribed_threads_pagination_emits_next_batch_when_more_pages() {
    let (service, store) = make_paginated_service();
    seed_subscriptions(&store, 5).await; // $t00, $t01, $t02, $t03, $t04

    let page1 = service.get_subscribed_threads("@alice:example.com", Some(2), None).await.expect("page 1");
    assert_eq!(page1.subscribed.len(), 2);
    assert_eq!(page1.subscribed[0].thread_id, "$t00");
    assert_eq!(page1.subscribed[1].thread_id, "$t01");
    assert_eq!(page1.next_batch.as_deref(), Some("$t01"));

    let page2 =
        service.get_subscribed_threads("@alice:example.com", Some(2), Some("$t01".to_string())).await.expect("page 2");
    assert_eq!(page2.subscribed.len(), 2);
    assert_eq!(page2.subscribed[0].thread_id, "$t02");
    assert_eq!(page2.subscribed[1].thread_id, "$t03");
    assert_eq!(page2.next_batch.as_deref(), Some("$t03"));
}

#[tokio::test]
async fn get_subscribed_threads_pagination_no_next_batch_on_last_page() {
    let (service, store) = make_paginated_service();
    seed_subscriptions(&store, 3).await;

    let page1 = service.get_subscribed_threads("@alice:example.com", Some(2), None).await.expect("page 1");
    assert_eq!(page1.subscribed.len(), 2);
    assert_eq!(page1.next_batch.as_deref(), Some("$t01"));

    let page2 =
        service.get_subscribed_threads("@alice:example.com", Some(2), Some("$t01".to_string())).await.expect("page 2");
    assert_eq!(page2.subscribed.len(), 1);
    assert_eq!(page2.subscribed[0].thread_id, "$t02");
    assert!(page2.next_batch.is_none());
}

#[tokio::test]
async fn get_subscribed_threads_pagination_respects_from_cursor() {
    let (service, store) = make_paginated_service();
    seed_subscriptions(&store, 4).await; // $t00..$t03

    let page =
        service.get_subscribed_threads("@alice:example.com", Some(10), Some("$t00".to_string())).await.expect("page");
    assert_eq!(page.subscribed.len(), 3, "from=$t00 must skip $t00");
    assert_eq!(page.subscribed[0].thread_id, "$t01");
    assert_eq!(page.subscribed[1].thread_id, "$t02");
    assert_eq!(page.subscribed[2].thread_id, "$t03");
    assert!(page.next_batch.is_none());
}

#[tokio::test]
async fn get_subscribed_threads_default_limit_when_omitted() {
    let (service, store) = make_paginated_service();
    seed_subscriptions(&store, 55).await;

    let page = service.get_subscribed_threads("@alice:example.com", None, None).await.expect("page");
    assert_eq!(page.subscribed.len(), 50, "default limit is 50");
    assert!(page.next_batch.is_some());

    let last_id = page.subscribed.last().expect("non-empty").thread_id.clone();
    let page2 = service.get_subscribed_threads("@alice:example.com", Some(50), Some(last_id)).await.expect("page 2");
    assert_eq!(page2.subscribed.len(), 5);
    assert!(page2.next_batch.is_none());
}

// ---- 搜索分页游标的编解码 ----

#[test]
fn thread_search_cursor_roundtrip_is_bit_exact() {
    let cursor = super::ThreadSearchCursor {
        search_relevance: 0.060_792_71_f64,
        sort_ts: 1_700_000_000_123,
        thread_id: "$root:example.com".to_string(),
    };

    let decoded = super::decode_thread_search_cursor(&super::encode_thread_search_cursor(&cursor))
        .expect("roundtrip must decode");

    assert_eq!(decoded, cursor);
    // ⚠️ 承重断言：这个 f64 会原样进 SQL 的 `search_relevance = $4`（精确比较），
    // 所以必须**逐位**往返，不能用近似相等来判。
    assert_eq!(
        decoded.search_relevance.to_bits(),
        cursor.search_relevance.to_bits(),
        "f64 经 Display → parse 必须逐位往返"
    );
}

#[test]
fn thread_search_cursor_keeps_thread_id_containing_separator() {
    // thread_id 若含 `|`：只按**前两个**分隔符切分，剩余整段仍是 thread_id（不截断）。
    let cursor = super::ThreadSearchCursor { search_relevance: 1.0, sort_ts: 7, thread_id: "$weird|id:x".to_string() };

    let decoded =
        super::decode_thread_search_cursor(&super::encode_thread_search_cursor(&cursor)).expect("must decode");

    assert_eq!(decoded.thread_id, "$weird|id:x");
}

#[test]
fn thread_search_cursor_rejects_malformed_payloads() {
    use base64::Engine as _;
    let enc = |raw: &[u8]| super::URL_SAFE_NO_PAD.encode(raw);

    let cases = [
        ("不是 base64", "not-base64!!".to_string()),
        ("没有分隔符", enc(b"1700000000123")),
        ("thread_id 为空", enc(b"0.5|1700000000123|")),
        ("相关性不是数字", enc(b"abc|1700000000123|$t:x")),
        ("时间戳不是数字", enc(b"0.5|abc|$t:x")),
    ];

    for (label, token) in cases {
        assert!(
            super::decode_thread_search_cursor(&token).is_none(),
            "{label}：必须解码失败 —— 否则会被当成有效游标，静默返回错误的一页"
        );
    }
}
