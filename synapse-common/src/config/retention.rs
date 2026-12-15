use serde::Deserialize;

// ============================================================================
// SECTION: Retention Policy
// ============================================================================

/// Message retention policy configuration.
///
/// Configures policies for automatically deleting old messages.
#[derive(Debug, Clone, Deserialize)]
pub struct RetentionConfig {
    /// Whether to enable continuous data lifecycle cleanup
    #[serde(default = "default_retention_lifecycle_cleanup_enabled")]
    pub lifecycle_cleanup_enabled: bool,

    /// Data lifecycle cleanup execution interval (seconds)
    #[serde(default = "default_retention_lifecycle_interval_secs")]
    pub lifecycle_cleanup_interval_secs: u64,

    /// Audit event retention days
    #[serde(default = "default_retention_audit_retention_days")]
    pub audit_retention_days: u64,

    /// Retention days for queued to-device messages (`to_device_messages`).
    ///
    /// `0` disables the prune. See `synapse_storage::pruning::prune_old_to_device_messages`.
    #[serde(default = "default_retention_to_device_days")]
    pub to_device_retention_days: u64,

    /// F4: retention days (TTL) for `leave` membership tombstones in inactive rooms.
    ///
    /// `0` (default) disables the cleanup entirely: the lifecycle cycle returns
    /// without issuing any SQL. Only `leave` rows in rooms with no current join
    /// member and no event newer than the cutoff are eligible; `join` / `invite`
    /// / `ban` rows are never deleted.
    #[serde(default = "default_retention_membership_tombstone_ttl")]
    pub membership_tombstone_ttl: u64,

    /// ARCH-04 cold archive of expired `events` before deletion.
    #[serde(default)]
    pub archive: ArchiveConfig,
}

/// Configuration for ARCH-04 `events` cold archive.
///
/// Disabled by default so retention keeps its existing direct-delete path.
#[derive(Debug, Clone, Deserialize)]
pub struct ArchiveConfig {
    /// Master switch; when false the archive pipeline is never invoked.
    #[serde(default)]
    pub enabled: bool,

    /// Count candidate rows only; never export or delete when true.
    #[serde(default = "default_archive_dry_run")]
    pub dry_run: bool,

    /// Maximum rows exported per batch.
    #[serde(default = "default_archive_batch_size")]
    pub batch_size: usize,

    /// Root directory of the local archive backend.
    #[serde(default = "default_archive_local_dir")]
    pub local_dir: String,

    /// Maximum rooms processed per archive cycle.
    #[serde(default = "default_archive_max_rooms_per_cycle")]
    pub max_rooms_per_cycle: usize,

    /// Object storage backend (`local` or `s3`).
    #[serde(default)]
    pub backend: ArchiveBackend,

    /// S3-compatible object storage settings (used when `backend = s3`).
    #[serde(default)]
    pub s3: S3ArchiveConfig,

    /// 是否允许管理 HTTP 端点手动触发归档周期（默认关闭，只走定时任务）。
    #[serde(default)]
    pub http_trigger_enabled: bool,
}

/// Object storage backend used by the ARCH-04 event archive pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchiveBackend {
    /// Local filesystem directory (`archive.local_dir`).
    #[default]
    Local,
    /// S3-compatible object storage (`archive.s3`).
    S3,
}

/// Server-side encryption mode for S3 archive objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub enum S3ServerSideEncryption {
    /// SSE-S3 (`AES256`).
    #[default]
    #[serde(rename = "AES256", alias = "aes256")]
    Aes256,
    /// SSE-KMS (`aws:kms`); requires `kms_key_id`.
    #[serde(rename = "KMS", alias = "kms")]
    Kms,
    /// Do not send a server-side encryption header.
    #[serde(rename = "none", alias = "NONE")]
    None,
}

/// S3-compatible object storage settings for the ARCH-04 archive sink.
///
/// Credentials are never accepted here: the sink reads `AWS_ACCESS_KEY_ID`,
/// `AWS_SECRET_ACCESS_KEY` / `AWS_SESSION_TOKEN` (or MinIO credential env vars
/// and cloud instance-role credentials) from the process environment.
#[derive(Debug, Clone, Deserialize)]
pub struct S3ArchiveConfig {
    /// Target bucket name (required when `backend = s3`).
    #[serde(default)]
    pub bucket: String,
    /// Optional key prefix prepended to archive object keys.
    #[serde(default)]
    pub prefix: String,
    /// Custom S3-compatible endpoint (MinIO etc.); empty uses AWS S3.
    #[serde(default)]
    pub endpoint: String,
    /// Region used for SigV4 signing.
    #[serde(default = "default_s3_region")]
    pub region: String,
    /// Use path-style addressing (`endpoint/bucket/key`) instead of virtual hosts.
    #[serde(default)]
    pub force_path_style: bool,
    /// Server-side encryption mode.
    #[serde(default)]
    pub server_side_encryption: S3ServerSideEncryption,
    /// KMS key id or ARN when `server_side_encryption = KMS`.
    #[serde(default)]
    pub kms_key_id: String,
    /// Per-request timeout in seconds.
    #[serde(default = "default_s3_request_timeout_secs")]
    pub request_timeout_secs: u64,
    /// Maximum retries after the first attempt for retryable failures.
    #[serde(default = "default_s3_max_retries")]
    pub max_retries: u32,
    /// Objects at or above this size use multipart upload.
    #[serde(default = "default_s3_multipart_threshold_bytes")]
    pub multipart_threshold_bytes: usize,
    /// Multipart part size in bytes (real S3 requires at least 5 MiB).
    #[serde(default = "default_s3_multipart_part_size_bytes")]
    pub multipart_part_size_bytes: usize,
}

