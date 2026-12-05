//! S4: worker-side heartbeat sender + load-stats collector.
//!
//! The homeserver exposes
//! `POST /_synapse/worker/v1/workers/{worker_id}/heartbeat`, which persists the
//! `load_stats` payload into `worker_statistics` (S1–S3). This module is the
//! missing **producer** half: it collects the metrics the worker process can
//! actually observe and POSTs them every `WorkerRuntimeConfig::heartbeat_interval_ms`
//! (see [`heartbeat_interval`] — no new interval knob is introduced).
//!
//! Authentication reuses the surface's existing mechanism: the route is gated by
//! `replication_http_auth_middleware`, which compares the `x-synapse-worker-secret`
//! header against `worker.replication.http.secret` / `secret_path`.
//!
//! # Scope (S4 only)
//!
//! There is deliberately **no** system collector here. CPU and memory stay
//! `None`: a real collector (`sysinfo` / `procfs`) is a separate step and would
//! add a dependency this change must not introduce. Only metrics with an
//! already-present source are reported; see [`collect_load_stats`].

use std::time::Duration;

use serde::Serialize;
use synapse_common::config::WorkerConfig;
use synapse_common::http_client::default_client;
use synapse_services::worker::topology_validator::{current_instance_worker_type, resolved_current_instance_name};
use synapse_services::worker::{WorkerLoadStatsUpdate, WorkerRuntimeConfig, WorkerStatus};
use synapse_storage::worker::WorkerType;
use tokio_util::sync::CancellationToken;

/// Header the server's `replication_http_auth_middleware` reads.
const SECRET_HEADER: &str = "x-synapse-worker-secret";

/// Default heartbeat interval, matching `WorkerRuntimeConfig`'s default.
const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 5000;

/// Longest a final `stopping` heartbeat may block shutdown.
const FINAL_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(3);

/// Collect the worker's current load metrics from sources that actually exist.
///
/// `queue_length` is the Redis task queue's pending-work count and
/// `active_connections` is the number of consumers currently connected to the
/// worker group — both are real sources visible to the worker process (INF-09).
/// The remaining fields are `None` on purpose because they have no cheap in-process
/// source today:
///
/// * `cpu_usage` / `memory_usage` need a real system collector (e.g.
///   `sysinfo`/`procfs`/`getrusage`); this change must not add a new dependency, so
///   nothing is invented. They are left `null` rather than faked as `0`.
/// * `requests_per_second` / `average_latency_ms` are not tracked anywhere in the
///   worker process today.
///
/// The inputs are parameters (not globals) so the mapping is trivially testable.
pub fn collect_load_stats(queue_length: Option<u64>, active_connections: Option<u64>) -> WorkerLoadStatsUpdate {
    WorkerLoadStatsUpdate {
        cpu_usage: None,
        memory_usage: None,
        // A value that does not fit `INTEGER` is reported as "unknown" rather than
        // truncated — `worker_statistics.active_connections` is an i32.
        active_connections: active_connections.and_then(|n| i32::try_from(n).ok()),
        requests_per_second: None,
        average_latency_ms: None,
        // A queue depth that does not fit `INTEGER` is reported as "unknown"
        // rather than truncated — `worker_statistics.queue_depth` is an i32.
        queue_depth: queue_length.and_then(|depth| i32::try_from(depth).ok()),
    }
}

/// Trim the shared replication secret and treat blank as absent.
///
/// `None` means "do not send heartbeats": the caller logs a startup warning and
/// skips the sender instead of crashing.
pub fn resolve_secret(secret: Option<String>) -> Option<String> {
    secret.map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

/// Resolve the control-plane base URL the heartbeat is POSTed to.
///
/// `SYNAPSE_WORKER_BASE_URL` wins when set; otherwise the main listener is
/// assumed to be local on `server_port` (the worker's own `server.host` is
/// typically `0.0.0.0`, which is not a connectable target).
pub fn resolve_base_url(configured: Option<String>, server_port: u16) -> String {
    configured
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("http://127.0.0.1:{server_port}"))
}

/// Heartbeat payload. Mirrors the route's `HeartbeatBody` — no `worker_id`
/// field, which arrives in the path and is rejected by `deny_unknown_fields` if
/// sent in the body.
///
/// The four identity fields (W-G) are what let the route create the registry row on
/// first contact; they are `Option` so the payload stays valid against a master that
/// predates them, and so a worker with an unset identity keeps heartbeating.
#[derive(Debug, Serialize)]
struct HeartbeatPayload<'a> {
    status: &'a str,
    load_stats: Option<WorkerLoadStatsUpdate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_type: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
}

