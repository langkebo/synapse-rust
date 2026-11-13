use super::models::{FriendListEntry, FriendListRequest, FriendRoomService};
use super::sharding::{shard_for_user_id, shard_to_state_key};
use serde_json::{json, Value};
use std::cmp::Ordering;

pub(crate) fn merge_friend_list_shards(shards: &[(String, Value)]) -> Value {
    if shards.is_empty() {
        return json!({ "friends": [], "version": 1 });
    }
    let mut all_friends: Vec<Value> = Vec::new();
    // W5 分片迁移期同一个好友可能同时留在 legacy `""` 通道和字母 shard 中：
    // 直接 extend 会让 `/friends` 返回重复项，`total` 与 cursor 分页偏移一并失真。
    // 按 `user_id` 去重并保留首次出现（shards 按 state_key 字典序，`""` 排最前，
    // 因此 legacy 里的旧条目胜出）。
    let mut seen_friend_ids: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut max_version: i64 = 0;
    for (_state_key, content) in shards {
        if let Some(arr) = content.get("friends").and_then(|f| f.as_array()) {
            for friend in arr {
                match friend.get("user_id").and_then(|u| u.as_str()) {
                    Some(friend_id) if !seen_friend_ids.insert(friend_id) => continue,
                    _ => all_friends.push(friend.clone()),
                }
            }
        }
        if let Some(v) = content.get("version").and_then(|x| x.as_i64()) {
            if v > max_version {
                max_version = v;
            }
        }
    }
    // v4 老 data 可能 version=1 默认；空 shards 返回 1；这里至少 1 起步避免 0
    if max_version < 1 {
        max_version = 1;
    }
    json!({ "friends": all_friends, "version": max_version })
}

/// 读取「用于更新的好友列表 shard」，兼容 v4 legacy 数据（W5 sharding）。
///
/// v5 好友按 `shard_for_user_id(friend_id)` 路由到对应 `state_key` 的 shard；
/// 但 v4 时代的好友全写在 `state_key=""` 遗留通道，W5 不主动迁移。因此只有
/// 当 legacy `""` 通道里**确实存在**该 friend 时才回退就地写回；否则说明这是
/// 一个新好友，必须新建/写入目标 shard（否则分片永远不生效）。
///
/// 返回 `(effective_state_key, content)`，调用方修改后写回 `effective_state_key` 即可
/// （新增好友写目标 shard；遗留好友就地写回 `""`，保持 no-migration 语义）。
///
/// ⚠️ `m.friends.list` 是**整条 state event 覆盖**语义：目标 shard 已存在时，
/// 即使其中暂不含该 friend，也必须返回其已有内容供调用方追加。若从空列表
/// 起步，同首字母（同 shard）的其他好友会被整条覆盖而静默丢失（B2）。
pub(crate) async fn read_friend_shard_for_update(
    storage: &synapse_storage::friend_room::FriendRoomStorage,
    room_id: &str,
    friend_id: &str,
) -> Result<(String, serde_json::Value), sqlx::Error> {
    let target = shard_to_state_key(shard_for_user_id(friend_id));
    // 先保留目标 shard 的现有内容：后面判定为「新增好友」时要基于它追加。
    let target_content = storage.get_friend_list_shard(room_id, &target).await?;
    if let Some(content) = target_content.as_ref() {
        if shard_contains_friend(content, friend_id) {
            return Ok((target, content.clone()));
        }
    }
    // v4 legacy 回退：只有升级前的老好友可能仍在 state_key=""。
    // 建房时就写了 `""` 空列表，所以该 shard 恒存在 —— 必须校验其中是否
    // 真的含该 friend，否则新好友会被一路写回 legacy，W5 分片永不生效。
    if let Some(content) = storage.get_friend_list_shard(room_id, "").await? {
        if shard_contains_friend(&content, friend_id) {
            return Ok(("".to_string(), content));
        }
    }
    // 既不在目标 shard 也不在 legacy：有旧 shard 内容就基于旧内容追加，
    // 只有 shard 不存在时才从空列表起步。
    Ok((target, target_content.unwrap_or_else(|| json!({ "friends": [], "version": 1 }))))
}

