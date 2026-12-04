//! 媒体清理失败退避：失败进入指数退避、窗口内被 `list_media_purge_due` 排除、
//! 窗口到期后重试成功并清除退避记录。

use std::sync::Mutex;

use super::*;

/// 可按 URL 注入失败的删除器；记录实际尝试删除的 URL。
#[derive(Default)]
struct ScriptedMediaDeleter {
    fail_urls: Mutex<Vec<String>>,
    attempted: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl ports::BurnMediaDeleter for ScriptedMediaDeleter {
    async fn media_uploader(&self, _mxc_url: &str) -> ApiResult<Option<String>> {
        Ok(Some("@u:ex.com".into()))
    }

    async fn delete_media_if_unreferenced(&self, mxc_url: &str, _uploader: &str) -> ApiResult<bool> {
        self.attempted.lock().expect("mutex poisoned").push(mxc_url.into());
        if self.fail_urls.lock().expect("mutex poisoned").iter().any(|url| url == mxc_url) {
            return Err(ApiError::internal("injected media delete failure"));
        }
        Ok(true)
    }
}

fn media_row(event_id: &str, url: &str) -> BurnMediaRow {
    BurnMediaRow {
        event_id: event_id.into(),
        media_url: url.into(),
        thumbnail_url: None,
        uploader: "@u:ex.com".into(),
        created_at: 0,
    }
}

fn media_service(store: Arc<FakeBurnStore>, deleter: Arc<ScriptedMediaDeleter>) -> Arc<BurnAfterReadService> {
    Arc::new(BurnAfterReadService::new(store).with_media_deleter(deleter).with_rollout_config(
        ports::BurnRolloutConfig { media_grace_ms: 0, media_purge_batch: 10, ..ports::BurnRolloutConfig::default() },
    ))
}

#[tokio::test]
async fn failed_media_delete_enters_backoff_and_is_excluded_on_next_tick() {
    let store = Arc::new(FakeBurnStore::new());
    {
        let mut s = store.state.lock().expect("mutex poisoned");
        s.due_media_events = vec!["$e1:ex.com".into()];
        s.burn_media_rows = vec![media_row("$e1:ex.com", "mxc://ex.com/a")];
    }
    let deleter =
        Arc::new(ScriptedMediaDeleter { fail_urls: Mutex::new(vec!["mxc://ex.com/a".into()]), ..Default::default() });
    let svc = media_service(store.clone(), deleter.clone());

    assert_eq!(svc.purge_burn_media().await.unwrap(), 0, "a failed file must not count as purged");
    assert_eq!(deleter.attempted.lock().unwrap().len(), 1);

    // 同一 tick 之前失败的事件仍在退避窗口内：第二轮查询应把它排除，
    // 不再重复打同一个坏文件。
    assert_eq!(svc.purge_burn_media().await.unwrap(), 0);
    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(s.media_purge_due_excludes.len(), 2);
    assert!(
        s.media_purge_due_excludes[1].contains(&"$e1:ex.com".to_string()),
        "a backing-off event must be excluded from the due query, got {:?}",
        s.media_purge_due_excludes[1]
    );
    assert_eq!(deleter.attempted.lock().unwrap().len(), 1, "backoff must suppress the retry");
    assert!(s.purged_media_events.is_empty(), "failed media rows must not be deleted");
    assert!(s.burn_event_states.iter().all(|(_, state)| state != "media_purged"));
}

#[tokio::test]
async fn expired_backoff_retries_and_success_clears_the_entry() {
    let store = Arc::new(FakeBurnStore::new());
    {
        let mut s = store.state.lock().expect("mutex poisoned");
        s.due_media_events = vec!["$e1:ex.com".into()];
        s.burn_media_rows = vec![media_row("$e1:ex.com", "mxc://ex.com/a")];
    }
    let deleter =
        Arc::new(ScriptedMediaDeleter { fail_urls: Mutex::new(vec!["mxc://ex.com/a".into()]), ..Default::default() });
    let svc = media_service(store.clone(), deleter.clone());

    svc.purge_burn_media().await.unwrap();

    // 模拟退避窗口已过：把记录的到期时间挪到过去，并解除注入的失败。
    {
        let mut retry = svc.media_retry.lock().expect("mutex poisoned");
        retry.get_mut("$e1:ex.com").expect("failure must be recorded").next_attempt_ts = 0;
    }
    deleter.fail_urls.lock().unwrap().clear();

    assert_eq!(svc.purge_burn_media().await.unwrap(), 1, "an expired backoff must be retried");
    assert!(svc.media_retry.lock().unwrap().is_empty(), "success must clear the backoff entry");
    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(s.purged_media_events, vec!["$e1:ex.com".to_string()]);
    assert!(s.burn_event_states.iter().any(|(id, state)| id == "$e1:ex.com" && state == "media_purged"));
}

/// B33：内存退避表达到容量上限时，新失败事件必须转成登记表死信，
/// 既不能无界增长，也不能被下一轮无限重试。
#[tokio::test]
async fn media_retry_table_cap_turns_new_failures_into_dead_letters() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store.clone());

    svc.record_media_retry_failure_with_cap("$e1:ex.com", 1_000, 1).await;
    // $e1 仍在退避窗口内、占满容量；$e2 应转死信而不是入表。
    svc.record_media_retry_failure_with_cap("$e2:ex.com", 1_000, 1).await;

    let retry = svc.media_retry.lock().expect("mutex poisoned");
    assert!(retry.contains_key("$e1:ex.com"));
    assert!(!retry.contains_key("$e2:ex.com"), "over-cap entries must not grow the in-memory table");
    drop(retry);

    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(
        s.burn_event_states,
        vec![("$e2:ex.com".to_string(), "media_purge_failed".to_string())],
        "over-cap failures must be parked as a durable dead letter"
    );
}

