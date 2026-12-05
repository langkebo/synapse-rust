use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
/// Represents PerformanceConfig.
pub struct PerformanceConfig {
    #[serde(default = "default_sync_event_limit")]
    /// `sync_event_limit` field.
    pub sync_event_limit: u32,
    #[serde(default = "default_sync_poll_interval_ms")]
    /// `sync_poll_interval_ms` field.
    pub sync_poll_interval_ms: u64,
    #[serde(default = "default_sync_slow_request_threshold_ms")]
    /// `sync_slow_request_threshold_ms` field.
    pub sync_slow_request_threshold_ms: u64,
    #[serde(default = "default_sync_to_device_limit")]
    /// `sync_to_device_limit` field.
    pub sync_to_device_limit: u32,
    #[serde(default = "default_sync_ephemeral_limit")]
    /// `sync_ephemeral_limit` field.
    pub sync_ephemeral_limit: u32,
    /// Hard ceiling (milliseconds) for a client-requested `/sync` long-poll
    /// `?timeout=`. Without it a client can ask for an arbitrarily long poll and
    /// pin a connection (and its request task) for hours.
    #[serde(default = "default_sync_max_timeout_ms")]
    /// `sync_max_timeout_ms` field.
    pub sync_max_timeout_ms: u64,
    /// Sliding sync response latency threshold in milliseconds. When a
    /// sliding sync response takes longer than this, a warning is logged
    /// and the request is counted in the slow-request metrics. This acts
    /// as a performance rollback gate inspired by Synapse v1.153.0rc3,
    /// which reverted a sliding-sync optimisation after performance
    /// regressions went unnoticed.
    #[serde(default = "default_sliding_sync_latency_threshold_ms")]
    /// `sliding_sync_latency_threshold_ms` field.
    pub sliding_sync_latency_threshold_ms: u64,
    /// BUS-01: ceiling on the number of rooms a non-incremental (`initial`)
    /// `/sync` builds state + timeline for. `0` disables the ceiling.
    ///
    /// Sliding sync is the primary room-list path for this deployment; legacy
    /// `/sync` is the fallback, and a bot account in thousands of rooms used to
    /// make one initial request materialise every room's full state. Rooms
    /// beyond the ceiling are omitted from this response and appear on a later
    /// incremental sync once they see activity.
    #[serde(default = "default_sync_max_initial_rooms")]
    /// `sync_max_initial_rooms` field.
    pub sync_max_initial_rooms: u32,
}

impl Default for PerformanceConfig {
    fn default() -> Self {
        Self {
            sync_event_limit: default_sync_event_limit(),
            sync_poll_interval_ms: default_sync_poll_interval_ms(),
            sync_slow_request_threshold_ms: default_sync_slow_request_threshold_ms(),
            sync_to_device_limit: default_sync_to_device_limit(),
            sync_ephemeral_limit: default_sync_ephemeral_limit(),
            sync_max_timeout_ms: default_sync_max_timeout_ms(),
            sliding_sync_latency_threshold_ms: default_sliding_sync_latency_threshold_ms(),
            sync_max_initial_rooms: default_sync_max_initial_rooms(),
        }
    }
}

fn default_sync_event_limit() -> u32 {
    100
}

fn default_sync_poll_interval_ms() -> u64 {
    250
}

fn default_sync_slow_request_threshold_ms() -> u64 {
    750
}

fn default_sync_to_device_limit() -> u32 {
    200
}

fn default_sync_ephemeral_limit() -> u32 {
    100
}

fn default_sync_max_timeout_ms() -> u64 {
    120_000
}

fn default_sliding_sync_latency_threshold_ms() -> u64 {
    5000
}

fn default_sync_max_initial_rooms() -> u32 {
    1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_performance_config_default() {
        let config = PerformanceConfig::default();
        assert_eq!(config.sync_event_limit, 100);
        assert_eq!(config.sync_poll_interval_ms, 250);
        assert_eq!(config.sync_slow_request_threshold_ms, 750);
        assert_eq!(config.sync_to_device_limit, 200);
        assert_eq!(config.sync_ephemeral_limit, 100);
        assert_eq!(config.sync_max_timeout_ms, 120_000);
        assert_eq!(config.sliding_sync_latency_threshold_ms, 5000);
        assert_eq!(config.sync_max_initial_rooms, 1000);
    }

    #[test]
    fn test_default_values() {
        assert_eq!(default_sync_event_limit(), 100);
        assert_eq!(default_sync_poll_interval_ms(), 250);
        assert_eq!(default_sync_slow_request_threshold_ms(), 750);
        assert_eq!(default_sync_to_device_limit(), 200);
        assert_eq!(default_sync_ephemeral_limit(), 100);
        assert_eq!(default_sync_max_timeout_ms(), 120_000);
        assert_eq!(default_sliding_sync_latency_threshold_ms(), 5000);
        assert_eq!(default_sync_max_initial_rooms(), 1000);
    }
}
