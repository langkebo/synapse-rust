//! Worker process entry point.
//!
//! Runs queue, replication, and metrics processing and serves the worker
//! metrics endpoint (`/metrics`), alongside (or instead of) the main homeserver
//! process.

use axum::{extract::State, response::IntoResponse, routing::get, Router};
use lettre::message::Mailbox;
use lettre::{AsyncTransport, Message, Tokio1Executor};
use std::net::SocketAddr;
use std::sync::Arc;
use synapse_rust::common::config::{Config, SmtpConfig};
use synapse_rust::common::BackgroundJob;
use synapse_rust::common::RedisTaskQueue;
use synapse_rust::worker::heartbeat::{
    collect_load_stats, heartbeat_interval, resolve_base_url, resolve_secret, HeartbeatSender, WorkerIdentity,
};
use synapse_rust::worker::topology_validator::{current_instance_worker_type, resolved_current_instance_name};
use synapse_rust::worker::{WorkerLoadStatsUpdate, WorkerRuntimeConfig};
use synapse_storage::event::EventStorage;
use tokio::signal;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct MetricsState {
    queue: Arc<RedisTaskQueue>,
    token: Option<String>,
}

type SmtpMailer = lettre::AsyncSmtpTransport<Tokio1Executor>;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Offline `--validate-topology` (W-B): a worker process reads the same
    // configuration file as the daemon, so the pre-deploy check must be reachable
    // from this binary too. Handled before any connection is opened.
    if synapse_rust::cli::wants_topology_validation(std::env::args()) {
        std::process::exit(synapse_rust::cli::run_offline_topology_check());
    }

    // Daemon mode only: the offline topology check above needs no token secret, but every
    // path that touches access/refresh tokens does (CODE-01b — release builds used to start
    // fine and then panic inside `hash_token` on the first lookup).
    synapse_rust::common::crypto::ensure_token_hash_secret_or_exit("synapse_worker");

    tracing_subscriber::fmt::init();

    let config = Config::load()?;

    // 脱敏：不打印 redis_url（其内嵌明文密码），仅记录 host:port。
    tracing::info!("Connecting to Redis at {}:{}", config.redis.host, config.redis.port);
    let queue = Arc::new(RedisTaskQueue::new(&config.redis)?);

    let db_url = config.database_url();
    tracing::info!("Connecting to Database...");
    let pool = sqlx::PgPool::connect(&db_url).await?;
    let server_name = config.server.name.clone();
    let event_storage = Arc::new(EventStorage::new(&Arc::new(pool), server_name));

    // Build SMTP transport if SMTP is enabled
    let smtp_config = config.smtp.clone();
    let smtp_mailer: Option<Arc<lettre::AsyncSmtpTransport<Tokio1Executor>>> =
        if smtp_config.enabled && !smtp_config.host.is_empty() {
            match build_smtp_mailer(&smtp_config) {
                Ok(mailer) => {
                    tracing::info!(
                        "SMTP enabled: {}:{} (from={}, tls={}, force_tls={})",
                        smtp_config.host,
                        smtp_config.port,
                        smtp_config.from,
                        smtp_config.tls,
                        smtp_config.force_tls
                    );
                    Some(Arc::new(mailer))
                }
                Err(e) => {
                    tracing::error!("Failed to build SMTP transport: {}. Email sending will be disabled.", e);
                    None
                }
            }
        } else {
            tracing::info!("SMTP not configured; email sending disabled");
            None
        };

    // Stable identity across restarts is required for heartbeats to land on the
    // registered worker row; operators set `SYNAPSE_WORKER_ID` (a random id is
    // generated otherwise, matching the previous behaviour).
    let worker_id = std::env::var("SYNAPSE_WORKER_ID")
        .ok()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let consumer_name = format!("worker-{worker_id}");
    let group_name = "synapse_workers";

    tracing::info!("Worker {} started. Joining group {}", consumer_name, group_name);

    let event_storage_clone = event_storage.clone();
    let smtp_mailer_clone = smtp_mailer.clone();
    let smtp_from = smtp_config.from.clone();
    let job_handler = move |job: BackgroundJob| {
        let event_storage = event_storage_clone.clone();
        let smtp_mailer = smtp_mailer_clone.clone();
        let smtp_from = smtp_from.clone();
        async move {
            // 每个 job 都被"消费"了，但**消费 ≠ 做完**。分类见
            // `synapse_common::background_job::WorkerSupport`：Handled 之外的变体都会留下一条
            // `worker_job_without_implementation` 告警，免得"作业完成"的指标与"什么都没做"
            // 看起来一样（NEW-06）。
            if job.worker_support() != synapse_common::background_job::WorkerSupport::Handled {
                tracing::warn!(
                    event = "worker_job_without_implementation",
                    support = ?job.worker_support(),
                    reason = job.worker_support_reason(),
                    "background job consumed without doing the work it advertises"
                );
            }
            match job {
                BackgroundJob::SendEmail { to, subject, body } => {
                    process_send_email_job(smtp_mailer.clone(), &smtp_from, &to, &subject, &body).await
                }
                BackgroundJob::ProcessMedia { file_id } => {
                    // 原来这里 `sleep(500ms)` 之后打 "Thumbnails generated for {id}"，但一张
                    // 缩略图都没生成 —— 真正的生成在 `media_service::get_thumbnail` 的
                    // cache-miss 路径上。保留 info 说明"这个 job 只是预热"，不假装做完（NEW-06）。
                    tracing::info!("[MEDIA] Media job received for {}（缩略图按需懒生成）", file_id);
                    Ok(())
                }
                BackgroundJob::FederationTransaction { txn_id, destination } => {
                    tracing::warn!(
                        event = "worker_job_unimplemented",
                        txn_id = %txn_id,
                        destination = %destination,
                        "收到 FederationTransaction job，但 worker 没有实现联邦发送（仓内也无生产者）；丢弃该 job 而非假装发送成功"
                    );
                    Ok(())
                }
                BackgroundJob::RedactEvent { room_id, event_id, reason } => {
                    tracing::info!("[REDACT] Executing redaction for room {} event {}", room_id, event_id);
                    if let Some(r) = reason {
                        tracing::info!("[REDACT] Reason: {}", r);
                    }

                    if let Err(e) = event_storage.redact_event_content(&event_id, &room_id, None).await {
                        tracing::error!("[REDACT] Failed to redact event {}: {}", event_id, e);
                        return Err(e.to_string());
                    }

                    tracing::info!("[REDACT] Event {} physically redacted/burnt", event_id);
                    Ok(())
                }
                BackgroundJob::DelayedEventProcessing { event_id } => {
                    // 延迟事件由 `room/scheduled_dispatch` 的调度器处理，这一支是冗余的。
                    tracing::info!(
                        "[DELAYED] delayed event {} 由 scheduled_dispatch 处理（worker 不做实事）",
                        event_id
                    );
                    Ok(())
                }
            }
        }
    };

    let queue_clone = queue.clone();
    let group_name_clone = group_name.to_string();
    // W-01: use a CancellationToken so the consume loop can drain the
    // current in-flight job before returning. Previously the worker
    // binary called `handle.abort()` which killed the task mid-handler,
    // leaving the in-flight message ACKed in the log but not in Redis
    // (the XACK never ran) — so the message was stuck in PEL forever
    // (effectively at-most-once).
    let consume_shutdown = CancellationToken::new();
    let consume_shutdown_signal = consume_shutdown.clone();
    let handle = tokio::spawn(async move {
        if let Err(e) =
            queue_clone.consume_loop(&group_name_clone, &consumer_name, job_handler, consume_shutdown_signal).await
        {
            tracing::error!("Worker loop terminated with error: {}", e);
        }
    });

    let metrics_host = std::env::var("SYNAPSE_WORKER_METRICS_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let metrics_port: u16 =
        std::env::var("SYNAPSE_WORKER_METRICS_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(9091);
    let metrics_addr: SocketAddr = format!("{metrics_host}:{metrics_port}").parse()?;
    let metrics_token = std::env::var("SYNAPSE_WORKER_METRICS_TOKEN").ok().filter(|t| !t.is_empty());
    let refuse_unprotected_metrics = !metrics_addr.ip().is_loopback() && metrics_token.is_none();

    let metrics_state = MetricsState { queue: queue.clone(), token: metrics_token.clone() };
    let metrics_app = Router::new().route("/metrics", get(get_metrics)).with_state(metrics_state);

    let metrics_handle = if refuse_unprotected_metrics {
        tracing::error!(
            "Refusing to expose metrics on non-loopback address {} without SYNAPSE_WORKER_METRICS_TOKEN",
            metrics_addr
        );
        None
    } else {
        tracing::info!("Metrics server listening on {}", metrics_addr);
        Some(tokio::spawn(async move {
            match tokio::net::TcpListener::bind(metrics_addr).await {
                Ok(listener) => {
                    if let Err(e) = axum::serve(listener, metrics_app).await {
                        tracing::error!("Metrics server error: {}", e);
                    }
                }
                Err(e) => {
                    tracing::error!("Failed to bind metrics server on {}: {}", metrics_addr, e);
                }
            }
        }))
    };

    let monitor_queue = queue.clone();
    let monitor_queue_for_exit = queue.clone();
    let monitor_shutdown = CancellationToken::new();
    let monitor_shutdown_signal = monitor_shutdown.clone();
    let monitor_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(15));
        loop {
            tokio::select! {
                _ = monitor_shutdown_signal.cancelled() => {
                    tracing::info!("monitor loop exiting on shutdown");
                    break;
                }
                _ = interval.tick() => {
                    match monitor_queue.get_metrics("synapse_workers").await {
                        Ok(metrics) => {
                            if metrics.queue_length > 1000 {
                                tracing::warn!("High Queue Depth: {} tasks pending!", metrics.queue_length);
                            }
                            if metrics.consumer_lag > 500 {
                                tracing::warn!("High Consumer Lag: {} unacknowledged tasks!", metrics.consumer_lag);
                            }
                        }
                        Err(e) => {
                            tracing::error!("Failed to fetch metrics for monitoring: {}", e);
                        }
                    }
                }
            }
        }
    });

    // S4: send heartbeats to the homeserver's worker surface so it persists
    // `load_stats` into `worker_statistics`. The interval is the existing
    // `WorkerRuntimeConfig::heartbeat_interval_ms` (no new interval setting), the
    // target is `SYNAPSE_WORKER_BASE_URL` or the local main listener, and the
    // credential is the same shared secret `replication_http_auth_middleware`
    // checks on the server. A missing/blank secret disables sending with a
    // startup warning — it must never crash the worker.
    let runtime_config = WorkerRuntimeConfig { worker_id: worker_id.clone(), ..Default::default() };
    let heartbeat_interval = heartbeat_interval(runtime_config.heartbeat_interval_ms);
    let heartbeat_secret =
        resolve_secret(config.worker.replication.http.secret.clone().or_else(|| {
            config.worker.replication.http.secret_path.as_ref().and_then(|p| std::fs::read_to_string(p).ok())
        }));
    let heartbeat_shutdown = CancellationToken::new();
    let heartbeat_handle = match heartbeat_secret {
        Some(secret) => {
            let base_url = resolve_base_url(std::env::var("SYNAPSE_WORKER_BASE_URL").ok(), config.server.port);
            // W-G: announce who we are, so the heartbeat can create our registry row.
            // Without this a worker holding only the shared secret can never register
            // (the register route needs an admin token), and `update_worker_status` is a
            // plain UPDATE that quietly changes zero rows — the worker then beats for
            // ever while the topology reports it missing.
            let identity = WorkerIdentity {
                worker_name: resolved_current_instance_name(&config.worker),
                worker_type: current_instance_worker_type(&config.worker).as_str().to_string(),
                host: Some(metrics_host.clone()),
                port: Some(metrics_port),
            };
            tracing::info!(
                worker_name = %identity.worker_name,
                worker_type = %identity.worker_type,
                "Worker self-announcement enabled (W-G)"
            );
            let sender =
                HeartbeatSender::new(base_url, worker_id.clone(), secret, heartbeat_interval).with_identity(identity);
            tracing::info!(
                worker_id = %worker_id,
                interval_ms = heartbeat_interval.as_millis() as u64,
                "Worker heartbeat sender enabled"
            );
            let queue_for_heartbeat = queue.clone();
            let heartbeat_shutdown_signal = heartbeat_shutdown.clone();
            Some(tokio::spawn(sender.run(heartbeat_shutdown_signal, move || {
                let queue = queue_for_heartbeat.clone();
                async move { heartbeat_load_stats(&queue).await }
            })))
        }
        None => {
            tracing::warn!(
                "Worker heartbeat disabled: no usable worker.replication.http secret \
                 (set worker.replication.http.secret / secret_path, or SYNAPSE_WORKER__REPLICATION__HTTP__SECRET)"
            );
            None
        }
    };

    match signal::ctrl_c().await {
        Ok(()) => {
            tracing::info!("Shutdown signal received");
        }
        Err(err) => {
            tracing::error!("Unable to listen for shutdown signal: {}", err);
        }
    }

    // Pre-exit log: capture worker type, queue metrics, and restart count.
    let worker_type = std::env::var("WORKER_TYPE")
        .or_else(|_| std::env::var("WORKER_INSTANCE_NAME"))
        .unwrap_or_else(|_| "unknown".to_string());
    let restart_count = std::env::var("RESTART_COUNT").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    let queue_snapshot = monitor_queue_for_exit.get_metrics("synapse_workers").await;
    match queue_snapshot {
        Ok(m) => {
            tracing::warn!(
                target: "worker_exit",
                worker_type = %worker_type,
                restart_count = %restart_count,
                queue_length = %m.queue_length,
                consumer_lag = %m.consumer_lag,
                "Worker exiting — check container restart policy for crash-loop evidence"
            );
        }
        Err(e) => {
            tracing::warn!(
                target: "worker_exit",
                worker_type = %worker_type,
                restart_count = %restart_count,
                queue_error = %e,
                "Worker exiting — queue metrics unavailable"
            );
        }
    }

    // W-01: graceful shutdown — cancel the consume loop, await it, and
    // only fall back to `abort()` if it fails to exit within a deadline.
    // The previous `handle.abort()` killed the task mid-handler, leaving
    // in-flight jobs ACKed in the log but not in Redis (the XACK never
    // ran) — those messages were stuck in PEL forever. Now: the loop
    // completes the current job, runs the XACK, then exits cleanly.
    let drain_timeout = std::time::Duration::from_secs(30);
    consume_shutdown.cancel();
    monitor_shutdown.cancel();
    // Cancelling before the drain await gives the heartbeat loop time to send its
    // final `stopping` beat (bounded internally) without delaying shutdown.
    heartbeat_shutdown.cancel();
    match tokio::time::timeout(drain_timeout, handle).await {
        Ok(Ok(())) => {
            tracing::info!("consume loop exited cleanly within drain window");
        }
        Ok(Err(join_err)) if join_err.is_cancelled() => {
            tracing::warn!("consume loop was cancelled (already exited)");
        }
        Ok(Err(join_err)) => {
            tracing::error!("consume loop panicked: {join_err}");
        }
        Err(_timeout) => {
            tracing::error!(
                "consume loop did not exit within {:?}; this is unexpected, will exit anyway",
                drain_timeout
            );
        }
    }
    if let Some(h) = metrics_handle {
        h.abort();
    }
    monitor_handle.abort();
    if let Some(h) = heartbeat_handle {
        h.abort();
    }
    tracing::info!("Synapse Worker shut down gracefully");

    Ok(())
}

