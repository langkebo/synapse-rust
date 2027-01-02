//! Pre-registered Prometheus counters/gauges/histograms exposed by the server.

use crate::burn_metrics::BurnMetrics;
use crate::metrics::{Counter, DynamicCounterTemplate, DynamicGaugeTemplate, Gauge, Histogram, MetricsCollector};
use crate::rtc_metrics::RtcMetricsRecord;
use std::sync::{Arc, OnceLock};

mod custom_metrics;
mod recorders;
mod registration;
#[cfg(test)]
mod tests;

/// Process-wide handle to the single [`ServerMetrics`] instance.
///
/// Needed by code paths that cannot take a constructor dependency on the container:
/// the `sqlx::query` tracing layer (which records `db_query_duration_ms`) and the
/// `From<sqlx::Error> for ApiError` conversion (which records `db_query_errors`).
/// Without it, both would have to be threaded through every call site — see the
/// `check_metric_instrumentation.py` gate for why that is worth avoiding.
static GLOBAL_SERVER_METRICS: OnceLock<Arc<ServerMetrics>> = OnceLock::new();

/// Installs the process-wide [`ServerMetrics`] handle. Idempotent: the first
/// installation wins, later ones are ignored (matching `init_error_metrics`).
pub fn install_global_server_metrics(metrics: Arc<ServerMetrics>) {
    drop(GLOBAL_SERVER_METRICS.set(metrics));
}

/// Returns the process-wide [`ServerMetrics`] handle, if installed yet.
///
/// `None` before startup wiring completes and in most test binaries; callers
/// must treat it as optional (metrics are best-effort and never load-bearing).
pub fn global_server_metrics() -> Option<&'static Arc<ServerMetrics>> {
    GLOBAL_SERVER_METRICS.get()
}

/// `synapse_storage_stream_current_position` 的 `stream` 标签取值。
///
/// 只收录本仓**真有单调位置列、且生产路径会推进**的 stream（数据源见
/// `synapse_storage::stream_positions`）：
///
/// * upstream 的 presence / typing / receipts / account_data / push_rules / e2ee_keys /
///   backfill / federation 在本仓**没有**位置列；
/// * `worker_events.stream_id` 由事件写入路径推进，但**只在 worker 模式**
///   （`worker.enabled`）下启用 ⇒ 单进程部署里该序列恒 0 是**预期**，不是漂移；
/// * `sync_stream_id` 只有 seed 写入（全仓无读/写者）；`device_lists_outbound_pokes`
///   在生产代码里既无 INSERT 也无 SELECT ⇒ **已整表删除**（2026-10-03），不再存在；
/// * `room_ephemeral.stream_id` **不是 stream 位置**：它是按房维度的新鲜度排序键
///   （UPSERT 覆盖，仅用于 `ORDER BY`），服务层从不读取它、也不做游标 ⇒ 永久排除。
///
/// `ALL` 与 storage 侧 SQL 的输出必须逐字一致，由
/// `tests/integration/stream_position_tests.rs` 守卫。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamPosition {
    /// `events.stream_ordering`
    Events,
    /// `to_device_messages.stream_id`
    ToDevice,
    /// `device_lists_stream.stream_id`
    DeviceLists,
    /// `sliding_sync_tokens.pos`
    SlidingSync,
    /// `quarantined_media_changes.stream_id`
    QuarantinedMedia,
    /// `worker_events.stream_id`（worker 模式下由事件写入路径推进）
    WorkerEvents,
}

impl StreamPosition {
    /// 登记表（顺序即 `StreamPosition::ALL` 的声明顺序）。
    pub const ALL: [StreamPosition; 6] = [
        StreamPosition::Events,
        StreamPosition::ToDevice,
        StreamPosition::DeviceLists,
        StreamPosition::SlidingSync,
        StreamPosition::QuarantinedMedia,
        StreamPosition::WorkerEvents,
    ];

