//! 新成员入房后转发历史 megolm 会话密钥（P2-1）。
//!
//! [`KeyRotationService::forward_keys_for_new_member`] 早已实现（含 E-07 逐接收者去重、
//! BE-04 一次批量查 `megolm_key_shares`），但全仓没有任何调用方 —— 新成员加入后收不到
//! 历史会话密钥，且不会报错，只表现为「看不到入房前的消息」。
//!
//! 用进程级安装点而不是给 `MembershipService` 加字段：后者要求 join 服务在构造期就依赖
//! e2ee 服务（`MembershipServiceConfig` 有 13 处构造点），而转发只需要「进程内有唯一的
//! megolm 持有者」。未安装（未配置服务端 megolm 的部署）时调用是空操作。

use super::service::KeyRotationService;
use std::sync::Arc;
use std::sync::OnceLock;

static KEY_ROTATION: OnceLock<Arc<KeyRotationService>> = OnceLock::new();

/// 安装进程内唯一的转发服务；重复安装返回 `false`（首个安装生效）。
pub fn install(service: Arc<KeyRotationService>) -> bool {
    KEY_ROTATION.set(service).is_ok()
}

/// 向 `new_user_id` 转发 `room_id` 的历史 megolm 会话密钥。
///
/// 未安装时直接返回；失败只记 `warn` —— 转发是 best-effort，不能让密钥转发失败
/// 影响已经提交的 join。
pub async fn forward_keys_for_new_member(room_id: &str, new_user_id: &str) {
    let Some(service) = KEY_ROTATION.get() else {
        return;
    };
    if let Err(error) = service.forward_keys_for_new_member(room_id, new_user_id).await {
        ::tracing::warn!(
            room_id,
            user_id = new_user_id,
            %error,
            "Failed to forward historical megolm sessions to the new member"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::forward_keys_for_new_member;

    /// 未安装（默认部署：没有服务端 megolm）时必须是空操作，而不是 panic。
    #[tokio::test]
    async fn test_forward_without_install_is_noop() {
        forward_keys_for_new_member("!room:example.com", "@alice:example.com").await;
    }
}
