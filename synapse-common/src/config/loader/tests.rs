use super::{
    builder_with_env_sources, resolve_env_in_string_with, resolve_secret_or_env, single_underscore_env_aliases,
};
use std::collections::HashMap;
use std::env::VarError;

fn lookup_from<'a>(map: &'a HashMap<&str, &str>) -> impl Fn(&str) -> Result<String, VarError> + 'a {
    |var: &str| map.get(var).map(|v| v.to_string()).ok_or(VarError::NotPresent)
}

// ── 环境变量**覆盖**的拼写（INF-10）────────────────────────────

/// README 曾写 `SYNAPSE_REDIS__HOST`（`SYNAPSE` 后**单**下划线），而
/// `config::Environment` 只认 `SYNAPSE__REDIS__HOST`（**双**下划线）。
///
/// INF-10 的处理：保留双下划线为规范写法，同时把单下划线形式当作别名
/// （见 [`single_underscore_env_aliases`]），两者都生效；同时设置时规范写法优先。
/// 本用例断言真实装配路径（[`builder_with_env_sources`]），不反序列化整份
/// `Config`，避免被无关字段的必填性干扰。
#[test]
fn env_override_accepts_both_separators_after_the_prefix() {
    let yaml = "redis:\n  host: from-file\n  port: 6379\n";
    let build = || {
        builder_with_env_sources(config::File::from_str(yaml, config::FileFormat::Yaml)).build().expect("config build")
    };

    // 场景 A：双下划线（规范写法）—— 必须生效。
    crate::config::test_env::set("SYNAPSE__REDIS__HOST", "double-underscore");
    assert_eq!(
        build().get_string("redis.host").expect("redis.host"),
        "double-underscore",
        "`SYNAPSE__REDIS__HOST` 必须能覆盖配置文件里的 redis.host"
    );
    crate::config::test_env::remove("SYNAPSE__REDIS__HOST");

    // 场景 B：单下划线（README 的旧写法）—— 作为别名生效。
    crate::config::test_env::set("SYNAPSE_REDIS__HOST", "single-underscore");
    assert_eq!(
        build().get_string("redis.host").expect("redis.host"),
        "single-underscore",
        "`SYNAPSE_REDIS__HOST`（前缀后单下划线）必须作为别名生效"
    );
    crate::config::test_env::remove("SYNAPSE_REDIS__HOST");

    // 场景 C：两者同时设置 —— 规范写法优先。
    crate::config::test_env::set("SYNAPSE_REDIS__HOST", "single-underscore");
    crate::config::test_env::set("SYNAPSE__REDIS__HOST", "double-underscore");
    assert_eq!(
        build().get_string("redis.host").expect("redis.host"),
        "double-underscore",
        "同时设置时 `SYNAPSE__REDIS__HOST` 必须覆盖别名"
    );
    crate::config::test_env::remove("SYNAPSE__REDIS__HOST");
    crate::config::test_env::remove("SYNAPSE_REDIS__HOST");
}

/// 运行时开关（`SYNAPSE_` 后单下划线、**没有** `__` 分隔层级）不能被当成
/// 配置别名 —— 否则 `Config` 的 `deny_unknown_fields` 会让启动失败。
#[test]
fn single_underscore_aliases_ignore_runtime_switches() {
    let vars = vec![
        ("SYNAPSE_CONFIG_PATH".to_string(), "./homeserver.yaml".to_string()),
        ("SYNAPSE_WORKER_ID".to_string(), "worker-1".to_string()),
        ("SYNAPSE_SKIP_DB_INIT".to_string(), "1".to_string()),
    ];
    assert!(single_underscore_env_aliases(vars).is_empty());
}

