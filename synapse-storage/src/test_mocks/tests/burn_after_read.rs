//! InMemoryBurnAfterReadStore 实现与用例（feature = "burn-after-read"）。

#[cfg(feature = "burn-after-read")]
use super::*;

// ── InMemoryBurnAfterReadStore ───────────────────────────────────────

/// The `InMemoryBurnAfterReadStore` struct.
#[cfg(feature = "burn-after-read")]
#[derive(Clone, Default)]
// reason: 内存 fake 的状态容器：`Arc<RwLock<…>>` 的嵌套（复合键 HashMap / Vec 队列）就是该状态本身的形状，没有再抽类型别名的价值
#[allow(clippy::type_complexity)]
pub struct InMemoryBurnAfterReadStore {
    settings: std::sync::Arc<
        tokio::sync::RwLock<std::collections::HashMap<(String, String), crate::burn_after_read::BurnSettingsRow>>,
    >,
    pending: std::sync::Arc<tokio::sync::RwLock<Vec<crate::burn_after_read::BurnPendingRow>>>,
    logs: std::sync::Arc<tokio::sync::RwLock<Vec<crate::burn_after_read::BurnLogRow>>>,
    defaults: std::sync::Arc<
        tokio::sync::RwLock<std::collections::HashMap<String, crate::burn_after_read::BurnUserDefaultsRow>>,
    >,
    registry: std::sync::Arc<
        tokio::sync::RwLock<std::collections::HashMap<String, crate::burn_after_read::BurnEventRegistryRow>>,
    >,
    media: std::sync::Arc<tokio::sync::RwLock<Vec<crate::burn_after_read::BurnMediaRow>>>,
    jobs: std::sync::Arc<tokio::sync::RwLock<Vec<crate::burn_after_read::BurnRedactionJobRow>>>,
    next_id: std::sync::Arc<std::sync::atomic::AtomicI64>,
}

#[cfg(feature = "burn-after-read")]
impl InMemoryBurnAfterReadStore {
    /// See [`new`].
    pub fn new() -> Self {
        Self::default()
    }
}

#[cfg(feature = "burn-after-read")]
#[async_trait::async_trait]
impl crate::burn_after_read::BurnAfterReadStoreApi for InMemoryBurnAfterReadStore {
    async fn get_settings(
        &self,
        user_id: &str,
        room_id: &str,
    ) -> Result<Option<crate::burn_after_read::BurnSettingsRow>, sqlx::Error> {
        Ok(self.settings.read().await.get(&(user_id.to_string(), room_id.to_string())).cloned())
    }

    async fn get_room_settings(
        &self,
        room_id: &str,
    ) -> Result<Option<crate::burn_after_read::BurnSettingsRow>, sqlx::Error> {
        // Mirror the SQL: newest row for the room wins, `user_id` as tie-break.
        Ok(self
            .settings
            .read()
            .await
            .values()
            .filter(|row| row.room_id == room_id)
            .max_by(|a, b| {
                let a_key = (a.updated_ts.unwrap_or(a.created_ts), std::cmp::Reverse(a.user_id.as_str()));
                let b_key = (b.updated_ts.unwrap_or(b.created_ts), std::cmp::Reverse(b.user_id.as_str()));
                a_key.cmp(&b_key)
            })
            .cloned())
    }

    async fn set_settings(
        &self,
        user_id: &str,
        room_id: &str,
        is_enabled: bool,
        burn_after_ms: i64,
    ) -> Result<crate::burn_after_read::BurnSettingsRow, sqlx::Error> {
        let now = current_timestamp_millis();
        let row = crate::burn_after_read::BurnSettingsRow {
            user_id: user_id.to_string(),
            room_id: room_id.to_string(),
            is_enabled,
            burn_after_ms,
            created_ts: now,
            updated_ts: Some(now),
        };
        self.settings.write().await.insert((user_id.to_string(), room_id.to_string()), row.clone());
        Ok(row)
    }

    async fn schedule_burn(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        delete_ts: i64,
    ) -> Result<crate::burn_after_read::BurnPendingRow, sqlx::Error> {
        // Mirror the Postgres upsert: re-scheduling never extends an existing
        // deadline, and `created_ts` is preserved.
        let mut pending = self.pending.write().await;
        if let Some(existing) =
            pending.iter_mut().find(|p| p.user_id == user_id && p.room_id == room_id && p.event_id == event_id)
        {
            existing.delete_ts = existing.delete_ts.min(delete_ts);
            return Ok(existing.clone());
        }

        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let row = crate::burn_after_read::BurnPendingRow {
            id,
            user_id: user_id.to_string(),
            room_id: room_id.to_string(),
            event_id: event_id.to_string(),
            created_ts: current_timestamp_millis(),
            delete_ts,
            is_processed: false,
            retry_count: 0,
            last_error: None,
            is_dead_letter: false,
        };
        pending.push(row.clone());
        Ok(row)
    }

