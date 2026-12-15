use crate::config::ServerConfig;

fn make_config() -> ServerConfig {
    ServerConfig::default()
}

/// `megolm_device_id` 默认 `None` ⇒ 服务端 megolm 轮换执行器**不启动**。
///
/// 这是刻意的 fail-closed：Matrix 把 megolm 轮换放在客户端，服务端侧 megolm 只在
/// bridge 场景成立，所以"默认不轮换"才是正常状态；要轮换必须显式声明身份
/// （`key_rotation_log.device_id` 是 NOT NULL，而本仓拒绝写合成设备号）。
#[test]
fn megolm_device_id_defaults_to_none_so_the_rotation_executor_stays_off() {
    assert_eq!(make_config().megolm_device_id, None);
}

/// B-7：`server_holds_room_keys()` 是全仓唯一判据，边界必须钉死。
#[test]
fn server_holds_room_keys_covers_the_blank_and_none_spellings() {
    let mut config = make_config();
    assert!(!config.server_holds_room_keys(), "默认不持有");

    config.megolm_device_id = Some("SERVER_MEGOLM".into());
    assert!(config.server_holds_room_keys(), "真设备号 = 持有");

    for blank in ["", "   ", "none", "NONE", "None"] {
        config.megolm_device_id = Some(blank.into());
        assert!(!config.server_holds_room_keys(), "空白 / none 是「留空」写法，不能当成启用（实测值: {blank:?}）");
    }
}

#[test]
fn megolm_device_id_parses_from_the_server_section() {
    // `ServerConfig` 里没有 `#[serde(default)]` 的非 Option 字段必须逐个给出，
    // 否则 serde 会先报 `missing field`，测不到本键。
    let yaml = "\
name: example.com
enable_registration: true
enable_registration_captcha: false
background_tasks_interval: 60
expire_access_token: true
expire_access_token_lifetime: 86400
refresh_token_sliding_window_size: 3600
megolm_device_id: SERVER_MEGOLM
";
    let parsed: ServerConfig = serde_norway::from_str(yaml).expect("deserialize");
    assert_eq!(parsed.megolm_device_id.as_deref(), Some("SERVER_MEGOLM"));
}

#[test]
fn get_server_name_prefers_server_name_field() {
    let mut config = make_config();
    config.name = "fallback.example.com".into();
    config.server_name = Some("primary.example.com".into());
    assert_eq!(config.get_server_name(), "primary.example.com");
}

#[test]
fn get_server_name_falls_back_to_name() {
    let mut config = make_config();
    config.name = "example.com".into();
    config.server_name = None;
    assert_eq!(config.get_server_name(), "example.com");
}

#[test]
fn get_public_baseurl_uses_configured_value() {
    let mut config = make_config();
    config.public_baseurl = Some("https://matrix.example.com".into());
    assert_eq!(config.get_public_baseurl(), "https://matrix.example.com");
}

#[test]
fn get_public_baseurl_empty_string_falls_back() {
    let mut config = make_config();
    config.public_baseurl = Some("".into());
    config.host = "192.168.1.1".into();
    config.port = 8448;
    assert_eq!(config.get_public_baseurl(), "http://192.168.1.1:8448");
}

#[test]
fn get_public_baseurl_zero_zero_zero_zero_replaced_with_localhost() {
    let mut config = make_config();
    config.public_baseurl = None;
    config.host = "0.0.0.0".into();
    config.port = 8008;
    assert_eq!(config.get_public_baseurl(), "http://localhost:8008");
}

#[test]
fn get_public_baseurl_double_colon_replaced_with_localhost() {
    let mut config = make_config();
    config.public_baseurl = None;
    config.host = "::".into();
    config.port = 443;
    assert_eq!(config.get_public_baseurl(), "http://localhost:443");
}

#[test]
fn get_public_baseurl_uses_host_as_is_when_not_wildcard() {
    let mut config = make_config();
    config.public_baseurl = None;
    config.host = "matrix.example.com".into();
    config.port = 8080;
    assert_eq!(config.get_public_baseurl(), "http://matrix.example.com:8080");
}

// ── exclude_rooms_from_presence (MSC-inspired, Synapse parity) ──

#[test]
fn exclude_rooms_from_presence_defaults_to_empty() {
    let config = make_config();
    assert!(config.exclude_rooms_from_presence.is_empty(), "default should be an empty list");
}

#[test]
fn exclude_rooms_from_presence_parses_from_yaml() {
    let config: ServerConfig = serde_norway::from_str(minimal_server_yaml()).expect("parse should succeed");
    assert!(config.exclude_rooms_from_presence.is_empty());
}

#[test]
fn exclude_rooms_from_presence_parses_populated_list() {
    let yaml = format!(
        r#"
{}
exclude_rooms_from_presence:
  - "!internal:example.com"
  - "!lobby:example.com"
"#,
        minimal_server_yaml_body()
    );
    let config: ServerConfig = serde_norway::from_str(&yaml).expect("parse should succeed");
    assert_eq!(config.exclude_rooms_from_presence, vec!["!internal:example.com", "!lobby:example.com"]);
}

// ── Presence tuning parameters (P2.4) ───────────────────────────

#[test]
fn last_active_granularity_defaults_to_two_minutes() {
    let config: ServerConfig = serde_norway::from_str(minimal_server_yaml()).expect("parse should succeed");
    assert_eq!(config.last_active_granularity, 120_000, "default should be 120000 ms (2 min)");
}

#[test]
fn sync_online_timeout_defaults_to_thirty_seconds() {
    let config: ServerConfig = serde_norway::from_str(minimal_server_yaml()).expect("parse should succeed");
    assert_eq!(config.sync_online_timeout, 30_000, "default should be 30000 ms (30 s)");
}

#[test]
fn idle_timeout_defaults_to_five_minutes() {
    let config: ServerConfig = serde_norway::from_str(minimal_server_yaml()).expect("parse should succeed");
    assert_eq!(config.idle_timeout, 300_000, "default should be 300000 ms (5 min)");
}

#[test]
fn presence_tuning_params_parse_from_yaml() {
    let yaml = format!(
        r#"
{}
last_active_granularity: 60000
sync_online_timeout: 15000
idle_timeout: 180000
"#,
        minimal_server_yaml_body()
    );
    let config: ServerConfig = serde_norway::from_str(&yaml).expect("parse should succeed");
    assert_eq!(config.last_active_granularity, 60_000);
    assert_eq!(config.sync_online_timeout, 15_000);
    assert_eq!(config.idle_timeout, 180_000);
}

// ── map_style_url (tile server map style) ──────────────────────

#[test]
fn map_style_url_defaults_to_none() {
    let config = make_config();
    assert!(config.map_style_url.is_none(), "default should be None");
}

#[test]
fn map_style_url_parses_from_yaml() {
    let yaml = format!(
        r#"
{}
map_style_url: "https://tiles.example.com/style.json"
"#,
        minimal_server_yaml_body()
    );
    let config: ServerConfig = serde_norway::from_str(&yaml).expect("parse should succeed");
    assert_eq!(config.map_style_url.as_deref(), Some("https://tiles.example.com/style.json"));
}

/// Minimal YAML body satisfying all required (non-defaulted) ServerConfig fields.
fn minimal_server_yaml_body() -> &'static str {
    r#"
name: example.com
registration_shared_secret: null
admin_contact: null
enable_registration: false
enable_registration_captcha: false
background_tasks_interval: 60
expire_access_token: false
expire_access_token_lifetime: 0
refresh_token_sliding_window_size: 0
"#
}

fn minimal_server_yaml() -> &'static str {
    minimal_server_yaml_body()
}
