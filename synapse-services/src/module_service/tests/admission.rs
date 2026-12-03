//! `EventAdmissionGate` / 第三方规则准入相关的异步测试。
//!
//! 从 `module_service/tests.rs` 再拆出（CQ-04 行数棘轮）。

use super::super::*;
use async_trait::async_trait;
use std::sync::Arc;

// ========== EventAdmissionGate impl tests ==========

/// A `ModuleService` whose storage is a lazy pool that never connects.
/// With no rules registered both gate methods return before touching storage;
/// once a rule *is* registered its result persistence is best-effort
/// (`let _ =`), so the unreachable pool is safe. The acquire timeout is
/// bounded so those best-effort writes fail fast instead of stalling the test
/// on the pool's 30s default.
fn module_service_without_db() -> ModuleService {
    let pool = Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgresql://unused:unused@127.0.0.1:1/unused")
            .expect("lazy pool"),
    );
    ModuleService::new(
        Arc::new(ModuleStorage::new(&pool)),
        Arc::new(synapse_cache::CacheManager::new(&synapse_cache::CacheConfig::default())),
        std::time::Duration::from_millis(synapse_common::config::DEFAULT_THIRD_PARTY_RULE_TIMEOUT_MS),
    )
}

/// A rule that never answers — the stand-in for a hung external policy server.
struct HangingRule;

#[async_trait]
impl ThirdPartyRule for HangingRule {
    fn name(&self) -> &str {
        "hanging_test_rule"
    }

    async fn check(&self, _context: &ThirdPartyRuleContext) -> Result<ThirdPartyRuleOutput, ApiError> {
        // 故障注入：规则永远不返回（不是固定窗口的 sleep），由规则级 deadline 取消。
        std::future::pending::<()>().await;
        Ok(ThirdPartyRuleOutput { is_allowed: true, reason: None, modified_content: None })
    }
}

/// P-19: a rule that hangs must be refused **by its own deadline**, not by the
/// whole request budget.
///
/// Before this there was no rule-level timeout at all: the only bound was
/// `request_timeout_middleware` (30s, whole request), so the client got an
/// unrelated `408 M_REQUEST_TIMEOUT` and an inbound federation transaction
/// held a request slot for the full budget. Fail-closed means the event is
/// refused (`403`), exactly like a rule that returns `Err` — and because the
/// gate runs *before* the write, nothing is persisted.
#[tokio::test]
async fn hanging_event_rule_is_refused_at_the_configured_deadline() {
    let pool = Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgresql://unused:unused@127.0.0.1:1/unused")
            .expect("lazy pool"),
    );
    let service = ModuleService::new(
        Arc::new(ModuleStorage::new(&pool)),
        Arc::new(synapse_cache::CacheManager::new(&synapse_cache::CacheConfig::default())),
        std::time::Duration::from_millis(120),
    );
    service.register_third_party_rule(Arc::new(HangingRule)).await;
    assert!(service.has_event_rules().await);

    // The state the rule sees comes from the shared cache; an empty cache
    // reads through the caller's reader, so give it a store that answers.
    let reader = synapse_storage::test_mocks::InMemoryEventStore::new();
    let mut params = synapse_storage::CreateEventParams {
        event_id: "$hang:localhost".to_string(),
        room_id: "!hang:localhost".to_string(),
        user_id: "@alice:localhost".to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({"body": "hi"}),
        state_key: None,
        origin_server_ts: 0,
        redacts: None,
    };

    let started = std::time::Instant::now();
    let error = consult_event_admission(&service, &reader, &mut params, true)
        .await
        .expect_err("a rule that never answers must be refused, not waited on");
    let elapsed = started.elapsed();

    assert!(
        matches!(error.kind, synapse_common::error::ApiErrorKind::Forbidden),
        "a rule timeout is a refusal (fail-closed), got {error:?}"
    );
    assert!(
        error.message().contains("no verdict within"),
        "the refusal must name the timeout so operators can tell it apart from a rule verdict: {error:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "the deadline must be the configured 120ms, not the rule's 30s sleep (took {elapsed:?})"
    );
}

#[tokio::test]
async fn event_admission_gate_reports_no_rules_until_one_is_registered() {
    let service = module_service_without_db();
    assert!(!service.has_event_rules().await, "a fresh service has no third-party rules");

    service
        .register_third_party_rule(Arc::new(SimpleThirdPartyRule::new("blocker", vec!["m.room.message".to_string()])))
        .await;
    assert!(service.has_event_rules().await, "registering a rule must be reflected by the gate");
}

