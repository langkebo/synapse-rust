//! 阅后即焚的「任务管道」外观。
//!
//! 三个阶段的职责固定、可重复执行（幂等）：
//!
//! 1. [`BurnRedactionPipeline::sweep_expired`]：审计 + 标记 pending 行 + 入队
//!    redaction job。由存储层 `finalize_expired_batch` 在**单事务**内完成；
//!    入队不受 redaction 开关影响，关闭期也不会把到期任务误标 `processed`。
//! 2. [`BurnRedactionPipeline::run_jobs`]：统一 `claim` → 以原作者身份 redact →
//!    推进状态机（`queued → redacting → redacted/failed`，含 stale 回收）。
//! 3. [`BurnRedactionPipeline::purge_media`]：宽限期 + 引用计数，删除不再被引用的媒体。
//!
//! 装配层（`start_burn_processor`）只调用这三个阶段方法，不再关心各阶段内部的
//! 重试、批大小与开关判断。

use std::sync::Arc;

use synapse_common::ApiResult;

use super::BurnAfterReadService;

/// 阅后即焚任务管道：对外的唯一编排入口。
pub struct BurnRedactionPipeline {
    svc: Arc<BurnAfterReadService>,
}

impl BurnRedactionPipeline {
    /// 由服务实例构造管道。
    pub fn new(svc: Arc<BurnAfterReadService>) -> Self {
        Self { svc }
    }

    /// 阶段一：扫描到期登记，审计 + 标记 + 入队（单事务）。返回本轮处理的条数。
    ///
    /// 积压时在同一个 tick 内连续取批（B26）：每批最多 `sweep_batch` 行，
    /// 直到返回不足一批、达到 `sweep_max_rounds`，或另一个实例持有全局锁
    /// （返回 0）为止。这样扫描间隔可放大而不会被单批上限拖住追赶速度。
    pub async fn sweep_expired(&self) -> ApiResult<u64> {
        let batch = self.svc.rollout_config().sweep_batch.max(1) as u64;
        let max_rounds = self.svc.rollout_config().sweep_max_rounds.max(1);
        let mut total = 0u64;
        for _ in 0..max_rounds {
            let processed = self.svc.process_expired_burns().await?.len() as u64;
            total += processed;
            if processed < batch {
                break;
            }
        }
        Ok(total)
    }

    /// 阶段二：认领到期 job 并执行 redaction。返回本轮成功撤回的事件数。
    pub async fn run_jobs(&self) -> ApiResult<u64> {
        Ok(self.svc.process_burn_redactions().await?.len() as u64)
    }

    /// 阶段三：清理宽限期已过的媒体。返回本轮处理的事件数。
    pub async fn purge_media(&self) -> ApiResult<u64> {
        self.svc.purge_burn_media().await
    }
}
