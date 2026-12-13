//! MSC4195 §5.2.9 —— 成员离开房间时把其 LiveKit 连接从 SFU 上摘掉。
//!
//! ## 为什么需要这一步
//!
//! `get_token` 只把 `roomJoin` 交给客户端，之后矩阵侧的 `leave` / `kick` / `ban`
//! **完全不会传到 SFU**：被移出房间的人如果客户端不主动断开，连接会一直留到 JWT
//! 过期（默认 1 小时）或 LiveKit 判定超时，期间仍能推流。所以离开路径必须由
//! homeserver 主动补一刀。
//!
//! ## 挂点
//!
//! [`Self::after_membership_committed`] 由
//! [`MembershipService::project_member_state`](super::service::MembershipService::project_member_state)
//! 调用 —— 那是本地 join/leave/kick/ban 与联邦入站 `m.room.member` 的**唯一汇点**。
//!
//! ## 守卫顺序（顺序本身是性能与正确性的一部分）
//!
//! 1. 未注入 [`RtcInfraService`](crate::rtc::RtcInfraService) ⇒ 直接返回（未启用 RTC 的部署）；
//! 2. 该房间根本没签发过 token ⇒ 返回，**一次数据库读都不做** —— 绝大多数
//!    `m.room.member` 事件与通话无关；
//! 3. 读这次事件，只有 `leave` / `ban` 才是离开；
//! 4. 取走**这个用户**在该房间的登记（同房间其他人继续通话），逐条异步摘除。
//!
//! 摘除是 `tokio::spawn` 出去的：`leave` 已经提交并会立刻返回给客户端，SFU 的
//! HTTP 往返（含超时）不该挂在请求路径上 —— 失败也只记日志与指标，不重试
//! （token 到期即自愈）。

use std::sync::Arc;

use super::service::MembershipService;
use crate::rtc::livekit_tracking::Participation;
use crate::rtc::metrics::RtcMetrics;
use crate::rtc::RtcInfraService;

impl MembershipService {
    /// 注入 SFU 清理所需的运行时。装配期调用一次，重复注入以最后一次为准。
    ///
    /// 走 `&self`（而非 `&mut self`）：调用点拿到的是已经在 `Arc` 里的
    /// `RoomService`，注入发生在 container 的 extensions 阶段 —— 那时
    /// [`RtcInfraService`] 才构造出来。
    pub fn set_rtc_tracker(&self, infra: Arc<RtcInfraService>) {
        match self.rtc_tracker.write() {
            Ok(mut guard) => *guard = Some(infra),
            // 锁中毒说明有别的线程在持锁时 panic；这里的替换本身是安全的。
            Err(poisoned) => *poisoned.into_inner() = Some(infra),
        }
    }

    /// 取当前注入的 RTC 运行时。持锁期间不跨 `await`。
    fn rtc_infra(&self) -> Option<Arc<RtcInfraService>> {
        self.rtc_tracker.read().ok().and_then(|guard| guard.clone())
    }

    /// 成员关系事件**已提交**之后的 SFU 收尾。
    ///
    /// 只依赖「事件已落库」这一事实，与 resolved-state record 的投影结果无关；
    /// 任何一步失败都只记日志，绝不把错误回抛给已经成功的 `leave`。
    pub(crate) async fn after_membership_committed(&self, room_id: &str, event_id: &str, state_key: &str) {
        let Some(infra) = self.rtc_infra() else {
            return;
        };

        // 闸门：这个房间没签发过 token ⇒ 与通话无关，不必读事件。
        if !infra.participations().tracks_room(room_id).await {
            return;
        }

        let event = match self.event_reader.get_event(event_id).await {
            Ok(Some(event)) => event,
            // 事件刚提交却读不到：只可能被并发删除，无事可做。
            Ok(None) => return,
            Err(error) => {
                ::tracing::warn!(
                    room_id = %room_id,
                    event_id = %event_id,
                    error = %error,
                    "Failed to read the membership event; skipping LiveKit cleanup"
                );
                return;
            }
        };
        if event.room_id != room_id || !is_departure(&event.content) {
            return;
        }

        // 只摘离开的这个用户：同房间其他人的通话必须继续。
        let taken = infra.participations().take_user(room_id, state_key).await;
        for participation in taken {
            let infra = Arc::clone(&infra);
            let room_id = room_id.to_string();
            tokio::spawn(async move {
                remove_participant(&infra, &room_id, participation).await;
            });
        }
    }
}

/// `m.room.member` 的内容是否表示「已经离开」。
///
/// `leave` 覆盖自己离开与被踢；`ban` 同样意味着不该再留在 SFU 里。
/// `invite` / `knock` / `join` 都不是离开 —— 尤其 `join`：那正是要保住连接的时刻。
pub(crate) fn is_departure(content: &serde_json::Value) -> bool {
    matches!(content.get("membership").and_then(|value| value.as_str()), Some("leave" | "ban"))
}

/// 把一条登记换成一次 `RemoveParticipant` 调用。
///
/// 凭据在这里按 `api_base` 重新解析：登记表**不落盘密钥**
/// （见 [`crate::rtc::livekit_tracking`]）。配置被改过导致解析不到时放过这条 ——
/// 连接已无从管理，只能等 token 过期。
async fn remove_participant(infra: &RtcInfraService, room_id: &str, participation: Participation) {
    let Some(transport) = infra.transport_for_api_base(&participation.api_base) else {
        RtcMetrics::increment_sfu_removal_failures();
        ::tracing::warn!(
            room_id = %room_id,
            api_base = %participation.api_base,
            "No configured LiveKit transport matches the recorded api_base; leaving the participant to expire"
        );
        return;
    };

    let api_key = transport.livekit_api_key.as_deref().unwrap_or_default();
    let api_secret = transport.livekit_api_secret.as_deref().unwrap_or_default();

    match infra
        .sfu()
        .remove_participant(
            &participation.api_base,
            api_key,
            api_secret,
            &participation.room_name,
            &participation.identity,
        )
        .await
    {
        Ok(()) => RtcMetrics::increment_sfu_participants_removed(),
        Err(error) => {
            RtcMetrics::increment_sfu_removal_failures();
            ::tracing::warn!(
                room_id = %room_id,
                room_name = %participation.room_name,
                error = %error,
                "Failed to remove the departing member from the LiveKit room"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn leave_and_ban_are_departures() {
        assert!(is_departure(&json!({ "membership": "leave" })));
        assert!(is_departure(&json!({ "membership": "ban" })));
    }

    #[test]
    fn join_invite_knock_are_not_departures() {
        assert!(!is_departure(&json!({ "membership": "join" })));
        assert!(!is_departure(&json!({ "membership": "invite" })));
        assert!(!is_departure(&json!({ "membership": "knock" })));
    }

    /// 缺字段 / 类型不对不能当成离开：宁可不摘，也不能误踢正在通话的人。
    #[test]
    fn malformed_content_is_not_a_departure() {
        assert!(!is_departure(&json!({})));
        assert!(!is_departure(&json!({ "membership": 1 })));
    }
}