fn default_s3_region() -> String {
    "us-east-1".to_string()
}

fn default_s3_request_timeout_secs() -> u64 {
    30
}

fn default_s3_max_retries() -> u32 {
    3
}

fn default_s3_multipart_threshold_bytes() -> usize {
    8 * 1024 * 1024
}

fn default_s3_multipart_part_size_bytes() -> usize {
    8 * 1024 * 1024
}

impl Default for S3ArchiveConfig {
    fn default() -> Self {
        Self {
            bucket: String::new(),
            prefix: String::new(),
            endpoint: String::new(),
            region: default_s3_region(),
            force_path_style: false,
            server_side_encryption: S3ServerSideEncryption::Aes256,
            kms_key_id: String::new(),
            request_timeout_secs: default_s3_request_timeout_secs(),
            max_retries: default_s3_max_retries(),
            multipart_threshold_bytes: default_s3_multipart_threshold_bytes(),
            multipart_part_size_bytes: default_s3_multipart_part_size_bytes(),
        }
    }
}

fn default_retention_lifecycle_cleanup_enabled() -> bool {
    true
}

fn default_retention_lifecycle_interval_secs() -> u64 {
    300
}

fn default_retention_audit_retention_days() -> u64 {
    90
}

fn default_retention_to_device_days() -> u64 {
    30
}

fn default_retention_membership_tombstone_ttl() -> u64 {
    0
}

fn default_archive_dry_run() -> bool {
    true
}

fn default_archive_batch_size() -> usize {
    5_000
}

fn default_archive_local_dir() -> String {
    "./data/event-archive".to_string()
}

fn default_archive_max_rooms_per_cycle() -> usize {
    10
}