/// The identity a worker announces about itself on every heartbeat (W-G).
///
/// `worker_name` must be the **configured instance name**
/// (`resolved_current_instance_name`) and `worker_type` the type `WorkerType::from_str`
/// accepts — the route feeds the former to `worker_name` and parses the latter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerIdentity {
    /// The instance name this process is configured as.
    pub worker_name: String,
    /// The worker type it serves, in `WorkerType::as_str` spelling.
    pub worker_type: String,
    /// Where it can be reached (a `synapse_worker` only serves `/metrics`).
    pub host: Option<String>,
    /// See [`WorkerIdentity::host`].
    pub port: Option<u16>,
}

/// POSTs worker heartbeats to the homeserver's worker surface.
#[derive(Debug, Clone)]
pub struct HeartbeatSender {
    client: reqwest::Client,
    base_url: String,
    worker_id: String,
    secret: String,
    interval: Duration,
    identity: WorkerIdentity,
}

impl HeartbeatSender {
    /// Build a sender from an already-resolved base URL and non-blank secret.
    ///
    /// Uses the process-wide shared `reqwest` client (connection pool + bounded
    /// timeouts) rather than constructing a new client per request.
    pub fn new(base_url: String, worker_id: String, secret: String, interval: Duration) -> Self {
        Self { client: default_client(), base_url, worker_id, secret, interval, identity: WorkerIdentity::default() }
    }

    /// Announce this worker's identity on every heartbeat (W-G).
    ///
    /// Without it the route cannot create the registry row (see
    /// `synapse-web/src/routes/worker/worker_self_announce.rs`), so the worker stays
    /// invisible to the topology despite beating happily: `update_worker_status` is a
    /// plain UPDATE that silently changes zero rows for an unknown worker.
    ///
    /// Builder rather than another `new` parameter so existing constructors and their
    /// tests keep working unchanged.
    #[must_use]
    pub fn with_identity(mut self, identity: WorkerIdentity) -> Self {
        self.identity = identity;
        self
    }

    /// The identity currently announced (empty by default).
    pub fn identity(&self) -> &WorkerIdentity {
        &self.identity
    }

    /// The full heartbeat URL for this worker.
    pub fn endpoint(&self) -> String {
        format!("{}/_synapse/worker/v1/workers/{}/heartbeat", self.base_url, self.worker_id)
    }

    /// The payload for one heartbeat, identity fields included when announced (W-G).
    ///
    /// Split from [`send`] so the wire shape is unit-testable without an HTTP server.
    /// The one property that matters most: when nothing is announced the identity keys
    /// are **absent**, not null — the route deserializes with `deny_unknown_fields`, and
    /// a pre-W-G master would reject keys it does not know.
    fn payload(&self, status: &'static str, load_stats: Option<WorkerLoadStatsUpdate>) -> HeartbeatPayload<'_> {
        let announced_name = self.identity.worker_name.trim();
        let announced_type = self.identity.worker_type.trim();
        HeartbeatPayload {
            status,
            load_stats,
            worker_name: (!announced_name.is_empty()).then_some(announced_name),
            worker_type: (!announced_type.is_empty()).then_some(announced_type),
            host: self.identity.host.as_deref(),
            port: self.identity.port,
        }
    }

    /// Send one heartbeat.
    ///
    /// Returns `Err` for transport failures and for **any** non-2xx response —
    /// the route deliberately returns 500 when persisting `load_stats` fails, so
    /// callers must log at WARN and retry on the next tick.
    pub async fn send(&self, status: WorkerStatus, load_stats: Option<WorkerLoadStatsUpdate>) -> Result<(), String> {
        let payload = self.payload(status.as_str(), load_stats);
        let endpoint = self.endpoint();

        let response = self
            .client
            .post(&endpoint)
            .header(SECRET_HEADER, &self.secret)
            .json(&payload)
            .send()
            .await
            .map_err(|error| format!("heartbeat POST {endpoint} failed: {error}"))?;

        let status_code = response.status();
        if !status_code.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(format!("heartbeat POST {endpoint} rejected with HTTP {status_code}: {body}"));
        }

        Ok(())
    }

