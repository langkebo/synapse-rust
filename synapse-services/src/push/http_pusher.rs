//! `kind: "http"` pusher 的投递。
//!
//! 客户端通过 `POST /_matrix/client/v3/pushers/set` 登记 `kind: "http"` 的 pusher，
//! `data.url` 是它自己的回调地址（通常是 Element 的 push gateway 或自建网关）。
//! 补齐本模块之前，`pushers` 表只有写入没有读取：事件提交后没有任何代码按
//! `data.url` 投递，客户端登记了 pusher 也永远收不到回调。
//!
//! 上游 Synapse 由 `HttpPusher` 在通知阶段 POST 到 `data.url`，本模块对齐该语义：
//! 事件提交后取房间**当前成员**里启用的 HTTP pusher，逐个 POST 事件摘要。
//! 投递是 best-effort —— 事件已经落库，投递失败只记 warn，不影响写入结果。

use std::sync::Arc;

use synapse_storage::event::RoomEvent;
use synapse_storage::push::PushStorage;
use tracing::{debug, info, warn};

use crate::push::gateway::{PushGateway, PushGatewayConfig, PushNotification};

/// 客户端登记的事件回调投递器。
pub struct HttpPusher {
    push_storage: Arc<PushStorage>,
    gateway: PushGateway,
    /// 只向本服务器用户投递；远端用户没有本地 inbox，也没有可信的 pusher 记录。
    local_server_name: String,
}

impl HttpPusher {
    /// Builds the dispatcher for a server whose local users are `@localpart:<server_name>`.
    ///
    /// `gateway_config` must be the same `push.gateway_allowlist` /
    /// `push.timeout` the registration path validates against. Building it from
    /// `PushGatewayConfig::default()` here would let a pusher pass registration
    /// (configured allowlist) and then be refused at delivery (empty allowlist).
    pub fn new(
        push_storage: Arc<PushStorage>,
        local_server_name: impl Into<String>,
        gateway_config: &PushGatewayConfig,
    ) -> Self {
        Self { push_storage, gateway: PushGateway::new(gateway_config), local_server_name: local_server_name.into() }
    }

    /// 把事件投递给房间内所有启用的 HTTP pusher（best-effort）。
    ///
    /// 失败不向上传播：调用点在事件提交之后，事件的持久化已经成功。
    pub async fn deliver_event(&self, event: &RoomEvent) {
        let pushers = match self.push_storage.get_room_member_http_pushers(&event.room_id, &event.user_id).await {
            Ok(pushers) => pushers,
            Err(error) => {
                warn!(
                    event_id = %event.event_id,
                    room_id = %event.room_id,
                    error = %error,
                    "Failed to load HTTP pushers for event"
                );
                return;
            }
        };

        for (user_id, pusher) in pushers {
            if !self.is_local(&user_id) {
                continue;
            }
            let Some(url) = pusher_url(&pusher) else {
                debug!(user_id = %user_id, device_id = %pusher.device_id, "Skipping HTTP pusher without data.url");
                continue;
            };

            match self.gateway.send_notification(url, &build_payload(event, &pusher)).await {
                Ok(_) => {
                    info!(
                        event_id = %event.event_id,
                        user_id = %user_id,
                        device_id = %pusher.device_id,
                        "Delivered event to HTTP pusher"
                    );
                }
                Err(error) => {
                    // pusher 的 URL 由客户端登记，失联/拒收都是常态；逐条记 warn 便于排障。
                    warn!(
                        event_id = %event.event_id,
                        user_id = %user_id,
                        device_id = %pusher.device_id,
                        error = %error,
                        "Failed to deliver event to HTTP pusher"
                    );
                }
            }
        }
    }

    fn is_local(&self, user_id: &str) -> bool {
        is_local_user(user_id, &self.local_server_name)
    }
}

fn is_local_user(user_id: &str, server_name: &str) -> bool {
    // Matrix user IDs are `@localpart:servername`. Matching on a raw suffix
    // (`":example.com"`) would accept malformed IDs such as `@a:x:example.com`
    // as local; parse the structure first and compare the server segment.
    let Some(rest) = user_id.strip_prefix('@') else {
        return false;
    };
    match rest.split_once(':') {
        Some((localpart, server)) => !localpart.is_empty() && server == server_name,
        None => false,
    }
}

