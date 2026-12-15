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
        assert!(!config.archive.enabled);
        assert!(config.archive.dry_run);
        assert_eq!(config.archive.batch_size, 5_000);
        assert_eq!(config.archive.local_dir, "./data/event-archive");
        assert_eq!(config.archive.max_rooms_per_cycle, 10);
    }

    #[test]
    fn test_archive_config_default() {
        let config = ArchiveConfig::default();
        assert!(!config.enabled, "archive must be disabled by default");
        assert!(config.dry_run, "dry_run must default to true (count-only)");
        assert_eq!(config.batch_size, 5_000);
        assert_eq!(config.local_dir, "./data/event-archive");
        assert_eq!(config.max_rooms_per_cycle, 10);
    }

    #[test]
    fn test_retention_config_without_archive_section_stays_disabled() {
        let config: RetentionConfig = serde_norway::from_str("{}").expect("empty retention YAML should load defaults");
        assert!(!config.archive.enabled);
        assert!(config.archive.dry_run);
        assert_eq!(config.archive.batch_size, 5_000);
        assert_eq!(config.archive.local_dir, "./data/event-archive");
        assert_eq!(config.archive.max_rooms_per_cycle, 10);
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
