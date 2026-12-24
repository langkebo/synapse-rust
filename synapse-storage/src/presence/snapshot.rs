//! presence 行快照：DB 读取、缓存读写与订阅者视图共用的同一种形状。
//!
//! 2026-12-11（CQ-04）：从 `presence/mod.rs` 拆出，字段与序列化行为不变。

use serde::{Deserialize, Serialize};

/// The `PresenceSnapshot` struct.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct PresenceSnapshot {
    /// The `user_id` field.
    pub user_id: String,
    /// The `presence` field.
    pub presence: String,
    /// The `status_msg` field.
    pub status_msg: Option<String>,
    /// The `last_active_ts` field.
    pub last_active_ts: Option<i64>,
}

/// K-74：应用强杀等场景下客户端无法上报 offline，由 homeserver 按
/// `server.idle_timeout` 把超过该时长没有活跃心跳的 `online` 判定为 `offline`。
///
/// `idle_timeout_ms <= 0` 表示关闭判定（兼容未配置 tuning 的调用方）。
pub fn effective_presence_state(
    presence: &str,
    last_active_ts: Option<i64>,
    now_ts: i64,
    idle_timeout_ms: i64,
) -> String {
    if idle_timeout_ms <= 0 || presence != "online" {
        return presence.to_string();
    }

    match last_active_ts {
        Some(ts) if now_ts.saturating_sub(ts) <= idle_timeout_ms => "online".to_string(),
        _ => "offline".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synapse_common::current_timestamp_millis;

    fn now_ms() -> i64 {
        current_timestamp_millis()
    }

    #[test]
    fn test_effective_presence_state_idle_timeout() {
        let now = 1_000_000_000_i64;
        // 在 idle 窗口内保持 online
        assert_eq!(effective_presence_state("online", Some(now - 10_000), now, 300_000), "online");
        // 超出 idle 窗口判定为离线（强杀后心跳中断）
        assert_eq!(effective_presence_state("online", Some(now - 300_001), now, 300_000), "offline");
        // online 但无活跃时间戳同样视为离线
        assert_eq!(effective_presence_state("online", None, now, 300_000), "offline");
        // 显式 offline / unavailable 不参与判定
        assert_eq!(effective_presence_state("unavailable", Some(now - 999_999), now, 300_000), "unavailable");
        assert_eq!(effective_presence_state("offline", Some(now), now, 300_000), "offline");
        // 关闭判定
        assert_eq!(effective_presence_state("online", Some(0), now, 0), "online");
    }

    #[test]
    fn test_presence_snapshot_construction_online() {
        let snapshot = PresenceSnapshot {
            user_id: "@alice:example.com".to_string(),
            presence: "online".to_string(),
            status_msg: Some("Working".to_string()),
            last_active_ts: Some(now_ms()),
        };
        assert_eq!(snapshot.user_id, "@alice:example.com");
        assert_eq!(snapshot.presence, "online");
        assert_eq!(snapshot.status_msg.as_deref(), Some("Working"));
        assert!(snapshot.last_active_ts.is_some());
    }

    #[test]
    fn test_presence_snapshot_construction_offline_no_status() {
        let snapshot = PresenceSnapshot {
            user_id: "@bob:example.com".to_string(),
            presence: "offline".to_string(),
            status_msg: None,
            last_active_ts: None,
        };
        assert_eq!(snapshot.presence, "offline");
        assert!(snapshot.status_msg.is_none());
        assert!(snapshot.last_active_ts.is_none());
    }

    #[test]
    fn test_presence_snapshot_serde_roundtrip_full() {
        let snapshot = PresenceSnapshot {
            user_id: "@carol:example.com".to_string(),
            presence: "away".to_string(),
            status_msg: Some("Be right back".to_string()),
            last_active_ts: Some(1_700_000_000_000),
        };
        let json = serde_json::to_string(&snapshot).expect("serialize PresenceSnapshot");
        let restored: PresenceSnapshot = serde_json::from_str(&json).expect("deserialize PresenceSnapshot");
        assert_eq!(restored.user_id, snapshot.user_id);
        assert_eq!(restored.presence, snapshot.presence);
        assert_eq!(restored.status_msg, snapshot.status_msg);
        assert_eq!(restored.last_active_ts, snapshot.last_active_ts);
    }

    #[test]
    fn test_presence_snapshot_serde_roundtrip_null_fields() {
        let snapshot = PresenceSnapshot {
            user_id: "@dave:example.com".to_string(),
            presence: "unavailable".to_string(),
            status_msg: None,
            last_active_ts: None,
        };
        let json = serde_json::to_string(&snapshot).expect("serialize");
        // Verify JSON contains null for optional fields
        assert!(json.contains("\"status_msg\":null"));
        assert!(json.contains("\"last_active_ts\":null"));
        let restored: PresenceSnapshot = serde_json::from_str(&json).expect("deserialize");
        assert!(restored.status_msg.is_none());
        assert!(restored.last_active_ts.is_none());
    }

    #[test]
    fn test_presence_snapshot_empty_status_message() {
        let snapshot = PresenceSnapshot {
            user_id: "@eve:example.com".to_string(),
            presence: "online".to_string(),
            status_msg: Some(String::new()),
            last_active_ts: Some(0),
        };
        assert_eq!(snapshot.status_msg.as_deref(), Some(""));
        assert_eq!(snapshot.last_active_ts, Some(0));
    }

    #[test]
    fn test_presence_snapshot_clone_preserves_fields() {
        let snapshot = PresenceSnapshot {
            user_id: "@frank:example.com".to_string(),
            presence: "online".to_string(),
            status_msg: Some("Busy".to_string()),
            last_active_ts: Some(now_ms()),
        };
        let cloned = snapshot.clone();
        assert_eq!(cloned.user_id, snapshot.user_id);
        assert_eq!(cloned.presence, snapshot.presence);
        assert_eq!(cloned.status_msg, snapshot.status_msg);
        assert_eq!(cloned.last_active_ts, snapshot.last_active_ts);
    }

    #[test]
    fn test_presence_snapshot_json_field_names() {
        // Verify the JSON field names match the Matrix spec format (snake_case)
        let snapshot = PresenceSnapshot {
            user_id: "@x:example.com".to_string(),
            presence: "online".to_string(),
            status_msg: None,
            last_active_ts: None,
        };
        let json = serde_json::to_string(&snapshot).expect("serialize");
        assert!(json.contains("\"user_id\""));
        assert!(json.contains("\"presence\""));
        assert!(json.contains("\"status_msg\""));
        assert!(json.contains("\"last_active_ts\""));
    }
}
