//! Unit tests for `ClientPushService` — coverage target ≥90%.
//!
//! Tested via the in-memory mock store (`InMemoryPushStore`) so the suite runs
//! without a real PostgreSQL pool. The four methods that read raw
//! `sqlx::postgres::PgRow` values from the trait (`get_pushers`, `get_user_push_rules`)
//! are now typed rows (`PusherRow` / `PushRuleRow`) and **are** exercised here;
//! `get_notifications` / `ack_notification` are exercised against a real
//! database by the storage-level `db_tests` and the integration suite.

// reason: `tests` 模块：内存替身 + 断言，失败应当直接 panic/unwrap，不是生产错误路径
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::rules::push_rule_size;
use super::*;
use crate::test_mocks::InMemoryPushStore;
use serde_json::{json, Value};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::MatrixErrorCode;

fn build_service() -> ClientPushService {
    ClientPushService::new(Arc::new(InMemoryPushStore::new()))
}

fn pusher_req(user_id: &str, pushkey: &str, url: &str) -> UpsertPusherRequest {
    UpsertPusherRequest {
        user_id: user_id.to_string(),
        device_id: "DEVICE".to_string(),
        pushkey: pushkey.to_string(),
        kind: "http".to_string(),
        app_id: "com.example.app".to_string(),
        app_display_name: "Example".to_string(),
        device_display_name: "Device".to_string(),
        profile_tag: None,
        lang: "en".to_string(),
        data: Some(json!({"url": url})),
    }
}

fn rule_req(user_id: &str, rule_id: &str, actions: Value) -> UpsertPushRuleRequest {
    UpsertPushRuleRequest {
        user_id: user_id.to_string(),
        scope: "global".to_string(),
        kind: "room".to_string(),
        rule_id: rule_id.to_string(),
        pattern: Some("!room:example.com".to_string()),
        conditions: None,
        actions,
        // `?before=` / `?after=` 排序锚点（575a2d5b8）加字段时漏了这个 crate 内测试
        // 辅助函数——`--workspace --lib --all-features` 车道因此整个编译不过（E0063）。
        before: None,
        after: None,
    }
}

#[tokio::test]
async fn test_upsert_pusher_returns_now_in_call_window() {
    let svc = build_service();
    let before = current_timestamp_millis();
    let ts = svc
        .upsert_pusher(pusher_req("@alice:example.com", "tok1", "https://push.example.com/v1"))
        .await
        .expect("upsert should succeed");
    let after = current_timestamp_millis();
    assert!(ts >= before, "ts {ts} must be >= start {before}");
    assert!(ts <= after, "ts {ts} must be <= end {after}");
}

#[tokio::test]
async fn test_upsert_pusher_idempotent_for_same_key() {
    let svc = build_service();
    // 3 upserts on the same (user, device, pushkey) — must all succeed.
    for i in 0..3 {
        svc.upsert_pusher(pusher_req("@bob:example.com", "tok_bob", &format!("https://push.example.com/v{i}")))
            .await
            .expect("repeat upsert should succeed (idempotent)");
    }
}

#[tokio::test]
async fn test_upsert_pusher_different_pushkeys_coexist() {
    let svc = build_service();
    svc.upsert_pusher(pusher_req("@bob:example.com", "tok_bob_iphone", "https://push1.example.com/v1")).await.unwrap();
    svc.upsert_pusher(pusher_req("@bob:example.com", "tok_bob_pixel", "https://push2.example.com/v1")).await.unwrap();
}

#[tokio::test]
async fn test_delete_pusher_succeeds_for_missing_row() {
    // DELETE on a non-existent pusher should be a no-op success
    // (mirrors the `DELETE WHERE user_id=$1 AND ...` SQL semantics).
    let svc = build_service();
    svc.delete_pusher("@nobody:example.com", "DEVICE_X", "absent_pushkey")
        .await
        .expect("delete of missing pusher must be idempotent");
}