    /// `stream` 标签取值。
    pub fn label(self) -> &'static str {
        match self {
            StreamPosition::Events => "events",
            StreamPosition::ToDevice => "to_device",
            StreamPosition::DeviceLists => "device_lists",
            StreamPosition::SlidingSync => "sliding_sync",
            StreamPosition::QuarantinedMedia => "quarantined_media",
            StreamPosition::WorkerEvents => "worker_events",
        }
    }

    /// 由标签取值反查；未登记的标签返回 `None`。
    ///
    /// 调用方对 `None` 应记 warn：那正是"SQL 加了新 stream、指标登记表没跟上"的漂移，
    /// 静默丢弃会让 `/metrics` 少一条序列而无人察觉。
    pub fn from_label(label: &str) -> Option<Self> {
        StreamPosition::ALL.into_iter().find(|stream| stream.label() == label)
    }
}

/// All server-level Prometheus metrics counters/gauges/histograms, wired into `MetricsCollector`.
pub struct ServerMetrics {
    /// Total authentication attempts (labeled by type).
    pub auth_attempts_total: Counter,
    /// Failed authentication attempts (labeled by type).
    pub auth_failures_total: Counter,
    /// Successful authentication attempts (labeled by type).
    pub auth_success_total: Counter,
    /// Total access-token validations.
    pub token_validations_total: Counter,
    /// Token validation failures (signature, expiry, format, etc.).
    pub token_validation_errors: Counter,
    /// PQ hybrid key uploads rejected because a post-quantum algorithm was missing.
    pub pq_hybrid_downgrade_rejections_total: Counter,
    /// Witness STH polls that failed transport, status, validation or storage checks.
    pub key_transparency_gossip_poll_failures_total: Counter,
    /// Split-view observations recorded by the gossip worker.
    pub key_transparency_split_view_observations_total: Counter,
    /// Split-view conflicts confirmed by witness quorum.
    pub key_transparency_split_view_confirmed_total: Counter,
    /// Successful external notary split-view reports.
    pub key_transparency_notary_reports_total: Counter,
    /// Failed external notary split-view reports.
    pub key_transparency_notary_report_errors_total: Counter,
    /// Current local Key Transparency tree size (0 when no head exists).
    pub key_transparency_tree_size: Gauge,

    /// Per-query database duration histogram (ms).
    pub db_query_duration: Histogram,
    /// Currently in-use DB connections.
    pub db_connections_active: Gauge,
    /// Idle DB connections available in the pool.
    pub db_connections_idle: Gauge,
    /// DB query failures.
    pub db_query_errors: Counter,
    /// Per-transaction duration histogram (ms).
    pub db_transaction_duration: Histogram,

    /// Cache lookups that returned a hit (labeled by result).
    pub cache_hits_total: Counter,
    /// Cache lookups that returned a miss (labeled by result).
    pub cache_misses_total: Counter,
    /// Cache entries evicted by capacity or TTL.
    pub cache_evictions_total: Counter,
    /// Cache backend errors (Redis down, timeout, etc.).
    pub cache_errors: Counter,

    /// Outgoing federation requests.
    pub federation_requests_total: Counter,
    /// Federation request duration histogram (ms).
    pub federation_request_duration: Histogram,
    /// Outgoing federation requests that failed at the transport/remote layer.
    ///
    /// Deliberately distinct from [`federation_signature_errors`](Self::federation_signature_errors):
    /// a DNS failure or a remote 503 is not a signature problem, and conflating the two
    /// made the signature counter unusable for alerting.
    pub federation_request_errors_total: Counter,
    /// Successful X-Matrix signature verifications.
    pub federation_signature_verifications: Counter,
    /// Failed signature verifications.
    pub federation_signature_errors: Counter,
    /// Federation requests rejected for replay.
    pub federation_replay_attacks_blocked: Counter,