/// 判断 shard content 的 `friends` 数组里是否已含该 friend。
fn shard_contains_friend(content: &serde_json::Value, friend_id: &str) -> bool {
    content
        .get("friends")
        .and_then(|f| f.as_array())
        .map(|arr| arr.iter().any(|f| f.get("user_id").and_then(|u| u.as_str()) == Some(friend_id)))
        .unwrap_or(false)
}

/// W6: cursor 翻页起点解析。
///
/// 输入：`items` 已排序的好友数组（cursor 翻页的目标数组）、
/// `request.from`（可选 cursor）和 `sort_by`。
/// 输出：`start_index: usize` —— cursor 翻页应跳过的 entry 数（unbounded 即 total）。
///
/// 算法：
/// 1. cursor 为 None → 用 `request.offset`（如有）或 0
/// 2. cursor 为 Some → 用 `partition_point` 二分查找首个
///    `compare_friend_entry_to_cursor(item, cursor) == Greater` 的位置（O(log n)）
///
/// W3 review 留下的 TODO 4 原本建议"二级缓存"消除 O(n) scan，但仔细分析后
/// `compare_friend_entry_to_cursor` 按 sort_by 决定的排序键是全序关系（`compare`
/// 走 Ord），`partition_point` 标准库二分天然成立：
/// - O(log n) vs 之前 O(n)：1000 好友 ~10 次比较 vs ~1000 次
/// - 0 cache 复杂度：不需要写回、不需要失效策略、不需要 Redis 反序列化额外字段
/// - cursor 数量无关：不像 cache 那样需要担心 BTreeMap 大小
///
/// `compare_friend_entry_to_cursor` 现有 `Greater` 含义"item 在 cursor 之后"，
/// 与本函数语义"返回比 cursor 严格更大（或靠后）的所有 entry"一致。
/// 谓词取反 `!= Greater` 等价于"≤ cursor"，partition_point 返回首个 true 位置
/// 即"第一个 > cursor"。
pub(crate) fn resolve_cursor_start_index(items: &[FriendListEntry], request: &FriendListRequest) -> usize {
    let Some(cursor) = request.from.as_ref() else {
        return request.offset.unwrap_or(0).min(items.len());
    };
    items.partition_point(|item| {
        FriendRoomService::compare_friend_entry_to_cursor(item, cursor, &request.sort_by) != Ordering::Greater
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn friend(user_id: &str, display_name: &str) -> Value {
        json!({ "user_id": user_id, "display_name": display_name })
    }

    #[test]
    fn merge_drops_the_same_friend_duplicated_across_legacy_and_letter_shards() {
        let shards = vec![
            ("".to_string(), json!({ "friends": [friend("@bob:example.com", "legacy")], "version": 3 })),
            ("b".to_string(), json!({ "friends": [friend("@bob:example.com", "letter")], "version": 7 })),
        ];

        let merged = merge_friend_list_shards(&shards);

        let friends = merged["friends"].as_array().expect("friends array");
        assert_eq!(friends.len(), 1, "同一个 user_id 只应出现一次: {merged}");
        assert_eq!(friends[0]["display_name"], "legacy", "legacy `\"\"` 通道先合并，其中的条目胜出");
        assert_eq!(merged["version"], 7, "version 仍取各 shard 最大值");
    }

    #[test]
    fn merge_keeps_distinct_friends_and_entries_without_a_user_id() {
        let shards = vec![
            ("a".to_string(), json!({ "friends": [friend("@alice:example.com", "Alice")] })),
            (
                "b".to_string(),
                json!({ "friends": [friend("@bob:example.com", "Bob"), json!({ "display_name": "no id" })] }),
            ),
        ];

        let merged = merge_friend_list_shards(&shards);

        let friends = merged["friends"].as_array().expect("friends array");
        assert_eq!(friends.len(), 3, "不同 user_id 与缺 user_id 的条目都要保留: {merged}");
    }
}
