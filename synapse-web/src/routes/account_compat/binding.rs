//! 账号敏感操作后的客户端 Token 绑定清理。

use super::*;

/// 自助改密后按 `logout_devices` 语义清理绑定：
/// `true` 清理该账号全部设备；`false` 保留当前设备，只清理其他设备。
pub(super) async fn clear_password_change_bindings(
    state: &AppState,
    user_id: &str,
    device_id: Option<&str>,
    logout_devices: bool,
) {
    if logout_devices {
        crate::routes::client_access::clear_user_token_bindings_best_effort(state, user_id).await;
    } else if let Some(device_id) = device_id {
        crate::routes::client_access::clear_user_token_bindings_except_device_best_effort(state, user_id, device_id)
            .await;
    }
}