/// 只有 `__` 嵌套 + 已知顶层 section 才被别名化；未知 section 与非 Unicode
/// 之外的杂项一律忽略，避免把拼错的名字变成启动期错误。
#[test]
fn single_underscore_aliases_only_map_known_sections() {
    let vars = vec![
        ("SYNAPSE_REDIS__HOST".to_string(), "legacy".to_string()),
        ("SYNAPSE_ADMIN_REGISTRATION__SHARED_SECRET".to_string(), "s3cret".to_string()),
        ("SYNAPSE_FOO__BAR".to_string(), "ignored".to_string()),
        ("SYNAPSE_REDIS___HOST".to_string(), "malformed".to_string()),
        ("SYNAPSE_REDIS__PASSWORD".to_string(), String::new()),
    ];
    let aliases = single_underscore_env_aliases(vars);

    assert_eq!(aliases.get("REDIS__HOST").map(String::as_str), Some("legacy"));
    assert_eq!(aliases.get("ADMIN_REGISTRATION__SHARED_SECRET").map(String::as_str), Some("s3cret"));
    assert!(!aliases.contains_key("FOO__BAR"), "未知顶层 section 不能被别名化");
    assert!(!aliases.contains_key("REDIS___HOST"), "畸形分隔符（三下划线）必须忽略");
    assert!(!aliases.contains_key("REDIS__PASSWORD"), "空值不能覆盖配置文件");
}

// ── C9: 部署侧用 env 覆盖 bool（管理员 MFA）──────────────────────

/// C9 的支点：`security.admin_mfa_required` 是 **bool**，`homeserver.yaml`
/// 的 `${VAR}` 插值只作用于 String 字段，无法用它开启 MFA。部署侧只能靠
/// `SYNAPSE__SECURITY__ADMIN_MFA_REQUIRED=true` 覆盖 —— 依赖 config crate
/// 把环境变量里的字符串 "true" 强制转成 bool。钉死这条行为，否则 config
/// 升级后可能静默失效，管理员 MFA 会在无人察觉的情况下被关掉。
#[test]
fn env_override_coerces_string_to_bool_for_admin_mfa() {
    let yaml = "security:\n  admin_mfa_required: false\n";
    let build = || {
        config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
            .add_source(config::Environment::with_prefix("SYNAPSE").separator("__"))
            .build()
            .expect("config build")
    };

    crate::config::test_env::set("SYNAPSE__SECURITY__ADMIN_MFA_REQUIRED", "true");
    assert!(
        build().get_bool("security.admin_mfa_required").expect("admin_mfa_required"),
        "`SYNAPSE__SECURITY__ADMIN_MFA_REQUIRED=true` 必须把字符串强制转成 bool true"
    );
    crate::config::test_env::remove("SYNAPSE__SECURITY__ADMIN_MFA_REQUIRED");
}

// ── 登录锁定豁免名单是列表：env 覆盖**不可用**（实测）────────────

/// 实测：`security.login_lockout_ip_allowlist`（`Vec<String>`）**无法**用
/// `SYNAPSE__…` 环境变量覆盖。三种格式均失败（config crate 0.14）：
/// 逗号分隔 / JSON 数组 / 带下标（`…_ALLOWLIST__0`）—— 前两者报
/// `expected an array`，带下标则退化成 map 仍报 `expected an array`。
///
/// 钉死该事实是为了**防止**运维手册写出「用 `SYNAPSE__SECURITY__..._ALLOWLIST`
/// 开豁免」这种看似合理、实则静默不生效的指引。结论：只能写在 `homeserver.yaml`。
#[test]
fn list_valued_security_field_cannot_be_overridden_by_env() {
    let yaml = "security:\n  login_lockout_ip_allowlist: []\n";
    let build = || {
        config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
            .add_source(config::Environment::with_prefix("SYNAPSE").separator("__"))
            .build()
            .expect("config build")
    };
    for (label, value) in [("comma", "127.0.0.1,10.0.0.0/8"), ("json", "[\"127.0.0.1\"]")] {
        crate::config::test_env::set("SYNAPSE__SECURITY__LOGIN_LOCKOUT_IP_ALLOWLIST", value);
        assert!(
            build().get_array("security.login_lockout_ip_allowlist").is_err(),
            "格式 `{label}` 若开始生效，说明 config crate 行为变了 —— 应更新用例与文档"
        );
        crate::config::test_env::remove("SYNAPSE__SECURITY__LOGIN_LOCKOUT_IP_ALLOWLIST");
    }
    // 对照：YAML 列表是唯一可行通道，必须真的解析成两项。
    let parsed: crate::config::security::SecurityConfig = serde_norway::from_str(
        "secret: s\nexpiry_time: 1\nrefresh_token_expiry: 2\n\
         login_lockout_ip_allowlist:\n  - 127.0.0.1\n  - 10.0.0.0/8\n",
    )
    .expect("yaml list must deserialize");
    assert_eq!(parsed.login_lockout_ip_allowlist.len(), 2, "YAML 才是该字段的官方通道");
}

