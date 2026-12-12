//! `kind: "http"` pusher 的投递。
//!
//! 客户端通过 `POST /_matrix/client/v3/pushers/set` 登记 `kind: "http"` 的 pusher，
//! `data.url` 是它自己的回调地址（通常是 Element 的 push gateway 或自建网关）。
//! 补齐本模块之前，`pushers` 表只有写入没有读取：事件提交后没有任何代码按
//! `data.url` 投递，客户端登记了 pusher 也永远收不到回调。
//!
//! 上游 Synapse 由 `HttpPusher` 在通知阶段 POST 到 `data.url`，本模块对齐该语义：
//! 事件提交后取房间**当前成员**里启用的 HTTP pusher，逐个 POST 事件摘要。
//! 投递是 best-effort —— 事件已经落库，投递失败不影响写入结果。
//!
//! ERR-03：失败不再只是一条 warn。`data.url` 由客户端登记，对端重启、瞬时 5xx、
//! 网关滚动发布都在正常运维范围内，只记日志等于这几分钟窗口里的通知永久丢失。
//! 失败时把 `url + payload` 写入 `push_delivery_retries`，由
//! [`crate::push::retry_worker`] 按退避序列重投，成功即删行、超过上限即丢弃。

use std::sync::Arc;

use synapse_storage::event::RoomEvent;
use synapse_storage::push::PushStorage;
use tracing::{debug, info, warn};

use crate::push::gateway::{PushGateway, PushGatewayConfig, PushNotification};

/// 首次投递失败后的重投间隔（秒），下标为已失败次数。
///
/// 30s 覆盖对端进程重启，120s 覆盖网关滚动发布，600s 覆盖短时分片故障；
/// 再长就没有意义 —— push 通知的有效窗口是分钟级，用户早就自己点开聊天了。
const PUSH_RETRY_BACKOFF_SECS: [i64; 3] = [30, 120, 600];

/// 一轮最多认领多少条待重投，避免单轮把进程钉在网络 IO 上。
const PUSH_RETRY_BATCH: i64 = 50;

/// 客户端登记的事件回调投递器。
pub struct HttpPusher {
    push_storage: Arc<PushStorage>,
    gateway: PushGateway,
    /// 只向本服务器用户投递；远端用户没有本地 inbox，也没有可信的 pusher 记录。
    local_server_name: String,
    /// 重投上限，取自 `push.max_retries`（见 [`PushGatewayConfig`]）。
    retry_limit: i32,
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
        Self {
            push_storage,
            gateway: PushGateway::new(gateway_config),
            local_server_name: local_server_name.into(),
            retry_limit: i32::try_from(gateway_config.max_retries).unwrap_or(i32::MAX),
        }
    }

    /// 把事件投递给房间内所有启用的 HTTP pusher（best-effort）。
    ///
    /// 失败不向上传播：调用点在事件提交之后，事件的持久化已经成功。失败的通知整包
    /// 落进重投队列，由 [`retry_due_deliveries`](Self::retry_due_deliveries) 补发。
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

            let payload = build_payload(event, &pusher);
            match self.gateway.send_notification(url, &payload).await {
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
                    match serde_json::to_value(&payload) {
                        Ok(payload) => {
                            self.enqueue_retry(&user_id, &pusher.device_id, url, &payload, 0, &error.to_string()).await;
                        }
                        Err(error) => {
                            warn!(user_id = %user_id, error = %error, "Failed to serialise HTTP push payload for retry");
                        }
                    }
                }
            }
        }
    }

    /// 一轮重投：认领到期的待重投行并逐条补发，返回补发成功的条数。
    ///
    /// 认领是 `DELETE ... RETURNING`（见 `PushStorage::claim_due_push_delivery_retries`），
    /// 所以同一行不会在多个实例上被重复投递；补发失败则按 `retry_count` 递增重新入队，
    /// 达到 [`PushGatewayConfig::max_retries`] 后丢弃并记 warn —— 失联的 `data.url`
    /// 不能永久占表，用户重开客户端会重新登记 pusher。
    pub async fn retry_due_deliveries(&self) -> usize {
        let now = synapse_common::current_timestamp_millis();
        let due = match self.push_storage.claim_due_push_delivery_retries(PUSH_RETRY_BATCH, now).await {
            Ok(due) => due,
            Err(error) => {
                warn!(error = %error, "Failed to claim due HTTP push retries");
                return 0;
            }
        };

        let mut delivered = 0;
        for row in due {
            let notification = match serde_json::from_value::<PushNotification>(row.payload.clone()) {
                Ok(notification) => notification,
                Err(error) => {
                    warn!(id = row.id, error = %error, "Discarding undecodable HTTP push retry payload");
                    continue;
                }
            };

            match self.gateway.send_notification(&row.url, &notification).await {
                Ok(_) => {
                    delivered += 1;
                    info!(
                        id = row.id,
                        user_id = %row.user_id,
                        device_id = %row.device_id,
                        attempt = row.retry_count + 1,
                        "Re-delivered event to HTTP pusher"
                    );
                }
                Err(error) => {
                    let attempt = row.retry_count + 1;
                    if attempt >= self.retry_limit {
                        warn!(
                            id = row.id,
                            user_id = %row.user_id,
                            device_id = %row.device_id,
                            attempts = attempt,
                            error = %error,
                            "Dropping HTTP push delivery after retry limit"
                        );
                        continue;
                    }
                    self.enqueue_retry(
                        &row.user_id,
                        &row.device_id,
                        &row.url,
                        &row.payload,
                        attempt,
                        &error.to_string(),
                    )
                    .await;
                }
            }
        }

        delivered
    }

    /// 把一次失败投递写入重投队列。入队本身失败只记 warn —— 这条链路整体是
    /// best-effort，重投基础设施不可用不应该反过来影响事件提交。
    async fn enqueue_retry(
        &self,
        user_id: &str,
        device_id: &str,
        url: &str,
        payload: &serde_json::Value,
        attempt: i32,
        last_error: &str,
    ) {
        let next_retry_ts = synapse_common::current_timestamp_millis() + retry_backoff_secs(attempt) * 1000;
        let entry = synapse_storage::push::store_api::NewPushDeliveryRetry {
            user_id,
            device_id,
            url,
            payload,
            retry_count: attempt,
            next_retry_ts,
            last_error: Some(last_error),
        };
        if let Err(error) = self.push_storage.enqueue_push_delivery_retry(&entry).await {
            warn!(user_id = %user_id, device_id = %device_id, error = %error, "Failed to enqueue HTTP push retry");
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

/// `attempt` 次失败之后要等多久再重投（秒）。
///
/// 序列末尾封顶：`max_retries` 被配置成大于序列长度时沿用最后一个间隔，
/// 而不是继续指数增长到"永远不重投"。
fn retry_backoff_secs(attempt: i32) -> i64 {
    let index = usize::try_from(attempt.max(0)).unwrap_or(0).min(PUSH_RETRY_BACKOFF_SECS.len() - 1);
    PUSH_RETRY_BACKOFF_SECS[index]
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
    fn retry_backoff_grows_then_caps_at_the_last_step() {
        assert_eq!(retry_backoff_secs(0), 30);
        assert_eq!(retry_backoff_secs(1), 120);
        assert_eq!(retry_backoff_secs(2), 600);
        // 超过序列长度（`max_retries` 被配大时）沿用最后一档，而不是继续指数增长。
        assert_eq!(retry_backoff_secs(3), 600);
        assert_eq!(retry_backoff_secs(99), 600);
        // 负数只可能来自脏数据，按首次失败处理。
        assert_eq!(retry_backoff_secs(-1), 30);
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