/// Build the heartbeat `load_stats` payload from the worker's own task queue.
///
/// `queue_depth` is the queue's pending-work count and `active_connections` is the
/// number of consumers currently connected to the worker group — the load metrics
/// with a real, cheap source in this process. On a metrics error the heartbeat still
/// goes out (liveness/status matter) with no queue depth or connection count;
/// [`collect_load_stats`] leaves CPU/memory and the untracked metrics as `None`.
///
/// The same reading feeds the `message_queue_depth` gauge, so the
/// `message_queue_depth > 100` alert is driven by the queue that actually backs
/// message delivery. This runs in the worker process: a single-process
/// deployment (no worker) reports no queue depth rather than a fabricated `0`.
async fn heartbeat_load_stats(queue: &RedisTaskQueue) -> Option<WorkerLoadStatsUpdate> {
    match queue.get_metrics("synapse_workers").await {
        Ok(metrics) => {
            if let Some(server_metrics) = synapse_common::server_metrics::global_server_metrics() {
                server_metrics.set_message_queue_depth(metrics.queue_length as f64);
            }
            let active_consumers = metrics.consumers.len() as u64;
            Some(collect_load_stats(Some(metrics.queue_length), Some(active_consumers)))
        }
        Err(error) => {
            tracing::debug!(%error, "heartbeat: queue metrics unavailable; reporting no queue depth");
            Some(collect_load_stats(None, None))
        }
    }
}

