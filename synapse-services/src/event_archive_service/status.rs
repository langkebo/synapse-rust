//! ARCH-04 归档状态与 manifest 只读查询端口（供管理 HTTP 端点使用）。

use serde::Serialize;
use synapse_common::config::{ArchiveBackend, ArchiveConfig};
use synapse_common::current_timestamp_millis;
use synapse_storage::archive::ArchiveManifest;

use super::{ArchiveError, EventArchiveService};

/// 允许用于 manifest 过滤的状态白名单。
pub const VALID_MANIFEST_STATUSES: &[&str] = &["exporting", "exported", "deleting", "deleted", "failed"];

/// 管理端点 `limit` 允许的最大值。
const MAX_MANIFEST_LIMIT: i64 = 200;

/// 归档状态快照（`GET /_synapse/admin/v1/archive/status`）。
#[derive(Debug, Clone, Serialize)]
pub struct ArchiveStatus {
    /// 归档管线是否启用。
    pub enabled: bool,
    /// 是否只统计不导出/删除（dry-run）。
    pub dry_run: bool,
    /// 当前对象存储后端（`local` / `s3`）。
    pub backend: String,
    /// 是否允许管理 HTTP 端点触发归档周期。
    pub http_trigger_enabled: bool,
    /// 按生命周期状态聚合的 manifest 数量。
    pub manifest_counts: ArchiveManifestCounts,
    /// 尚未进入终态（`exporting` / `exported` / `deleting`）的 manifest 数。
    pub pending_manifests: i64,
    /// 最老的未终态 manifest 已持续秒数；空闲时为 0。
    pub lag_seconds: f64,
    /// 失败 manifest 数。
    pub failed_manifests: i64,
}

/// manifest 各状态计数。
#[derive(Debug, Clone, Default, Serialize)]
pub struct ArchiveManifestCounts {
    /// 导出中。
    pub exporting: i64,
    /// 已导出待删除。
    pub exported: i64,
    /// 删除中。
    pub deleting: i64,
    /// 已完成。
    pub deleted: i64,
    /// 失败。
    pub failed: i64,
}

/// manifest 分页结果。
#[derive(Debug, Clone, Serialize)]
pub struct ArchiveManifestPage {
    /// 当前页 manifest（`id DESC`）。
    pub manifests: Vec<ArchiveManifest>,
    /// 过滤条件下的总条数（不受游标影响）。
    pub total: i64,
    /// 下一页游标（上一页最后一条 id）；没有下一页时为 `None`。
    pub next_batch: Option<String>,
}

impl EventArchiveService {
    /// 读取当前配置与 manifest 汇总，组装状态快照。
    pub async fn status(&self, config: &ArchiveConfig) -> Result<ArchiveStatus, ArchiveError> {
        let summary = self.storage.manifest_summary().await?;
        let now_ts = current_timestamp_millis();
        let lag_seconds = summary
            .oldest_active_started_ts
            .map_or(0.0, |started| (now_ts.saturating_sub(started).max(0) as f64) / 1000.0);
        Ok(ArchiveStatus {
            enabled: config.enabled,
            dry_run: config.dry_run,
            backend: match config.backend {
                ArchiveBackend::Local => "local",
                ArchiveBackend::S3 => "s3",
            }
            .to_string(),
            http_trigger_enabled: config.http_trigger_enabled,
            pending_manifests: summary.exporting + summary.exported + summary.deleting,
            failed_manifests: summary.failed,
            lag_seconds,
            manifest_counts: ArchiveManifestCounts {
                exporting: summary.exporting,
                exported: summary.exported,
                deleting: summary.deleting,
                deleted: summary.deleted,
                failed: summary.failed,
            },
        })
    }

    /// 按主键读取单条 manifest。
    pub async fn manifest(&self, id: i64) -> Result<Option<ArchiveManifest>, ArchiveError> {
        Ok(self.storage.manifest_by_id(id).await?)
    }

    /// 按房间/状态过滤并分页列出 manifest。
    pub async fn list_manifests(
        &self,
        room_id: Option<&str>,
        status: Option<&str>,
        from: Option<i64>,
        limit: i64,
    ) -> Result<ArchiveManifestPage, ArchiveError> {
        let limit = limit.clamp(1, MAX_MANIFEST_LIMIT);
        let manifests = self.storage.list_manifests(room_id, status, from, limit).await?;
        let total = self.storage.count_manifests(room_id, status).await?;
        let next_batch = (manifests.len() as i64 >= limit)
            .then(|| manifests.last().map(|manifest| manifest.id.to_string()))
            .flatten();
        Ok(ArchiveManifestPage { manifests, total, next_batch })
    }
}

pub(super) fn batch_limit(config: &ArchiveConfig) -> Result<i64, ArchiveError> {
    if config.batch_size == 0 {
        return Err(ArchiveError::Config("archive.batch_size must be greater than 0".to_string()));
    }
    i64::try_from(config.batch_size).map_err(|_| ArchiveError::Config("archive.batch_size is too large".to_string()))
}

pub(super) fn is_unique_violation(error: &sqlx::Error) -> bool {
    error.as_database_error().is_some_and(|db_error| db_error.is_unique_violation())
}
