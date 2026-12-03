//! `push_rules` 表的读写、启停与排序用例。

use super::*;
use serde_json::json;

// ── push_rules tests ─────────────────────────────────────────────────

#[tokio::test]
async fn test_upsert_and_get_push_rule() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    cleanup_push_rules(&pool, &user_id).await;

    storage
        .upsert_push_rule(&user_id, "global", "override", "rule1", &None, &None, &json!(["notify"]), None, None, now)
        .await
        .expect("upsert_push_rule should succeed");

    let rows =
        storage.get_user_push_rules(&user_id, "global", "override").await.expect("get_user_push_rules should succeed");
    assert!(!rows.is_empty(), "should return at least one rule");

    let enabled = storage
        .get_push_rule_enabled(&user_id, "global", "override", "rule1")
        .await
        .expect("get_push_rule_enabled should succeed");
    assert_eq!(enabled, Some(true), "new rule should be enabled by default");

    cleanup_push_rules(&pool, &user_id).await;
}

#[tokio::test]
async fn test_get_user_push_rules_returns_empty_for_no_rules() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");

    let rows =
        storage.get_user_push_rules(&user_id, "global", "override").await.expect("get_user_push_rules should succeed");
    assert!(rows.is_empty(), "unknown user should have no push rules");
}

/// `get_user_push_rules` 的宏化（2026-12-03，D-113 / S1）把三列的解码交给编译期：
/// `is_enabled` / `is_default` 在 DDL 里可空（宏侧 `AS "…!"` 断言），`priority` 是
/// `BIGINT NOT NULL`。原用例只断言 `!rows.is_empty()`，所以「删掉 `ORDER BY priority`」
/// 或「把 `is_enabled` 断言写反」都不会红。
///
/// 本条钉住三件事：① 三列按结构体字段解码；② `ORDER BY priority ASC, rule_id ASC`
/// 真的生效 —— **插入顺序故意与 `rule_id` 字典序相反**（zz → aa → mm），所以按
/// `rule_id` 排序的退化实现会立刻判红；③ 追加写入从 `0` 起连续编号。
#[tokio::test]
async fn test_get_user_push_rules_decodes_columns_and_orders_by_priority() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();
    cleanup_push_rules(&pool, &user_id).await;

    // 无 before/after ⇒ 追加到组尾，priority 依次 0/1/2。
    for rule in ["zz_first", "aa_second", "mm_third"] {
        storage
            .upsert_push_rule(&user_id, "global", "override", rule, &None, &None, &json!(["notify"]), None, None, now)
            .await
            .expect("append upsert should succeed");
    }

    let rows =
        storage.get_user_push_rules(&user_id, "global", "override").await.expect("get_user_push_rules should succeed");

    assert_eq!(
        rows.iter().map(|r| r.rule_id.as_str()).collect::<Vec<_>>(),
        ["zz_first", "aa_second", "mm_third"],
        "rows must come back in priority order, not rule_id order"
    );
    assert_eq!(rows.iter().map(|r| r.priority).collect::<Vec<_>>(), [0, 1, 2], "append numbering starts at 0");
    assert!(rows.iter().all(|r| r.is_enabled), "is_enabled must decode to true");
    assert!(rows.iter().all(|r| !r.is_default), "is_default must decode to false");
    let actions_len = rows.first().and_then(|r| r.actions.as_ref()).and_then(|a| a.as_array()).map(|a| a.len());
    assert_eq!(actions_len, Some(1), "actions JSONB must round-trip as an array of one action");

    cleanup_push_rules(&pool, &user_id).await;
}

#[tokio::test]
async fn test_upsert_push_rule_updates_existing() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    cleanup_push_rules(&pool, &user_id).await;

    storage
        .upsert_push_rule(
            &user_id,
            "global",
            "override",
            "rule2",
            &Some("original".to_string()),
            &None,
            &json!(["notify"]),
            None,
            None,
            now,
        )
        .await
        .expect("first upsert should succeed");

    storage
        .upsert_push_rule(
            &user_id,
            "global",
            "override",
            "rule2",
            &Some("updated".to_string()),
            &None,
            &json!(["dont_notify"]),
            None,
            None,
            now,
        )
        .await
        .expect("second upsert should succeed");

    let rows =
        storage.get_user_push_rules(&user_id, "global", "override").await.expect("get_user_push_rules should succeed");
    assert_eq!(rows.len(), 1, "should still have exactly one rule after upsert");
    assert_eq!(rows[0].pattern.as_deref(), Some("updated"));

    cleanup_push_rules(&pool, &user_id).await;
}