/// `data.url`，客户端没登记或类型不对时返回 `None`。
fn pusher_url(pusher: &synapse_storage::push::PusherRow) -> Option<&str> {
    pusher.data.as_ref()?.get("url")?.as_str().filter(|url| !url.is_empty())
}

/// 上游 `HttpPusher` 的投递体：一条 `notification`，`devices` 只带本次命中的 pusher。
fn build_payload(event: &RoomEvent, pusher: &synapse_storage::push::PusherRow) -> PushNotification {
    use crate::push::gateway::{NotificationContent, NotificationCounts, PushDevice};

    let device = PushDevice {
        app_id: pusher.app_id.clone(),
        pushkey: pusher.pushkey.clone(),
        pushkey_ts: None,
        data: pusher.data.clone(),
        tweaks: None,
    };

    PushNotification {
        notification: NotificationContent {
            event_id: event.event_id.clone(),
            room_id: event.room_id.clone(),
            event_type: event.event_type.clone(),
            sender: event.user_id.clone(),
            room_name: None,
            room_alias: None,
            user_is_target: None,
            // 未读数由客户端的 `/notifications` 自己算；pusher 只需要「有新事件」。
            counts: NotificationCounts { missed_calls: 0, unread: Some(1) },
            devices: None,
        },
        devices: Some(vec![device]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use synapse_storage::push::PusherRow;

    fn event() -> RoomEvent {
        RoomEvent {
            event_id: "$evt:example.com".into(),
            room_id: "!room:example.com".into(),
            user_id: "@alice:example.com".into(),
            event_type: "m.room.message".into(),
            content: json!({"body": "hi", "msgtype": "m.text"}),
            state_key: None,
            depth: 0,
            origin_server_ts: 1_700_000_000_000,
            processed_ts: 1_700_000_000_000,
            not_before: 0,
            status: None,
            origin: "self".into(),
            stream_ordering: Some(1),
            redacts: None,
            unsigned: None,
        }
    }

    fn pusher(data: serde_json::Value) -> PusherRow {
        PusherRow {
            pushkey: "key".into(),
            kind: "http".into(),
            app_id: "com.example.app".into(),
            app_display_name: "Example".into(),
            device_display_name: "Phone".into(),
            profile_tag: None,
            lang: "en".into(),
            data: Some(data),
            device_id: "DEV".into(),
        }
    }

    #[test]
    fn pusher_url_requires_a_non_empty_string() {
        assert_eq!(
            pusher_url(&pusher(json!({"url": "https://push.example.com/x"}))),
            Some("https://push.example.com/x")
        );
        assert_eq!(pusher_url(&pusher(json!({"url": ""}))), None);
        assert_eq!(pusher_url(&pusher(json!({"url": 42}))), None);
        assert_eq!(pusher_url(&pusher(json!({}))), None);
    }

    #[test]
    fn payload_carries_event_identity_and_the_matching_pusher() {
        let payload = build_payload(&event(), &pusher(json!({"url": "https://push.example.com/x"})));

        assert_eq!(payload.notification.event_id, "$evt:example.com");
        assert_eq!(payload.notification.room_id, "!room:example.com");
        assert_eq!(payload.notification.event_type, "m.room.message");
        assert_eq!(payload.notification.sender, "@alice:example.com");
        assert_eq!(payload.notification.counts.unread, Some(1));

        let devices = payload.devices.expect("devices must be present");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].app_id, "com.example.app");
        assert_eq!(devices[0].pushkey, "key");
    }

    #[test]
    fn local_users_are_matched_by_server_name_suffix() {
        assert!(is_local_user("@bob:example.com", "example.com"));
        assert!(!is_local_user("@bob:other.example.com", "example.com"));
        assert!(!is_local_user("@bob:example.com.evil", "example.com"));
        // Malformed IDs must not be treated as local just because they end
        // with the server name.
        assert!(!is_local_user("@a:x:example.com", "example.com"));
        assert!(!is_local_user("bob:example.com", "example.com"));
        assert!(!is_local_user("@:example.com", "example.com"));
    }
}