impl Default for ArchiveConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dry_run: default_archive_dry_run(),
            batch_size: default_archive_batch_size(),
            local_dir: default_archive_local_dir(),
            max_rooms_per_cycle: default_archive_max_rooms_per_cycle(),
            backend: ArchiveBackend::Local,
            s3: S3ArchiveConfig::default(),
            http_trigger_enabled: false,
        }
    }
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            lifecycle_cleanup_enabled: default_retention_lifecycle_cleanup_enabled(),
            lifecycle_cleanup_interval_secs: default_retention_lifecycle_interval_secs(),
            audit_retention_days: default_retention_audit_retention_days(),
            to_device_retention_days: default_retention_to_device_days(),
            membership_tombstone_ttl: default_retention_membership_tombstone_ttl(),
            archive: ArchiveConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_retention_config_default() {
        let config = RetentionConfig::default();
        assert!(config.lifecycle_cleanup_enabled);
        assert_eq!(config.lifecycle_cleanup_interval_secs, 300);
        assert_eq!(config.audit_retention_days, 90);
        assert_eq!(config.to_device_retention_days, 30);
        assert_eq!(config.membership_tombstone_ttl, 0, "F4 membership tombstone cleanup must default to disabled");
        assert!(!config.archive.enabled);
        assert!(config.archive.dry_run);
        assert_eq!(config.archive.batch_size, 5_000);
        assert_eq!(config.archive.local_dir, "./data/event-archive");
        assert_eq!(config.archive.max_rooms_per_cycle, 10);
        assert_eq!(config.archive.backend, ArchiveBackend::Local);
        assert!(!config.archive.http_trigger_enabled, "HTTP archive trigger must default to disabled");
    }

    #[test]
    fn test_archive_config_default() {
        let config = ArchiveConfig::default();
        assert!(!config.enabled, "archive must be disabled by default");
        assert!(config.dry_run, "dry_run must default to true (count-only)");
        assert_eq!(config.batch_size, 5_000);
        assert_eq!(config.local_dir, "./data/event-archive");
        assert_eq!(config.max_rooms_per_cycle, 10);
        assert_eq!(config.backend, ArchiveBackend::Local);
        assert_eq!(config.s3.bucket, "");
        assert_eq!(config.s3.prefix, "");
        assert_eq!(config.s3.endpoint, "");
        assert_eq!(config.s3.region, "us-east-1");
        assert!(!config.s3.force_path_style);
        assert_eq!(config.s3.server_side_encryption, S3ServerSideEncryption::Aes256);
        assert_eq!(config.s3.kms_key_id, "");
        assert_eq!(config.s3.request_timeout_secs, 30);
        assert_eq!(config.s3.max_retries, 3);
        assert_eq!(config.s3.multipart_threshold_bytes, 8 * 1024 * 1024);
        assert_eq!(config.s3.multipart_part_size_bytes, 8 * 1024 * 1024);
    }

    #[test]
    fn test_archive_s3_backend_yaml_overrides_defaults() {
        let yaml = "archive:\n  backend: s3\n  s3:\n    bucket: archive-bucket\n    prefix: cold/events\n    endpoint: http://127.0.0.1:9000\n    region: cn-north-1\n    force_path_style: true\n    server_side_encryption: KMS\n    kms_key_id: alias/archive\n    request_timeout_secs: 5\n    max_retries: 1\n    multipart_threshold_bytes: 1024\n    multipart_part_size_bytes: 512\n";
        let config: RetentionConfig = serde_norway::from_str(yaml).expect("s3 archive YAML should load");
        assert_eq!(config.archive.backend, ArchiveBackend::S3);
        assert_eq!(config.archive.s3.bucket, "archive-bucket");
        assert_eq!(config.archive.s3.prefix, "cold/events");
        assert_eq!(config.archive.s3.endpoint, "http://127.0.0.1:9000");
        assert_eq!(config.archive.s3.region, "cn-north-1");
        assert!(config.archive.s3.force_path_style);
        assert_eq!(config.archive.s3.server_side_encryption, S3ServerSideEncryption::Kms);
        assert_eq!(config.archive.s3.kms_key_id, "alias/archive");
        assert_eq!(config.archive.s3.request_timeout_secs, 5);
        assert_eq!(config.archive.s3.max_retries, 1);
        assert_eq!(config.archive.s3.multipart_threshold_bytes, 1024);
        assert_eq!(config.archive.s3.multipart_part_size_bytes, 512);
    }

    #[test]
    fn test_archive_s3_server_side_encryption_variants() {
        for (raw, expected) in [
            ("AES256", S3ServerSideEncryption::Aes256),
            ("KMS", S3ServerSideEncryption::Kms),
            ("none", S3ServerSideEncryption::None),
        ] {
            let yaml = format!("archive:\n  backend: s3\n  s3:\n    server_side_encryption: {raw}\n");
            let config: RetentionConfig = serde_norway::from_str(&yaml).expect("sse variant should load");
            assert_eq!(config.archive.s3.server_side_encryption, expected);
        }
    }

    #[test]
    fn test_retention_config_without_archive_section_stays_disabled() {
        let config: RetentionConfig = serde_norway::from_str("{}").expect("empty retention YAML should load defaults");
        assert!(!config.archive.enabled);
        assert!(config.archive.dry_run);
        assert_eq!(config.archive.batch_size, 5_000);
        assert_eq!(config.archive.local_dir, "./data/event-archive");
        assert_eq!(config.archive.max_rooms_per_cycle, 10);
        assert_eq!(config.membership_tombstone_ttl, 0);
    }

    #[test]
    fn test_membership_tombstone_ttl_yaml_override() {
        let config: RetentionConfig =
            serde_norway::from_str("membership_tombstone_ttl: 45\n").expect("ttl YAML should load");
        assert_eq!(config.membership_tombstone_ttl, 45);
        assert!(config.lifecycle_cleanup_enabled, "unspecified lifecycle flag keeps its default");
    }

    #[test]
    fn test_archive_config_partial_section_uses_defaults() {
        let config: RetentionConfig =
            serde_norway::from_str("archive:\n  enabled: true\n").expect("partial archive section should load");
        assert!(config.archive.enabled);
        assert!(config.archive.dry_run);
        assert_eq!(config.archive.batch_size, 5_000);
        assert_eq!(config.archive.local_dir, "./data/event-archive");
        assert_eq!(config.archive.max_rooms_per_cycle, 10);
    }

    #[test]
    fn test_archive_config_explicit_values_override_defaults() {
        let yaml = "archive:\n  enabled: true\n  dry_run: false\n  batch_size: 250\n  local_dir: /var/lib/archive\n  max_rooms_per_cycle: 3\n";
        let config: RetentionConfig = serde_norway::from_str(yaml).expect("explicit archive YAML should load");
        assert!(config.archive.enabled);
        assert!(!config.archive.dry_run, "explicit dry_run=false must survive deserialization");
        assert_eq!(config.archive.batch_size, 250);
        assert_eq!(config.archive.local_dir, "/var/lib/archive");
        assert_eq!(config.archive.max_rooms_per_cycle, 3);
    }
}