#[tokio::test]
async fn media_retry_backoff_applies_deterministic_jitter() {
    let svc = make_service(Arc::new(FakeBurnStore::new()));
    let now_ms = 1_000;

    svc.record_media_retry_failure_with_cap("$jitter:ex.com", now_ms, 10).await;

    let retry = svc.media_retry.lock().expect("mutex poisoned");
    let next = retry.get("$jitter:ex.com").expect("entry must exist").next_attempt_ts;
    // B42：首次失败退避 5000ms，抖动范围是 backoff/4 = 1250ms，用于打散
    // 重启后同一批失败事件的集中重试。
    assert!((now_ms + 5_000..=now_ms + 5_000 + 1_250).contains(&next), "jitter must stay within backoff/4, got {next}");
}

#[test]
fn media_backoff_grows_exponentially_and_is_capped() {
    let svc = make_service(Arc::new(FakeBurnStore::new()));
    assert_eq!(svc.media_retry_backoff_ms(1), 5_000);
    assert_eq!(svc.media_retry_backoff_ms(2), 10_000);
    assert_eq!(svc.media_retry_backoff_ms(3), 20_000);
    assert_eq!(svc.media_retry_backoff_ms(100), 600_000, "backoff must be capped");
}

#[test]
fn media_backoff_honours_configured_bounds() {
    // B26：退避基数/上限/指数上限全部来自灰度配置，而不是编译期常量。
    let config = BurnRolloutConfig {
        media_retry_base_ms: 1_000,
        media_retry_max_ms: 8_000,
        media_retry_max_exponent: 4,
        ..Default::default()
    };
    let svc = Arc::new(BurnAfterReadService::new(Arc::new(FakeBurnStore::new())).with_rollout_config(config));

    assert_eq!(svc.media_retry_backoff_ms(1), 1_000);
    assert_eq!(svc.media_retry_backoff_ms(2), 2_000);
    assert_eq!(svc.media_retry_backoff_ms(3), 4_000);
    assert_eq!(svc.media_retry_backoff_ms(4), 8_000);
    assert_eq!(svc.media_retry_backoff_ms(5), 8_000, "cap comes from the configured max");
}
