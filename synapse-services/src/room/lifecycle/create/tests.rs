//! `room/lifecycle/create.rs` 的单元测试（从原文件拆出，满足文件行数棘轮）。

use super::*;
use crate::room::lifecycle::create_sequence::strip_creators_from_power_levels;
use crate::room::lifecycle::dm_privacy_policy::allow_single_dm_privacy_write;

// ── determine_join_rule ────────────────────────────────────────

#[test]
fn determine_join_rule_public_chat() {
    assert_eq!(LifecycleService::determine_join_rule(Some("public_chat")), "public");
}

#[test]
fn determine_join_rule_private_chat() {
    assert_eq!(LifecycleService::determine_join_rule(Some("private_chat")), "invite");
}

#[test]
fn determine_join_rule_none() {
    assert_eq!(LifecycleService::determine_join_rule(None), "invite");
}

#[test]
fn determine_join_rule_unknown_preset() {
    assert_eq!(LifecycleService::determine_join_rule(Some("trusted_private_chat")), "invite");
}

// ── is_public_visibility ────────────────────────────────────────

#[test]
fn is_public_visibility_public() {
    assert!(LifecycleService::is_public_visibility(Some("public")));
}

#[test]
fn is_public_visibility_private() {
    assert!(!LifecycleService::is_public_visibility(Some("private")));
}

#[test]
fn is_public_visibility_none_defaults_private() {
    assert!(!LifecycleService::is_public_visibility(None));
}

// ── build_room_response ─────────────────────────────────────────

#[test]
fn build_room_response_with_alias() {
    let resp = LifecycleService::build_room_response("!room:ex.com", Some("#alias:ex.com"));
    assert_eq!(resp["room_id"], "!room:ex.com");
    assert_eq!(resp["room_alias"], "#alias:ex.com");
}

#[test]
fn build_room_response_without_alias() {
    let resp = LifecycleService::build_room_response("!room:ex.com", None);
    assert_eq!(resp["room_id"], "!room:ex.com");
    assert!(resp["room_alias"].is_null());
}

// ── build_create_event_content (P0-1 regression) ────────────────

#[test]
fn build_create_event_content_includes_is_direct_when_true() {
    let config = CreateRoomConfig { is_direct: Some(true), ..Default::default() };
    let content = build_create_event_content("@alice:ex.com", "11", &config);
    assert_eq!(content["is_direct"], json!(true));
    assert_eq!(content["creator"], "@alice:ex.com");
    assert_eq!(content["room_version"], "11");
}

#[test]
fn build_create_event_content_omits_is_direct_when_false() {
    let config = CreateRoomConfig { is_direct: Some(false), ..Default::default() };
    let content = build_create_event_content("@alice:ex.com", "11", &config);
    assert!(content.get("is_direct").is_none(), "is_direct must be absent when Some(false)");
}

#[test]
fn build_create_event_content_omits_is_direct_when_none() {
    let config = CreateRoomConfig { is_direct: None, ..Default::default() };
    let content = build_create_event_content("@alice:ex.com", "11", &config);
    assert!(content.get("is_direct").is_none(), "is_direct must be absent when None");
}

#[test]
fn build_create_event_content_merges_creation_content_extras() {
    let config = CreateRoomConfig {
        is_direct: Some(true),
        room_type: Some("m.direct".to_string()),
        creation_content: Some(json!({ "m.federate": false, "creator": "should_be_ignored" })),
        ..Default::default()
    };
    let content = build_create_event_content("@alice:ex.com", "11", &config);
    assert_eq!(content["is_direct"], json!(true));
    assert_eq!(content["type"], "m.direct");
    assert_eq!(content["m.federate"], json!(false));
    // Reserved keys in creation_content must not override the canonical ones.
    assert_eq!(content["creator"], "@alice:ex.com");
    assert_eq!(content["room_version"], "11");
}

// ── MSC4289 rule 10.4：初始 power_levels 不得点名创建者 ──────────────────────

#[test]
fn strip_creators_removes_only_the_creator() {
    let mut power_levels = json!({
        "users": { "@alice:ex.com": 100, "@bob:ex.com": 50 },
        "state_default": 50,
    });
    let creators = BTreeSet::from(["@alice:ex.com".to_string()]);

    let stripped = strip_creators_from_power_levels(&mut power_levels, &creators);

    assert_eq!(stripped, vec!["@alice:ex.com".to_string()], "只该剥掉创建者本人");
    assert_eq!(power_levels["users"], json!({ "@bob:ex.com": 50 }), "非创建者条目必须原样保留");
    assert_eq!(power_levels["state_default"], json!(50), "其它键不能被连带改动");
}

