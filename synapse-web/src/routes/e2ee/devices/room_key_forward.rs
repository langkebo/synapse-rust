//! D5：同用户多设备之间的 room key request 转发与兑现。

use crate::routes::context::DeviceContext;
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::ApiError;

/// D5：把 `m.room_key_request` 转发给同用户的其它设备（MSC2732 语义）。
///
/// 服务端只负责转发：持有会话密钥的设备收到后自行回 `m.forwarded_room_key`，
/// 由 [`super::send_to_device`] 侧记录兑现元数据。服务端从不下发会话密钥明文（S-12），
/// 也不允许同设备自我兑现（O-3）。
///
/// `sender_key` 是请求方设备的 curve25519 身份密钥。**收端要靠它匹配"想要哪个发送者的
/// 会话"**，所以为空时非本 SDK 客户端无法定位会话（历史缺陷：这里曾硬编码 `""`）。
/// 现在由 `POST /room_keys/request` 的 body 携带；缺省时仍发空串以保持旧行为。
pub(super) async fn forward_room_key_request(
    ctx: &DeviceContext,
    user_id: &str,
    sender_device_id: &str,
    action: &str,
    request: &synapse_e2ee::key_request::KeyRequestInfo,
    sender_key: Option<&str>,
) -> Result<(), ApiError> {
    let content = room_key_request_content(action, request, sender_device_id, sender_key);

    let devices = ctx.account_device_list_service.get_user_devices(user_id).await?;
    let mut recipients = serde_json::Map::new();
    for device in devices {
        if device.device_id == sender_device_id {
            continue;
        }
        recipients.insert(device.device_id, content.clone());
    }

    if recipients.is_empty() {
        tracing::debug!("No other devices to forward room key request {} to for {}", request.request_id, user_id);
        return Ok(());
    }

    let messages = json!({ user_id: Value::Object(recipients) });
    let transaction_id = uuid::Uuid::new_v4().to_string();
    ctx.to_device_service
        .send_messages(user_id, sender_device_id, "m.room_key_request", Some(&transaction_id), &messages)
        .await?;

    // 唤醒对端设备的长轮询 /sync，避免 to-device 事件要等下一个轮询周期。
    ctx.event_notifier.notify_user(user_id);

    Ok(())
}

/// 组装单条 `m.room_key_request` 的 to-device 内容。
///
/// 抽成纯函数是为了让"`sender_key` 是否被带到报文里"能被单测钉住 —— 这条链路的
/// 历史缺陷（硬编码空串）在集成测试里几乎不可见：收端拿不到 key 只会静默无法解密。
fn room_key_request_content(
    action: &str,
    request: &synapse_e2ee::key_request::KeyRequestInfo,
    sender_device_id: &str,
    sender_key: Option<&str>,
) -> Value {
    // 只去掉首尾空白；**空串按缺省处理**（发 `""`，与旧行为一致），不做格式校验 ——
    // 各家客户端对 curve25519 key 的编码（是否带 padding、是否带 `curve25519:` 前缀）
    // 并不统一，服务端在这里做格式判定只会误伤。
    let sender_key = sender_key.map(str::trim).filter(|key| !key.is_empty()).unwrap_or("");

    json!({
        "action": action,
        "body": {
            "room_id": request.room_id,
            "session_id": request.session_id,
            "algorithm": request.algorithm,
            "sender_key": sender_key,
        },
        "requesting_device_id": sender_device_id,
        "request_id": request.request_id,
    })
}