    async fn cancel_burn(&self, user_id: &str, room_id: &str, event_id: &str) -> Result<bool, sqlx::Error> {
        let mut pending = self.pending.write().await;
        let mut cancelled = false;
        for p in pending.iter_mut().filter(|p| p.event_id == event_id) {
            cancelled |= !p.is_processed && p.user_id == user_id && p.room_id == room_id;
            p.is_processed |= p.user_id == user_id && p.room_id == room_id;
        }
        Ok(cancelled)
    }

    async fn get_pending_burns(
        &self,
        user_id: &str,
        room_id: &str,
    ) -> Result<Vec<crate::burn_after_read::BurnPendingRow>, sqlx::Error> {
        Ok(self
            .pending
            .read()
            .await
            .iter()
            .filter(|p| p.user_id == user_id && p.room_id == room_id && !p.is_processed)
            .cloned()
            .collect())
    }

    async fn get_processed_burns(
        &self,
        user_id: &str,
        room_id: &str,
        min_delete_ts: i64,
    ) -> Result<Vec<crate::burn_after_read::BurnPendingRow>, sqlx::Error> {
        let pending = self.pending.read().await;
        let logs = self.logs.read().await;
        Ok(pending
            .iter()
            .filter(|p| {
                p.user_id == user_id
                    && p.room_id == room_id
                    && p.is_processed
                    && p.delete_ts >= min_delete_ts
                    && logs.iter().any(|l| l.user_id == p.user_id && l.event_id == p.event_id)
            })
            .cloned()
            .collect())
    }

    async fn list_burn_readers(&self, event_id: &str) -> Result<Vec<String>, sqlx::Error> {
        // Mirror `SELECT DISTINCT user_id ... WHERE event_id = $1`.
        let pending = self.pending.read().await;
        let mut readers: Vec<String> =
            pending.iter().filter(|p| p.event_id == event_id).map(|p| p.user_id.clone()).collect();
        readers.sort();
        readers.dedup();
        Ok(readers)
    }

    async fn purge_processed_burns(&self, cutoff_ts: i64, _limit: i64) -> Result<u64, sqlx::Error> {
        let mut pending = self.pending.write().await;
        let before = pending.len();
        pending.retain(|p| !((p.is_processed || p.is_dead_letter) && p.delete_ts < cutoff_ts));
        Ok((before - pending.len()) as u64)
    }

    async fn purge_burn_log(&self, cutoff_ts: i64, _limit: i64) -> Result<u64, sqlx::Error> {
        let mut logs = self.logs.write().await;
        let before = logs.len();
        logs.retain(|l| l.burned_ts >= cutoff_ts);
        Ok((before - logs.len()) as u64)
    }

    async fn get_expired_burns(
        &self,
        now_ms: i64,
        limit: i64,
    ) -> Result<Vec<crate::burn_after_read::BurnPendingRow>, sqlx::Error> {
        Ok(self
            .pending
            .read()
            .await
            .iter()
            .filter(|p| p.delete_ts <= now_ms && !p.is_processed && !p.is_dead_letter)
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }

    async fn mark_burn_processed(&self, id: i64) -> Result<(), sqlx::Error> {
        let mut pending = self.pending.write().await;
        for p in pending.iter_mut().filter(|p| p.id == id) {
            p.is_processed = true;
        }
        Ok(())
    }

    async fn mark_burn_processed_batch(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        let id_set: std::collections::HashSet<i64> = ids.iter().copied().collect();
        let mut pending = self.pending.write().await;
        for p in pending.iter_mut().filter(|p| id_set.contains(&p.id)) {
            p.is_processed = true;
        }
        Ok(())
    }

    async fn log_burned_event(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        burned_ts: i64,
    ) -> Result<(), sqlx::Error> {
        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.logs.write().await.push(crate::burn_after_read::BurnLogRow {
            id,
            user_id: user_id.to_string(),
            room_id: room_id.to_string(),
            event_id: event_id.to_string(),
            burned_ts,
        });
        Ok(())
    }

    async fn log_burned_event_batch(&self, entries: &[(String, String, String, i64)]) -> Result<(), sqlx::Error> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut logs = self.logs.write().await;
        for (user_id, room_id, event_id, burned_ts) in entries {
            let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            logs.push(crate::burn_after_read::BurnLogRow {
                id,
                user_id: user_id.clone(),
                room_id: room_id.clone(),
                event_id: event_id.clone(),
                burned_ts: *burned_ts,
            });
        }
        Ok(())
    }

