//! Rate-limit config file types and hot-reload manager (see `RateLimitConfigManager`).
//!
//! 2026-12-15：按 CQ-04 拆分为模块目录 —— `schema.rs` 放 YAML 形态与校验，
//! 本文件放热重载管理器；五个测试模块各自独立成文件（模块路径不变）。

mod schema;

use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub use schema::*;

/// Hot-reloading watcher that loads `RateLimitConfigFile` from disk and notifies subscribers.
pub struct RateLimitConfigManager {
    config: Arc<RwLock<RateLimitConfigFile>>,
    config_path: PathBuf,
    /// Reload health + config source, shared across `Arc` clones so the watcher
    /// and the health endpoint observe the same state.
    /// endpoint observe the same state.
    degradation: Arc<parking_lot::Mutex<RateLimitDegradation>>,
    /// Raw bytes of the last successfully-read config file, used to decide
    /// whether a periodic reload actually changed anything.
    ///
    /// The watcher polls every `reload_interval_seconds` (default 30s) forever.
    /// Without this, each tick re-parsed the file, took the config write lock and
    /// logged an INFO line even when the file was byte-identical — measured on the
    /// deployed server 2026-09-12: **480 identical**
    /// `Rate limit configuration reloaded` lines in 4 hours (~2,880/day).
    loaded_contents: Arc<parking_lot::Mutex<Option<String>>>,
}

/// Where the currently-effective rate-limit configuration came from.
///
/// Exposed via [`RateLimitConfigManager::degradation`] so an operator can tell
/// "my config file is in effect" from "the file was missing/unparseable and the
/// built-in defaults silently took over".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSource {
    /// Loaded from the path named by `RATE_LIMIT_CONFIG_PATH`.
    File,
    /// Fell back to [`RateLimitConfigFile::default`] because the file was
    /// missing or could not be parsed.
    Defaults,
}

impl ConfigSource {
    /// Stable label for metrics / health JSON. Renaming is a breaking change.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Defaults => "defaults",
        }
    }
}

/// Snapshot of rate-limit configuration health.
///
/// A degraded manager keeps serving the **last-good** config (or the built-in
/// defaults) rather than failing closed, so the only way to notice is to
/// observe this state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitDegradation {
    /// Where the effective config came from.
    pub source: ConfigSource,
    /// Failed hot-reload attempts since the last success.
    pub consecutive_failures: u64,
    /// Failed hot-reload attempts over the process lifetime.
    pub total_failures: u64,
    /// Most recent failure message, if any.
    pub last_error: Option<String>,
}

impl RateLimitDegradation {
    /// True when the effective config is not the configured file, or a reload
    /// is currently failing.
    pub fn is_degraded(&self) -> bool {
        self.source == ConfigSource::Defaults || self.consecutive_failures > 0
    }
}

