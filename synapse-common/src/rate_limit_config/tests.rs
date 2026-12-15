use super::*;
use tempfile::NamedTempFile;

#[test]
fn test_default_config() {
    let config = RateLimitConfigFile::default();
    assert!(config.enabled);
    assert_eq!(config.default.per_second, 10);
    assert_eq!(config.default.burst_size, 20);
    assert!(config.include_headers);
}

#[test]
fn test_config_validation() {
    let mut config = RateLimitConfigFile::default();
    config.default.per_second = 0;
    assert!(config.validate().is_err());

    config.default.per_second = 10;
    config.default.burst_size = 0;
    assert!(config.validate().is_err());
}

#[test]
fn test_endpoint_validation() {
    let mut config = RateLimitConfigFile::default();
    config.endpoints.push(RateLimitEndpointRule {
        path: "".to_string(),
        match_type: RateLimitMatchType::Exact,
        rule: RateLimitRule::default(),
    });
    assert!(config.validate().is_err());
}

#[tokio::test]
async fn test_config_save_and_load() {
    let config = RateLimitConfigFile {
        enabled: true,
        default: RateLimitRule { per_second: 50, burst_size: 100 },
        endpoints: vec![RateLimitEndpointRule {
            path: "/_matrix/client/r0/login".to_string(),
            match_type: RateLimitMatchType::Exact,
            rule: RateLimitRule { per_second: 5, burst_size: 10 },
        }],
        ..Default::default()
    };

    let temp_file = NamedTempFile::new().unwrap();
    let path = temp_file.path().to_path_buf();
    config.save(&path).await.unwrap();

    let loaded = RateLimitConfigFile::load(&path).await.unwrap();
    assert_eq!(loaded.enabled, config.enabled);
    assert_eq!(loaded.default.per_second, 50);
    assert_eq!(loaded.endpoints.len(), 1);
}

#[test]
fn test_select_endpoint_rule_exact() {
    let config = RateLimitConfigFile {
        endpoints: vec![RateLimitEndpointRule {
            path: "/_matrix/client/r0/login".to_string(),
            match_type: RateLimitMatchType::Exact,
            rule: RateLimitRule { per_second: 5, burst_size: 10 },
        }],
        ..Default::default()
    };

    let (id, rule) = select_endpoint_rule(&config, "/_matrix/client/r0/login");
    assert_eq!(id, "/_matrix/client/r0/login");
    assert_eq!(rule.per_second, 5);
}

#[test]
fn test_select_endpoint_rule_prefix() {
    let config = RateLimitConfigFile {
        endpoints: vec![
            RateLimitEndpointRule {
                path: "/_matrix/client".to_string(),
                match_type: RateLimitMatchType::Prefix,
                rule: RateLimitRule { per_second: 50, burst_size: 100 },
            },
            RateLimitEndpointRule {
                path: "/_matrix/client/r0/sync".to_string(),
                match_type: RateLimitMatchType::Prefix,
                rule: RateLimitRule { per_second: 20, burst_size: 40 },
            },
        ],
        ..Default::default()
    };

    let (id, rule) = select_endpoint_rule(&config, "/_matrix/client/r0/sync?since=123");
    assert_eq!(id, "/_matrix/client/r0/sync");
    assert_eq!(rule.per_second, 20);

    let (id, rule) = select_endpoint_rule(&config, "/_matrix/client/versions");
    assert_eq!(id, "/_matrix/client");
    assert_eq!(rule.per_second, 50);
}

#[test]
fn test_select_endpoint_rule_default() {
    let config = RateLimitConfigFile::default();
    let (id, rule) = select_endpoint_rule(&config, "/unknown/path");
    assert_eq!(id, "/unknown/path");
    assert_eq!(rule.per_second, config.default.per_second);
}

#[test]
fn test_endpoint_aliases() {
    let mut config = RateLimitConfigFile::default();
    config.endpoint_aliases.insert("/_matrix/client/r0/login".to_string(), "login_endpoint".to_string());
    config.endpoints.push(RateLimitEndpointRule {
        path: "/_matrix/client/r0/login".to_string(),
        match_type: RateLimitMatchType::Exact,
        rule: RateLimitRule { per_second: 5, burst_size: 10 },
    });

    let (id, _) = select_endpoint_rule(&config, "/_matrix/client/r0/login");
    assert_eq!(id, "login_endpoint");
}