    /// Total HTTP requests handled.
    pub http_requests_total: Counter,
    /// HTTP request duration histogram (ms).
    pub http_request_duration: Histogram,
    /// HTTP requests that returned 4xx/5xx.
    pub http_request_errors_total: Counter,
    /// Currently in-flight HTTP requests.
    pub http_active_requests: Gauge,

    /// JWT-specific validation failures.
    pub security_jwt_validation_errors: Counter,
    /// Origin validation failures.
    pub security_origin_validation_errors: Counter,
    /// Timestamp validation failures.
    pub security_timestamp_validation_errors: Counter,

    /// Worker pool utilization (0.0-1.0).
    pub pool_utilization: Gauge,
    /// Worker pool health (1=healthy, 0=degraded).
    pub pool_health_status: Gauge,

    // Admin / Global Stats
    /// Total registered users on this server.
    pub total_users: Gauge,
    /// Total rooms on this server.
    pub total_rooms: Gauge,
    /// 每个 stream 的当前位置，标签 `stream`。
    ///
    /// 指标名与上游同名（`synapse_storage_stream_current_position{stream="…"}`），
    /// 标签取值见 [`StreamPosition`]：只登记本仓**真有单调位置列、且生产路径会推进**
    /// 的 stream（数据源 `synapse_storage::stream_positions::get_stream_positions`）。
    ///
    /// 由 `src/server/mod.rs` 的 30s 指标循环周期刷新；此前只有 `events` 一条，且只在
    /// admin `/statistics` 被访问时才更新。
    pub storage_stream_current_position: DynamicGaugeTemplate,

    /// 容量门禁：重点表的大小 / 行数 / 死元组 / autovacuum 次数。
    ///
    /// 指标名 `synapse_db_table_capacity`，标签 `table`（表名）与 `metric`
    /// （`total_bytes` / `live_tuples` / `dead_tuples` / `autovacuum_count`）。
    /// 数据源是 `DatabaseMaintenance::capacity_watchlist()`，由维护任务周期刷新；
    /// 越过 STO-34b 阈值时维护任务同时打 warn 日志。
    pub db_table_capacity: DynamicGaugeTemplate,

    // Dehydrated Device Cleanup Metrics
    /// Dehydrated-device cleanup runs started.
    pub dehydrated_device_cleanup_total: Counter,
    /// Dehydrated devices successfully cleaned up.
    pub dehydrated_device_cleaned_total: Counter,
    /// Dehydrated-device cleanup failures.
    pub dehydrated_device_cleanup_errors_total: Counter,
    /// Dehydrated-device cleanup duration histogram (ms).
    pub dehydrated_device_cleanup_duration: Histogram,

    // Room Operations Metrics
    /// Total room create operations.
    pub room_creates_total: Counter,
    /// Total room join operations.
    pub room_joins_total: Counter,
    /// Total room leave operations.
    pub room_leaves_total: Counter,

    // Push Notification Metrics
    /// Total push notifications attempted.
    pub push_notifications_total: Counter,
    /// Total push notification failures.
    pub push_notification_errors_total: Counter,
    /// Room operation duration histogram (ms).
    pub room_operation_duration: Histogram,

    // Message/Sync Operations Metrics
    /// Total `/sync` requests.
    pub sync_requests_total: Counter,
    /// `/sync` request duration histogram (ms).
    pub sync_duration: Histogram,
    /// Total messages sent (state events and messages).
    pub messages_sent_total: Counter,
    /// Message-send duration histogram (ms).
    pub message_send_duration: Histogram,

    // Presence Operations Metrics
    /// Total presence status updates.
    pub presence_updates_total: Counter,
    /// Presence sync duration histogram (ms).
    pub presence_sync_duration: Histogram,

    // State Group Operations Metrics
    /// Total state-group conflict resolutions.
    pub state_group_resolves_total: Counter,
    /// State-group resolve duration histogram (ms).
    pub state_group_resolve_duration: Histogram,

