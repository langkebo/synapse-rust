//! 焚毁事件的媒体清理。
//!
//! Redaction 只移除事件内容，媒体文件仍留在磁盘上。这里在 `media_grace_ms`
//! 宽限期结束后逐个事件清理：只有当没有任何其它事件仍引用同一 `mxc://` 时
//! 才真正删除文件，否则只解除当前事件自己的引用登记。

use super::*;

/// 媒体退避表（进程内存）的容量上限（B33）。
///
/// 退避表只为「下一轮再试」服务，不能随失败事件无限增长。达到上限后，新失败
/// 的事件直接转 `media_purge_failed` 死信（登记表终态，保留期内可人工补偿），
/// 而不是继续往内存里塞条目。
const MEDIA_RETRY_MAX_ENTRIES: usize = 10_000;

/// 单次媒体清理的结果。
///
/// B23：文件是逐个删除的，一次事件里可能「删掉了一部分、另一部分失败」。
/// 只用一个 `bool` 无法区分「已删」与「部分失败」，调用方就会把部分失败也
/// 记成 `success`，失败的文件再也没人盯。这里把两个维度分开表达。
#[derive(Debug, Clone, Copy, Default)]
struct MediaPurgeOutcome {
    /// 至少删除成功了一个文件。
    deleted: bool,
    /// 有文件删除失败，登记已保留，下一轮重试。
    failed: bool,
}

impl BurnAfterReadService {
    /// 第 `attempts` 次连续失败后的退避间隔（毫秒）。
    ///
    /// `base` / `max` / 指数上限来自 [`BurnRolloutConfig`]（B26），默认
    /// 5s / 600s / 10，即 5s / 10s / 20s … 指数增长并封顶。
    pub(super) fn media_retry_backoff_ms(&self, attempts: u32) -> i64 {
        let exponent = attempts.saturating_sub(1).min(self.rollout_config.media_retry_max_exponent);
        self.rollout_config
            .media_retry_base_ms
            .saturating_mul(1i64 << exponent)
            .min(self.rollout_config.media_retry_max_ms)
    }

    /// 仍在退避窗口内的 `event_id`，交给 `list_media_purge_due` 排除。
    fn media_retry_excluded(&self, now_ms: i64) -> Vec<String> {
        let guard = self.media_retry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.iter().filter(|(_, state)| state.next_attempt_ts > now_ms).map(|(id, _)| id.clone()).collect()
    }

    /// 记录一次媒体清理失败并写入退避窗口。
    ///
    /// B33：退避表是进程内存结构，必须有上限；容量耗尽时把新失败事件写成
    /// `media_purge_failed` 死信，避免无界增长，也让漏删有据可查。
    async fn record_media_retry_failure(&self, event_id: &str, now_ms: i64) {
        self.record_media_retry_failure_with_cap(event_id, now_ms, MEDIA_RETRY_MAX_ENTRIES).await;
    }

    pub(super) async fn record_media_retry_failure_with_cap(&self, event_id: &str, now_ms: i64, cap: usize) {
        let mut backoff = None;
        {
            let mut guard = self.media_retry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            // 先清掉已过退避窗口的条目：它们下一轮本来就会被重新扫描，
            // 不应长期占用容量。
            guard.retain(|_, state| state.next_attempt_ts > now_ms);
            if !guard.contains_key(event_id) && guard.len() >= cap {
                // 容量耗尽：不插入，落到下面的死信分支。
            } else {
                let attempts = guard.get(event_id).map_or(1, |state| state.attempts.saturating_add(1));
                let backoff_ms = self.media_retry_backoff_ms(attempts);
                // B42：退避表只存在于进程内存，重启后同一批失败事件会拿到
                // 相同的 `next_attempt_ts`，下一轮集中撞击媒体存储。按
                // `event_id` 做确定性抖动（0..=backoff/4）打散重启后的重试，
                // 又不引入随机源，便于复现。
                let jitter_ms = media_retry_jitter_ms(event_id, backoff_ms);
                guard.insert(
                    event_id.to_owned(),
                    MediaRetryState {
                        attempts,
                        next_attempt_ts: now_ms.saturating_add(backoff_ms).saturating_add(jitter_ms),
                    },
                );
                backoff = Some((attempts, backoff_ms, jitter_ms));
            }
        }

        if let Some((attempts, backoff_ms, jitter_ms)) = backoff {
            ::tracing::warn!(event_id, attempts, backoff_ms, jitter_ms, "焚毁媒体清理失败，进入指数退避");
            return;
        }

        ::tracing::error!(event_id, cap, "焚毁媒体退避表已达容量上限，转 media_purge_failed 死信");
        if let Err(e) = self.storage.set_burn_event_state(event_id, "media_purge_failed").await {
            ::tracing::error!(error = %e, event_id, "无法写入媒体清理死信状态，下一轮仍会重试");
        }
    }

    /// 媒体清理成功（或已无媒体）后清除退避记录。
    fn clear_media_retry(&self, event_id: &str) {
        let mut guard = self.media_retry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(event_id);
    }