#[tokio::test]
async fn test_update_push_rule_actions() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    cleanup_push_rules(&pool, &user_id).await;

    storage
        .upsert_push_rule(
            &user_id,
            "global",
            "override",
            "rule_actions",
            &None,
            &None,
            &json!(["notify"]),
            None,
            None,
            now,
        )
        .await
        .expect("upsert should succeed");

    storage
        .update_push_rule_actions(
            &user_id,
            "global",
            "override",
            "rule_actions",
            &json!(["dont_notify", {"set_tweak": "highlight"}]),
        )
        .await
        .expect("update_push_rule_actions should succeed");

    let rows =
        storage.get_user_push_rules(&user_id, "global", "override").await.expect("get_user_push_rules should succeed");
    assert!(!rows.is_empty());
    let actions = rows[0].actions.as_ref().expect("actions are stored as JSONB");
    assert!(actions.as_array().is_some_and(|a| a.len() >= 2));

    cleanup_push_rules(&pool, &user_id).await;
}

#[tokio::test]
async fn test_delete_push_rule() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    cleanup_push_rules(&pool, &user_id).await;

    storage
        .upsert_push_rule(&user_id, "global", "override", "rule_del", &None, &None, &json!(["notify"]), None, None, now)
        .await
        .expect("upsert should succeed");

    let affected = storage
        .delete_push_rule(&user_id, "global", "override", "rule_del")
        .await
        .expect("delete_push_rule should succeed");
    assert_eq!(affected, 1, "should delete exactly one row");

    let affected2 = storage
        .delete_push_rule(&user_id, "global", "override", "rule_del")
        .await
        .expect("second delete should succeed");
    assert_eq!(affected2, 0, "second delete should affect zero rows");

    cleanup_push_rules(&pool, &user_id).await;
}

#[tokio::test]
async fn test_get_push_rule_enabled_returns_none_for_nonexistent() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");

    let enabled = storage
        .get_push_rule_enabled(&user_id, "global", "override", "no_such_rule")
        .await
        .expect("get_push_rule_enabled should succeed");
    assert_eq!(enabled, None, "non-existent rule should return None");
}

#[tokio::test]
async fn test_set_push_rule_enabled() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    cleanup_push_rules(&pool, &user_id).await;

    storage
        .upsert_push_rule(
            &user_id,
            "global",
            "override",
            "rule_toggle",
            &None,
            &None,
            &json!(["notify"]),
            None,
            None,
            now,
        )
        .await
        .expect("upsert should succeed");

    storage
        .set_push_rule_enabled(&user_id, "global", "override", "rule_toggle", false)
        .await
        .expect("set_push_rule_enabled should succeed");

    let enabled = storage
        .get_push_rule_enabled(&user_id, "global", "override", "rule_toggle")
        .await
        .expect("get_push_rule_enabled should succeed");
    assert_eq!(enabled, Some(false), "rule should be disabled");

    storage
        .set_push_rule_enabled(&user_id, "global", "override", "rule_toggle", true)
        .await
        .expect("re-enable should succeed");

    let enabled = storage
        .get_push_rule_enabled(&user_id, "global", "override", "rule_toggle")
        .await
        .expect("get_push_rule_enabled should succeed");
    assert_eq!(enabled, Some(true), "rule should be re-enabled");

    cleanup_push_rules(&pool, &user_id).await;
}

#[tokio::test]
async fn test_get_user_push_rules_scoped_by_scope_and_kind() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let now = current_timestamp_millis();

    cleanup_push_rules(&pool, &user_id).await;

    // Create rules in different scope/kind combinations
    storage
        .upsert_push_rule(&user_id, "global", "override", "r1", &None, &None, &json!(["notify"]), None, None, now)
        .await
        .expect("upsert r1");
    storage
        .upsert_push_rule(&user_id, "global", "content", "r2", &None, &None, &json!(["notify"]), None, None, now)
        .await
        .expect("upsert r2");
    storage
        .upsert_push_rule(&user_id, "devices/DEV1", "override", "r3", &None, &None, &json!(["notify"]), None, None, now)
        .await
        .expect("upsert r3");

    let global_override =
        storage.get_user_push_rules(&user_id, "global", "override").await.expect("get global override");
    assert_eq!(global_override.len(), 1, "should return only global/override rules");
    assert_eq!(global_override[0].rule_id, "r1");

    let global_content = storage.get_user_push_rules(&user_id, "global", "content").await.expect("get global content");
    assert_eq!(global_content.len(), 1);
    assert_eq!(global_content[0].rule_id, "r2");

    let device_override =
        storage.get_user_push_rules(&user_id, "devices/DEV1", "override").await.expect("get device override");
    assert_eq!(device_override.len(), 1);
    assert_eq!(device_override[0].rule_id, "r3");

    cleanup_push_rules(&pool, &user_id).await;
}

