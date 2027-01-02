//! Test configuration utilities
//!
//! Provides centralized configuration for test environments,
//! eliminating hardcoded connection strings and paths.

#![cfg(any(test, feature = "test-utils"))]

use synapse_common::config::Config;
use synapse_common::config::{
    AdminRegistrationConfig, CorsConfig, DatabaseConfig, FederationConfig, FederationRateLimitConfig,
    PostgresFtsConfig, RateLimitConfig, RedisConfig, SearchConfig, SecurityConfig, ServerConfig, SmtpConfig,
    WorkerConfig,
};

/// Returns the test database URL from the **single** resolver.
///
/// This used to be an independent chain (`TEST_DATABASE_URL` or a hard-coded
/// `postgres://…localhost:5432/synapse_test`). That made it a second implementation
/// of a job that already has one (AGENTS.md 铁律 2) *and* let it fall back to
/// localhost under CI — the exact silent misconfiguration that
/// `every_resolver_copy_disables_the_fallback_under_ci` blocks for the five
/// canonical copies. It now delegates, so that gate covers this call site too.
pub fn test_database_url() -> String {
    synapse_common::test_isolation::test_database_url()
}

/// Returns the test Redis URL from environment or default
///
/// Reads from TEST_REDIS_URL environment variable.
/// Default: redis://localhost:6379
pub fn test_redis_url() -> String {
    std::env::var("TEST_REDIS_URL").unwrap_or_else(|_| "redis://localhost:6379".to_string())
}

