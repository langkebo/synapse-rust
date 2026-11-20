use super::*;
use synapse_storage::test_mocks::{
    shared_fake_user_store, InMemoryAdminMediaStore, InMemoryQuarantineMediaChangeStore,
};

fn test_service() -> (AdminMediaService, Arc<InMemoryAdminMediaStore>, Arc<InMemoryQuarantineMediaChangeStore>) {
    let store = Arc::new(InMemoryAdminMediaStore::new());
    let quarantine_store = Arc::new(InMemoryQuarantineMediaChangeStore::new());
    let user_store = shared_fake_user_store();
    let user_service = Arc::new(crate::account::UserService::new(user_store.clone()));
    let svc = AdminMediaService::new(store.clone(), quarantine_store.clone(), user_service, "example.com".to_string());
    (svc, store, quarantine_store)
}

fn sample_media(id: &str, uploader: &str) -> AdminMediaInfo {
    AdminMediaInfo {
        media_id: id.into(),
        content_type: Some("image/png".into()),
        file_name: Some("test.png".into()),
        size: 1024,
        uploader_user_id: Some(uploader.into()),
        created_ts: 1_700_000_000_000,
        last_accessed_at: None,
        quarantined: false,
        server_name: "ex.com".to_string(),
    }
}

#[tokio::test]
async fn delete_media_removes_existing() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    svc.delete_media("media-1").await.unwrap();
    assert!(store.get_media_info("media-1").await.unwrap().is_none());
}

#[tokio::test]
async fn delete_media_returns_not_found_for_missing() {
    let (svc, _store, _q) = test_service();
    let err = svc.delete_media("nonexistent").await.unwrap_err();
    assert!(err.to_string().contains("not found"));
}

#[tokio::test]
async fn get_media_info_returns_media() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    let info = svc.get_media_info("media-1").await.unwrap();
    assert!(info.is_some());
    assert_eq!(info.unwrap().media_id, "media-1");
}

#[tokio::test]
async fn get_media_info_returns_none() {
    let (svc, _store, _q) = test_service();
    assert!(svc.get_media_info("nonexistent").await.unwrap().is_none());
}

#[tokio::test]
async fn get_all_media_returns_results() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    store.insert_media(sample_media("media-2", "@bob:example.com")).await;
    let page = svc.get_all_media(100, None).await.unwrap();
    assert_eq!(page.media.len(), 2);
}

#[tokio::test]
async fn get_media_quota_returns_summary() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    let mut m2 = sample_media("media-2", "@bob:example.com");
    m2.size = 2048;
    store.insert_media(m2).await;
    let quota = svc.get_media_quota().await.unwrap();
    assert_eq!(quota.total_count, 2);
    assert_eq!(quota.total_size, 3072);
}

#[tokio::test]
async fn get_media_quota_empty() {
    let (svc, _store, _q) = test_service();
    let quota = svc.get_media_quota().await.unwrap();
    assert_eq!(quota.total_count, 0);
    assert_eq!(quota.total_size, 0);
}

#[tokio::test]
async fn get_user_media_user_not_found() {
    let (svc, _store, _q) = test_service();
    let err = svc.get_user_media("@unknown:example.com", 100, None).await.unwrap_err();
    assert!(err.to_string().contains("not found"));
}

#[tokio::test]
async fn delete_user_media_user_not_found() {
    let (svc, _store, _q) = test_service();
    let err = svc.delete_user_media("@unknown:example.com").await.unwrap_err();
    assert!(err.to_string().contains("not found"));
}

// ── P0.2 TDD: quarantine change history (RED → GREEN) ──

fn sample_change(stream_id: i64, media_id: &str, change_type: &str) -> QuarantinedMediaChange {
    QuarantinedMediaChange {
        stream_id,
        media_id: media_id.to_string(),
        server_name: "example.com".to_string(),
        change_type: change_type.to_string(),
        changed_by: "@admin:example.com".to_string(),
        created_ts: 1_700_000_000_000 + stream_id * 1_000,
    }
}

#[tokio::test]
async fn get_media_quarantine_changes_returns_seeded_changes_for_target_media() {
    let (svc, _store, q_store) = test_service();
    q_store.seed_change(sample_change(1, "media-A", "quarantine")).await;
    q_store.seed_change(sample_change(2, "media-B", "quarantine")).await;
    q_store.seed_change(sample_change(3, "media-A", "unquarantine")).await;

    let changes = svc.get_media_quarantine_changes("media-A", 0, 100).await.unwrap();
    assert_eq!(changes.len(), 2, "only media-A changes should be returned");
    assert_eq!(changes[0].stream_id, 1);
    assert_eq!(changes[0].change_type, "quarantine");
    assert_eq!(changes[1].stream_id, 3);
    assert_eq!(changes[1].change_type, "unquarantine");
}