#[tokio::test]
async fn event_admission_gate_surfaces_a_rule_refusal() {
    let service = module_service_without_db();
    service
        .register_third_party_rule(Arc::new(SimpleThirdPartyRule::new("blocker", vec!["m.room.message".to_string()])))
        .await;

    let context = ThirdPartyRuleContext {
        event_id: "$ev:example.com".to_string(),
        room_id: "!room:example.com".to_string(),
        sender: "@alice:example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "body": "hi" }),
        state_events: vec![],
    };

    let outcome = service.check_event_allowed(&context).await.expect("gate check");
    assert!(!outcome.is_allowed, "the blocking rule must refuse m.room.message");
}

/// A rule whose callback always errors, pinning the fail-closed contract.
struct FailingThirdPartyRule;

#[async_trait]
impl ThirdPartyRule for FailingThirdPartyRule {
    fn name(&self) -> &str {
        "failing"
    }

    async fn check(&self, _context: &ThirdPartyRuleContext) -> Result<ThirdPartyRuleOutput, ApiError> {
        Err(ApiError::internal("rule blew up"))
    }
}

#[tokio::test]
async fn event_admission_gate_fails_closed_when_a_rule_errors() {
    // Upstream refuses the event when a `check_event_allowed` callback raises
    // (#11033); an erroring rule must never be read as "allow".
    let service = module_service_without_db();
    service.register_third_party_rule(Arc::new(FailingThirdPartyRule)).await;

    let context = ThirdPartyRuleContext {
        event_id: "$ev:example.com".to_string(),
        room_id: "!room:example.com".to_string(),
        sender: "@alice:example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "body": "hi" }),
        state_events: vec![],
    };

    let outcome = service.check_event_allowed(&context).await.expect("a rule error is a refusal, not a gate error");
    assert!(!outcome.is_allowed, "an erroring rule must refuse the event (fail-closed)");
    assert_eq!(outcome.reason, None, "the failure detail is logged, not surfaced to the client");
}

#[tokio::test]
async fn register_configured_third_party_rules_wires_config_into_the_gate() {
    // The production trigger path: a `third_party_rules` config entry must
    // become a registered rule, flip `has_event_rules()` on, and then refuse
    // the event types it names.
    let service = module_service_without_db();
    assert!(!service.has_event_rules().await, "no rules before the config is applied");

    let config = ThirdPartyRulesConfig {
        rules: vec![synapse_common::ThirdPartyRuleConfig {
            name: "block_redactions".to_string(),
            blocked_event_types: vec!["m.room.redaction".to_string()],
            modification: None,
        }],
        rule_timeout_ms: synapse_common::config::DEFAULT_THIRD_PARTY_RULE_TIMEOUT_MS,
    };
    service.register_configured_third_party_rules(&config).await;

    assert!(service.has_event_rules().await, "config-registered rules must reach the gate");

    let blocked = ThirdPartyRuleContext {
        event_id: "$ev:example.com".to_string(),
        room_id: "!room:example.com".to_string(),
        sender: "@alice:example.com".to_string(),
        event_type: "m.room.redaction".to_string(),
        content: serde_json::json!({}),
        state_events: vec![],
    };
    assert!(!service.check_event_allowed(&blocked).await.expect("blocked check").is_allowed);

    let allowed = ThirdPartyRuleContext { event_type: "m.room.message".to_string(), ..blocked };
    assert!(service.check_event_allowed(&allowed).await.expect("allowed check").is_allowed);
}

#[tokio::test]
async fn register_configured_third_party_rules_leaves_gate_disabled_for_empty_config() {
    let service = module_service_without_db();
    service.register_configured_third_party_rules(&ThirdPartyRulesConfig::default()).await;
    assert!(!service.has_event_rules().await, "an empty config must not enable the gate");
}

#[tokio::test]
async fn register_configured_third_party_rules_carries_the_configured_rewrite() {
    // A configured rule with a `modification` must reach the gate as a
    // rewrite: a matching event is admitted *and* its content comes back
    // replaced, mirroring an upstream `check_event_allowed` `(True, dict)`.
    let service = module_service_without_db();
    let config = ThirdPartyRulesConfig {
        rules: vec![synapse_common::ThirdPartyRuleConfig {
            name: "annotate_messages".to_string(),
            blocked_event_types: vec![],
            modification: Some(ThirdPartyRuleModification {
                event_types: vec!["m.room.message".to_string()],
                content: serde_json::json!({ "msgtype": "m.notice", "body": "[rewritten by policy]" }),
            }),
        }],
        rule_timeout_ms: synapse_common::config::DEFAULT_THIRD_PARTY_RULE_TIMEOUT_MS,
    };
    service.register_configured_third_party_rules(&config).await;

    let context = ThirdPartyRuleContext {
        event_id: "$ev:example.com".to_string(),
        room_id: "!room:example.com".to_string(),
        sender: "@alice:example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "msgtype": "m.text", "body": "hi" }),
        state_events: vec![],
    };

    let outcome = service.check_event_allowed(&context).await.expect("rewrite check");
    assert!(outcome.is_allowed, "a rewrite does not refuse the event");
    assert_eq!(
        outcome.modified_content,
        Some(serde_json::json!({ "msgtype": "m.notice", "body": "[rewritten by policy]" })),
        "the configured content must be returned verbatim"
    );

    // A type the rule does not name is admitted unchanged.
    let untouched = ThirdPartyRuleContext { event_type: "m.room.member".to_string(), ..context };
    let outcome = service.check_event_allowed(&untouched).await.expect("untouched check");
    assert!(outcome.is_allowed);
    assert_eq!(outcome.modified_content, None, "an unnamed type must not be rewritten");
}