    // CSRF/Security Metrics
    /// Total CSRF token validations.
    pub csrf_validations_total: Counter,
    /// Failed CSRF token validations.
    pub csrf_validation_failures_total: Counter,

    // Event Notifier Metrics (S-6)
    /// Total Redis subscriber failures in EventNotifier.
    pub event_notifier_subscriber_failures_total: Counter,

    /// 阅后即焚 redaction 指标（拆到 `burn_metrics` 以免本文件继续增长）。
    pub burn: BurnMetrics,

    /// RTC（TURN / 通话 / 会话 / SFU 清理）指标，写入侧见 `synapse-services/src/rtc/metrics.rs`。
    pub rtc: RtcMetricsRecord,

    // ========================================================================
    // NEW CUSTOM METRICS FOR OBSERVABILITY OPTIMIZATION (2026-09-30)
    // Following Phase 1 of prometheus-custom-metrics.md implementation guide
    // ========================================================================

    // Message Delivery Metrics
    /// End-to-end message delivery latency histogram (seconds).
    pub message_delivery_latency: Histogram,
    /// Current message queue depth gauge.
    pub message_queue_depth: Gauge,

    // Room Creation Metrics
    /// Complete room creation process duration histogram (seconds).
    pub room_creation_duration: Histogram,

    // E2EE Handshake Metrics
    /// E2EE handshake/key exchange duration histogram (seconds).
    pub e2ee_handshake_duration: Histogram,

    // Enhanced Operation Metrics (replacing legacy counters with dynamic templates)
    /// Dynamic counter template for unified room operations with granular labels.
    pub room_operations_total: DynamicCounterTemplate,
    /// Dynamic counter template for cache operations with backend/type/result labels.
    pub cache_operations_total: DynamicCounterTemplate,
    /// Write forwarding outcomes, labelled by `stream` and `outcome`.
    ///
    /// `outcome ∈ ok / upstream_error / unreachable / refused` (W-I,
    /// `synapse-web::middleware::write_forwarding`). This is the only signal that
    /// distinguishes "the writer rejected this write" from "the writer was down", and
    /// with `worker.write_forwarding = true` a burst of `unreachable` means every write
    /// on that stream is now failing rather than being executed locally.
    pub worker_write_forward_total: DynamicCounterTemplate,

    // Megolm (E2EE) Metrics — Phase 1 vodozemac migration observability.
    // These cover share/get flows; legacy AES-256-GCM path also uses the
    // same counter names so dashboards do not need to special-case
    // backends during the migration window.
    /// Megolm key-share operations (vodozemac + legacy).
    pub megolm_share_total: Counter,
    /// Total recipients across all megolm shares.
    pub megolm_share_recipients_total: Counter,
    /// Megolm share DB-lookup duration (ms).
    pub megolm_share_db_duration_ms: Histogram,
    /// Megolm share cache-lookup duration (ms).
    pub megolm_share_cache_duration_ms: Histogram,
    /// Megolm share cache failures.
    pub megolm_share_cache_errors_total: Counter,
    /// Megolm share DB failures.
    pub megolm_share_db_errors_total: Counter,
    /// Megolm session key reads.
    pub megolm_session_key_read_total: Counter,
    /// Megolm session key read duration (ms).
    pub megolm_session_key_read_duration_ms: Histogram,

