//! MSC4195 cross-server `get_token`: 「对端服务器是否还在房间里」判定。

use synapse_common::error::{ApiError, ApiResult};

use super::service::MembershipService;

impl MembershipService {
    /// Upstream `is_host_joined(room_id, server_name)`：该服务器在房间里是否
    /// 还有**已加入**的成员。
    ///
    /// MSC4195 跨服务器 `get_token` 用它判断「对端是否也在房间里」——
    /// 不在就没有资格为这个房间签发 token（上游 `matrixrtc_livekit.py`）。
    ///
    /// 底层 `get_joined_servers_in_room` 会按名字排除本机，这里传空串让本机
    /// 也留在结果里：域名不可能是空串，所以没有误伤，而上游对本机的答案与
    /// 其它服务器同源，不该被这条排除规则改写。
    pub async fn is_host_joined(&self, room_id: &str, server_name: &str) -> ApiResult<bool> {
        let joined = self
            .member_storage
            .get_joined_servers_in_room(room_id, "")
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to list the room's joined servers", e))?;
        Ok(joined.iter().any(|server| server == server_name))
    }
}