/// Build a `Config` suitable for `ServiceContainer::new_test*` flows.
///
/// Reads `DATABASE_HOST` / `DATABASE_PORT` / `DATABASE_USER` /
/// `DATABASE_PASSWORD` / `DATABASE_NAME` env vars (defaulting to
/// `localhost:5432` / `synapse` / `synapse` / `synapse`) and wires up
/// sensible test defaults for every other sub-config.
pub fn build_test_config() -> Config {
    let host = std::env::var("DATABASE_HOST").unwrap_or_else(|_| "localhost".to_string());
    let port: u16 = std::env::var("DATABASE_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5432);
    let user = std::env::var("DATABASE_USER").unwrap_or_else(|_| "synapse".to_string());
    let pass = std::env::var("DATABASE_PASSWORD").unwrap_or_else(|_| "synapse".to_string());
    let name = std::env::var("DATABASE_NAME").unwrap_or_else(|_| "synapse".to_string());
    let test_pool_max_connections = crate::test_utils::configured_test_pool_max_connections();
    let test_pool_min_connections = crate::test_utils::configured_test_pool_min_connections();

    Config {
        server: ServerConfig {
            name: "localhost".to_string(),
            host: "0.0.0.0".to_string(),
            port: 8008,
            public_baseurl: None,
            signing_key_path: None,
            // A macaroon secret is a *required* server secret (access tokens). The e2ee
            // wiring also derives the optional server-side megolm at-rest key from it when
            // `megolm_encryption_key_path` is unset, so a test container must not leave it
            // empty; fixed non-production value.
            macaroon_secret_key: Some("test-macaroon-secret-not-for-production".to_string()),
            server_name: None,
            serve_server_wellknown: false,
            web_client_location: None,
            registration_shared_secret: None,
            admin_contact: None,
            max_upload_size: 1000000,
            remote_media_lifetime: 2592000,
            local_media_lifetime: 0,
            enable_registration: true,
            enable_registration_without_verification: true,
            enable_registration_captcha: false,
            background_tasks_interval: 60,
            dehydrated_device_cleanup_interval_secs: 3600,
            expire_access_token: true,
            expire_access_token_lifetime: 3600,
            refresh_token_sliding_window_size: 1000,
            allow_public_rooms_without_auth: false,
            allow_public_rooms_over_federation: true,
            auto_join_rooms: vec![],
            autocreate_auto_join_rooms: true,
            encryption_enabled_by_default_for_room_type: None,
            app_service_config_files: vec![],
            presence_enabled: true,
            media_path: "./data/media".to_string(),
            megolm_encryption_key_path: None,
            enable_burn_after_read_processor: true,
            // `ServerConfig` derives `Default`, so `..Default::default()` sets every
            // numeric field to **0** — the `#[serde(default = "...")]` attributes only
            // apply when deserializing a config file, which tests never do. For the
            // to-device limits that means "max 0 recipients", i.e. **every**
            // `PUT /sendToDevice` is rejected with 400 `M_BAD_JSON`. A test container
            // must therefore state these explicitly, otherwise no to-device flow
            // (including the spec-defined `m.key.verification.*` relay) is exercisable.
            to_device_max_recipients: 5000,
            to_device_max_payload_bytes: 64 * 1024,
            // Same `..Default::default()` caveat as above, for a `bool` this time:
            // the field defaults to `false` here while production (which reads a
            // YAML file) gets `true` from `#[serde(default = "default_true")]`.
            // Stating it explicitly keeps the test container in the same
            // anti-enumeration mode as production; otherwise the `/requestToken`
            // integration tests would silently exercise the *honest* branch
            // (the opposite of what ships).
            request_token_inhibit_3pid_errors: true,
            // `ServerConfig::default()` 把 bool 置 false，而生产 YAML 反序列化默认是
            // true（审计 #9）；测试容器显式对齐生产行为。
            enable_3pid_changes: true,
            ..Default::default()
        },
        database: DatabaseConfig {
            host,
            port,
            username: user,
            password: pass,
            name,
            max_size: test_pool_max_connections,
            min_idle: Some(test_pool_min_connections),
            connection_timeout: crate::test_utils::configured_test_pool_acquire_timeout().as_secs(),
            ..Default::default()
        },
        redis: RedisConfig {
            host: "localhost".to_string(),
            port: 6379,
            username: None,
            password: None,
            key_prefix: "test:".to_string(),
            pool_size: 10,
            enabled: false,
            connection_timeout_ms: 5000,
            command_timeout_ms: 3000,
            circuit_breaker: synapse_common::config::CircuitBreakerConfig::default(),
        },
        logging: synapse_common::config::LoggingConfig {
            level: "info".to_string(),
            format: "json".to_string(),
            log_file: None,
        },
        federation: FederationConfig {
            enabled: true,
            allow_ingress: false,
            server_name: "test.example.com".to_string(),
            federation_port: 8448,
            max_transaction_payload: 50000,
            ca_file: None,
            client_ca_file: None,
            // Deterministic ed25519 test signing key (seed = SHA256("synapse-rust-test-signing-key")).
            // Needed so /_matrix/key/v2/server returns verify_keys even without a key file on disk.
            signing_key: Some("vaHKerAFvTHAL9lAGI81AoxPGihV/Xj27u6hvUp63as=".to_string()),
            key_id: Some("ed25519:test".to_string()),
            trusted_key_servers: vec![],
            signature_cache_ttl: 3600,
            key_cache_ttl: 3600,
            key_rotation_grace_period_ms: 60_0000,
            key_fetch_max_concurrency: 32,
            key_fetch_timeout_ms: 5000,
            allow_http_key_fetch: true,
            skip_ssrf_check: true, // E-2: test config uses localhost, safe to skip SSRF
            process_inbound_edus: false,
            inbound_edus_max_per_txn: 100,
            inbound_edu_max_concurrency: 8,
            inbound_edu_acquire_timeout_ms: 250,
            inbound_edu_per_origin_max_concurrency: 2,
            process_inbound_presence_edus: false,
            inbound_presence_updates_max_per_txn: 50,
            inbound_presence_backoff_ms: 3000,
            join_max_concurrency: 16,
            join_acquire_timeout_ms: 750,
            admission_mode: false,
            signing_key_master_key: None,
            allow_plaintext_signing_keys: false,
            event_broadcast_batch_size: 100,
            signing_ts_tolerance_ms: 86_400_000,
            replay_protection_enabled: true,
            rate_limit: FederationRateLimitConfig::default(),
            ..Default::default()
        },
        security: SecurityConfig {
            secret: "test_secret".to_string(),
            expiry_time: 3600,
            refresh_token_expiry: 604800,
            argon2_m_cost: 65536,
            argon2_t_cost: 3,
            argon2_p_cost: 1,
            allow_legacy_hashes: false,
            login_failure_lockout_threshold: 5,
            login_lockout_enabled: true,
            login_lockout_duration_seconds: 900,
            login_lockout_max_duration_seconds: 3600,
            login_lockout_fail_open_on_redis_error: true,
            login_lockout_max_ip_attempts: 30,
            login_lockout_ip_allowlist: Vec::new(),
            admin_mfa_required: false,
            admin_mfa_shared_secret: String::new(),
            admin_mfa_allowed_drift_steps: 1,
            admin_rbac_enabled: true,
            ui_auth_session_timeout: 900,
            csrf_secret: None,
            audit_async_enabled: false,
            audit_batch_size: 100,
            audit_channel_capacity: 1024,
            audit_flush_interval_ms: 1000,
        },
        password_config: synapse_common::config::PasswordConfig::default(),
        client_access: synapse_common::config::ClientAccessConfig::default(),
        auth_secrets: synapse_common::config::AuthSecretsConfig::default(),
        search: SearchConfig {
            enabled: false,
            elasticsearch_url: "http://localhost:9200".to_string(),
            postgres_fts: PostgresFtsConfig { enabled: true, weights: Default::default() },
            provider: "postgres".to_string(),
            search_index_name: "synapse_search".to_string(),
        },
        rate_limit: RateLimitConfig::default(),
        rendezvous: synapse_common::config::RendezvousConfig::default(),
        admin_registration: AdminRegistrationConfig {
            enabled: true,
            shared_secret: "test_shared_secret".to_string(),
            nonce_timeout_seconds: 60,
            allow_external_access: false,
            production_only: true,
            ip_whitelist: Vec::new(),
            require_captcha: false,
            require_manual_approval: false,
            approval_tokens: Vec::new(),
        },
        worker: WorkerConfig::default(),
        cors: CorsConfig::default(),
        smtp: SmtpConfig::default(),
        sms: synapse_common::config::SmsConfig::default(),
        voip: synapse_common::config::VoipConfig::default(),
        matrix_rtc: synapse_common::config::MatrixRtcConfig::default(),
        push: synapse_common::config::PushConfig::default(),
        url_preview: synapse_common::config::UrlPreviewConfig::default(),
        media: synapse_common::config::MediaConfig::default(),
        retention: synapse_common::config::RetentionConfig::default(),
        self_destruct: synapse_common::config::SelfDestructConfig::default(),
        policy_server: synapse_common::config::PolicyServerConfig::default(),
        telemetry: synapse_common::telemetry_config::OpenTelemetryConfig::default(),
        prometheus: synapse_common::telemetry_config::PrometheusConfig::default(),
        performance: synapse_common::config::PerformanceConfig::default(),
        task_scheduler: synapse_common::config::TaskSchedulerConfig::default(),
        experimental: synapse_common::config::ExperimentalConfig::default(),
        identity: synapse_common::config::IdentityConfig::default(),
        translate: synapse_common::config::TranslateConfig::default(),
        content_scanner: synapse_common::content_scanner::ContentScannerConfig::default(),
        redaction_allowed_period: None,
        third_party_rules: synapse_common::config::ThirdPartyRulesConfig::default(),
        key_transparency: synapse_common::config::KeyTransparencyConfig::default(),
        sealed_sender: synapse_common::config::SealedSenderConfig::default(),
        pq_hybrid: synapse_common::config::PqHybridConfig::default(),
        agent: synapse_common::config::AgentConfig::default(),
    }
}