/// D5：从一次 to-device `m.forwarded_room_key` 投递中兑现同用户密钥请求。
///
/// 只有在收发双方是同一用户时才处理 —— 密钥请求本身是「同用户多设备」场景，
/// 跨用户转发不会兑现任何请求。兑现失败只记日志，不影响已经投递成功的
/// to-device 消息（元数据缺失不应回滚密钥分发）。
pub(super) async fn fulfill_room_key_requests_from_forwarded_key(
    ctx: &DeviceContext,
    sender_user_id: &str,
    sender_device_id: &str,
    messages: &Value,
) {
    let Some(msg_map) = messages.as_object() else { return };

    for (recipient_user_id, devices) in msg_map {
        if recipient_user_id != sender_user_id {
            continue;
        }
        let Some(devices) = devices.as_object() else { continue };

        for (recipient_device_id, message) in devices {
            let payload = message.get("content").unwrap_or(message);
            let (Some(room_id), Some(session_id)) =
                (payload.get("room_id").and_then(Value::as_str), payload.get("session_id").and_then(Value::as_str))
            else {
                continue;
            };

            match ctx
                .key_request_service
                .fulfill_pending_request(recipient_user_id, recipient_device_id, room_id, session_id, sender_device_id)
                .await
            {
                Ok(0) => {}
                Ok(count) => {
                    tracing::info!(
                        fulfilled = count,
                        room_id,
                        session_id,
                        fulfilled_by = sender_device_id,
                        recipient_device_id,
                        "Room key request fulfilled by forwarded key"
                    );
                }
                Err(error) => {
                    tracing::warn!(%error, room_id, session_id, "Failed to record room key request fulfillment");
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateRoomKeyRequestBody {
    pub(super) algorithm: String,
    pub(super) room_id: String,
    pub(super) session_id: String,
    pub(super) request_type: Option<String>,
    pub(super) request_id: Option<String>,
    /// 请求方设备的 curve25519 身份密钥，仅用于转发给同用户其它设备。
    ///
    /// **不落库**（`e2ee_key_requests` 无该列），也不参与服务端任何校验；缺省时转发报文里
    /// 仍是空串（保持旧行为）。非本 SDK 客户端不带这个字段时，收端无法匹配会话 —— 这正是
    /// 本字段被补上的原因。
    #[serde(default)]
    pub(super) sender_key: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use synapse_e2ee::key_request::KeyRequestInfo;

    fn sample_request() -> KeyRequestInfo {
        KeyRequestInfo {
            request_id: "req-1".to_string(),
            user_id: "@alice:test.localhost".to_string(),
            device_id: "SENDERDEV".to_string(),
            room_id: "!room:test.localhost".to_string(),
            session_id: "SESSION1".to_string(),
            algorithm: "m.megolm.v1.aes-sha2".to_string(),
            action: "request".to_string(),
            created_ts: 1_700_000_000_000,
            is_fulfilled: false,
            fulfilled_by_device: None,
            fulfilled_ts: None,
        }
    }

    /// 正控：body 带了 `sender_key` 就必须原样进报文（去掉首尾空白）。
    ///
    /// 这是本缺陷的回归守卫 —— 此前该字段被硬编码成 `""`，收端拿不到 key，只会在
    /// 解密侧静默失败，集成测试里几乎看不出来。
    #[test]
    fn forwarded_content_carries_the_requested_sender_key() {
        let request = sample_request();
        let content = room_key_request_content("request", &request, "SENDERDEV", Some(" curve25519:abc123 "));

        assert_eq!(content["body"]["sender_key"], json!("curve25519:abc123"));
        assert_eq!(content["body"]["room_id"], json!("!room:test.localhost"));
        assert_eq!(content["body"]["session_id"], json!("SESSION1"));
        assert_eq!(content["body"]["algorithm"], json!("m.megolm.v1.aes-sha2"));
        assert_eq!(content["requesting_device_id"], json!("SENDERDEV"));
        assert_eq!(content["request_id"], json!("req-1"));
    }

    /// 缺省 / 纯空白：保持旧行为（发空串），不做格式校验、也不省略字段 ——
    /// 收端与旧客户端都按"字段存在、值为空"处理。
    #[test]
    fn forwarded_content_falls_back_to_empty_sender_key() {
        let request = sample_request();

        let absent = room_key_request_content("request", &request, "SENDERDEV", None);
        assert_eq!(absent["body"]["sender_key"], json!(""));

        let blank = room_key_request_content("request", &request, "SENDERDEV", Some("   "));
        assert_eq!(blank["body"]["sender_key"], json!(""));
    }

    /// 撤销报文同样携带同一字段（客户端可以用 `request_type=cancellation` 再发一次）。
    #[test]
    fn cancellation_forwards_the_sender_key_too() {
        let mut request = sample_request();
        request.action = "cancellation".to_string();
        let content = room_key_request_content("cancellation", &request, "SENDERDEV", Some("curve25519:abc123"));

        assert_eq!(content["action"], json!("cancellation"));
        assert_eq!(content["body"]["sender_key"], json!("curve25519:abc123"));
    }
}
