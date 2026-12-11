//! L1（进程内）缓存的管理与跨实例失效消息处理。

use std::sync::Arc;

use synapse_common::ApiError;

use super::CacheManager;
use crate::invalidation::{CacheInvalidationManager, CacheInvalidationMessage, InvalidationType};
use crate::local::LocalCache;

impl CacheManager {
    /// Starts the background subscription to cross-instance cache invalidation messages.
    pub fn start_invalidation_subscriber(&self) -> Result<(), ApiError> {
        if let Some(im) = &self.invalidation_manager {
            im.start_subscriber()?;
        }
        Ok(())
    }

    /// Returns a reference to the [`CacheInvalidationManager`] if pub/sub is configured.
    pub fn invalidation_manager(&self) -> Option<&Arc<CacheInvalidationManager>> {
        self.invalidation_manager.as_ref()
    }

    /// Returns the configured TTL for local (L1) cache entries.
    pub fn local_cache_ttl(&self) -> std::time::Duration {
        self.local_cache_ttl
    }

    /// Removes a specific key from the local (L1) cache.
    pub fn invalidate_local_key(&self, key: &str) {
        self.local.remove(key);
    }

    /// Returns all local cache keys that start with `prefix`.
    pub fn get_keys_with_prefix(&self, prefix: &str) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        // B2: only scan the instances that can hold a matching key. A key routed
        // to a namespace always carries that namespace's leading segment, so a
        // prefix that diverges from every segment cannot match it.
        if LocalCache::generic_may_match_prefix(prefix) {
            keys.extend(self.local.cache.iter().filter(|(k, _)| k.starts_with(prefix)).map(|(k, _)| k.to_string()));
        }
        for ns_name in LocalCache::namespaces_for_prefix(prefix) {
            if let Some(ns) = self.local.namespaces.get(ns_name) {
                keys.extend(ns.cache.iter().filter(|(k, _)| k.starts_with(prefix)).map(|(k, _)| k.to_string()));
            }
        }
        keys
    }

    /// Retrieves a raw string value from the local (L1) cache.
    pub fn get_local_raw(&self, key: &str) -> Option<String> {
        self.local.get_raw(key)
    }

    /// Removes all local keys matching a glob `pattern`.
    pub fn invalidate_local_pattern(&self, pattern: &str) {
        let matcher = |k: &str| {
            if pattern.contains('*') {
                let prefix = pattern.trim_end_matches('*');
                k.starts_with(prefix)
            } else {
                k.contains(pattern)
            }
        };

        // B2: a trailing-`*` pattern is a pure prefix query, so only the
        // instances that could hold a matching key need scanning. A `contains`
        // pattern (no `*`), or a malformed one with an inner `*` left after
        // trimming, has no usable prefix and falls back to a full scan.
        let narrow_prefix = if pattern.contains('*') {
            let prefix = pattern.trim_end_matches('*');
            if prefix.contains('*') {
                None
            } else {
                Some(prefix)
            }
        } else {
            None
        };

        let scan_generic = match narrow_prefix {
            Some(prefix) => LocalCache::generic_may_match_prefix(prefix),
            None => true,
        };
        if scan_generic {
            let keys_to_remove: Vec<String> =
                self.local.cache.iter().filter(|(k, _)| matcher(k)).map(|(k, _)| k.to_string()).collect();
            for key in keys_to_remove {
                self.local.remove(&key);
            }
        }

        let ns_names: Vec<&'static str> = match narrow_prefix {
            Some(prefix) => LocalCache::namespaces_for_prefix(prefix),
            None => self.local.namespaces.keys().copied().collect(),
        };
        for ns_name in ns_names {
            if let Some(ns) = self.local.namespaces.get(ns_name) {
                let ns_keys: Vec<String> =
                    ns.cache.iter().filter(|(k, _)| matcher(k)).map(|(k, _)| k.to_string()).collect();
                for key in ns_keys {
                    ns.deadlines.write().remove(&key);
                    ns.cache.remove(&key);
                }
            }
        }
    }

    /// Clears the entire local (L1) cache including all namespaces.
    pub fn invalidate_local_all(&self) {
        self.local.cache.invalidate_all();
        // D-2: 同时清空所有命名空间缓存
        for ns in self.local.namespaces.values() {
            ns.cache.invalidate_all();
            ns.deadlines.write().clear();
        }
    }

    /// Broadcasts a cache-invalidation event to all instances via Redis pub/sub.
    pub async fn broadcast_invalidation(&self, key: &str, invalidation_type: InvalidationType) -> Result<(), ApiError> {
        // PERF-08: 本地 L1 同步失效。Redis 订阅端会跳过本实例的自回声
        // （sender_instance == instance_id），不在这里处理本地就永远没人处理，
        // 调用方一旦忘记先删本地，本实例 L1 残留陈旧数据直到 TTL 过期。
        self.handle_invalidation_message(&CacheInvalidationMessage::new(
            key.to_string(),
            invalidation_type,
            String::new(),
        ));
        if let Some(im) = &self.invalidation_manager {
            im.broadcaster()
                .ok_or_else(|| ApiError::internal("Invalidation broadcaster not available"))?
                .broadcast_invalidation(key, invalidation_type)
                .await?;
        }
        Ok(())
    }

    /// Applies a cache-invalidation message to the local L1 cache.
    pub fn handle_invalidation_message(&self, msg: &CacheInvalidationMessage) {
        match msg.invalidation_type {
            InvalidationType::Key => {
                self.local.remove(&msg.key);
            }
            InvalidationType::Pattern => {
                self.invalidate_local_pattern(&msg.key);
            }
            InvalidationType::Prefix => {
                self.invalidate_local_pattern(&msg.key);
            }
            InvalidationType::All => {
                self.local.cache.invalidate_all();
                // D-2: 同时清空所有命名空间缓存
                for ns in self.local.namespaces.values() {
                    ns.cache.invalidate_all();
                    ns.deadlines.write().clear();
                }
            }
        }
    }
}