    // Client access (TJG-Client-Proof) metrics
    /// 客户端 Proof 拒绝次数，标签 `mode`（audit/app_only）与 `reason`。
    pub client_access_rejections_total: DynamicCounterTemplate,
    /// 客户端 Proof 校验耗时（ms）。
    pub client_access_proof_verification_duration_ms: Histogram,
    /// 当前 active 状态的客户端安装数。
    pub client_access_active_installations: Gauge,
    /// 应用证明验证服务实际调用次数。
    pub client_access_attestation_verifier_calls_total: Counter,
    /// 应用证明验证结果缓存命中次数。
    pub client_access_attestation_cache_hits_total: Counter,
    /// 应用证明失败次数，标签 `reason`（missing/rejected/network/upstream_status 等）。
    pub client_access_attestation_failures_total: DynamicCounterTemplate,
    /// 客户端绑定冲突次数，标签 `reason`。
    pub client_access_binding_conflicts_total: DynamicCounterTemplate,
    /// 设备密钥 backing 上报次数，标签 `backing`（hardware/os_keystore/software/unknown）。
    pub client_access_key_backing_reports_total: DynamicCounterTemplate,
    /// 指向已从密钥环移除/未知旧 kid 的残留绑定数。
    pub client_access_old_kid_bindings: Gauge,
    /// 过期 Token 绑定清理删除数量。
    pub client_access_binding_cleanup_deleted_total: Counter,
    /// 过期 Token 绑定清理失败次数。
    pub client_access_binding_cleanup_failures_total: Counter,
    /// Token 签名密钥轮换次数，标签 `kind`（normal/emergency）。
    pub client_access_key_rotations_total: DynamicCounterTemplate,
    collector: Arc<MetricsCollector>,
}

/// Discriminator for the three security validation pipelines (JWT, Origin, Timestamp).
#[derive(Debug, Clone, Copy)]
pub enum SecurityValidationType {
    /// JWT/JWT validation failure.
    Jwt,
    /// Origin header validation failure.
    Origin,
    /// Timestamp validation failure.
    Timestamp,
}

#[derive(Debug, Clone)]
/// Snapshot of current counter values for admin/debug endpoints.
pub struct MetricsSummary {
    /// Total auth attempts since startup.
    pub auth_attempts: u64,
    /// Total auth failures.
    pub auth_failures: u64,
    /// Total auth successes.
    pub auth_success: u64,
    /// Total token validations.
    pub token_validations: u64,
    /// Total token validation errors.
    pub token_errors: u64,
    /// Total cache hits.
    pub cache_hits: u64,
    /// Total cache misses.
    pub cache_misses: u64,
    /// Pre-computed cache hit rate (0-1).
    pub cache_hit_rate: f64,
    /// Total outgoing federation requests.
    pub federation_requests: u64,
    /// Total federation request errors.
    pub federation_errors: u64,
    /// Total replay attacks blocked.
    pub replay_attacks_blocked: u64,
    /// Total HTTP requests.
    pub http_requests: u64,
    /// Total HTTP error responses.
    pub http_errors: u64,
    /// Total database query errors.
    pub db_errors: u64,
    /// Total room create operations.
    pub room_creates: u64,
    /// Total room join operations.
    pub room_joins: u64,
    /// Total room leave operations.
    pub room_leaves: u64,
    /// Total `/sync` requests.
    pub sync_requests: u64,
    /// Total messages sent.
    pub messages_sent: u64,
    /// Total presence updates.
    pub presence_updates: u64,
    /// Total state-group conflict resolutions.
    pub state_group_resolves: u64,
    /// Total CSRF token validations.
    pub csrf_validations: u64,
    /// Total failed CSRF validations.
    pub csrf_validation_failures: u64,
    // NEW CUSTOM METRICS (2026-09-30)
    /// Total unified room operations with granular labels.
    pub room_operations_total: u64,
    /// Total cache operations with backend/type/result labels.
    pub cache_operations_total: u64,
}

impl MetricsSummary {
    /// Returns auth success rate as a percentage (0-100), or 0 if no attempts.
    pub fn auth_success_rate(&self) -> f64 {
        if self.auth_attempts == 0 {
            0.0
        } else {
            (self.auth_success as f64 / self.auth_attempts as f64) * 100.0
        }
    }

    /// Returns HTTP error rate as a percentage (0-100), or 0 if no requests.
    pub fn error_rate(&self) -> f64 {
        if self.http_requests == 0 {
            0.0
        } else {
            (self.http_errors as f64 / self.http_requests as f64) * 100.0
        }
    }
}