#[test]
fn test_simple_third_party_rule_rewrites_matching_type() {
    let rule = SimpleThirdPartyRule::new("annotate", vec![]).with_modification(Some(ThirdPartyRuleModification {
        event_types: vec!["m.room.message".to_string()],
        content: serde_json::json!({ "body": "[rewritten]" }),
    }));

    let matching = ThirdPartyRuleContext {
        event_id: "$ev1:example.com".to_string(),
        room_id: "!room:example.com".to_string(),
        sender: "@alice:example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "body": "hi" }),
        state_events: vec![],
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(rule.check(&matching)).unwrap();
    assert!(result.is_allowed);
    assert_eq!(result.modified_content, Some(serde_json::json!({ "body": "[rewritten]" })));

    // A blocked type still wins over a rewrite for the same event.
    let blocking = SimpleThirdPartyRule::new("block", vec!["m.room.message".to_string()]).with_modification(Some(
        ThirdPartyRuleModification {
            event_types: vec!["m.room.message".to_string()],
            content: serde_json::json!({ "body": "[rewritten]" }),
        },
    ));
    let result = rt.block_on(blocking.check(&matching)).unwrap();
    assert!(!result.is_allowed, "refusal must take precedence over a rewrite");
}
// ---------------------------------------------------------------------
// P-6: the gate's room state is served from the shared cache
// ---------------------------------------------------------------------

fn cached_state_event(event_id: &str) -> synapse_storage::event::StateEvent {
    synapse_storage::event::StateEvent {
        event_id: event_id.to_string(),
        room_id: "!cached:example.com".to_string(),
        sender: "@alice:example.com".to_string(),
        event_type: Some("m.room.create".to_string()),
        content: serde_json::json!({ "room_version": "12" }),
        state_key: Some(String::new()),
        unsigned: None,
        is_redacted: Some(false),
        origin_server_ts: 1,
        depth: None,
        processed_ts: None,
        not_before: None,
        status: None,
        origin: None,
        user_id: None,
        stream_ordering: None,
        prev_events: None,
        auth_events: None,
        signatures: None,
        hashes: None,
    }
}

/// The gate's state comes from the shared `room_state:{room_id}` cache — the
/// same entry sliding-sync reads — instead of materialising the room's whole
/// state on every event write while a rule is registered (P-6).
///
/// Proof: the cache is pre-seeded with a sentinel the storage double does
/// **not** contain. Reading through to storage would return no sentinel.
#[tokio::test]
async fn room_state_for_rules_is_served_from_the_shared_cache() {
    use std::sync::Arc;
    use synapse_storage::event::EventReader;
    use synapse_storage::test_mocks::InMemoryEventStore;

    let service = module_service_without_db();
    let reader: Arc<dyn EventReader> = Arc::new(InMemoryEventStore::new());
    let room = "!cached:example.com";

    let sentinel = vec![cached_state_event("$from_cache:example.com")];
    service
        .state_cache
        .set(&crate::room_state_cache::room_state_cache_key(room), &sentinel, 300)
        .await
        .expect("seed the shared cache");

    let seen = service.room_state_for_rules(room, reader.as_ref()).await.expect("room state");
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].event_id, "$from_cache:example.com",
        "the gate must serve state from the shared cache, not read it through to storage"
    );
}

/// A miss reads through and populates the shared entry, so the *next* reader
/// (sliding-sync or the gate) hits it.
#[tokio::test]
async fn room_state_for_rules_populates_the_shared_cache_on_a_miss() {
    use std::sync::Arc;
    use synapse_storage::event::EventReader;
    use synapse_storage::test_mocks::InMemoryEventStore;

    let service = module_service_without_db();
    let room = "!miss:example.com";
    let key = crate::room_state_cache::room_state_cache_key(room);
    service.state_cache.delete(&key).await;

    let reader: Arc<dyn EventReader> = Arc::new(InMemoryEventStore::new());
    service.room_state_for_rules(room, reader.as_ref()).await.expect("room state");

    assert!(
        service
            .state_cache
            .get::<Vec<synapse_storage::event::StateEvent>>(&key)
            .await
            .expect("cache readable")
            .is_some(),
        "a cache miss must populate the shared entry so the next reader hits it"
    );
}