fn build_smtp_mailer(config: &SmtpConfig) -> Result<SmtpMailer, Box<dyn std::error::Error>> {
    // 三档 TLS，对齐上游 Synapse 的 `enable_tls` / `force_tls`：
    // - `tls && force_tls`  → 隐式 TLS（SMTPS，465）：TCP 建连即握手，无明文阶段。
    // - `tls && !force_tls` → STARTTLS（587）：先明文连接再升级。
    // - `!tls`              → 不加密；`force_tls` 在此被忽略。
    //
    // 此前只有前两档的后一种，且是手工 `builder_dangerous(...).tls(Tls::Required(..))`
    // 拼出来的 —— 语义正确但表达迂回；改用 lettre 的 `relay` / `starttls_relay`
    // 让"是否允许明文连接"这件事由库本身保证，而不是靠我们记得传对 Tls 变体。
    let mut builder = if !config.tls {
        lettre::AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&config.host)
    } else if config.force_tls {
        lettre::AsyncSmtpTransport::<Tokio1Executor>::relay(&config.host)?
    } else {
        lettre::AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&config.host)?
    };
    builder = builder.port(config.port);

    if !config.username.is_empty() {
        let credentials =
            lettre::transport::smtp::authentication::Credentials::new(config.username.clone(), config.password.clone());
        builder = builder.credentials(credentials);
    }

    Ok(builder.build())
}