    /// Send heartbeats until `shutdown` is cancelled.
    ///
    /// While the process is alive the worker reports [`WorkerStatus::Running`];
    /// on cancellation a best-effort [`WorkerStatus::Stopping`] is sent (bounded
    /// by [`FINAL_HEARTBEAT_TIMEOUT`]) so the control plane can unregister the
    /// worker promptly. A failed beat only logs at WARN — the loop never panics
    /// and never aborts the worker.
    ///
    /// `collect` yields the `load_stats` for the tick; it is awaited on every
    /// tick so the caller can refresh queue metrics.
    pub async fn run<F, Fut>(self, shutdown: CancellationToken, mut collect: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Option<WorkerLoadStatsUpdate>>,
    {
        let mut ticker = tokio::time::interval(self.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    match tokio::time::timeout(
                        FINAL_HEARTBEAT_TIMEOUT,
                        self.send(WorkerStatus::Stopping, None),
                    )
                    .await
                    {
                        Ok(Ok(())) => tracing::info!(worker_id = %self.worker_id, "final stopping heartbeat sent"),
                        Ok(Err(error)) => {
                            tracing::warn!(worker_id = %self.worker_id, %error, "final stopping heartbeat failed");
                        }
                        Err(_) => {
                            tracing::warn!(worker_id = %self.worker_id, "final stopping heartbeat timed out");
                        }
                    }
                    break;
                }
                _ = ticker.tick() => {
                    let load_stats = collect().await;
                    match self.send(WorkerStatus::Running, load_stats).await {
                        Ok(()) => tracing::debug!(worker_id = %self.worker_id, "worker heartbeat sent"),
                        Err(error) => tracing::warn!(
                            worker_id = %self.worker_id,
                            %error,
                            "worker heartbeat failed; retrying on next tick"
                        ),
                    }
                }
            }
        }
    }
}

/// Build the sender's interval from the existing `WorkerRuntimeConfig` default.
///
/// Reuses `heartbeat_interval_ms` rather than introducing a new interval knob.
pub fn heartbeat_interval(configured_ms: Option<u64>) -> Duration {
    Duration::from_millis(configured_ms.unwrap_or(DEFAULT_HEARTBEAT_INTERVAL_MS))
}

