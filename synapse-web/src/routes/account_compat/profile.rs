use super::*;
use crate::routes::AppState;
use synapse_services::account_data_service::EXTENDED_PROFILE_DATA_TYPE;

/// See [`get_profile`].
pub(crate) async fn get_profile(
    State(ctx): State<AuthContext>,
    State(app): State<AppState>,
    headers: HeaderMap,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;
    // O-5: Rate limit per-caller for profile reads.
    take_rc_profile_for_caller(&ctx, &headers, &user_id).await?;
    enforce_profile_visibility(ctx.token_auth.as_ref(), &ctx.account_identity_service, &headers, &user_id).await?;

    // Remote user: proxy profile query via federation.
    // Reference: element-hq/synapse `synapse/handlers/profile.py::ProfileHandler.get_profile`
    if let Some(remote_profile) = try_fetch_remote_profile(&ctx, &user_id).await? {
        return Ok(Json(remote_profile));
    }

    let mut profile = ctx.registration_service.get_profile(&user_id).await?;
    // D-13：MSC4133 扩展资料字段（resume/gender 等）存放在 account_data 的
    // `uk.tcpip.msc4133.profile` 文档里，整包 GET /profile/{userId} 必须把它们合并进来，
    // 与逐字段扩展端点语义一致；标准字段以 registration profile 为准，不被覆盖。
    let extended = app.services.core.account_data_service.get_account_data(&user_id, EXTENDED_PROFILE_DATA_TYPE).await;
    match extended {
        Ok(doc) => merge_extended_profile_fields(&mut profile, doc),
        Err(error) => {
            tracing::warn!(user_id = %user_id, error = %error, "failed to read extended profile document; returning base profile");
        }
    }

    Ok(Json(profile))
}

/// Merge the MSC4133 extended-profile document into the standard profile response.
///
/// Standard fields (`user_id` / `displayname` / `avatar_url`) always win; extended
/// fields are added when absent. Non-object documents are ignored (mirrors the
/// tolerant read in `extended_profile::load_extended_profile_document`).
pub(crate) fn merge_extended_profile_fields(profile: &mut Value, extended: Option<Value>) {
    let Some(extended_object) = extended.and_then(|value| match value {
        Value::Object(map) => Some(map),
        _ => None,
    }) else {
        return;
    };
    let Some(profile_object) = profile.as_object_mut() else {
        return;
    };
    for (key, value) in extended_object {
        profile_object.entry(key).or_insert(value);
    }
}