impl RateLimitConfigManager {
    /// Constructs a new instance.
    ///
    /// Marks the source as [`ConfigSource::Defaults`]: this constructor is the
    /// fallback path used when the config file is absent or unparseable.
    pub fn new(config: RateLimitConfigFile, config_path: PathBuf) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
            config_path,
            degradation: Arc::new(parking_lot::Mutex::new(RateLimitDegradation {
                source: ConfigSource::Defaults,
                consecutive_failures: 0,
                total_failures: 0,
                last_error: None,
            })),
            // Nothing read yet. The first successful `reload()` on this instance
            // must count as a change, so that a manager booted on defaults starts
            // honouring the file the moment it becomes readable.
            loaded_contents: Arc::new(parking_lot::Mutex::new(None)),
        }
    }

    /// Constructs from file.
    pub async fn from_file<P: Into<PathBuf>>(path: P) -> Result<Self, RateLimitConfigError> {
        let path = path.into();
        let contents = tokio::fs::read_to_string(&path).await.map_err(RateLimitConfigError::ReadError)?;
        let config: RateLimitConfigFile =
            serde_norway::from_str(&contents).map_err(RateLimitConfigError::ParseError)?;
        config.validate()?;
        let manager = Self {
            config: Arc::new(RwLock::new(config)),
            config_path: path,
            degradation: Arc::new(parking_lot::Mutex::new(RateLimitDegradation {
                source: ConfigSource::File,
                consecutive_failures: 0,
                total_failures: 0,
                last_error: None,
            })),
            // Seeded with the bytes we just parsed, so the first watcher tick
            // does not re-log an unchanged file.
            loaded_contents: Arc::new(parking_lot::Mutex::new(Some(contents))),
        };
        Ok(manager)
    }

    /// Returns the config.
    pub fn get_config(&self) -> RateLimitConfigFile {
        self.config.read().clone()
    }

    /// Returns the config ref.
    pub fn get_config_ref(&self) -> Arc<RwLock<RateLimitConfigFile>> {
        self.config.clone()
    }

    /// Returns the path the manager watches.
    pub fn config_path(&self) -> &std::path::Path {
        &self.config_path
    }

    /// Snapshot of configuration health for metrics / health endpoints.
    pub fn degradation(&self) -> RateLimitDegradation {
        self.degradation.lock().clone()
    }

    /// Performs reload.
    ///
    /// On success the degradation counters reset; on failure the previous
    /// config stays in effect and the failure is recorded (see
    /// [`RateLimitDegradation`]) instead of being visible only as a log line.
    ///
    /// **Idempotent when the file is unchanged**: the watcher polls every
    /// `reload_interval_seconds` (default 30s) forever, so this method compares
    /// the raw bytes against what it last applied and returns early — no config
    /// write lock, no log line — when nothing changed.
    pub async fn reload(&self) -> Result<(), RateLimitConfigError> {
        // Read raw bytes first: comparing them is what makes this idempotent.
        // Comparing the *parsed* config would need `PartialEq` on every
        // rate-limit struct; the bytes are exact and free.
        let contents = match tokio::fs::read_to_string(&self.config_path).await {
            Ok(contents) => contents,
            Err(e) => {
                let error = RateLimitConfigError::ReadError(e);
                let mut state = self.degradation.lock();
                state.consecutive_failures += 1;
                state.total_failures += 1;
                state.last_error = Some(error.to_string());
                return Err(error);
            }
        };

        let new_config = match serde_norway::from_str::<RateLimitConfigFile>(&contents) {
            Ok(config) => config,
            Err(e) => {
                let error = RateLimitConfigError::ParseError(e);
                let mut state = self.degradation.lock();
                state.consecutive_failures += 1;
                state.total_failures += 1;
                state.last_error = Some(error.to_string());
                return Err(error);
            }
        };
        if let Err(e) = new_config.validate() {
            let mut state = self.degradation.lock();
            state.consecutive_failures += 1;
            state.total_failures += 1;
            state.last_error = Some(e.to_string());
            return Err(e);
        }

        // Decide whether anything changed BEFORE taking the config write lock, so
        // an unchanged file costs one read + one parse and nothing else.
        let changed = {
            let mut loaded = self.loaded_contents.lock();
            if loaded.as_deref() == Some(contents.as_str()) {
                false
            } else {
                *loaded = Some(contents);
                true
            }
        };

        let was_degraded = {
            let mut state = self.degradation.lock();
            // A successful read means the file is being honoured again, so the
            // source is File even if we booted on defaults.
            let was_degraded = state.consecutive_failures > 0 || state.source != ConfigSource::File;
            state.source = ConfigSource::File;
            state.consecutive_failures = 0;
            state.last_error = None;
            was_degraded
        };

        if !changed {
            // Recovery deserves a line even when the bytes match the last read;
            // a steady-state tick deserves silence.
            if was_degraded {
                tracing::info!(
                    path = %self.config_path.display(),
                    "Rate limit configuration readable again; unchanged contents reapplied"
                );
            }
            return Ok(());
        }

        {
            let mut config = self.config.write();
            *config = new_config;
        }
        // Only on an actual change. This is the line that used to fire every
        // `reload_interval_seconds` forever (measured: 480 identical lines in 4h).
        tracing::info!("Rate limit configuration reloaded from {:?}", self.config_path);
        Ok(())
    }

    /// Performs update.
    pub async fn update<F>(&self, f: F) -> Result<(), RateLimitConfigError>
    where
        F: FnOnce(&mut RateLimitConfigFile),
    {
        let config_to_save = {
            let mut config = self.config.write();
            f(&mut config);
            config.validate()?;
            config.clone()
        };
        config_to_save.save(&self.config_path).await?;
        tracing::info!("Rate limit configuration updated and saved to {:?}", self.config_path);
        Ok(())
    }
}

