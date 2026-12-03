//! `${VAR}` 插值相关测试（从 `config/tests.rs` 拆出，满足文件行数棘轮）。

use super::super::*;

/// 从根 crate 薄壳层迁入（RD-5）：`server.map_style_url` 的 `${VAR}` 插值
/// 也走 `resolve_env_variables`，此前只在根 crate 的重复测试里覆盖。
#[test]
fn test_resolve_env_variables_resolves_server_map_style_url() -> Result<(), String> {
    test_env::set("TEST_MAP_STYLE_URL", "https://tiles.example.com/style.json");

    let mut config = Config::default();
    config.server.map_style_url = Some("${TEST_MAP_STYLE_URL:?missing}".to_string());

    let result = config.resolve_env_variables();
    test_env::remove("TEST_MAP_STYLE_URL");
    result?;

    assert_eq!(config.server.map_style_url.as_deref(), Some("https://tiles.example.com/style.json"));
    Ok(())
}

/// 从根 crate 薄壳层迁入（RD-5）：worker 实例表与 replication HTTP 配置的
/// `${VAR}` 插值。`worker.rs` 的弱密钥注释引用的正是这个测试名。
#[test]
fn test_resolve_env_variables_resolves_worker_replication_config() -> Result<(), String> {
    test_env::set("TEST_WORKER_INSTANCE", "sync_worker");
    test_env::set("TEST_WORKER_HOST", "sync-worker");
    test_env::set("TEST_REPLICATION_SECRET", "worker_replication_secret_2026");

    let mut config = Config::default();
    config.worker.enabled = true;
    config.worker.instance_name = "${TEST_WORKER_INSTANCE:-master}".to_string();
    config.worker.instance_map.insert(
        "sync_worker".to_string(),
        InstanceLocationConfig { host: "${TEST_WORKER_HOST:?missing}".to_string(), port: 8008, tls: false },
    );
    config.worker.replication.enabled = true;
    config.worker.replication.server_name = "${TEST_WORKER_HOST:-matrix.test}".to_string();
    config.worker.replication.http.enabled = true;
    config.worker.replication.http.host = "${TEST_WORKER_HOST:-0.0.0.0}".to_string();
    config.worker.replication.http.secret = Some("${TEST_REPLICATION_SECRET:?missing}".to_string());
    config.worker.replication.http.secret_path =
        Some("${TEST_WORKER_SECRET_PATH:-/tmp/replication.secret}".to_string());

    let result = config.resolve_env_variables();
    test_env::remove("TEST_WORKER_INSTANCE");
    test_env::remove("TEST_WORKER_HOST");
    test_env::remove("TEST_REPLICATION_SECRET");
    result?;

    assert_eq!(config.worker.instance_name, "sync_worker");
    assert_eq!(
        config.worker.instance_map.get("sync_worker").map(|instance| instance.host.as_str()),
        Some("sync-worker")
    );
    assert_eq!(config.worker.replication.server_name, "sync-worker");
    assert_eq!(config.worker.replication.http.host, "sync-worker");
    assert_eq!(config.worker.replication.http.secret.as_deref(), Some("worker_replication_secret_2026"));
    assert_eq!(config.worker.replication.http.secret_path.as_deref(), Some("/tmp/replication.secret"));

    Ok(())
}