    /// 清理 `event_id` 登记的媒体引用，返回是否真的删除了文件。
    ///
    /// 无论文件是否被删除，只要处理过程中没有错误，都会移除本事件的媒体登记
    /// 并把登记表状态推进到 `media_purged`：其它事件仍引用同一 URL 时，文件
    /// 保留给它们，但本事件不会再被重复扫描。
    ///
    /// 需要区分「部分失败」时用 [`Self::purge_event_media_outcome`]。
    pub async fn purge_event_media(&self, event_id: &str) -> ApiResult<bool> {
        Ok(self.purge_event_media_outcome(event_id).await?.deleted)
    }

    /// B23：与 [`Self::purge_event_media`] 相同，但把「删除成功」与「部分失败」
    /// 分别返回，供后台循环正确记录指标与决定是否重试。
    async fn purge_event_media_outcome(&self, event_id: &str) -> ApiResult<MediaPurgeOutcome> {
        let Some(deleter) = self.media_deleter.as_ref() else {
            ::tracing::warn!(event_id, "媒体清理端口未注入，跳过");
            return Ok(MediaPurgeOutcome::default());
        };

        let rows = self
            .storage
            .list_burn_media(event_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to list burn media", e))?;

        if rows.is_empty() {
            self.mark_media_purged(event_id).await;
            return Ok(MediaPurgeOutcome::default());
        }

        let mut outcome = MediaPurgeOutcome::default();
        for row in &rows {
            // B6：缩略图同样是本事件引用的媒体文件，必须和主媒体一起统计引用
            // 并清理，否则缩略图会永久残留。去重避免 thumbnail 与主媒体相同。
            let mut urls = vec![row.media_url.as_str()];
            if let Some(thumbnail) = row.thumbnail_url.as_deref() {
                if thumbnail != row.media_url.as_str() {
                    urls.push(thumbnail);
                }
            }

            for url in urls {
                let refs =
                    self.storage.count_burn_media_refs(url, event_id).await.map_err(|e| {
                        synapse_common::ApiError::internal_with_cause("Failed to count burn media refs", e)
                    })?;
                if refs > 0 {
                    // 其它事件还在引用：文件留给它们，仅解除本事件的登记。
                    continue;
                }

                match deleter.delete_media_if_unreferenced(url, &row.uploader).await {
                    Ok(true) => outcome.deleted = true,
                    Ok(false) => {}
                    Err(e) => {
                        // 保留登记，下一轮重试，避免一次瞬时失败就永久漏删。
                        outcome.failed = true;
                        ::tracing::warn!(error = %e, event_id, media_url = %url, "焚毁媒体删除失败，保留登记待下一轮重试");
                    }
                }
            }
        }

        if outcome.failed {
            return Ok(outcome);
        }

        self.storage
            .delete_burn_media(event_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to delete burn media rows", e))?;
        self.mark_media_purged(event_id).await;

        Ok(outcome)
    }

    /// 扫描宽限期已过的已撤回事件，逐个清理媒体。返回本轮处理的事件数。
    pub async fn purge_burn_media(&self) -> ApiResult<u64> {
        if self.media_deleter.is_none() {
            return Ok(0);
        }

        let now_ms = current_timestamp_millis();
        // 把仍在退避窗口内的事件从查询里排除：避免它们按 `created_at` 排序
        // 长期占据 LIMIT 头部，让后面本来能清成功的事件拿不到执行机会。
        let excluded = self.media_retry_excluded(now_ms);
        let due = self
            .storage
            .list_media_purge_due(
                self.rollout_config.media_grace_ms,
                now_ms,
                self.rollout_config.media_purge_batch.max(1),
                &excluded,
            )
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to list media purge due", e))?;

        let mut purged = 0u64;
        for event_id in due {
            match self.purge_event_media_outcome(&event_id).await {
                Ok(outcome) if outcome.failed => {
                    // B23：部分文件删除失败不能记 success；登记已保留，退避后再试。
                    self.record_media_retry_failure(&event_id, now_ms).await;
                    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                        metrics.burn.record_media_purge("failure");
                    }
                }
                Ok(_) => {
                    self.clear_media_retry(&event_id);
                    purged += 1;
                    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                        metrics.burn.record_media_purge("success");
                    }
                }
                Err(e) => {
                    self.record_media_retry_failure(&event_id, now_ms).await;
                    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                        metrics.burn.record_media_purge("failure");
                    }
                    ::tracing::warn!(error = %e, event_id = %event_id, "焚毁媒体清理失败，退避后重试");
                }
            }
        }

        Ok(purged)
    }

    async fn mark_media_purged(&self, event_id: &str) {
        if let Err(e) = self.storage.set_burn_event_state(event_id, "media_purged").await {
            ::tracing::warn!(error = %e, event_id, "无法把焚毁登记表推进到 media_purged");
        }
    }
}

/// B42：媒体清理退避的确定性抖动，范围 `0..=backoff_ms / 4`。
///
/// 用 FNV-1a 对 `event_id` 取哈希而不是随机数：同一事件在任意实例、任意
/// 时刻都得到相同抖动，重启后不会同步重试，也便于在测试与排障中复现。
pub(super) fn media_retry_jitter_ms(event_id: &str, backoff_ms: i64) -> i64 {
    if backoff_ms <= 1 {
        return 0;
    }

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in event_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }

    let span = (backoff_ms / 4).max(1) as u64;
    (hash % (span + 1)) as i64
}
