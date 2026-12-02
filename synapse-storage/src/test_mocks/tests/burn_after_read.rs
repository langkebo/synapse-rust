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

    async fn cancel_burn(&self, user_id: &str, room_id: &str, event_id: &str) -> Result<(), sqlx::Error> {
        let mut pending = self.pending.write().await;
        for p in pending.iter_mut() {
            if p.user_id == user_id && p.room_id == room_id && p.event_id == event_id && !p.is_processed {
                p.is_processed = true;
            }
        }
        Ok(())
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

    async fn purge_processed_burns(&self, cutoff_ts: i64) -> Result<u64, sqlx::Error> {
        let mut pending = self.pending.write().await;
        let before = pending.len();
        pending.retain(|p| !((p.is_processed || p.is_dead_letter) && p.delete_ts < cutoff_ts));
        Ok((before - pending.len()) as u64)
    }

    async fn purge_burn_log(&self, cutoff_ts: i64) -> Result<u64, sqlx::Error> {
        let mut logs = self.logs.write().await;
        let before = logs.len();
        logs.retain(|l| l.burned_ts >= cutoff_ts);
        Ok((before - logs.len()) as u64)
    }

    async fn get_expired_burns(&self, now_ms: i64) -> Result<Vec<crate::burn_after_read::BurnPendingRow>, sqlx::Error> {
        Ok(self
            .pending
            .read()
            .await
            .iter()
            .filter(|p| p.delete_ts <= now_ms && !p.is_processed && !p.is_dead_letter)
            .cloned()
            .collect())
    }

    async fn mark_burn_processed(&self, id: i64) -> Result<(), sqlx::Error> {
        let mut pending = self.pending.write().await;
        for p in pending.iter_mut() {
            if p.id == id {
                p.is_processed = true;
            }
        }
        Ok(())
    }

    async fn mark_burn_processed_batch(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        let id_set: std::collections::HashSet<i64> = ids.iter().copied().collect();
        let mut pending = self.pending.write().await;
        for p in pending.iter_mut() {
            if id_set.contains(&p.id) {
                p.is_processed = true;
            }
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
        // B8: 与 PG 实现同口径——先按 room_id 归约到「最新一行」再计数
        // （`ORDER BY updated_ts DESC NULLS LAST, created_ts DESC`），
        // 否则同一房间里每个成员各有一行时会把 `rooms_enabled` 放大。
        let rank = |row: &crate::burn_after_read::BurnSettingsRow| {
            (row.updated_ts.is_some(), row.updated_ts.unwrap_or(i64::MIN), row.created_ts)
        };
        let mut latest_by_room: std::collections::HashMap<&str, &crate::burn_after_read::BurnSettingsRow> =
            std::collections::HashMap::new();
        for ((uid, room_id), row) in settings.iter() {
            if uid != user_id {
                continue;
            }
            match latest_by_room.get(room_id.as_str()) {
                Some(current) if rank(current) >= rank(row) => {}
                _ => {
                    latest_by_room.insert(room_id.as_str(), row);
                }
            }
        }
        Ok(crate::burn_after_read::BurnStatsRow {
            total_burned: logs.iter().filter(|l| l.user_id == user_id).count() as i64,
            total_pending: pending.iter().filter(|p| p.user_id == user_id && !p.is_processed).count() as i64,
            rooms_enabled: latest_by_room.values().filter(|row| row.is_enabled).count() as i64,
        })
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
        for p in pending.iter_mut() {
            if id_set.contains(&p.id) && !p.is_processed {
                p.retry_count += 1;
                p.last_error = Some(last_error.to_string());
            }
        }
        Ok(())
    }

    async fn mark_dead_letter(&self, ids: &[i64]) -> Result<(), sqlx::Error> {
        let id_set: std::collections::HashSet<i64> = ids.iter().copied().collect();
        let mut pending = self.pending.write().await;
        for p in pending.iter_mut() {
            if id_set.contains(&p.id) && !p.is_processed {
                p.is_dead_letter = true;
                if let Some(err) = &p.last_error {
                    p.last_error = Some(format!("{err} [moved to dead-letter]"));
                }
            }
        }
        Ok(())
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

    async fn list_media_purge_due(&self, grace_ms: i64, now_ms: i64, limit: i64) -> Result<Vec<String>, sqlx::Error> {
        let jobs = self.jobs.read().await;
        let registry = self.registry.read().await;
        let mut due = Vec::new();
        for job in jobs.iter() {
            if due.len() as i64 >= limit {
                break;
            }
            let redacted = registry.get(&job.event_id).is_some_and(|row| row.state == "redacted");
            if job.state == "done" && redacted && job.created_at + grace_ms <= now_ms {
                due.push(job.event_id.clone());
            }
        }
        Ok(due)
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
                job.state = "queued".to_string();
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
}

#[cfg(feature = "burn-after-read")]
#[tokio::test]
async fn burn_after_read_settings_round_trip() {
    let store = InMemoryBurnAfterReadStore::new();
    let result = store.get_settings("@alice:example.com", "!room:example.com").await.unwrap();
    assert!(result.is_none());

    let row = store.set_settings("@alice:example.com", "!room:example.com", true, 60_000).await.unwrap();
    assert!(row.is_enabled);
    assert_eq!(row.burn_after_ms, 60_000);

    let fetched = store.get_settings("@alice:example.com", "!room:example.com").await.unwrap().unwrap();
    assert!(fetched.is_enabled);
}

#[cfg(feature = "burn-after-read")]
#[tokio::test]
async fn burn_after_read_room_settings_are_shared_across_members() {
    // D17: the switch is room-level. Alice enables it; Bob, who never wrote a
    // row of his own, must observe the same enabled state.
    let store = InMemoryBurnAfterReadStore::new();
    store.set_settings("@alice:example.com", "!room:example.com", true, 30_000).await.unwrap();

    assert!(store.get_settings("@bob:example.com", "!room:example.com").await.unwrap().is_none());

    let room = store.get_room_settings("!room:example.com").await.unwrap().expect("room settings");
    assert!(room.is_enabled);
    assert_eq!(room.burn_after_ms, 30_000);
    assert_eq!(room.user_id, "@alice:example.com");

    assert!(store.get_room_settings("!other:example.com").await.unwrap().is_none());
}

#[cfg(feature = "burn-after-read")]
#[tokio::test]
async fn burn_after_read_schedule_and_expire() {
    let store = InMemoryBurnAfterReadStore::new();
    let now = current_timestamp_millis();

    store.schedule_burn("@alice:example.com", "!room:example.com", "$ev1", now + 60_000).await.unwrap();
    store.schedule_burn("@alice:example.com", "!room:example.com", "$ev2", now - 60_000).await.unwrap();

    let pending = store.get_pending_burns("@alice:example.com", "!room:example.com").await.unwrap();
    assert_eq!(pending.len(), 2);

    let expired = store.get_expired_burns(now).await.unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].event_id, "$ev2");
}

#[cfg(feature = "burn-after-read")]
#[tokio::test]
async fn burn_after_read_cancel_removes_from_pending() {
    let store = InMemoryBurnAfterReadStore::new();
    let now = current_timestamp_millis();

    store.schedule_burn("@alice:example.com", "!room:example.com", "$ev1", now + 60_000).await.unwrap();

    store.cancel_burn("@alice:example.com", "!room:example.com", "$ev1").await.unwrap();

    let pending = store.get_pending_burns("@alice:example.com", "!room:example.com").await.unwrap();
    assert!(pending.is_empty());
}

#[cfg(feature = "burn-after-read")]
#[tokio::test]
async fn burn_after_read_user_default() {
    let store = InMemoryBurnAfterReadStore::new();
    let result = store.get_user_default("@alice:example.com").await.unwrap();
    assert!(result.is_none());

    store.set_user_default("@alice:example.com", 30_000).await.unwrap();

    let fetched = store.get_user_default("@alice:example.com").await.unwrap().unwrap();
    assert_eq!(fetched.default_burn_ms, 30_000);
}
