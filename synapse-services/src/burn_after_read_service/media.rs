//! 焚毁事件的媒体清理。
//!
//! Redaction 只移除事件内容，媒体文件仍留在磁盘上。这里在 `media_grace_ms`
//! 宽限期结束后逐个事件清理：只有当没有任何其它事件仍引用同一 `mxc://` 时
//! 才真正删除文件，否则只解除当前事件自己的引用登记。

use super::*;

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

        let due = self
            .storage
            .list_media_purge_due(
                self.rollout_config.media_grace_ms,
                current_timestamp_millis(),
                self.rollout_config.media_purge_batch.max(1),
            )
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to list media purge due", e))?;

        let mut purged = 0u64;
        for event_id in due {
            match self.purge_event_media_outcome(&event_id).await {
                Ok(outcome) if outcome.failed => {
                    // B23：部分文件删除失败不能记 success；登记已保留，下一轮重试。
                    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                        metrics.burn.record_media_purge("failure");
                    }
                    ::tracing::warn!(event_id = %event_id, "焚毁媒体部分删除失败，保留登记待下一轮重试");
                }
                Ok(_) => {
                    purged += 1;
                    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                        metrics.burn.record_media_purge("success");
                    }
                }
                Err(e) => {
                    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                        metrics.burn.record_media_purge("failure");
                    }
                    ::tracing::warn!(error = %e, event_id = %event_id, "焚毁媒体清理失败，下一轮重试");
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