async fn process_send_email_job(
    smtp_mailer: Option<Arc<SmtpMailer>>,
    smtp_from: &str,
    to: &str,
    subject: &str,
    body: &str,
) -> Result<(), String> {
    tracing::info!("[EMAIL] Sending email (recipient masked)");
    tracing::debug!("[EMAIL] Recipient: {}", to);
    tracing::debug!("[EMAIL] Subject: {}", subject);

    let mailer = match smtp_mailer.as_ref() {
        Some(m) => m,
        None => {
            tracing::error!("[EMAIL] SMTP not configured, cannot send email (recipient masked)");
            return Err("SMTP not configured".to_string());
        }
    };

    let from: Mailbox = match smtp_from.parse() {
        Ok(f) => f,
        Err(e) => {
            tracing::error!("[EMAIL] Invalid from address '{}': {}", smtp_from, e);
            return Err(format!("Invalid from address: {}", e));
        }
    };

    let to_mailbox: Mailbox = match to.parse() {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("[EMAIL] Invalid to address (recipient masked): {}", e);
            return Err(format!("Invalid to address: {}", e));
        }
    };

    let email = match Message::builder().from(from).to(to_mailbox).subject(subject.to_string()).body(body.to_string()) {
        Ok(e) => e,
        Err(e) => {
            tracing::error!("[EMAIL] Failed to build email message: {}", e);
            return Err(format!("Failed to build email: {}", e));
        }
    };

    match mailer.send(email).await {
        Ok(_) => {
            tracing::info!("[EMAIL] Sent successfully (recipient masked)");
            Ok(())
        }
        Err(e) => {
            tracing::error!("[EMAIL] Failed to send email (recipient masked): {}", e);
            Err(format!("SMTP send error: {}", e))
        }
    }
}

