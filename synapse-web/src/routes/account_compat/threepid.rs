use super::*;

/// The `DeleteThreepidRequest` struct.
#[derive(Debug, Deserialize)]
pub(crate) struct DeleteThreepidRequest {
    medium: String,
    address: String,
    /// UIA authentication payload.
    #[serde(default)]
    auth: Option<Value>,
    /// Identity server to unbind from (required for `unbind`, ignored by `delete`).
    #[serde(default)]
    id_server: Option<String>,
    /// Access token for the identity server (required for `unbind`, ignored by `delete`).
    #[serde(default)]
    id_access_token: Option<String>,
}

/// See [`delete_threepid`].
pub(crate) async fn delete_threepid(
    State(ctx): State<AuthContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<DeleteThreepidRequest>,
) -> Result<axum::response::Response, ApiError> {
    if !ctx.config.server.enable_3pid_changes {
        return Err(ApiError::forbidden("3PID changes are disabled on this server".to_string()));
    }
    let user_id = &auth_user.user_id;

    if let Err(uia_response) = ctx
        .account_identity_service
        .require_add_threepid_uia(&ctx.uia_service, body.auth.as_ref(), user_id, &ctx.credential_auth)
        .await
    {
        return Ok((StatusCode::UNAUTHORIZED, Json(uia_response)).into_response());
    }

    ctx.account_identity_service.remove_threepid(user_id, &body.medium, &body.address).await?;

    Ok(Json(json!({})).into_response())
}

/// See [`unbind_threepid`].
pub(crate) async fn unbind_threepid(
    State(ctx): State<AuthContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<DeleteThreepidRequest>,
) -> Result<axum::response::Response, ApiError> {
    if !ctx.config.server.enable_3pid_changes {
        return Err(ApiError::forbidden("3PID changes are disabled on this server".to_string()));
    }
    let user_id = &auth_user.user_id;

    if let Err(uia_response) = ctx
        .account_identity_service
        .require_add_threepid_uia(&ctx.uia_service, body.auth.as_ref(), user_id, &ctx.credential_auth)
        .await
    {
        return Ok((StatusCode::UNAUTHORIZED, Json(uia_response)).into_response());
    }

    // If id_server and id_access_token are provided, unbind from the remote
    // identity server first. Local removal proceeds regardless of remote
    // outcome to avoid leaking stale local bindings.
    if let (Some(id_server), Some(id_access_token)) = (&body.id_server, &body.id_access_token) {
        if let Err(e) =
            ctx.identity_service.unbind_three_pid(id_server, id_access_token, &body.address, &body.medium).await
        {
            tracing::warn!(
                id_server = %id_server,
                medium = %body.medium,
                error = %e,
                "Failed to unbind 3PID from remote identity server; proceeding with local removal"
            );
        }
    }

    ctx.account_identity_service.remove_threepid(user_id, &body.medium, &body.address).await?;

    Ok(Json(json!({})).into_response())
}
