use super::*;

#[tokio::test]
async fn test_freeze_thread() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_fr_{suffix}:localhost");
    let thread_id = format!("thread-fr-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    // Verify not frozen initially
    let root = storage.get_thread_root(&room_id, &thread_id).await.unwrap().unwrap();
    assert!(!root.is_fetched, "thread should not be frozen initially");

    // Freeze
    storage.freeze_thread(&room_id, &thread_id).await.expect("should freeze");

    // Verify frozen (is_fetched maps to is_frozen in summaries)
    let root = storage.get_thread_root(&room_id, &thread_id).await.unwrap().unwrap();
    assert!(root.is_fetched, "thread should be frozen (is_fetched=true) after freeze_thread");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 35. test_unfreeze_thread
#[tokio::test]
async fn test_unfreeze_thread() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_uf_{suffix}:localhost");
    let thread_id = format!("thread-uf-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    // Freeze first
    storage.freeze_thread(&room_id, &thread_id).await.expect("should freeze");
    let root = storage.get_thread_root(&room_id, &thread_id).await.unwrap().unwrap();
    assert!(root.is_fetched, "should be frozen after freeze");

    // Unfreeze
    storage.unfreeze_thread(&room_id, &thread_id).await.expect("should unfreeze");

    // Verify unfrozen
    let root = storage.get_thread_root(&room_id, &thread_id).await.unwrap().unwrap();
    assert!(!root.is_fetched, "thread should not be frozen after unfreeze_thread");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 36. test_list_thread_roots_with_from_cursor
#[tokio::test]
async fn test_list_thread_roots_with_from_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_ltf_{suffix}:localhost");
    // Use sortable thread IDs so the `from` cursor (thread_id > $2) works deterministically
    let t1 = format!("aaa-thread-ltf-{suffix}");
    let t2 = format!("bbb-thread-ltf-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &t1).await;
    cleanup_thread_data(&pool, &room_id, &t2).await;

    for tid in [&t1, &t2] {
        storage
            .create_thread_root(CreateThreadRootParams {
                room_id: room_id.clone(),
                root_event_id: format!("$ev_{}", tid),
                sender: "@sender:localhost".to_string(),
                thread_id: Some((*tid).to_string()),
            })
            .await
            .expect("should create root");
    }

    // First page: get all roots ordered by thread_id ASC, take the first one
    let first_page = storage
        .list_thread_roots(ThreadListParams {
            room_id: room_id.clone(),
            limit: Some(1),
            from: None,
            participated_by: None,
        })
        .await
        .expect("first page should succeed");
    assert_eq!(first_page.len(), 1, "first page should have 1 root");
    let first_tid = first_page[0].thread_id.clone().unwrap();

    // Second page: use the first thread_id as the `from` cursor
    let second_page = storage
        .list_thread_roots(ThreadListParams {
            room_id: room_id.clone(),
            limit: Some(10),
            from: Some(first_tid.clone()),
            participated_by: None,
        })
        .await
        .expect("second page should succeed");
    assert!(
        second_page.iter().all(|r| r.thread_id.as_deref().unwrap_or("") > first_tid.as_str()),
        "all second-page roots should have thread_id > from cursor"
    );
    assert!(second_page.iter().any(|r| r.thread_id.as_deref() == Some(t2.as_str())), "second page should contain t2");

    cleanup_thread_data(&pool, &room_id, &t1).await;
    cleanup_thread_data(&pool, &room_id, &t2).await;
}

// 37. test_list_all_thread_roots_with_from_cursor
#[tokio::test]
async fn test_list_all_thread_roots_with_from_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_latf_{suffix}:localhost");
    let t1 = format!("aaa-thread-latf-{suffix}");
    let t2 = format!("bbb-thread-latf-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &t1).await;
    cleanup_thread_data(&pool, &room_id, &t2).await;

    for tid in [&t1, &t2] {
        storage
            .create_thread_root(CreateThreadRootParams {
                room_id: room_id.clone(),
                root_event_id: format!("$ev_{}", tid),
                sender: "@sender:localhost".to_string(),
                thread_id: Some((*tid).to_string()),
            })
            .await
            .expect("should create root");
    }

    // First page: limit=1, no cursor
    let first_page = storage.list_all_thread_roots(Some(1), None).await.expect("first page should succeed");
    assert_eq!(first_page.len(), 1, "first page should have 1 root");
    let first_tid = first_page[0].thread_id.clone().unwrap();

    // Second page: use first thread_id as from cursor
    let second_page =
        storage.list_all_thread_roots(Some(10), Some(first_tid.clone())).await.expect("second page should succeed");
    assert!(
        second_page.iter().all(|r| r.thread_id.as_deref().unwrap_or("") > first_tid.as_str()),
        "all second-page roots should have thread_id > from cursor"
    );
    assert!(second_page.iter().any(|r| r.thread_id.as_deref() == Some(t2.as_str())), "second page should contain t2");

    cleanup_thread_data(&pool, &room_id, &t1).await;
    cleanup_thread_data(&pool, &room_id, &t2).await;
}

// 38. test_get_thread_replies_with_from_cursor
#[tokio::test]
async fn test_get_thread_replies_with_from_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_gtrf_{suffix}:localhost");
    let thread_id = format!("thread-gtrf-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    // Create two replies with deterministic event_ids for cursor pagination
    // The `from` cursor filters by event_id > $3, so use sortable IDs
    let event_a = format!("aaa_reply_{suffix}");
    let event_b = format!("bbb_reply_{suffix}");
    let ts = current_timestamp_millis();
    for (i, eid) in [event_a.clone(), event_b.clone()].iter().enumerate() {
        storage
            .create_thread_reply(CreateThreadReplyParams {
                room_id: room_id.clone(),
                thread_id: thread_id.clone(),
                event_id: eid.clone(),
                root_event_id: format!("$root_{suffix}:localhost"),
                sender: "@replier:localhost".to_string(),
                in_reply_to_event_id: None,
                content: serde_json::json!({"body": "reply"}),
                origin_server_ts: ts + i as i64,
            })
            .await
            .expect("should create reply");
    }

    // First page: get all replies, take the first one (ordered by origin_server_ts ASC)
    let first_page =
        storage.get_thread_replies(&room_id, &thread_id, Some(1), None).await.expect("first page should succeed");
    assert_eq!(first_page.len(), 1, "first page should have 1 reply");
    let first_eid = first_page[0].event_id.clone();

    // Second page: use first event_id as from cursor
    let second_page = storage
        .get_thread_replies(&room_id, &thread_id, Some(10), Some(first_eid.clone()))
        .await
        .expect("second page should succeed");
    assert!(
        second_page.iter().all(|r| r.event_id > first_eid),
        "all second-page replies should have event_id > from cursor"
    );
    assert_eq!(second_page.len(), 1, "second page should have the remaining 1 reply");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 38b. STO-07: `from` 游标必须与 `origin_server_ts` 排序键一致。
//
// 旧实现用 `event_id > $cursor` 过滤、却按时间排序：下面这条用例里，
// 时间更早的回复 event_id 字典序更大（zzz > aaa），旧实现翻到第二页会
// 返回空集、把时间更晚的那条永久漏掉；复合键集必须返回它。
#[tokio::test]
async fn test_get_thread_replies_cursor_follows_timestamp_not_event_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_gtrf2_{suffix}:localhost");
    let thread_id = format!("thread-gtrf2-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root2_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    let ts = current_timestamp_millis();
    let earlier_but_lexicographically_larger = format!("zzz_reply_{suffix}");
    let later_but_lexicographically_smaller = format!("aaa_reply_{suffix}");
    for (eid, reply_ts) in
        [(earlier_but_lexicographically_larger.clone(), ts), (later_but_lexicographically_smaller.clone(), ts + 1_000)]
    {
        storage
            .create_thread_reply(CreateThreadReplyParams {
                room_id: room_id.clone(),
                thread_id: thread_id.clone(),
                event_id: eid,
                root_event_id: format!("$root2_{suffix}:localhost"),
                sender: "@replier:localhost".to_string(),
                in_reply_to_event_id: None,
                content: serde_json::json!({"body": "reply"}),
                origin_server_ts: reply_ts,
            })
            .await
            .expect("should create reply");
    }

    let first_page =
        storage.get_thread_replies(&room_id, &thread_id, Some(1), None).await.expect("first page should succeed");
    assert_eq!(first_page.len(), 1, "first page should have 1 reply");
    assert_eq!(
        first_page[0].event_id, earlier_but_lexicographically_larger,
        "first page must be the earliest reply by timestamp"
    );

    let second_page = storage
        .get_thread_replies(&room_id, &thread_id, Some(10), Some(earlier_but_lexicographically_larger.clone()))
        .await
        .expect("second page should succeed");
    assert_eq!(second_page.len(), 1, "the later reply must not be skipped by the cursor");
    assert_eq!(second_page[0].event_id, later_but_lexicographically_smaller);

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}

// 39. test_get_thread_replies_page_direction_and_anchor
//
// `get_thread_replies_page` 把排序方向与 `(origin_server_ts, event_id)` 复合游标下推到
// SQL：`dir=b` 不再需要整条线程回内存排序，锚点缺失必须返回 `None`（调用方回 400），
// 而不是静默回落到第一页。
#[tokio::test]
async fn test_get_thread_replies_page_direction_and_anchor() {
    let (_isolated, pool) = test_pool().await;
    let storage = ThreadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let room_id = format!("!room_gtrp_{suffix}:localhost");
    let thread_id = format!("thread-gtrp-{suffix}");

    ensure_test_room(&pool, &room_id).await;
    cleanup_thread_data(&pool, &room_id, &thread_id).await;

    storage
        .create_thread_root(CreateThreadRootParams {
            room_id: room_id.clone(),
            root_event_id: format!("$root_{suffix}:localhost"),
            sender: "@sender:localhost".to_string(),
            thread_id: Some(thread_id.clone()),
        })
        .await
        .expect("should create root");

    // event_id 字典序与 origin_server_ts 相反，用来证明排序键是时间而不是 event_id。
    let ts = current_timestamp_millis();
    let replies = [
        (format!("ccc_reply_{suffix}"), ts + 10),
        (format!("bbb_reply_{suffix}"), ts + 20),
        (format!("aaa_reply_{suffix}"), ts + 30),
    ];
    for (eid, origin_server_ts) in &replies {
        storage
            .create_thread_reply(CreateThreadReplyParams {
                room_id: room_id.clone(),
                thread_id: thread_id.clone(),
                event_id: eid.clone(),
                root_event_id: format!("$root_{suffix}:localhost"),
                sender: "@replier:localhost".to_string(),
                in_reply_to_event_id: None,
                content: serde_json::json!({"body": "reply"}),
                origin_server_ts: *origin_server_ts,
            })
            .await
            .expect("should create reply");
    }

    let forward = storage
        .get_thread_replies_page(&room_id, &thread_id, "f", Some(2), None)
        .await
        .expect("forward page should succeed")
        .expect("no anchor means the first page");
    assert_eq!(
        forward.iter().map(|r| r.event_id.clone()).collect::<Vec<_>>(),
        vec![replies[0].0.clone(), replies[1].0.clone()]
    );

    let next = storage
        .get_thread_replies_page(&room_id, &thread_id, "f", Some(2), Some(&replies[1].0))
        .await
        .expect("forward cursor should succeed")
        .expect("known anchor must not be rejected");
    assert_eq!(next.iter().map(|r| r.event_id.clone()).collect::<Vec<_>>(), vec![replies[2].0.clone()]);

    let backward = storage
        .get_thread_replies_page(&room_id, &thread_id, "b", Some(2), None)
        .await
        .expect("backward page should succeed")
        .expect("no anchor means the first page");
    assert_eq!(
        backward.iter().map(|r| r.event_id.clone()).collect::<Vec<_>>(),
        vec![replies[2].0.clone(), replies[1].0.clone()]
    );

    let older = storage
        .get_thread_replies_page(&room_id, &thread_id, "b", Some(2), Some(&replies[1].0))
        .await
        .expect("backward cursor should succeed")
        .expect("known anchor must not be rejected");
    assert_eq!(older.iter().map(|r| r.event_id.clone()).collect::<Vec<_>>(), vec![replies[0].0.clone()]);

    let missing = storage
        .get_thread_replies_page(&room_id, &thread_id, "f", Some(2), Some("$missing:localhost"))
        .await
        .expect("unknown anchor is not a database error");
    assert!(missing.is_none(), "unknown anchor must be reported, not silently reset to page one");

    cleanup_thread_data(&pool, &room_id, &thread_id).await;
}
