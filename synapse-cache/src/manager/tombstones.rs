//! 有界墓碑集合：Redis 删除失败后禁止 L2 旧值被读回（INF-04）。

use std::collections::{HashSet, VecDeque};

/// 删除墓碑集合的最大容量（INF-04）。
///
/// Redis 长期不可用时 [`CacheManager::record_delete_outcome`] 会为每个删除失败的 key
/// 打墓碑，而墓碑只在「该键的 L2 旧值被成功覆盖/删除」后摘除。若 Redis 持续故障，
/// 集合会无界增长导致内存泄漏（OOM）。这里设硬上限，超限时按插入顺序（FIFO）淘汰
/// 最早的墓碑——极端长期故障下最多牺牲最旧 tombstone 的精确性，换取内存有界。
///
/// [`CacheManager::record_delete_outcome`]: super::CacheManager::record_delete_outcome
const MAX_TOMBSTONES: usize = 10_000;

/// 有界墓碑集合：`HashSet` 负责 O(1) 判存在，`VecDeque` 记录插入顺序用于 FIFO 淘汰。
///
/// `remove` 惰性删除（仅从 `set` 移除，不重建 `order`）；`insert` 在 `order` 超限时
/// 从队首淘汰并同步从 `set` 移除，因此 `order.len()` 恒 ≤ [`MAX_TOMBSTONES`]，`set`
/// 也相应有界。
#[derive(Debug, Default)]
pub(super) struct Tombstones {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl Tombstones {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn insert(&mut self, key: String) {
        if !self.set.insert(key.clone()) {
            return;
        }
        self.order.push_back(key);
        while self.order.len() > MAX_TOMBSTONES {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }

    pub(super) fn remove(&mut self, key: &str) {
        self.set.remove(key);
    }

    pub(super) fn contains(&self, key: &str) -> bool {
        self.set.contains(key)
    }
}

#[cfg(test)]
mod tests {
    use super::{Tombstones, MAX_TOMBSTONES};

    /// INF-04：墓碑集合必须有上限，且超限时淘汰最旧（FIFO）项，避免 Redis 长期
    /// 故障时无界增长导致 OOM。
    #[test]
    fn tombstones_are_capped_and_evict_oldest_first() {
        let mut tombstones = Tombstones::new();
        for i in 0..(MAX_TOMBSTONES + 250) {
            tombstones.insert(format!("key-{i}"));
        }
        assert_eq!(tombstones.order.len(), MAX_TOMBSTONES, "插入顺序队列不得超过上限");
        assert!(!tombstones.contains("key-0"), "最早的墓碑应被淘汰");
        assert!(tombstones.contains(&format!("key-{}", MAX_TOMBSTONES + 249)), "最新的墓碑必须保留");
    }

    #[test]
    fn removing_a_tombstone_frees_it_for_reinsertion() {
        let mut tombstones = Tombstones::new();
        tombstones.insert("k".to_string());
        assert!(tombstones.contains("k"));
        tombstones.remove("k");
        assert!(!tombstones.contains("k"));
        tombstones.insert("k".to_string());
        assert!(tombstones.contains("k"));
    }
}
