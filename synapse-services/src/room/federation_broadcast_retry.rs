//! ERR-03：本地事件"签名前/广播中"失败的补偿 worker。
//!
//! 队列在 `federation_outbound_retries`（见
//! [`synapse_storage::federation_outbound`]），入队点是
//! [`super::federation_broadcast::sign_and_broadcast_event`]。这里只负责按固定节奏
//! 认领到期行、重读事件并**重新签名广播**——重签而不是重放缓存，是因为入队时我们
//! 还停在"PDU 都没构建出来"之前，没有任何可重放的字节。
//!
//! 与 [`crate::push::retry_worker`] 同构：库里有队列、进程重启不丢，worker 不持有
//! 业务状态；只多一条"上限到了就放弃"，避免一条确定性失败的事件永远占着表。

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use synapse_common::config::worker::WorkerConfig;
use synapse_common::current_timestamp_millis;
use synapse_storage::federation_outbound::FederationOutboundRetryStorage;

use super::federation_broadcast::{sign_and_broadcast_event, BroadcastContext};
use crate::container::ServiceContainer;
use crate::worker::topology_validator::should_run_global_maintenance;

/// 单轮认领上限。失败事件的量级远小于 push（只有本地写的联邦广播会入队），
/// 50 条足够把一次故障窗口排空，又不会让单轮持锁太久。
const FEDERATION_OUTBOUND_BATCH: i64 = 50;

/// 认领租约。行留在表里等下一轮，租约确保多实例不会同时重投同一事件。
/// 取值需大于一轮扫描的最坏耗时（`BATCH` × 单次签名 + 广播），又小于最短退避。
const FEDERATION_OUTBOUND_LEASE_MS: i64 = 120_000;

/// 重投上限。超过即放弃：`sign_and_broadcast_event` 的失败分支里既有瞬时故障
/// （数据库、密钥未就绪），也有确定性故障（签名实现报错），后者需要一条止损线。
pub(crate) const FEDERATION_OUTBOUND_MAX_RETRIES: i32 = 5;

/// 扫描间隔：最短退避 30s，15s 扫描让补发最多晚半档。
const FEDERATION_OUTBOUND_TICK_SECS: u64 = 15;

/// 按拓扑决定是否在本实例启动补偿 worker（只在维护属主实例上跑）。
pub fn start(container: &ServiceContainer, worker_config: &WorkerConfig) {
    if !should_run_global_maintenance(worker_config) {
        info!("Skipping federation outbound retry worker startup on this worker instance");
        return;
    }

    let retry_store = Arc::new(FederationOutboundRetryStorage::new((**container.rooms.event_writer.pool()).clone()));
    let ctx = BroadcastContext {
        server_name: container.core.server_name.clone(),
        event_reader: container.rooms.event_reader.clone(),
        event_writer: container.rooms.event_writer.clone(),
        key_rotation_manager: Some(Arc::new(container.federation.key_rotation_manager.clone())),
        event_broadcaster: Some(container.core.event_broadcaster.clone()),
        room_storage: container.rooms.room_storage.clone(),
    };

    spawn_federation_outbound_retry_worker(ctx, retry_store, container.shutdown_token.clone());
}

/// 启动补偿 worker；随 `shutdown` 取消（`select!` 里取消分支优先）。
fn spawn_federation_outbound_retry_worker(
    ctx: BroadcastContext,
    retry_store: Arc<FederationOutboundRetryStorage>,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(FEDERATION_OUTBOUND_TICK_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {
                    debug!("Federation outbound retry worker shutting down");
                    break;
                }
                _ = ticker.tick() => {
                    let republished = retry_due_broadcasts(&ctx, &retry_store).await;
                    if republished > 0 {
                        info!(republished, "Re-broadcast events whose federation signing failed earlier");
                    }
                }
            }
        }
    })
}

/// 认领到期行并逐条重投，返回成功补发的事件数。
///
/// 三类结局：
/// * 事件行已不存在 → 删行（本地都没了，重投无意义）；
/// * [`sign_and_broadcast_event`] 返回 `Ok` → 删行。**注意**它还会在"确定性跳过"
///   （图元数据不全、房间版本未知）时返回 `Ok`，这正是我们要的：这类事件重投
///   一万次也是同样结果；
/// * 返回 `Err` → 留行，等租约到期后再试；`retry_count` 超过上限则删行并 warn。
pub(crate) async fn retry_due_broadcasts(
    ctx: &BroadcastContext,
    retry_store: &FederationOutboundRetryStorage,
) -> usize {
    let now = current_timestamp_millis();
    let claimed = match retry_store.claim_due(FEDERATION_OUTBOUND_BATCH, now, now + FEDERATION_OUTBOUND_LEASE_MS).await
    {
        Ok(rows) => rows,
        Err(e) => {
            warn!(error = %e, "Failed to claim due federation outbound retries");
            return 0;
        }
    };

    let mut republished = 0;
    for row in claimed {
        if row.retry_count > FEDERATION_OUTBOUND_MAX_RETRIES {
            warn!(
                event_id = %row.event_id,
                room_id = %row.room_id,
                retry_count = row.retry_count,
                "Giving up re-broadcasting this event after too many federation failures"
            );
            if let Err(e) = retry_store.remove(row.id).await {
                warn!(event_id = %row.event_id, error = %e, "Failed to drop abandoned federation outbound retry");
            }
            continue;
        }

        let event = match ctx.event_reader.get_event(&row.event_id).await {
            Ok(Some(event)) => event,
            Ok(None) => {
                warn!(
                    event_id = %row.event_id,
                    room_id = %row.room_id,
                    "Event no longer exists; dropping federation outbound retry"
                );
                if let Err(e) = retry_store.remove(row.id).await {
                    warn!(event_id = %row.event_id, error = %e, "Failed to drop stale federation outbound retry");
                }
                continue;
            }
            Err(e) => {
                // 读库失败：留着，租约到期后自然重试。
                warn!(event_id = %row.event_id, error = %e, "Failed to load event for federation re-broadcast");
                continue;
            }
        };

        match sign_and_broadcast_event(ctx, &event).await {
            Ok(()) => match retry_store.remove(row.id).await {
                Ok(()) => republished += 1,
                Err(e) => {
                    warn!(event_id = %row.event_id, error = %e, "Failed to drop completed federation outbound retry")
                }
            },
            Err(e) => {
                // 失败分支内部已刷新 `last_error` 与下一次退避时间，这里只记日志。
                warn!(
                    event_id = %row.event_id,
                    room_id = %row.room_id,
                    retry_count = row.retry_count,
                    error = %e,
                    "Federation re-broadcast failed; will retry after backoff"
                );
            }
        }
    }

    republished
}