// ── push_rules ordering tests ────────────────────────────────────────

/// B-34: `before` / `after` define the order within a kind; with neither, a
/// **new** rule appends to the end of its kind while an **existing** rule keeps
/// its position (a plain body update must not reorder the list).
#[tokio::test]
async fn test_upsert_push_rule_positions_rules_within_kind() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@pushorder");
    cleanup_push_rules(&pool, &user_id).await;

    async fn put(storage: &PushStorage, user_id: &str, rule_id: &str, before: Option<&str>, after: Option<&str>) {
        storage
            .upsert_push_rule(
                user_id,
                "global",
                "override",
                rule_id,
                &None,
                &None,
                &json!(["notify"]),
                before,
                after,
                current_timestamp_millis(),
            )
            .await
            .expect("positioned upsert should succeed");
    }

    async fn order(storage: &PushStorage, user_id: &str) -> Vec<String> {
        storage
            .get_user_push_rules(user_id, "global", "override")
            .await
            .expect("get_user_push_rules should succeed")
            .into_iter()
            .map(|r| r.rule_id)
            .collect()
    }

    // No anchor: each new rule appends, so the order is insertion order — not
    // `rule_id` order (the pre-B-34 behaviour this feature replaces).
    put(&storage, &user_id, "zzz", None, None).await;
    put(&storage, &user_id, "aaa", None, None).await;
    put(&storage, &user_id, "mmm", None, None).await;
    assert_eq!(order(&storage, &user_id).await, vec!["zzz", "aaa", "mmm"]);

    // `after` = next-less important → immediately after the anchor.
    put(&storage, &user_id, "d", None, Some("zzz")).await;
    assert_eq!(order(&storage, &user_id).await, vec!["zzz", "d", "aaa", "mmm"]);

    // `before` = next-most important → immediately before the anchor.
    put(&storage, &user_id, "e", Some("aaa"), None).await;
    assert_eq!(order(&storage, &user_id).await, vec!["zzz", "d", "e", "aaa", "mmm"]);

    // Updating an existing rule without anchors leaves its position untouched.
    put(&storage, &user_id, "aaa", None, None).await;
    assert_eq!(order(&storage, &user_id).await, vec!["zzz", "d", "e", "aaa", "mmm"]);

    // An existing rule may be moved: it is removed before the anchor is resolved.
    put(&storage, &user_id, "zzz", Some("mmm"), None).await;
    assert_eq!(order(&storage, &user_id).await, vec!["d", "e", "aaa", "zzz", "mmm"]);

    cleanup_push_rules(&pool, &user_id).await;
}

/// `before` + `after` together is client input we cannot honour → typed error
/// (the service maps it to `400 M_INVALID_PARAM`), not a silent pick.
#[tokio::test]
async fn test_upsert_push_rule_rejects_conflicting_position() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@pushorder");
    cleanup_push_rules(&pool, &user_id).await;

    let err = storage
        .upsert_push_rule(
            &user_id,
            "global",
            "override",
            "conflict",
            &None,
            &None,
            &json!(["notify"]),
            Some("a"),
            Some("b"),
            current_timestamp_millis(),
        )
        .await
        .expect_err("both anchors must be rejected");
    assert!(matches!(err, PushRuleWriteError::ConflictingPosition), "unexpected error: {err}");
}

/// An unknown anchor — including a server default rule, which is not a row in
/// this table — is a client error, not a database error.
#[tokio::test]
#[allow(clippy::panic, reason = "test-only: an unexpected error variant is reported via panic! in a match arm")]
async fn test_upsert_push_rule_rejects_unknown_anchor() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@pushorder");
    cleanup_push_rules(&pool, &user_id).await;

    let err = storage
        .upsert_push_rule(
            &user_id,
            "global",
            "override",
            "orphan",
            &None,
            &None,
            &json!(["notify"]),
            Some(".m.rule.master"),
            None,
            current_timestamp_millis(),
        )
        .await
        .expect_err("unknown anchor must be rejected");
    match err {
        PushRuleWriteError::AnchorNotFound { anchor } => assert_eq!(anchor, ".m.rule.master"),
        other => panic!("expected AnchorNotFound, got {other}"),
    }

    // The rejected write must not leave a partial row behind.
    let rows = storage.get_user_push_rules(&user_id, "global", "override").await.expect("get_user_push_rules");
    assert!(rows.is_empty(), "a failed positioned write must not insert the rule");
}