    async fn get_user_stats(&self, user_id: &str) -> Result<crate::burn_after_read::BurnStatsRow, sqlx::Error> {
        let pending = self.pending.read().await;
        let logs = self.logs.read().await;
        let settings = self.settings.read().await;
        Ok(super::burn_after_read_helpers::user_stats(user_id, &pending, &logs, &settings))
    }

    async fn get_user_default(
        &self,
        user_id: &str,
    ) -> Result<Option<crate::burn_after_read::BurnUserDefaultsRow>, sqlx::Error> {
        Ok(self.defaults.read().await.get(user_id).cloned())
    }

    async fn set_user_default(&self, user_id: &str, default_burn_ms: i64) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        self.defaults.write().await.insert(
            user_id.to_string(),
            crate::burn_after_read::BurnUserDefaultsRow {
                user_id: user_id.to_string(),
                default_burn_ms,
                created_ts: now,
                updated_ts: Some(now),
            },
        );
        Ok(())
    }

    async fn increment_retry_count(&self, ids: &[i64], _now_ms: i64, last_error: &str) -> Result<(), sqlx::Error> {
        let id_set: std::collections::HashSet<i64> = ids.iter().copied().collect();
        let mut pending = self.pending.write().await;
        for p in pending.iter_mut().filter(|p| id_set.contains(&p.id) && !p.is_processed) {
            p.retry_count += 1;
            p.last_error = Some(last_error.to_string());
        }
        Ok(())
    }

    async fn mark_dead_letter(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        let id_set: std::collections::HashSet<i64> = ids.iter().copied().collect();
        let mut pending = self.pending.write().await;
        for p in pending.iter_mut().filter(|p| id_set.contains(&p.id) && !p.is_processed) {
            p.is_dead_letter = true;
            if let Some(err) = &p.last_error {
                p.last_error = Some(format!("{err} [moved to dead-letter]"));
            }
        }
        Ok(())
    }

    async fn requeue_dead_letter_burns(&self, _now_ms: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let mut pending = self.pending.write().await;
        let mut replayed = 0u64;
        for p in pending.iter_mut().filter(|p| p.is_dead_letter && !p.is_processed).take(limit.max(0) as usize) {
            p.is_dead_letter = false;
            p.retry_count = 0;
            if let Some(err) = &p.last_error {
                p.last_error = Some(format!("{err} [manual replay]"));
            }
            replayed += 1;
        }
        Ok(replayed)
    }

    async fn list_dead_letter_burns(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        error_contains: Option<&str>,
        after_id: Option<i64>,
    ) -> Result<Vec<crate::burn_after_read::BurnPendingRow>, sqlx::Error> {
        let pending = self.pending.read().await;
        let mut rows: Vec<_> = pending
            .iter()
            .filter(|p| p.is_dead_letter && !p.is_processed)
            .filter(|p| room_id.is_none_or(|room| p.room_id == room))
            .filter(|p| user_id.is_none_or(|user| p.user_id == user))
            .filter(|p| {
                error_contains.is_none_or(|needle| p.last_error.as_deref().is_some_and(|error| error.contains(needle)))
            })
            .filter(|p| after_id.is_none_or(|cursor| p.id > cursor))
            .cloned()
            .collect();
        rows.sort_by_key(|row| row.id);
        rows.truncate(limit.max(0) as usize);
        Ok(rows)
    }

    async fn list_dead_letter_media_events(
        &self,
        limit: i64,
        room_id: Option<&str>,
        user_id: Option<&str>,
        after_created_at: Option<i64>,
        after_event_id: Option<&str>,
    ) -> Result<Vec<String>, sqlx::Error> {
        let registry = self.registry.read().await;
        let mut rows: Vec<_> = registry
            .values()
            .filter(|r| r.state == "media_purge_failed")
            .filter(|r| room_id.is_none_or(|room| r.room_id == room))
            .filter(|r| user_id.is_none_or(|user| r.sender == user))
            .filter(|r| {
                after_created_at
                    .is_none_or(|cursor| (r.created_at, r.event_id.as_str()) > (cursor, after_event_id.unwrap_or("")))
            })
            .collect();
        rows.sort_by(|left, right| {
            left.created_at.cmp(&right.created_at).then_with(|| left.event_id.cmp(&right.event_id))
        });
        Ok(rows.into_iter().take(limit.max(0) as usize).map(|r| r.event_id.clone()).collect())
    }

    async fn requeue_dead_letter_media_events(&self, limit: i64) -> Result<u64, sqlx::Error> {
        let mut registry = self.registry.write().await;
        let mut replayed = 0u64;
        for row in registry.values_mut().filter(|r| r.state == "media_purge_failed").take(limit.max(0) as usize) {
            row.state = "redacted".to_string();
            replayed += 1;
        }
        Ok(replayed)
    }

    async fn register_burn_event(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        ttl_ms: i64,
    ) -> Result<crate::burn_after_read::BurnEventRegistryRow, sqlx::Error> {
        let mut registry = self.registry.write().await;
        if let Some(existing) = registry.get(event_id) {
            return Ok(existing.clone());
        }
        let row = crate::burn_after_read::BurnEventRegistryRow {
            event_id: event_id.to_string(),
            room_id: room_id.to_string(),
            sender: sender.to_string(),
            ttl_ms,
            state: "sent".to_string(),
            created_at: current_timestamp_millis(),
        };
        registry.insert(event_id.to_string(), row.clone());
        Ok(row)
    }

    async fn get_burn_event(
        &self,
        event_id: &str,
    ) -> Result<Option<crate::burn_after_read::BurnEventRegistryRow>, sqlx::Error> {
        Ok(self.registry.read().await.get(event_id).cloned())
    }

    async fn set_burn_event_state(&self, event_id: &str, state: &str) -> Result<(), sqlx::Error> {
        if let Some(row) = self.registry.write().await.get_mut(event_id) {
            row.state = state.to_string();
        }
        Ok(())
    }

    async fn add_burn_media(
        &self,
        event_id: &str,
        url: &str,
        thumbnail_url: Option<&str>,
        uploader: &str,
    ) -> Result<(), sqlx::Error> {
        let mut media = self.media.write().await;
        if media.iter().any(|m| m.event_id == event_id && m.media_url == url) {
            return Ok(());
        }
        media.push(crate::burn_after_read::BurnMediaRow {
            event_id: event_id.to_string(),
            media_url: url.to_string(),
            thumbnail_url: thumbnail_url.map(str::to_string),
            uploader: uploader.to_string(),
            created_at: current_timestamp_millis(),
        });
        Ok(())
    }

    async fn list_burn_media(&self, event_id: &str) -> Result<Vec<crate::burn_after_read::BurnMediaRow>, sqlx::Error> {
        Ok(self.media.read().await.iter().filter(|m| m.event_id == event_id).cloned().collect())
    }

    async fn count_burn_media_refs(&self, url: &str, exclude_event_id: &str) -> Result<i64, sqlx::Error> {
        Ok(self.media.read().await.iter().filter(|m| m.media_url == url && m.event_id != exclude_event_id).count()
            as i64)
    }

    async fn delete_burn_media(&self, event_id: &str) -> Result<(), sqlx::Error> {
        self.media.write().await.retain(|m| m.event_id != event_id);
        Ok(())
    }

    async fn list_media_purge_due(
        &self,
        grace_ms: i64,
        now_ms: i64,
        limit: i64,
        exclude: &[String],
    ) -> Result<Vec<String>, sqlx::Error> {
        let jobs = self.jobs.read().await;
        let registry = self.registry.read().await;
        Ok(super::burn_after_read_helpers::media_purge_due(&jobs, &registry, grace_ms, now_ms, limit, exclude))
    }

    async fn enqueue_redaction_job(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        due_ts: i64,
    ) -> Result<(), sqlx::Error> {
        let mut jobs = self.jobs.write().await;
        if jobs.iter().any(|j| j.event_id == event_id) {
            return Ok(());
        }
        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        jobs.push(crate::burn_after_read::BurnRedactionJobRow {
            id,
            event_id: event_id.to_string(),
            room_id: room_id.to_string(),
            sender: sender.to_string(),
            due_ts,
            retry_count: 0,
            last_error: None,
            state: "queued".to_string(),
            created_at: current_timestamp_millis(),
        });
        Ok(())
    }

    async fn claim_due_redaction_jobs(
        &self,
        now_ms: i64,
        limit: i64,
    ) -> Result<Vec<crate::burn_after_read::BurnRedactionJobRow>, sqlx::Error> {
        let mut jobs = self.jobs.write().await;
        let mut claimed = Vec::new();
        for job in jobs.iter_mut() {
            if claimed.len() as i64 >= limit {
                break;
            }
            if job.state == "queued" && job.due_ts <= now_ms {
                job.state = "redacting".to_string();
                // 认领即刷新 due_ts，崩溃回收据此判断卡在 redacting 的时长。
                job.due_ts = now_ms;
                claimed.push(job.clone());
            }
        }
        Ok(claimed)
    }

    async fn reclaim_stale_redaction_jobs(&self, stale_before_ms: i64) -> Result<u64, sqlx::Error> {
        let mut jobs = self.jobs.write().await;
        let mut reclaimed = 0u64;
        for job in jobs.iter_mut() {
            if job.state == "redacting" && job.due_ts <= stale_before_ms {
                job.retry_count += 1;
                job.state = if job.retry_count >= 5 { "failed" } else { "queued" }.to_string();
                job.last_error.get_or_insert_with(|| "reclaimed after stale redacting".to_string());
                reclaimed += 1;
            }
        }
        Ok(reclaimed)
    }

    async fn finish_redaction_job(&self, id: i64) -> Result<(), sqlx::Error> {
        if let Some(job) = self.jobs.write().await.iter_mut().find(|j| j.id == id) {
            job.state = "done".to_string();
        }
        Ok(())
    }

    async fn fail_redaction_job(&self, id: i64, last_error: &str) -> Result<(), sqlx::Error> {
        if let Some(job) = self.jobs.write().await.iter_mut().find(|j| j.id == id) {
            job.retry_count += 1;
            job.last_error = Some(last_error.to_string());
            job.state = if job.retry_count >= 5 { "failed" } else { "queued" }.to_string();
            // B22：与 Postgres 同口径推进 `due_ts`，避免失败任务被下一轮立刻重选。
            let exponent = job.retry_count.min(crate::burn_after_read::BURN_RETRY_MAX_EXPONENT) as u32;
            let backoff = crate::burn_after_read::BURN_RETRY_BASE_MS
                .saturating_mul(1i64 << exponent)
                .min(crate::burn_after_read::BURN_RETRY_MAX_MS);
            job.due_ts = current_timestamp_millis() + backoff;
        }
        Ok(())
    }

    async fn requeue_failed_redaction_jobs(&self, now_ms: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let mut jobs = self.jobs.write().await;
        let mut replayed = 0u64;
        for job in jobs.iter_mut() {
            if replayed as i64 >= limit {
                break;
            }
            if job.state == "failed" {
                job.state = "queued".to_string();
                job.retry_count = 0;
                job.last_error = Some("manual replay".to_string());
                job.due_ts = now_ms;
                replayed += 1;
            }
        }
        Ok(replayed)
    }

    async fn mark_redaction_job_dry_run(&self, id: i64) -> Result<(), sqlx::Error> {
        if let Some(job) = self.jobs.write().await.iter_mut().find(|j| j.id == id) {
            job.state = "dry_run".to_string();
        }
        Ok(())
    }

    async fn requeue_dry_run_redaction_jobs(&self, now_ms: i64) -> Result<u64, sqlx::Error> {
        let mut jobs = self.jobs.write().await;
        let mut requeued = 0u64;
        for job in jobs.iter_mut() {
            if job.state == "dry_run" {
                job.state = "queued".to_string();
                job.due_ts = now_ms;
                requeued += 1;
            }
        }
        Ok(requeued)
    }
    async fn purge_burn_events(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let (media, mut registry) = (self.media.read().await, self.registry.write().await);
        let victims = super::burn_after_read_helpers::purge_event_victims(&registry, &media, cutoff_ts, limit);
        registry.retain(|event_id, _| !victims.contains(event_id));
        drop((registry, media));
        self.media.write().await.retain(|m| !victims.contains(&m.event_id));
        Ok(victims.len() as u64)
    }

    async fn purge_redaction_jobs(&self, cutoff_ts: i64, limit: i64) -> Result<u64, sqlx::Error> {
        let registry = self.registry.read().await;
        let mut jobs = self.jobs.write().await;
        let before = jobs.len();
        // 保留仍处于 `redacted` 的事件，媒体清理还需要这些 job 定位。
        let victims = super::burn_after_read_helpers::purge_job_ids_to_remove(&registry, &jobs, cutoff_ts, limit);
        jobs.retain(|job| !victims.contains(&job.id));
        Ok((before - jobs.len()) as u64)
    }

    async fn redaction_job_stats(&self) -> Result<crate::burn_after_read::BurnRedactionJobStats, sqlx::Error> {
        let jobs = self.jobs.read().await;
        let mut stats = crate::burn_after_read::BurnRedactionJobStats::default();
        for job in jobs.iter() {
            match job.state.as_str() {
                "queued" => stats.queued += 1,
                "redacting" => stats.redacting += 1,
                "dry_run" => stats.dry_run += 1,
                "done" => stats.done += 1,
                "failed" => stats.failed += 1,
                _ => {}
            }
        }
        Ok(stats)
    }
}