#[tokio::test]
async fn get_media_quarantine_changes_respects_since_stream_id() {
    let (svc, _store, q_store) = test_service();
    q_store.seed_change(sample_change(1, "media-A", "quarantine")).await;
    q_store.seed_change(sample_change(2, "media-A", "unquarantine")).await;
    q_store.seed_change(sample_change(3, "media-A", "quarantine")).await;

    let changes = svc.get_media_quarantine_changes("media-A", 1, 100).await.unwrap();
    assert_eq!(changes.len(), 2, "should skip stream_id <= since_stream_id");
    assert_eq!(changes[0].stream_id, 2);
    assert_eq!(changes[1].stream_id, 3);
}

#[tokio::test]
async fn get_media_quarantine_changes_respects_limit() {
    let (svc, _store, q_store) = test_service();
    for i in 1..=5 {
        q_store.seed_change(sample_change(i, "media-A", "quarantine")).await;
    }

    let changes = svc.get_media_quarantine_changes("media-A", 0, 3).await.unwrap();
    assert_eq!(changes.len(), 3, "limit should cap the result count");
    assert_eq!(changes[0].stream_id, 1);
    assert_eq!(changes[2].stream_id, 3);
}

#[tokio::test]
async fn get_media_quarantine_changes_empty_when_no_history() {
    let (svc, _store, _q_store) = test_service();
    let changes = svc.get_media_quarantine_changes("nonexistent", 0, 100).await.unwrap();
    assert!(changes.is_empty());
}

// ── S3 P0：破坏性媒体策略端点的入参护栏 ──
//
// `delete_media_by_policy` / `purge_media_cache` 在服务层原本是零校验透传，而存储谓词
// 曾把两个维度平铺成 `$1 = 0 OR ... OR $2 = 0 OR ...`：于是「只按时间删」这种正常请求
// （`max_size = 0`）会命中全部媒体，`(0, 0)` 更是无条件清空。存储谓词已修为「每个维度
// 只门控自己的比较」，这里再锁死服务层的拒绝语义：双零/负值一律 400 且一行都不动。

#[tokio::test]
async fn delete_media_by_policy_rejects_double_zero_and_keeps_everything() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    store.insert_media(sample_media("media-2", "@bob:example.com")).await;

    let err = svc.delete_media_by_policy(0, 0).await.unwrap_err();
    assert!(err.is_bad_request(), "双零 ⇒ 400，而不是静默全删（got {}）", err.code_str());
    assert_eq!(store.get_media_quota().await.unwrap().total_count, 2, "被拒绝的请求不得删除任何行");
}

#[tokio::test]
async fn delete_media_by_policy_rejects_negative_dimensions() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;

    // 负值语义上等同"不设限"（`size > -1` 命中所有行），必须与双零同样拒绝
    for (before_ts, max_size) in [(-1_i64, 500_i64), (500, -1)] {
        let err = svc.delete_media_by_policy(before_ts, max_size).await.unwrap_err();
        assert!(err.is_bad_request(), "({before_ts}, {max_size}) 必须 400");
    }
    assert_eq!(store.get_media_quota().await.unwrap().total_count, 1, "被拒绝的请求不得删除任何行");
}

#[tokio::test]
async fn delete_media_by_policy_allows_a_single_dimension() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await; // size = 1024

    // before_ts=0 = 时间维度不设限；max_size=500 ⇒ 这一行命中尺寸维度
    assert_eq!(svc.delete_media_by_policy(0, 500).await.unwrap(), 1);
    assert!(store.get_media_info("media-1").await.unwrap().is_none());
}

#[tokio::test]
async fn purge_media_cache_rejects_non_positive_before_ts() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;

    for before_ts in [0_i64, -1] {
        let err = svc.purge_media_cache(before_ts).await.unwrap_err();
        assert!(err.is_bad_request(), "before_ts={before_ts} ⇒ 400（否则清掉所有从未被访问的行）");
    }
    assert_eq!(store.get_media_quota().await.unwrap().total_count, 1, "被拒绝的请求不得清理任何行");
}

#[tokio::test]
async fn purge_media_cache_deletes_with_a_positive_threshold() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await; // last_accessed_at = None

    assert_eq!(svc.purge_media_cache(1_700_000_000_000).await.unwrap(), 1);
    assert!(store.get_media_info("media-1").await.unwrap().is_none());
}