#[tokio::test]
async fn test_delete_pusher_after_upsert() {
    let svc = build_service();
    svc.upsert_pusher(pusher_req("@carol:example.com", "tok_carol", "https://push.example.com/v1")).await.unwrap();
    svc.delete_pusher("@carol:example.com", "DEVICE", "tok_carol").await.unwrap();
}

#[tokio::test]
async fn test_upsert_push_rule_inserts_new() {
    let svc = build_service();
    svc.upsert_push_rule(rule_req("@dave:example.com", ".m.rule.dave", json!([{"kind": "notify"}])))
        .await
        .expect("upsert rule should succeed");
}

#[tokio::test]
async fn test_upsert_push_rule_overwrites_via_on_conflict() {
    let svc = build_service();
    svc.upsert_push_rule(rule_req("@eve:example.com", ".m.rule.eve", json!([{"kind": "notify"}]))).await.unwrap();
    // Overwrite with disabled notification — must not error.
    svc.upsert_push_rule(rule_req("@eve:example.com", ".m.rule.eve", json!([{"kind": "dont_notify"}])))
        .await
        .expect("overwrite via ON CONFLICT must succeed");
}

#[tokio::test]
async fn test_upsert_push_rule_rejects_oversized_rule_id() {
    // ELEMENTSEC-2026-1071: a rule ID longer than 300 bytes is rejected.
    let svc = build_service();
    let long_id = "a".repeat(MAX_PUSH_RULE_ID_LEN + 1);
    let err = svc
        .upsert_push_rule(rule_req("@mallory:example.com", &long_id, json!([{"kind": "notify"}])))
        .await
        .expect_err("oversized rule ID must be rejected");
    assert!(err.code_is(MatrixErrorCode::TooLarge), "must be 413 M_TOO_LARGE, got {err:?}");
}

#[tokio::test]
async fn test_upsert_push_rule_accepts_rule_id_at_limit() {
    let svc = build_service();
    let max_id = "a".repeat(MAX_PUSH_RULE_ID_LEN);
    svc.upsert_push_rule(rule_req("@mallory:example.com", &max_id, json!([{"kind": "notify"}])))
        .await
        .expect("rule ID exactly at the limit must be accepted");
}

#[tokio::test]
async fn test_upsert_push_rule_rejects_oversized_rule() {
    // `actions` alone exceeding the 1024-byte combined cap must be rejected.
    let svc = build_service();
    let fat_actions = json!([{"kind": "notify", "blob": "x".repeat(MAX_PUSH_RULE_SIZE)}]);
    let err = svc
        .upsert_push_rule(rule_req("@mallory:example.com", ".m.rule.fat", fat_actions))
        .await
        .expect_err("oversized rule must be rejected");
    assert!(err.code_is(MatrixErrorCode::TooLarge), "must be 413 M_TOO_LARGE, got {err:?}");
}

