//! ERR-03：HTTP pusher 投递失败后的重投后台任务。
//!
//! 队列本身在 `push_delivery_retries`（见 `synapse_storage::push::store_api`），
//! 本轮策略（退避序列、上限、补发）在 [`HttpPusher::retry_due_deliveries`]。
//! 这里只负责"按固定节奏触发"，不持有任何业务状态 —— 队列在库里，进程重启不丢。

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use synapse_common::config::worker::WorkerConfig;

use crate::container::ServiceContainer;
use crate::push::http_pusher::HttpPusher;
use crate::worker::topology_validator::should_run_global_maintenance;

/// 扫描间隔。退避序列最短一档是 30s（见 `PUSH_RETRY_BACKOFF_SECS`），
/// 10s 扫描让补发最多晚一档的 1/3，代价只是一条按索引的 `SELECT`。
const PUSH_RETRY_TICK_SECS: u64 = 10;

/// 按拓扑决定是否在本实例启动重投 worker。
///
/// 只在维护属主实例上启动：多实例同时跑不会重复投递（认领是
/// `DELETE ... RETURNING`），但会让日志噪音翻倍。
pub fn start(container: &ServiceContainer, worker_config: &WorkerConfig) {
    if !should_run_global_maintenance(worker_config) {
        info!("Skipping HTTP push retry worker startup on this worker instance");
        return;
    }
    spawn_http_push_retry_worker(container.rooms.http_pusher.clone(), container.shutdown_token.clone());
}

/// 启动 HTTP pusher 重投 worker。
///
/// 任务随 `shutdown` 取消：`select!` 里取消分支优先，关机时不等待当前一轮扫描结束。
fn spawn_http_push_retry_worker(pusher: Arc<HttpPusher>, shutdown: CancellationToken) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(PUSH_RETRY_TICK_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {
                    debug!("HTTP push retry worker shutting down");
                    break;
                }
                _ = ticker.tick() => {
                    let delivered = pusher.retry_due_deliveries().await;
                    if delivered > 0 {
                        info!(delivered, "Retried pending HTTP push deliveries");
                    }
                }
            }
        }
    })
}