/// Spawn the self-registration heartbeat for a **root-binary** instance that is
/// running as a worker role.
///
/// # Why this exists
///
/// Until now only `synapse_worker` sent these heartbeats. That made
/// ["run the root binary per role and turn `worker.surface_gate` on"] a plan that
/// could never work: the instance would serve exactly the right HTTP surface and
/// still never appear in the registry, so `GET /_synapse/worker/v1/topology/validate`
/// would report every such instance as `runtime.missing` — and a reverse proxy
/// cannot be handed an upstream that the control plane believes is absent.
///
/// # Scope
///
/// Returns `None` (and stays silent) unless the process is a **non-master**
/// instance with `worker.enabled = true`. Master keeps the single-process
/// behaviour byte-for-byte, and a disabled worker block never starts a task.
/// A missing/blank `worker.replication.http` secret also yields `None` with a
/// warning rather than a failure: heartbeat loss must never take a server down.
///
/// Load stats are `None`: the root binary's useful counters live in its own
/// `/metrics`, and inventing numbers here would make `worker_statistics` look
/// populated while measuring nothing.
pub fn spawn_instance_heartbeat(
    config: &WorkerConfig,
    server_port: u16,
    shutdown: CancellationToken,
) -> Option<tokio::task::JoinHandle<()>> {
    if !config.enabled {
        return None;
    }
    let worker_type = current_instance_worker_type(config);
    if worker_type == WorkerType::Master {
        // The master is not a registered worker; announcing it would create a row
        // that nothing ever ages out and make `runtime.missing` meaningless.
        return None;
    }

    let secret =
        resolve_secret(config.replication.http.secret.clone().or_else(|| {
            config.replication.http.secret_path.as_ref().and_then(|path| std::fs::read_to_string(path).ok())
        }));
    let Some(secret) = secret else {
        tracing::warn!(
            instance = %resolved_current_instance_name(config),
            "Worker heartbeat disabled: no usable worker.replication.http secret \
             (set worker.replication.http.secret / secret_path)"
        );
        return None;
    };

    let worker_id = resolved_current_instance_name(config);
    let base_url = resolve_base_url(std::env::var("SYNAPSE_WORKER_BASE_URL").ok(), server_port);
    let interval = heartbeat_interval(WorkerRuntimeConfig::default().heartbeat_interval_ms);
    let identity = WorkerIdentity {
        worker_name: worker_id.clone(),
        worker_type: worker_type.as_str().to_string(),
        // The registry column is informational ("where it can be reached"); the
        // container hostname is the only address that is true on every replica.
        host: std::env::var("HOSTNAME").ok(),
        port: Some(server_port),
    };

    tracing::info!(
        worker_name = %identity.worker_name,
        worker_type = %identity.worker_type,
        interval_ms = interval.as_millis() as u64,
        "Instance self-announcement enabled (root binary in worker role)"
    );

    let sender = HeartbeatSender::new(base_url, worker_id, secret, interval).with_identity(identity);
    Some(tokio::spawn(sender.run(shutdown, || async { None })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_load_stats_maps_queue_length_to_queue_depth() {
        let stats = collect_load_stats(Some(42), None);

        assert_eq!(stats.queue_depth, Some(42));
    }

    #[test]
    fn collect_load_stats_maps_active_connections() {
        let stats = collect_load_stats(Some(1), Some(3));

        assert_eq!(stats.active_connections, Some(3));
    }

    #[test]
    fn collect_load_stats_without_a_source_reports_no_queue_depth() {
        let stats = collect_load_stats(None, None);

        assert_eq!(stats.queue_depth, None, "a missing queue source must not be faked as 0");
        assert_eq!(stats.active_connections, None);
    }

    #[test]
    fn collect_load_stats_leaves_cpu_and_memory_unset() {
        // No system collector exists in-process; CPU/memory must stay NULL until a
        // real collector supplies them — they must never be faked as 0.
        let stats = collect_load_stats(Some(7), Some(2));

        assert_eq!(stats.cpu_usage, None);
        assert_eq!(stats.memory_usage, None);
    }

    #[test]
    fn collect_load_stats_leaves_untracked_metrics_unset() {
        let stats = collect_load_stats(Some(7), Some(2));

        assert_eq!(stats.requests_per_second, None);
        assert_eq!(stats.average_latency_ms, None);
    }

    #[test]
    fn collect_load_stats_reports_unknown_when_queue_length_overflows_i32() {
        let stats = collect_load_stats(Some(i32::MAX as u64 + 1), None);

        assert_eq!(stats.queue_depth, None);
    }

    #[test]
    fn collect_load_stats_reports_unknown_when_active_connections_overflows_i32() {
        let stats = collect_load_stats(None, Some(i32::MAX as u64 + 1));

        assert_eq!(stats.active_connections, None);
    }

    #[test]
    fn collect_load_stats_accepts_i32_max() {
        let stats = collect_load_stats(Some(i32::MAX as u64), Some(i32::MAX as u64));

        assert_eq!(stats.queue_depth, Some(i32::MAX));
        assert_eq!(stats.active_connections, Some(i32::MAX));
    }

    #[test]
    fn resolve_secret_rejects_missing_and_blank_secrets() {
        assert_eq!(resolve_secret(None), None);
        assert_eq!(resolve_secret(Some(String::new())), None);
        assert_eq!(resolve_secret(Some("   \n".to_string())), None);
    }

    #[test]
    fn resolve_secret_trims_a_real_secret() {
        assert_eq!(
            resolve_secret(Some("  worker_replication_secret_2026 \n".to_string())).as_deref(),
            Some("worker_replication_secret_2026")
        );
    }

    #[test]
    fn resolve_base_url_falls_back_to_the_local_main_listener() {
        assert_eq!(resolve_base_url(None, 8008), "http://127.0.0.1:8008");
        assert_eq!(resolve_base_url(Some("   ".to_string()), 8008), "http://127.0.0.1:8008");
    }

    #[test]
    fn resolve_base_url_trims_trailing_slash_from_override() {
        assert_eq!(
            resolve_base_url(Some("https://master.example.com/".to_string()), 8008),
            "https://master.example.com"
        );
    }

    fn worker_config(enabled: bool, instance_name: &str, secret: Option<&str>) -> WorkerConfig {
        let mut config = WorkerConfig { enabled, instance_name: instance_name.to_string(), ..Default::default() };
        config.replication.http.secret = secret.map(std::string::ToString::to_string);
        config
    }

    #[test]
    fn instance_heartbeat_is_a_no_op_when_the_worker_block_is_disabled() {
        // Single-process deployments never set `worker.enabled`, so this path must
        // stay inert — no spawned task, no announcements, no registry rows.
        let config = worker_config(false, "sync_worker", Some("s3cret"));
        assert!(spawn_instance_heartbeat(&config, 8008, CancellationToken::new()).is_none());
    }

    #[test]
    fn instance_heartbeat_never_announces_the_master() {
        // Announcing the master would create a registry row nothing ages out,
        // making `runtime.missing` meaningless.
        let config = worker_config(true, "master", Some("s3cret"));
        assert!(spawn_instance_heartbeat(&config, 8008, CancellationToken::new()).is_none());
    }

    #[test]
    fn instance_heartbeat_without_a_secret_warns_instead_of_registering_anonymously() {
        // A worker holding no shared secret cannot authenticate; registering anyway
        // would look live while every heartbeat 401s.
        let config = worker_config(true, "sync_worker", None);
        assert!(spawn_instance_heartbeat(&config, 8008, CancellationToken::new()).is_none());
    }

    #[tokio::test]
    async fn instance_heartbeat_spawns_for_a_non_master_role_with_a_secret() {
        let config = worker_config(true, "sync_worker", Some("s3cret"));
        let handle = spawn_instance_heartbeat(&config, 8008, CancellationToken::new());
        let handle = handle.expect("a classified worker role with a secret must announce itself");
        // The first tick POSTs to the default local base URL (nothing listens in
        // unit tests) — that failure is logged and retried, never fatal. Abort so
        // the test leaves no task behind.
        handle.abort();
    }

    #[test]
    fn heartbeat_interval_reuses_the_runtime_config_default() {
        assert_eq!(heartbeat_interval(None), Duration::from_millis(5000));
        assert_eq!(heartbeat_interval(Some(1500)), Duration::from_millis(1500));
    }

    #[test]
    fn sender_endpoint_has_no_double_slash() {
        let sender = HeartbeatSender::new(
            resolve_base_url(Some("https://master.example.com/".to_string()), 8008),
            "worker-1".to_string(),
            "secret".to_string(),
            Duration::from_millis(5000),
        );

        assert_eq!(sender.endpoint(), "https://master.example.com/_synapse/worker/v1/workers/worker-1/heartbeat");
    }

    // === W-G: the heartbeat carries the worker's identity so the route can create the
    // registry row (a worker holding only the shared secret has no register route) ===

    fn sender_without_identity() -> HeartbeatSender {
        HeartbeatSender::new(
            "http://127.0.0.1:8008".to_string(),
            "worker-1".to_string(),
            "secret".to_string(),
            Duration::from_millis(5000),
        )
    }

    #[test]
    fn a_heartbeat_without_an_announced_identity_omits_the_identity_keys() {
        // Absent, not null: the route uses `deny_unknown_fields`, and a master that
        // predates W-G rejects keys it does not know. This is what keeps a mixed
        // deployment (new worker, old master) working.
        let sender = sender_without_identity();
        let value = serde_json::to_value(sender.payload("running", None)).expect("payload must serialize");
        let object = value.as_object().expect("payload is a JSON object");

        assert_eq!(object.get("status").and_then(|v| v.as_str()), Some("running"));
        for key in ["worker_name", "worker_type", "host", "port"] {
            assert!(
                !object.contains_key(key),
                "'{key}' must be absent (not null) when nothing is announced; got {value}"
            );
        }
    }

    #[test]
    fn an_announced_identity_is_carried_on_every_heartbeat() {
        let sender = sender_without_identity().with_identity(WorkerIdentity {
            worker_name: "event_persister".to_string(),
            worker_type: "event_persister".to_string(),
            host: Some("127.0.0.1".to_string()),
            port: Some(9091),
        });

        let value = serde_json::to_value(sender.payload("running", None)).expect("payload must serialize");

        assert_eq!(value.get("worker_name").and_then(|v| v.as_str()), Some("event_persister"));
        assert_eq!(value.get("worker_type").and_then(|v| v.as_str()), Some("event_persister"));
        assert_eq!(value.get("host").and_then(|v| v.as_str()), Some("127.0.0.1"));
        assert_eq!(value.get("port").and_then(|v| v.as_u64()), Some(9091));
    }

    #[test]
    fn a_blank_announced_name_is_treated_as_not_announced() {
        // A deployment that leaves the instance name unset must keep heartbeating
        // rather than start sending a name the route would refuse to build a row from.
        let sender = sender_without_identity().with_identity(WorkerIdentity {
            worker_name: "   ".to_string(),
            worker_type: String::new(),
            host: None,
            port: None,
        });

        let value = serde_json::to_value(sender.payload("running", None)).expect("payload must serialize");
        let object = value.as_object().expect("payload is a JSON object");

        assert!(!object.contains_key("worker_name"), "a blank name must not be announced");
        assert!(!object.contains_key("worker_type"), "a blank type must not be announced");
    }

    #[test]
    fn with_identity_is_a_builder_that_leaves_the_original_alone() {
        // `with_identity` takes `self` by value; the point of pinning it is that the
        // default (no identity) stays the default for every existing constructor call.
        let plain = sender_without_identity();
        assert_eq!(plain.identity(), &WorkerIdentity::default());

        let announced = sender_without_identity().with_identity(WorkerIdentity {
            worker_name: "sync_worker".to_string(),
            worker_type: "synchrotron".to_string(),
            host: None,
            port: None,
        });
        assert_eq!(announced.identity().worker_name, "sync_worker");
        assert_eq!(announced.identity().worker_type, "synchrotron");
    }
}