#[tokio::test]
async fn unprotect_media_returns_not_found_for_missing_media_without_audit() {
    let (svc, _store, q_store) = test_service();

    let err = svc.unprotect_media("missing", "@admin:example.com").await.unwrap_err();
    assert!(err.is_not_found(), "缺失行 ⇒ 404，不能把空操作报成成功");
    assert_eq!(q_store.get_current_stream_id().await.unwrap(), 0, "失败的请求不得写审计流");
}

#[tokio::test]
async fn unprotect_media_returns_not_found_for_unprotected_media_without_audit() {
    let (svc, store, q_store) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await; // quarantined/protected = false

    let err = svc.unprotect_media("media-1", "@admin:example.com").await.unwrap_err();
    assert!(err.is_not_found());
    assert!(
        err.to_string().contains("was not protected"),
        "必须区分「本来就没有保护」与「媒体不存在」，实际错误: {err}"
    );
    assert_eq!(q_store.get_current_stream_id().await.unwrap(), 0, "失败的请求不得写审计流");
}

#[tokio::test]
async fn unprotect_media_clears_status_and_records_audit_with_the_actor() {
    let (svc, store, q_store) = test_service();
    let mut protected = sample_media("media-1", "@alice:example.com");
    protected.quarantined = true; // mock 用 quarantined 代表 protected
    store.insert_media(protected).await;

    let stream_id = svc.unprotect_media("media-1", "@admin:example.com").await.unwrap();
    assert_eq!(stream_id, 1);
    assert!(!store.get_media_info("media-1").await.unwrap().unwrap().quarantined, "protected 状态必须被清掉");

    let changes = q_store.get_changes_by_media("media-1", 0, 10).await.unwrap();
    assert_eq!(changes.len(), 1, "成功路径必须恰好写一条审计");
    assert_eq!(changes[0].change_type, "unprotect");
    assert_eq!(changes[0].changed_by, "@admin:example.com", "审计必须记录操作者，而不是被操作的用户");
}

// ── 房间 / 全局 / 用户维度的隔离与解隔离 ──
//
// 这些端点（U-5 补齐的 `get_room_media` / `delete_room_media` / `quarantine_room_media` /
// `unquarantine_room_media` / `protect_media` / `quarantine_user_media` /
// `get_global_media_quarantine_changes`）此前**零单元测试**：路由层有集成用例，
// 但服务层的分支（空房间 404、uploader 过滤、重复隔离的 0 命中）一条也没走过。

#[tokio::test]
async fn get_room_media_returns_the_storage_page() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    store.insert_media(sample_media("media-2", "@bob:example.com")).await;

    let page = svc.get_room_media("!room:example.com", 100, None).await.unwrap();
    assert_eq!(page.media.len(), 2);
}

#[tokio::test]
async fn delete_room_media_reports_missing_and_removes_existing() {
    let (svc, store, _q) = test_service();

    let err = svc.delete_room_media("!room:example.com", "missing").await.unwrap_err();
    assert!(err.is_not_found(), "房间里没有这条媒体 ⇒ 404");

    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    svc.delete_room_media("!room:example.com", "media-1").await.unwrap();
    assert!(store.get_media_info("media-1").await.unwrap().is_none());
}

#[tokio::test]
async fn get_global_media_quarantine_changes_spans_all_media() {
    let (svc, _store, q_store) = test_service();
    q_store.seed_change(sample_change(1, "media-A", "quarantine")).await;
    q_store.seed_change(sample_change(2, "media-B", "protect")).await;

    let changes = svc.get_global_media_quarantine_changes(0, 10).await.unwrap();
    assert_eq!(changes.len(), 2, "全局流不受 media_id 限制");
    assert_eq!(changes[1].media_id, "media-B");

    let after = svc.get_global_media_quarantine_changes(1, 10).await.unwrap();
    assert_eq!(after.len(), 1, "since_stream_id 之后的才返回");
    assert_eq!(after[0].stream_id, 2);
}

#[tokio::test]
async fn quarantine_and_unquarantine_media_write_audit_with_the_change_type() {
    let (svc, _store, q_store) = test_service();

    let q_id = svc.quarantine_media("example.com", "media-1", "@admin:example.com").await.unwrap();
    let u_id = svc.unquarantine_media("example.com", "media-1", "@admin:example.com").await.unwrap();
    assert!(u_id > q_id, "解隔离的 stream_id 必须晚于隔离");

    let changes = q_store.get_changes_by_media("media-1", 0, 10).await.unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[0].change_type, "quarantine");
    assert_eq!(changes[1].change_type, "unquarantine");
    assert!(changes.iter().all(|c| c.changed_by == "@admin:example.com"));
}