#[tokio::test]
async fn test_upsert_push_rule_accepts_rule_at_size_limit() {
    let svc = build_service();
    // Pad to exactly the limit: the serialised action list plus its two
    // enclosing brackets must total `MAX_PUSH_RULE_SIZE` bytes.
    let pad = "x".repeat(MAX_PUSH_RULE_SIZE - r#"[{"kind":"notify","blob":""}]"#.len());
    let actions = json!([{"kind": "notify", "blob": pad}]);
    assert_eq!(push_rule_size(None, &actions), MAX_PUSH_RULE_SIZE);
    svc.upsert_push_rule(rule_req("@mallory:example.com", ".m.rule.at_limit", actions))
        .await
        .expect("rule exactly at the size limit must be accepted");
}

#[tokio::test]
async fn test_upsert_push_rule_rejects_rule_at_count_limit() {
    // ELEMENTSEC-2026-1071: a user at the per-user cap cannot add another rule.
    let svc = build_service();
    let user = "@quentin:example.com";
    for i in 0..MAX_PUSH_RULES_PER_USER {
        svc.upsert_push_rule(rule_req(user, &format!(".m.rule.{i}"), json!([{"kind": "notify"}])))
            .await
            .expect("seeding rules below the cap must succeed");
    }
    let err = svc
        .upsert_push_rule(rule_req(user, ".m.rule.one_too_many", json!([{"kind": "notify"}])))
        .await
        .expect_err("adding a rule past the cap must be rejected");
    assert!(err.code_is(MatrixErrorCode::TooLarge), "must be 413 M_TOO_LARGE, got {err:?}");
}

#[tokio::test]
async fn test_upsert_push_rule_allows_updating_existing_rule_at_count_limit() {
    // The rule being written is excluded from the count, so re-saving an
    // existing rule (an update, not an insert) stays allowed at the cap.
    let svc = build_service();
    let user = "@rhea:example.com";
    for i in 0..MAX_PUSH_RULES_PER_USER {
        svc.upsert_push_rule(rule_req(user, &format!(".m.rule.{i}"), json!([{"kind": "notify"}])))
            .await
            .expect("seeding rules below the cap must succeed");
    }
    svc.upsert_push_rule(rule_req(user, ".m.rule.0", json!([{"kind": "dont_notify"}])))
        .await
        .expect("updating an existing rule at the cap must succeed");
}

#[tokio::test]
async fn test_set_push_rule_actions_rejects_oversized_actions() {
    let svc = build_service();
    svc.upsert_push_rule(rule_req("@tina:example.com", ".m.rule.tina", json!([{"kind": "notify"}]))).await.unwrap();
    let fat_actions = json!([{"kind": "notify", "blob": "x".repeat(MAX_PUSH_RULE_SIZE)}]);
    let err = svc
        .set_push_rule_actions("@tina:example.com", "global", "room", ".m.rule.tina", &fat_actions)
        .await
        .expect_err("oversized actions must be rejected");
    assert!(err.code_is(MatrixErrorCode::TooLarge), "must be 413 M_TOO_LARGE, got {err:?}");
}

#[tokio::test]
async fn test_delete_push_rule_returns_true_for_existing() {
    let svc = build_service();
    svc.upsert_push_rule(rule_req("@frank:example.com", ".m.rule.frank", json!([{"kind": "notify"}]))).await.unwrap();
    let existed = svc.delete_push_rule("@frank:example.com", "global", "room", ".m.rule.frank").await.unwrap();
    assert!(existed, "deleting existing rule must return true");
}

#[tokio::test]
async fn test_delete_push_rule_returns_false_for_missing() {
    let svc = build_service();
    let existed = svc.delete_push_rule("@ghost:example.com", "global", "room", ".m.rule.absent").await.unwrap();
    assert!(!existed, "deleting missing rule must return false");
}

#[tokio::test]
async fn test_set_push_rule_actions_on_existing_rule() {
    let svc = build_service();
    svc.upsert_push_rule(rule_req("@gina:example.com", ".m.rule.gina", json!([{"kind": "notify"}]))).await.unwrap();
    svc.set_push_rule_actions("@gina:example.com", "global", "room", ".m.rule.gina", &json!([{"kind": "dont_notify"}]))
        .await
        .expect("set actions on existing rule must succeed");
}

#[tokio::test]
async fn test_set_push_rule_actions_silently_noop_for_missing() {
    // Mock is a no-op for non-existent rules (mirrors `UPDATE WHERE`
    // returning 0 rows). Service must not error.
    let svc = build_service();
    svc.set_push_rule_actions("@henry:example.com", "global", "room", ".m.rule.absent", &json!([{"kind": "notify"}]))
        .await
        .expect("set actions on missing rule must not error");
}

#[tokio::test]
async fn test_get_push_rule_enabled_returns_none_when_missing() {
    let svc = build_service();
    let result = svc.get_push_rule_enabled("@ivy:example.com", "global", "room", "never_existed").await.unwrap();
    assert!(result.is_none());
}

#[tokio::test]
async fn test_push_rule_enabled_default_true_after_upsert() {
    let svc = build_service();
    svc.upsert_push_rule(rule_req("@jack:example.com", ".m.rule.jack", json!([{"kind": "notify"}]))).await.unwrap();
    let enabled = svc.get_push_rule_enabled("@jack:example.com", "global", "room", ".m.rule.jack").await.unwrap();
    assert_eq!(enabled, Some(true), "freshly upserted rule must default to enabled");
}

#[tokio::test]
async fn test_set_push_rule_enabled_round_trip() {
    let svc = build_service();
    svc.upsert_push_rule(rule_req("@kate:example.com", ".m.rule.kate", json!([{"kind": "notify"}]))).await.unwrap();

    // Disable
    svc.set_push_rule_enabled("@kate:example.com", "global", "room", ".m.rule.kate", false).await.unwrap();
    let enabled = svc.get_push_rule_enabled("@kate:example.com", "global", "room", ".m.rule.kate").await.unwrap();
    assert_eq!(enabled, Some(false));

    // Re-enable
    svc.set_push_rule_enabled("@kate:example.com", "global", "room", ".m.rule.kate", true).await.unwrap();
    let enabled = svc.get_push_rule_enabled("@kate:example.com", "global", "room", ".m.rule.kate").await.unwrap();
    assert_eq!(enabled, Some(true));
}

#[tokio::test]
async fn test_set_push_rule_enabled_silently_noop_for_missing() {
    let svc = build_service();
    svc.set_push_rule_enabled("@liam:example.com", "global", "room", ".m.rule.absent", false)
        .await
        .expect("set_enabled on missing rule must not error");
}

#[tokio::test]
async fn test_get_push_rules_content_returns_none_when_absent() {
    let svc = build_service();
    let content = svc.get_push_rules_content("@mia:example.com").await.unwrap();
    assert!(content.is_none(), "an empty push_rules table should yield None (caller falls back to defaults)");
}

/// The full-document reader and the per-rule CRUD share one authority (the
/// `push_rules` table): a rule written through `upsert_push_rule` is visible in
/// the `GET /pushrules` document, grouped by scope and kind.
#[tokio::test]
async fn test_get_push_rules_content_rebuilds_document_from_table() {
    let svc = build_service();
    svc.upsert_push_rule(rule_req("@ross:example.com", ".m.rule.ross", json!([{"kind": "notify"}])))
        .await
        .expect("upsert global rule");
    let mut device_rule = rule_req("@ross:example.com", ".m.rule.ross.device", json!([{"kind": "dont_notify"}]));
    device_rule.scope = "device/DEVICE".to_string();
    svc.upsert_push_rule(device_rule).await.expect("upsert device rule");

    let content = svc.get_push_rules_content("@ross:example.com").await.expect("content").expect("some content");
    assert_eq!(
        content,
        json!({
            "global": {
                "room": [{
                    "rule_id": ".m.rule.ross",
                    "default": false,
                    "enabled": true,
                    "pattern": "!room:example.com",
                    "conditions": null,
                    "actions": [{"kind": "notify"}]
                }]
            },
            "devices": {
                "DEVICE": {
                    "room": [{
                        "rule_id": ".m.rule.ross.device",
                        "default": false,
                        "enabled": true,
                        "pattern": "!room:example.com",
                        "conditions": null,
                        "actions": [{"kind": "dont_notify"}]
                    }]
                }
            }
        })
    );
}

// ── C33: typed-row readers (previously `PgRow` ⇒ mock had to `unimplemented!()`) ──

/// `get_pushers` 现在返回 `PusherRow`，因此这个映射**第一次**能在纯内存里被测到。
/// 断言整份 JSON：这就是响应形状的锁定点。
#[tokio::test]
async fn test_get_pushers_maps_typed_row_to_json() {
    let svc = build_service();
    let mut request = pusher_req("@nina:example.com", "pk1", "https://push.example.com/v1");
    request.profile_tag = Some("iphone".to_string());
    svc.upsert_pusher(request).await.expect("upsert should succeed");

    let pushers = svc.get_pushers("@nina:example.com", Some("DEVICE")).await.expect("get_pushers");
    assert_eq!(
        pushers,
        vec![json!({
            "pushkey": "pk1",
            "kind": "http",
            "app_id": "com.example.app",
            "app_display_name": "Example",
            "device_display_name": "Device",
            "profile_tag": "iphone",
            "lang": "en",
            "data": {"url": "https://push.example.com/v1"}
        })]
    );
}

/// 镜像 SQL 的 `device_id IS NOT DISTINCT FROM $2`：该列 NOT NULL，故 `None` 匹配不到任何行。
#[tokio::test]
async fn test_get_pushers_with_none_device_id_matches_nothing() {
    let svc = build_service();
    svc.upsert_pusher(pusher_req("@omar:example.com", "pk2", "https://push.example.com/v2")).await.unwrap();
    let pushers = svc.get_pushers("@omar:example.com", None).await.expect("get_pushers with None");
    assert!(pushers.is_empty(), "device_id is NOT NULL in the table, so NULL matches nothing");
}

/// 同上：`get_user_push_rules` 的列 → JSON 映射首次可测。
#[tokio::test]
async fn test_get_user_push_rules_maps_typed_row_to_json() {
    let svc = build_service();
    svc.upsert_push_rule(rule_req("@pia:example.com", ".m.rule.pia", json!([{"kind": "notify"}])))
        .await
        .expect("upsert rule should succeed");

    let rules = svc.get_user_push_rules("@pia:example.com", "global", "room").await.expect("get rules");
    assert_eq!(
        rules,
        vec![json!({
            "rule_id": ".m.rule.pia",
            "default": false,
            "enabled": true,
            "pattern": "!room:example.com",
            "conditions": null,
            "actions": [{"kind": "notify"}]
        })]
    );
}

/// 内存 mock **不存**通知 ⇒ 空列表是"这个 fake 里没有通知"的忠实答案（而不是 panic）。
#[tokio::test]
async fn test_get_notifications_empty_without_a_notification_store() {
    let svc = build_service();
    let notifications = svc.get_notifications("@quinn:example.com", 10).await.expect("get_notifications");
    assert!(notifications.is_empty());
    assert!(!svc.ack_notification(4242, "@quinn:example.com").await.expect("ack_notification"));
}

// ── B-7: `/notifications` 分页与 `only` 过滤 ────────────────────────────

fn build_service_with_store() -> (ClientPushService, Arc<InMemoryPushStore>) {
    let store = Arc::new(InMemoryPushStore::new());
    (ClientPushService::new(store.clone()), store)
}

async fn seed_three(store: &InMemoryPushStore) {
    for (event_id, room_id, ts) in
        [("$e1", "!r1:example.com", 1_000_i64), ("$e2", "!r2:example.com", 2_000), ("$e3", "!r1:example.com", 3_000)]
    {
        store
            .record_notification("@quinn:example.com", Some(event_id), Some(room_id), "highlight", ts)
            .await
            .expect("seed notification");
    }
}

#[test]
fn test_from_only_params_parses_supported_filters() {
    let filters = NotificationFilters::from_only_params(&[
        "room_id:!r1:example.com".to_string(),
        "room_id:!r2:example.com".to_string(),
        "type:m.room.message".to_string(),
        "sender:@alice:example.com".to_string(),
    ])
    .expect("supported filters must parse");
    assert_eq!(filters.room_ids, vec!["!r1:example.com", "!r2:example.com"]);
    assert_eq!(filters.event_types, vec!["m.room.message"]);
    assert_eq!(filters.senders, vec!["@alice:example.com"]);
}

#[test]
fn test_from_only_params_rejects_missing_colon() {
    let err = NotificationFilters::from_only_params(&["highlight".to_string()])
        .expect_err("a filter without `:` must be rejected");
    assert!(err.code_is(MatrixErrorCode::InvalidParam), "must be 400 M_INVALID_PARAM, got {err:?}");
}

#[test]
fn test_from_only_params_rejects_empty_value() {
    let err = NotificationFilters::from_only_params(&["type:".to_string()])
        .expect_err("an empty filter value must be rejected");
    assert!(err.code_is(MatrixErrorCode::InvalidParam), "must be 400 M_INVALID_PARAM, got {err:?}");
}

/// 未实现的过滤器必须 400，而不是静默返回未过滤的一页。
#[test]
fn test_from_only_params_rejects_unsupported_key() {
    let err = NotificationFilters::from_only_params(&["highlight:true".to_string()])
        .expect_err("unsupported filters must be rejected, not ignored");
    assert!(err.code_is(MatrixErrorCode::InvalidParam), "must be 400 M_INVALID_PARAM, got {err:?}");
}

#[tokio::test]
async fn test_notifications_page_reports_next_token_only_when_more_rows_exist() {
    let (svc, store) = build_service_with_store();
    seed_three(&store).await;

    let first =
        svc.get_notifications_page("@quinn:example.com", Some(2), None, NotificationFilters::default()).await.unwrap();
    assert_eq!(first.notifications.len(), 2);
    assert_eq!(first.notifications[0]["event_id"], "$e3");
    assert_eq!(first.notifications[1]["event_id"], "$e2");
    // 游标是页内最后一行，而不是"还有更多"之外的东西。
    assert_eq!(first.next_token.as_deref(), Some("2000_2"));

    let second = svc
        .get_notifications_page(
            "@quinn:example.com",
            Some(2),
            first.next_token.as_deref(),
            NotificationFilters::default(),
        )
        .await
        .unwrap();
    assert_eq!(second.notifications.len(), 1);
    assert_eq!(second.notifications[0]["event_id"], "$e1");
    assert_eq!(second.next_token, None, "last page must not advertise a cursor");
}

#[tokio::test]
async fn test_notifications_page_exact_page_size_has_no_next_token() {
    let (svc, store) = build_service_with_store();
    seed_three(&store).await;

    let page =
        svc.get_notifications_page("@quinn:example.com", Some(3), None, NotificationFilters::default()).await.unwrap();
    assert_eq!(page.notifications.len(), 3);
    assert_eq!(page.next_token, None, "limit == row count must not fabricate a next page");
}

#[tokio::test]
async fn test_notifications_page_filters_by_room_id() {
    let (svc, store) = build_service_with_store();
    seed_three(&store).await;

    let filters = NotificationFilters::from_only_params(&["room_id:!r1:example.com".to_string()]).unwrap();
    let page = svc.get_notifications_page("@quinn:example.com", Some(10), None, filters).await.unwrap();
    let event_ids: Vec<_> = page.notifications.iter().map(|n| n["event_id"].as_str().unwrap()).collect();
    assert_eq!(event_ids, vec!["$e3", "$e1"]);
    assert_eq!(page.next_token, None);
}

#[tokio::test]
async fn test_notifications_page_rejects_invalid_cursor() {
    let svc = build_service();
    let err = svc
        .get_notifications_page("@quinn:example.com", Some(10), Some("not-a-cursor"), NotificationFilters::default())
        .await
        .expect_err("a malformed `from` must be rejected");
    assert!(err.code_is(MatrixErrorCode::InvalidParam), "must be 400 M_INVALID_PARAM, got {err:?}");
}

#[tokio::test]
async fn test_notifications_page_rejects_negative_limit() {
    let svc = build_service();
    let err = svc
        .get_notifications_page("@quinn:example.com", Some(-1), None, NotificationFilters::default())
        .await
        .expect_err("a negative `limit` must be rejected");
    assert!(err.code_is(MatrixErrorCode::InvalidParam), "must be 400 M_INVALID_PARAM, got {err:?}");
}

#[tokio::test]
async fn test_notifications_page_empty_from_is_first_page() {
    let (svc, store) = build_service_with_store();
    seed_three(&store).await;
    let page = svc
        .get_notifications_page("@quinn:example.com", Some(2), Some(""), NotificationFilters::default())
        .await
        .unwrap();
    assert_eq!(page.notifications[0]["event_id"], "$e3");
    assert_eq!(page.next_token.as_deref(), Some("2000_2"));
}
