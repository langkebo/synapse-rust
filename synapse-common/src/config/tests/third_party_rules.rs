//! 第三方准入规则配置的解析测试（从 `config/tests.rs` 拆出，满足文件行数棘轮）。

use super::super::*;
use serde_json::json;

#[test]
fn test_third_party_rules_rule_without_blocked_types_is_allowed() {
    // `blocked_event_types` 缺省为空——该规则不阻断任何事件类型。
    let config: ThirdPartyRulesConfig = serde_json::from_value(json!({ "rules": [{ "name": "noop" }] })).unwrap();
    assert_eq!(config.rules.len(), 1);
    assert!(config.rules[0].blocked_event_types.is_empty());
    // 未声明改写——该规则只做拒绝判定。
    assert!(config.rules[0].modification.is_none());
}

#[test]
fn test_third_party_rules_parses_modification() {
    // 规则可携带改写指令，对齐上游 `check_event_allowed` 返回 `(True, dict)`。
    let config: ThirdPartyRulesConfig = serde_json::from_value(json!({
        "rules": [
            {
                "name": "annotate_messages",
                "modification": {
                    "event_types": ["m.room.message"],
                    "content": { "msgtype": "m.notice", "body": "[rewritten by policy]" },
                },
            },
        ],
    }))
    .unwrap();

    let modification = config.rules[0].modification.as_ref().expect("modification should be present");
    assert_eq!(modification.event_types, vec!["m.room.message".to_string()]);
    assert_eq!(modification.content, json!({ "msgtype": "m.notice", "body": "[rewritten by policy]" }));
}