// ── ${VAR} simple substitution ─────────────────────────────────

#[test]
fn resolve_secret_or_env_supports_file_reference_and_plain_value() {
    let path = std::env::temp_dir().join(format!(
        "synapse-secret-ref-{}-{}.txt",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_nanos()
    ));
    std::fs::write(&path, "fixed-secret-value\n").expect("write temp secret");
    let resolved = resolve_secret_or_env(&format!("file:{}", path.display())).expect("resolve file ref");
    assert_eq!(resolved, "fixed-secret-value");
    let _ = std::fs::remove_file(&path);
    assert_eq!(resolve_secret_or_env("plain-value").expect("plain"), "plain-value");
    assert!(resolve_secret_or_env("${MISSING:-}").is_err());
    assert!(resolve_secret_or_env("__REQUIRED_FROM_SECRET_STORE__").is_err());
    assert!(resolve_secret_or_env("CHANGE_ME").is_err());
}

#[test]
fn resolves_env_var() {
    let vars = HashMap::from([("HOST", "localhost")]);
    let result = resolve_env_in_string_with("${HOST}:8080", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "localhost:8080");
}

#[test]
fn unresolved_var_becomes_empty() {
    let vars = HashMap::new();
    let result = resolve_env_in_string_with("host=${MISSING}", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "host=");
}

#[test]
fn no_placeholders_returns_unchanged() {
    let vars = HashMap::new();
    let result = resolve_env_in_string_with("plain text", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "plain text");
}

#[test]
fn resolves_multiple_vars() {
    let vars = HashMap::from([("HOST", "example.com"), ("PORT", "443")]);
    let result = resolve_env_in_string_with("https://${HOST}:${PORT}", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "https://example.com:443");
}

// ── ${VAR:-default} syntax ─────────────────────────────────────

#[test]
fn default_syntax_uses_var_when_set() {
    let vars = HashMap::from([("HOST", "prod.example.com")]);
    let result = resolve_env_in_string_with("${HOST:-localhost}", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "prod.example.com");
}

#[test]
fn default_syntax_falls_back_to_default() {
    let vars = HashMap::new();
    let result = resolve_env_in_string_with("${HOST:-localhost}", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "localhost");
}

#[test]
fn default_syntax_with_empty_default() {
    let vars = HashMap::new();
    let result = resolve_env_in_string_with("${HOST:-}", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "");
}

// ── ${VAR:=assign} syntax ──────────────────────────────────────

#[test]
fn assign_syntax_uses_var_when_set() {
    let vars = HashMap::from([("TOKEN", "secret123")]);
    let result = resolve_env_in_string_with("${TOKEN:=fallback}", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "secret123");
}

#[test]
fn assign_syntax_falls_back_to_default() {
    let vars = HashMap::new();
    let result = resolve_env_in_string_with("${TOKEN:=fallback}", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "fallback");
}

// ── ${VAR:?error} syntax ───────────────────────────────────────

#[test]
fn required_syntax_returns_value_when_set() {
    let vars = HashMap::from([("SECRET", "key123")]);
    let result = resolve_env_in_string_with("${SECRET:?Must set SECRET}", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "key123");
}

#[test]
fn required_syntax_errors_when_unset() {
    let vars = HashMap::new();
    let err = resolve_env_in_string_with("${SECRET:?Must set SECRET}", &lookup_from(&vars)).unwrap_err();
    assert!(err.contains("SECRET is required"));
    assert!(err.contains("Must set SECRET"));
}

// ── Edge cases ─────────────────────────────────────────────────

#[test]
fn empty_string_input() {
    let vars = HashMap::new();
    let result = resolve_env_in_string_with("", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "");
}

#[test]
fn adjacent_placeholders() {
    let vars = HashMap::from([("A", "hello"), ("B", "world")]);
    let result = resolve_env_in_string_with("${A}${B}", &lookup_from(&vars)).unwrap();
    assert_eq!(result, "helloworld");
}

#[test]
fn nested_braces_in_default_value() {
    let vars = HashMap::new();
    let result = resolve_env_in_string_with("${VAR:-default{with}braces}", &lookup_from(&vars)).unwrap();
    // Regex \$\{([^}]+)\} stops at the first }, so it captures
    // "VAR:-default{with" and "braces}" remains as literal text.
    assert_eq!(result, "default{withbraces}");
}
