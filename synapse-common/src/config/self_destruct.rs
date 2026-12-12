use serde::Deserialize;

// ============================================================================
// SECTION: Self-Destructing Events (MSC2228)
// ============================================================================

/// Policy for `m.self_destruct` events (MSC2228).
///
/// The field itself is carried in event content — `{"m.self_destruct":
/// {"expiry_ts": <ms>}}` — and is honoured by the send path plus a background
/// sweeper. This section bounds what clients are allowed to ask for.
#[derive(Debug, Clone, Deserialize)]
pub struct SelfDestructConfig {
    /// Whether the server accepts `m.self_destruct` at all.
    ///
    /// When `false`, a send carrying the field is rejected rather than stored
    /// without ever expiring — a silently never-expiring "self-destruct" event
    /// is worse than a clear error.
    #[serde(default = "default_self_destruct_enabled")]
    pub enabled: bool,

    /// Upper bound on how far in the future `expiry_ts` may point, in
    /// milliseconds. Requests beyond it are rejected with `M_BAD_JSON`.
    #[serde(default = "default_max_self_destruct_ms")]
    pub max_self_destruct_ms: i64,

    /// How often the sweeper looks for due events, in seconds.
    #[serde(default = "default_sweep_interval_secs")]
    pub sweep_interval_secs: u64,

    /// How many due rows one sweep claims.
    #[serde(default = "default_batch_size")]
    pub batch_size: i64,

    /// Retries before a row is marked dead-lettered.
    #[serde(default = "default_max_retry")]
    pub max_retry: i32,
}

fn default_self_destruct_enabled() -> bool {
    true
}

fn default_max_self_destruct_ms() -> i64 {
    30 * 24 * 60 * 60 * 1000
}

fn default_sweep_interval_secs() -> u64 {
    5
}

fn default_batch_size() -> i64 {
    100
}

fn default_max_retry() -> i32 {
    5
}

impl Default for SelfDestructConfig {
    fn default() -> Self {
        Self {
            enabled: default_self_destruct_enabled(),
            max_self_destruct_ms: default_max_self_destruct_ms(),
            sweep_interval_secs: default_sweep_interval_secs(),
            batch_size: default_batch_size(),
            max_retry: default_max_retry(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_permissive_but_bounded() {
        let config = SelfDestructConfig::default();
        assert!(config.enabled);
        assert_eq!(config.max_self_destruct_ms, 30 * 24 * 60 * 60 * 1000);
        assert_eq!(config.sweep_interval_secs, 5);
        assert_eq!(config.batch_size, 100);
        assert_eq!(config.max_retry, 5);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let config: SelfDestructConfig = serde_json::from_str("{}").expect("empty object is valid");
        assert!(config.enabled);
        assert_eq!(config.sweep_interval_secs, 5);
    }
}