/// Shared longest-prefix rule selection over an endpoint list (B-1: single
/// implementation for both the hot-reload file config and the runtime
/// homeserver.yaml view — the leaf types are the same types).
fn select_rule(
    endpoints: &[RateLimitEndpointRule],
    endpoint_aliases: &HashMap<String, String>,
    default: &RateLimitRule,
    path: &str,
) -> (String, RateLimitRule) {
    let mut best_match: Option<&RateLimitEndpointRule> = None;
    let mut best_match_len = 0;

    for rule in endpoints {
        let is_match = match rule.match_type {
            RateLimitMatchType::Exact => rule.path == path,
            RateLimitMatchType::Prefix => path.starts_with(&rule.path),
        };

        if is_match && rule.path.len() > best_match_len {
            best_match = Some(rule);
            best_match_len = rule.path.len();
        }
    }

    match best_match {
        Some(rule) => {
            let endpoint_id = endpoint_aliases.get(&rule.path).cloned().unwrap_or_else(|| rule.path.clone());
            (endpoint_id, rule.rule.clone())
        }
        None => (path.to_string(), default.clone()),
    }
}

/// Selects the endpoint.
pub fn select_endpoint_rule(config: &RateLimitConfigFile, path: &str) -> (String, RateLimitRule) {
    select_rule(&config.endpoints, &config.endpoint_aliases, &config.default, path)
}

/// Same selection over the runtime `config::RateLimitConfig` view. The leaf
/// types are re-exports of this module's types, so this is a thin wrapper.
pub fn select_endpoint_rule_runtime(config: &crate::config::RateLimitConfig, path: &str) -> (String, RateLimitRule) {
    select_rule(&config.endpoints, &config.endpoint_aliases, &config.default, path)
}

/// Starts the config.
///
/// Reload failures are recorded on the manager (see
/// [`RateLimitConfigManager::degradation`]) and escalate from WARN to ERROR
/// after [`RELOAD_FAILURE_ESCALATION_THRESHOLD`] consecutive attempts, so a
/// persistently broken config file cannot hide behind a repeating WARN.
pub async fn start_config_watcher(
    manager: Arc<RateLimitConfigManager>,
    interval_seconds: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_seconds));
        loop {
            interval.tick().await;
            if let Err(e) = manager.reload().await {
                let state = manager.degradation();
                if state.consecutive_failures >= RELOAD_FAILURE_ESCALATION_THRESHOLD {
                    tracing::error!(
                        target: "security_audit",
                        event = "rate_limit_config_degraded",
                        path = %manager.config_path().display(),
                        consecutive_failures = state.consecutive_failures,
                        total_failures = state.total_failures,
                        error = %e,
                        "限流配置热加载持续失败，仍在沿用最后一次成功的配置；\
                         rate_limit_config_source_is_file 与 /health 会报告 degraded"
                    );
                } else {
                    tracing::warn!(
                        path = %manager.config_path().display(),
                        consecutive_failures = state.consecutive_failures,
                        "Failed to reload rate limit config: {}",
                        e
                    );
                }
            }
        }
    })
}

/// Consecutive reload failures after which the watcher logs at ERROR level.
///
/// At the default 30s interval this is ~90s of a broken config file — long
/// enough to ride out an atomic-rename race, short enough to alert promptly.
pub const RELOAD_FAILURE_ESCALATION_THRESHOLD: u64 = 3;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod degradation_tests;

#[cfg(test)]
mod strictness_tests;

#[cfg(test)]
mod runtime_fallback_tests;

#[cfg(test)]
mod watcher_recovery_tests;
