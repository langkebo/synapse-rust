use super::*;

/// 联邦入站 invite 的 `state_key` 必须是本服务器用户。
pub(super) fn ensure_local_invite_target(state_key: &str, local_server: &str) -> Result<(), ApiError> {
    if synapse_common::types::mxid_server_segment(state_key) != local_server {
        return Err(ApiError::forbidden("Invite target must be a local user".to_string()));
    }
    Ok(())
}

/// 在持久化 v2 入站 invite 前完成房间 ACL、成员/邀请权限与 PDU 完整性校验。
pub(super) async fn authorize_invite_v2(
    ctx: &FederationContext,
    room_id: &str,
    origin: &str,
    sender: &str,
    state_key: &str,
    room_version: &str,
    event: &Value,
) -> Result<bool, ApiError> {
    let room_is_hosted = ctx.room_service.messaging().get_room_create_event_id(room_id).await?.is_some();
    if room_is_hosted {
        super::check_server_acl(ctx, room_id, origin).await?;
        ctx.space_service.authorize_space_room_invite(room_id, sender).await?;
        ctx.room_service
            .membership()
            .authorize_inbound_member_transition(room_id, sender, state_key, Membership::Invite)
            .await?;
    } else {
        // 未托管房间也可能是本地已登记空间的底层房间（例如 create 事件缺失的异常状态）。
        // 空间创建者校验不依赖 create 事件是否存在，必须在 not-hosted 分支同样执行。
        ctx.space_service.authorize_space_room_invite(room_id, sender).await?;
        ctx.room_service.membership().authorize_invite_policy(room_id, sender, state_key).await?;
    }
    super::verify_inbound_membership_pdu_integrity(ctx, room_version, event).await?;
    Ok(room_is_hosted)
}
