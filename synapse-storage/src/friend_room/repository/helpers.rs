//! Content helpers for the friend-list shard layout.

/// 判断某 shard 的 content 是否包含指定 friend_id。
pub(super) fn content_contains_friend(content: &serde_json::Value, friend_id: &str) -> bool {
    content
        .get("friends")
        .and_then(|f| f.as_array())
        .is_some_and(|friends| friends.iter().any(|f| f.get("user_id").and_then(|u| u.as_str()) == Some(friend_id)))
}

/// 从某 shard 的 content 中取出指定 friend_id 的条目（克隆），找不到返回 None。
pub(super) fn find_friend_in_content(content: &serde_json::Value, friend_id: &str) -> Option<serde_json::Value> {
    content.get("friends").and_then(|f| f.as_array()).and_then(|friends| {
        friends.iter().find(|f| f.get("user_id").and_then(|u| u.as_str()) == Some(friend_id)).cloned()
    })
}