#[tokio::test]
async fn quarantine_room_media_records_one_change_per_media() {
    let (svc, store, q_store) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    store.insert_media(sample_media("media-2", "@bob:example.com")).await;

    let last = svc.quarantine_room_media("!room:example.com", None, "@admin:example.com").await.unwrap();
    assert_eq!(last, 2, "两条媒体各写一条变更，返回最后一条的 stream_id");

    let changes = q_store.get_quarantined_media_changes(0, 10).await.unwrap();
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|c| c.change_type == "quarantine"));
}

#[tokio::test]
async fn quarantine_room_media_filters_by_uploader() {
    let (svc, store, q_store) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    store.insert_media(sample_media("media-2", "@bob:example.com")).await;

    svc.quarantine_room_media("!room:example.com", Some("@alice:example.com"), "@admin:example.com").await.unwrap();

    let changes = q_store.get_quarantined_media_changes(0, 10).await.unwrap();
    assert_eq!(changes.len(), 1, "带 uploader 过滤时只动这个人的媒体");
    assert_eq!(changes[0].media_id, "media-1");
}

#[tokio::test]
async fn quarantine_room_media_returns_not_found_for_a_room_without_media() {
    let (svc, _store, q_store) = test_service();

    let err = svc.quarantine_room_media("!empty:example.com", None, "@admin:example.com").await.unwrap_err();
    assert!(err.is_not_found(), "空房间不得报成功");
    assert_eq!(q_store.get_current_stream_id().await.unwrap(), 0, "失败的请求不得写审计流");
}

#[tokio::test]
async fn unquarantine_room_media_records_changes_and_reports_an_empty_room() {
    let (svc, store, q_store) = test_service();

    let err = svc.unquarantine_room_media("!empty:example.com", None, "@admin:example.com").await.unwrap_err();
    assert!(err.is_not_found());

    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    let last = svc.unquarantine_room_media("!room:example.com", None, "@admin:example.com").await.unwrap();
    assert_eq!(last, 1);
    let changes = q_store.get_quarantined_media_changes(0, 10).await.unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].change_type, "unquarantine");
}

#[tokio::test]
async fn protect_media_records_a_protect_change() {
    let (svc, _store, q_store) = test_service();

    let stream_id = svc.protect_media("example.com", "media-1", "@admin:example.com").await.unwrap();
    assert_eq!(stream_id, 1);

    let changes = q_store.get_changes_by_media("media-1", 0, 10).await.unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].change_type, "protect");
    assert_eq!(changes[0].changed_by, "@admin:example.com");
}

#[tokio::test]
async fn quarantine_user_media_records_audit_and_reports_a_user_without_media() {
    let (svc, store, q_store) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    store.insert_media(sample_media("media-2", "@alice:example.com")).await;
    store.insert_media(sample_media("media-3", "@bob:example.com")).await;

    let stream_id = svc.quarantine_user_media("@alice:example.com", "@admin:example.com").await.unwrap();
    assert_eq!(stream_id, 1, "整用户隔离只写一条审计，而不是每媒体一条");

    let changes = q_store.get_changes_by_media("user:@alice:example.com/*", 0, 10).await.unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].change_type, "quarantine_by_user");

    // 第二次调用：alice 的媒体已全部隔离 ⇒ 0 命中 ⇒ 404（不能报成成功）
    let err = svc.quarantine_user_media("@alice:example.com", "@admin:example.com").await.unwrap_err();
    assert!(err.is_not_found(), "没有可隔离的媒体时必须 404，实际：{err}");
    assert_eq!(q_store.get_current_stream_id().await.unwrap(), 1, "失败请求不得二次写审计");
}

#[tokio::test]
async fn delete_user_media_removes_only_that_uploaders_rows() {
    let (svc, store, _q) = test_service();
    store.insert_media(sample_media("media-1", "@alice:example.com")).await;
    store.insert_media(sample_media("media-2", "@bob:example.com")).await;

    assert_eq!(svc.delete_user_media("@alice:example.com").await.unwrap(), 1);
    assert!(store.get_media_info("media-1").await.unwrap().is_none());
    assert!(store.get_media_info("media-2").await.unwrap().is_some(), "不得误删别人的媒体");
}