#[test]
fn strip_creators_also_removes_additional_creators() {
    // `additional_creators` 走同一条规则：它和 sender 一样属于创建者集合。
    let create_content = json!({
        "creator": "@alice:ex.com",
        "room_version": "12",
        "additional_creators": ["@co-admin:ex.com"],
    });
    let creators = creators_of(&create_content, "@alice:ex.com");
    let mut power_levels = json!({
        "users": { "@alice:ex.com": 100, "@co-admin:ex.com": 100, "@bob:ex.com": 50 },
    });

    let stripped = strip_creators_from_power_levels(&mut power_levels, &creators);

    assert_eq!(stripped.len(), 2, "sender 与 additional_creators 都要剥：{stripped:?}");
    assert_eq!(power_levels["users"], json!({ "@bob:ex.com": 50 }));
}

#[test]
fn strip_creators_is_a_no_op_without_a_users_map() {
    let creators = BTreeSet::from(["@alice:ex.com".to_string()]);
    for mut content in [json!({}), json!({ "users": null }), json!({ "users": "not-an-object" })] {
        let before = content.clone();
        let stripped = strip_creators_from_power_levels(&mut content, &creators);
        assert!(stripped.is_empty(), "没有可用 users 时不应报告剥离：{content}");
        assert_eq!(content, before, "没有可用 users 时不得改动内容：{content}");
    }
}

#[test]
fn single_dm_initial_power_levels_allow_privacy_state_by_members() {
    let config = CreateRoomConfig {
        is_direct: Some(true),
        invite_list: Some(vec!["@bob:ex.com".to_string()]),
        ..Default::default()
    };
    let mut power_levels = json!({
        "users": {},
        "users_default": 0,
        "events_default": 0,
        "state_default": 50,
        "events": { "m.room.name": 50 },
        "invite": 50,
    });

    allow_single_dm_privacy_write(&mut power_levels, &config);

    assert_eq!(power_levels["events"]["com.hula.privacy"], json!(0));
    assert_eq!(power_levels["events"]["m.room.name"], json!(50), "既有 events 条目必须保留");
    assert_eq!(power_levels["state_default"], json!(50));
}

#[test]
fn multi_party_dm_and_non_direct_room_do_not_open_privacy_state() {
    let group_dm = CreateRoomConfig {
        is_direct: Some(true),
        invite_list: Some(vec!["@bob:ex.com".to_string(), "@carol:ex.com".to_string()]),
        ..Default::default()
    };
    let mut group_power_levels = json!({ "events": {}, "state_default": 50 });
    allow_single_dm_privacy_write(&mut group_power_levels, &group_dm);
    assert!(group_power_levels["events"].get("com.hula.privacy").is_none());

    let normal_room = CreateRoomConfig { invite_list: Some(vec!["@bob:ex.com".to_string()]), ..Default::default() };
    let mut normal_power_levels = json!({ "events": {}, "state_default": 50 });
    allow_single_dm_privacy_write(&mut normal_power_levels, &normal_room);
    assert!(normal_power_levels["events"].get("com.hula.privacy").is_none());
}

#[test]
fn single_dm_explicit_privacy_override_is_preserved() {
    let config = CreateRoomConfig {
        is_direct: Some(true),
        invite_list: Some(vec!["@bob:ex.com".to_string()]),
        ..Default::default()
    };
    let mut power_levels = json!({ "events": { "com.hula.privacy": 50 }, "state_default": 50 });

    allow_single_dm_privacy_write(&mut power_levels, &config);

    assert_eq!(power_levels["events"]["com.hula.privacy"], json!(50));
}

#[test]
fn single_dm_privacy_write_creates_missing_events_map() {
    let config = CreateRoomConfig {
        is_direct: Some(true),
        invite_list: Some(vec!["@bob:ex.com".to_string()]),
        ..Default::default()
    };
    let mut power_levels = json!({ "state_default": 50 });

    allow_single_dm_privacy_write(&mut power_levels, &config);

    assert_eq!(power_levels["events"]["com.hula.privacy"], json!(0));
}
