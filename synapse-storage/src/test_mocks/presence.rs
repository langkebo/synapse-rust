use super::*;
use crate::presence::PresenceStoreApi;
use std::sync::atomic::{AtomicBool, Ordering};
use synapse_common::current_timestamp_millis;

/// In-memory presence snapshot: `(presence, status_msg, last_active_ts)`.
type PresenceSnapshot = (String, Option<String>, Option<i64>);

/// In-memory presence store for testing [`PresenceService`] and
/// [`FriendRoomService`] without a real PostgreSQL pool.
///
/// Stores presence snapshots in a `HashMap<user_id, PresenceSnapshot>`
/// and subscriptions in a `Vec<(subscriber, target)>`.
///
/// Ref: TDD落地执行清单 §8.3 ARC-12a (Problem #6 Trait 采纳补齐)
#[derive(Clone, Default)]
pub struct InMemoryPresenceStore {
    presences: Arc<tokio::sync::RwLock<HashMap<String, PresenceSnapshot>>>,
    subscriptions: Arc<tokio::sync::RwLock<Vec<(String, String)>>>,
    fail_snapshots: Arc<AtomicBool>,
    fail_subscriptions: Arc<AtomicBool>,
}

impl InMemoryPresenceStore {
    /// See [`new`].
    pub fn new() -> Self {
        Self::default()
    }

    /// 3-R1 failure injection: make `get_presence_snapshots` return an error.
    pub fn fail_snapshots(&self) {
        self.fail_snapshots.store(true, Ordering::Relaxed);
    }

    /// 3-R2 failure injection: make `get_subscriptions` return an error.
    pub fn fail_subscriptions(&self) {
        self.fail_subscriptions.store(true, Ordering::Relaxed);
    }
}

#[async_trait::async_trait]
impl PresenceStoreApi for InMemoryPresenceStore {
    // reason: 内存替身没有真实连接池；调用即 panic 才能 fail-loud，而不是静默返回无效池
    #[allow(clippy::unimplemented)]
    fn pool(&self) -> &Arc<sqlx::PgPool> {
        unimplemented!("InMemoryPresenceStore has no database pool")
    }

    async fn set_presence(&self, user_id: &str, presence: &str, status_msg: Option<&str>) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        self.presences
            .write()
            .await
            .insert(user_id.to_string(), (presence.to_string(), status_msg.map(|s| s.to_string()), Some(now)));
        Ok(())
    }

    async fn set_presence_batch(&self, entries: &[(String, String, Option<String>)]) -> Result<(), sqlx::Error> {
        let now = current_timestamp_millis();
        let mut map = self.presences.write().await;
        for (uid, presence, status_msg) in entries {
            map.insert(uid.clone(), (presence.clone(), status_msg.clone(), Some(now)));
        }
        Ok(())
    }

    async fn get_presences(
        &self,
        user_ids: &[String],
    ) -> Result<HashMap<String, (String, Option<String>)>, sqlx::Error> {
        let map = self.presences.read().await;
        let mut result = HashMap::new();
        for user_id in user_ids {
            if let Some((presence, status_msg, _)) = map.get(user_id) {
                result.insert(user_id.clone(), (presence.clone(), status_msg.clone()));
            }
        }
        Ok(result)
    }

    async fn get_presence_with_meta(
        &self,
        user_id: &str,
    ) -> Result<Option<(String, Option<String>, Option<i64>)>, sqlx::Error> {
        Ok(self.presences.read().await.get(user_id).cloned())
    }

    async fn remove_subscription(&self, subscriber_id: &str, target_id: &str) -> Result<(), sqlx::Error> {
        self.subscriptions.write().await.retain(|(s, t)| !(*s == subscriber_id && *t == target_id));
        Ok(())
    }

    async fn add_subscription(&self, subscriber_id: &str, target_id: &str) -> Result<(), sqlx::Error> {
        let mut subs = self.subscriptions.write().await;
        let entry = (subscriber_id.to_string(), target_id.to_string());
        if !subs.contains(&entry) {
            subs.push(entry);
        }
        Ok(())
    }

    async fn get_subscriptions(&self, subscriber_id: &str) -> Result<Vec<String>, sqlx::Error> {
        if self.fail_subscriptions.load(Ordering::Relaxed) {
            return Err(sqlx::Error::Protocol("injected subscription failure".to_string()));
        }
        Ok(self.subscriptions.read().await.iter().filter(|(s, _)| s == subscriber_id).map(|(_, t)| t.clone()).collect())
    }

    async fn get_subscribers(&self, target_id: &str) -> Result<Vec<String>, sqlx::Error> {
        Ok(self.subscriptions.read().await.iter().filter(|(_, t)| t == target_id).map(|(s, _)| s.clone()).collect())
    }

    async fn get_presence_batch_with_meta(
        &self,
        user_ids: &[String],
    ) -> Result<Vec<(String, String, Option<String>, Option<i64>)>, sqlx::Error> {
        let map = self.presences.read().await;
        let mut results = Vec::new();
        for user_id in user_ids {
            if let Some((presence, status_msg, last_active_ts)) = map.get(user_id) {
                results.push((user_id.clone(), presence.clone(), status_msg.clone(), *last_active_ts));
            }
        }
        Ok(results)
    }

    async fn get_presence_snapshots(
        &self,
        user_ids: &[String],
    ) -> Result<HashMap<String, crate::presence::PresenceSnapshot>, sqlx::Error> {
        if self.fail_snapshots.load(Ordering::Relaxed) {
            return Err(sqlx::Error::Protocol("injected snapshot failure".to_string()));
        }
        let map = self.presences.read().await;
        let mut result = HashMap::new();
        for user_id in user_ids {
            if let Some((presence, status_msg, last_active_ts)) = map.get(user_id) {
                result.insert(
                    user_id.clone(),
                    crate::presence::PresenceSnapshot {
                        user_id: user_id.clone(),
                        presence: presence.clone(),
                        status_msg: status_msg.clone(),
                        last_active_ts: *last_active_ts,
                    },
                );
            }
        }
        Ok(result)
    }

    async fn set_typing(&self, _room_id: &str, _user_id: &str, _typing: bool) -> Result<(), sqlx::Error> {
        Ok(())
    }
}