async fn get_metrics(State(state): State<MetricsState>, headers: axum::http::HeaderMap) -> impl IntoResponse {
    if let Some(token) = &state.token {
        let provided = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Bearer "))
            .unwrap_or_default();
        if provided != token {
            return (axum::http::StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
        }
    }

    match state.queue.get_metrics("synapse_workers").await {
        Ok(metrics) => {
            let mut body = String::new();

            body.push_str("# HELP synapse_worker_queue_length Current length of the job queue\n");
            body.push_str("# TYPE synapse_worker_queue_length gauge\n");
            body.push_str(&format!("synapse_worker_queue_length {}\n", metrics.queue_length));

            body.push_str("# HELP synapse_worker_consumer_lag Total unacknowledged messages\n");
            body.push_str("# TYPE synapse_worker_consumer_lag gauge\n");
            body.push_str(&format!("synapse_worker_consumer_lag {}\n", metrics.consumer_lag));

            body.push_str("# HELP synapse_worker_consumer_pending Pending messages per consumer\n");
            body.push_str("# TYPE synapse_worker_consumer_pending gauge\n");
            for (consumer, pending) in metrics.consumers {
                body.push_str(&format!("synapse_worker_consumer_pending{{consumer=\"{consumer}\"}} {pending}\n"));
            }

            ([(axum::http::header::CONTENT_TYPE, "text/plain; version=0.0.4")], body).into_response()
        }
        Err(e) => {
            tracing::error!("Failed to get metrics: {}", e);
            (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

#[cfg(test)]
mod smtp_smoke_tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    #[test]
    fn test_build_smtp_mailer_with_tls() {
        let config = SmtpConfig {
            enabled: true,
            host: "smtp.example.com".to_string(),
            port: 587,
            from: "noreply@example.com".to_string(),
            username: "user".to_string(),
            password: "pass".to_string(),
            tls: true,
            force_tls: false,
        };
        let result = build_smtp_mailer(&config);
        // TLS parameters for "smtp.example.com" may fail DNS resolution,
        // but the builder should be constructable
        match result {
            Ok(_) => { /* mailer built successfully */ }
            Err(e) => {
                let msg = e.to_string();
                assert!(
                    msg.contains("dns") || msg.contains("TLS") || msg.contains("resolve"),
                    "unexpected error: {msg}"
                );
            }
        }
    }

    /// `force_tls: true` 走隐式 TLS（`relay`），与 STARTTLS（`starttls_relay`）
    /// 是两个不同的 transport 构造路径 —— 只要 builder 能建出来即说明分支可达。
    #[test]
    fn test_build_smtp_mailer_force_tls_uses_implicit_tls() {
        let config = SmtpConfig {
            enabled: true,
            host: "smtp.example.com".to_string(),
            port: 465,
            from: "noreply@example.com".to_string(),
            tls: true,
            force_tls: true,
            ..Default::default()
        };
        match build_smtp_mailer(&config) {
            Ok(_) => {}
            Err(e) => {
                let msg = e.to_string();
                assert!(
                    msg.contains("dns") || msg.contains("TLS") || msg.contains("resolve"),
                    "unexpected error: {msg}"
                );
            }
        }
    }

    #[test]
    fn test_build_smtp_mailer_without_tls() {
        let config = SmtpConfig {
            enabled: true,
            host: "localhost".to_string(),
            port: 25,
            from: "noreply@example.com".to_string(),
            tls: false,
            ..Default::default()
        };
        let result = build_smtp_mailer(&config);
        // No TLS, no credentials — should succeed
        assert!(result.is_ok(), "mailer should build without TLS: {:?}", result.err());
    }

    #[test]
    fn test_build_smtp_mailer_no_credentials() {
        let config = SmtpConfig {
            host: "localhost".to_string(),
            port: 25,
            from: "noreply@example.com".to_string(),
            tls: false,
            ..Default::default()
        };
        let result = build_smtp_mailer(&config);
        assert!(result.is_ok(), "mailer should build without auth credentials");
    }

    #[test]
    fn test_email_job_message_building() {
        // Verify that a valid email message can be constructed
        let from: Mailbox =
            "noreply@example.com".parse().unwrap_or_else(|e| panic!("valid from address parse failed: {e}"));
        let to: Mailbox = "user@example.com".parse().unwrap_or_else(|e| panic!("valid to address parse failed: {e}"));
        let message = Message::builder()
            .from(from)
            .to(to)
            .subject("Test Subject".to_string())
            .body("Test Body".to_string())
            .unwrap_or_else(|e| panic!("message should build: {e}"));
        // Verify message is well-formed
        let formatted = format!("{:?}", message);
        assert!(!formatted.is_empty(), "message debug output should not be empty");
    }

    #[tokio::test]
    async fn test_process_send_email_job_smoke_against_fake_smtp_server() {
        let listener =
            TcpListener::bind("127.0.0.1:0").await.unwrap_or_else(|e| panic!("bind fake smtp listener: {e}"));
        let port = listener.local_addr().unwrap_or_else(|e| panic!("read fake smtp addr: {e}")).port();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap_or_else(|e| panic!("accept smtp client: {e}"));
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            let mut data_mode = false;
            let mut message = String::new();

            writer.write_all(b"220 localhost ESMTP test\r\n").await.unwrap_or_else(|e| panic!("write greeting: {e}"));

            loop {
                line.clear();
                let read = reader.read_line(&mut line).await.unwrap_or_else(|e| panic!("read smtp line: {e}"));
                if read == 0 {
                    break;
                }

                if data_mode {
                    if line == ".\r\n" || line == ".\n" {
                        data_mode = false;
                        writer.write_all(b"250 queued\r\n").await.unwrap_or_else(|e| panic!("ack DATA: {e}"));
                    } else {
                        message.push_str(&line);
                    }
                    continue;
                }

                if line.starts_with("EHLO") || line.starts_with("HELO") {
                    writer
                        .write_all(b"250-localhost\r\n250 PIPELINING\r\n")
                        .await
                        .unwrap_or_else(|e| panic!("reply ehlo: {e}"));
                } else if line.starts_with("MAIL FROM:") || line.starts_with("RCPT TO:") {
                    writer.write_all(b"250 OK\r\n").await.unwrap_or_else(|e| panic!("ack envelope: {e}"));
                } else if line.starts_with("DATA") {
                    data_mode = true;
                    writer
                        .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                        .await
                        .unwrap_or_else(|e| panic!("ack data: {e}"));
                } else if line.starts_with("QUIT") {
                    writer.write_all(b"221 Bye\r\n").await.unwrap_or_else(|e| panic!("ack quit: {e}"));
                    break;
                } else {
                    writer.write_all(b"250 OK\r\n").await.unwrap_or_else(|e| panic!("ack generic: {e}"));
                }
            }

            message
        });

        let config = SmtpConfig {
            enabled: true,
            host: "127.0.0.1".to_string(),
            port,
            from: "noreply@example.com".to_string(),
            tls: false,
            ..Default::default()
        };
        let mailer = Arc::new(build_smtp_mailer(&config).unwrap_or_else(|e| panic!("build fake smtp mailer: {e}")));

        process_send_email_job(Some(mailer), &config.from, "user@example.com", "Smoke Test Subject", "Smoke Test Body")
            .await
            .unwrap_or_else(|e| panic!("smtp send should succeed: {e}"));

        let message = match server.await {
            Ok(message) => message,
            Err(e) => panic!("fake smtp server should finish: {e}"),
        };
        assert!(message.contains("Subject: Smoke Test Subject"), "smtp payload should contain subject");
        assert!(message.contains("Smoke Test Body"), "smtp payload should contain body");
        assert!(message.contains("To: user@example.com"), "smtp payload should contain recipient");
    }
}
