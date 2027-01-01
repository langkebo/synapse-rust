use super::*;

/// See [`thirdparty_invite`].
pub(crate) async fn thirdparty_invite(
    State(ctx): State<FederationContext>,
    Extension(auth): Extension<FederationRequestAuth>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Json<Value>, ApiError> {
    let room_id = body
        .get("room_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("room_id required".to_string()))?;
    if !synapse_common::room_id::is_well_formed_room_id(room_id) {
        return Err(ApiError::bad_request("Invalid room_id format".to_string()));
    }

    let invitee = body
        .get("invitee")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("invitee required".to_string()))?;
    let sender = body
        .get("sender")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("sender required".to_string()))?;
    super::super::validate_federation_user_origin(&auth.origin, sender)?;
    // OPT-017: Check room access BEFORE room version to prevent existence leaking.
    super::super::validate_federation_origin_can_observe_room(&ctx, room_id, &auth.origin).await?;
    let _room_version = federatable_room_version(&ctx, room_id).await?;

    // Same gate as the client invite path: a remote inviter must not be able
    // to place an invite that the room's lists or the invitee's own account
    // policy would have refused locally.
    ctx.room_service.membership().authorize_invite_policy(room_id, sender, invitee).await?;

    // A placeholder for the third-party token below only: the write entry below
    // replaces it with the final ID (reference hash for v3+), which is the value
    // consumed further down. `generate_event_id` already carries its own `$`.
    let event_id = synapse_common::crypto::generate_event_id(&ctx.server_name);

    let content = json!({
        "membership": "invite",
        "third_party_invite": {
            "signed": {
                "mxid": invitee,
                "token": format!("third_party_token_{}", event_id)
            }
        }
    });
    let params = synapse_services::event::CreateEventParams {
        event_id: event_id.clone(),
        room_id: room_id.to_string(),
        user_id: sender.to_string(),
        event_type: "m.room.member".to_string(),
        content: content.clone(),
        state_key: Some(invitee.to_string()),
        origin_server_ts: current_timestamp_millis(),
        redacts: None,
    };

    let stored = ctx
        .room_service
        .messaging()
        .create_event(params, None)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create invite event", e))?;

    // The write entry point owns event identity (§4.1): consume the ID it
    // returns rather than the locally generated placeholder, otherwise the row
    // lookup below finds nothing and the invite stays unsigned.
    let event_id = stored.event_id;

    // F-03: sign the PDU the persisted row projects to, so other origins can
    // verify the invite. The helper reads the row back itself — a
    // hand-assembled partial dict would hash bytes no peer can reproduce.
    re_sign_pdu_locally(&ctx, &event_id).await;
    dispatch_federation_member_event_to_appservice(&ctx, &event_id, room_id, sender, &content, Some(invitee)).await;

    Ok(Json(json!({
        "event_id": event_id,
        "room_id": room_id,
        "state": "invited"
    })))
}
