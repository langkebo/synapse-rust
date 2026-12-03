use crate::routes::context::AdminContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::MatrixJson;
use crate::routes::{AdminUser, AppState};
use axum::{extract::State, http::HeaderMap, response::IntoResponse, Json};
use serde::{Deserialize, Serialize};
use synapse_common::ApiError;
use synapse_services::feature_flag_service::{CreateFeatureFlagRequest, FeatureFlagFilters, UpdateFeatureFlagRequest};

fn decode_feature_flag_cursor(cursor: Option<&str>) -> Option<(i64, &str)> {
    let cursor = cursor?;
    let (updated_ts, flag_key) = cursor.split_once('|')?;
    let updated_ts = updated_ts.parse::<i64>().ok()?;
    if flag_key.is_empty() {
        return None;
    }
    Some((updated_ts, flag_key))
}

fn encode_feature_flag_cursor(updated_ts: i64, flag_key: &str) -> String {
    format!("{updated_ts}|{flag_key}")
}

#[cfg(test)]
mod cursor_tests {
    use super::{decode_feature_flag_cursor, encode_feature_flag_cursor};

    #[test]
    fn test_feature_flag_cursor_round_trip() {
        let cursor = encode_feature_flag_cursor(1_700_000_000_000, "my.flag");
        assert_eq!(decode_feature_flag_cursor(Some(&cursor)), Some((1_700_000_000_000, "my.flag")));
    }

    #[test]
    fn test_feature_flag_cursor_rejects_invalid_value() {
        assert_eq!(decode_feature_flag_cursor(Some("bad-cursor")), None);
        assert_eq!(decode_feature_flag_cursor(Some("123|")), None);
    }
}

/// The `FeatureFlagListQuery` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureFlagListQuery {
    /// The `target_scope` field.
    pub target_scope: Option<String>,
    /// The `status` field.
    pub status: Option<String>,
    /// The `limit` field.
    pub limit: Option<i64>,
    /// The `from` field.
    pub from: Option<String>,
}

/// The `FeatureFlagListResponse` struct.
#[derive(Debug, Serialize)]
pub struct FeatureFlagListResponse<T> {
    /// The `flags` field.
    pub flags: Vec<T>,
    /// The `total` field.
    pub total: i64,
    /// The `next_batch` field.
    pub next_batch: Option<String>,
}

/// See [`create_feature_flag`].
pub async fn create_feature_flag(
    State(ctx): State<AdminContext>,
    headers: HeaderMap,
    admin_user: AdminUser,
    MatrixJson(body): MatrixJson<CreateFeatureFlagRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let request_id = request_id(&headers);
    let flag = ctx.feature_flag_service.create_flag(&admin_user.user_id, &request_id, body).await?;
    Ok(Json(flag))
}

/// See [`update_feature_flag`].
pub async fn update_feature_flag(
    State(ctx): State<AdminContext>,
    headers: HeaderMap,
    admin_user: AdminUser,
    MatrixPath(flag_key): MatrixPath<String>,
    MatrixJson(body): MatrixJson<UpdateFeatureFlagRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let request_id = request_id(&headers);
    let flag = ctx.feature_flag_service.update_flag(&admin_user.user_id, &request_id, &flag_key, body).await?;
    Ok(Json(flag))
}

/// See [`delete_feature_flag`].
pub async fn delete_feature_flag(
    State(ctx): State<AdminContext>,
    headers: HeaderMap,
    admin_user: AdminUser,
    MatrixPath(flag_key): MatrixPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let request_id = request_id(&headers);
    ctx.feature_flag_service.delete_flag(&admin_user.user_id, &request_id, &flag_key).await?;
    Ok(Json(serde_json::json!({})))
}

/// See [`get_feature_flag`].
pub async fn get_feature_flag(
    State(ctx): State<AdminContext>,
    MatrixPath(flag_key): MatrixPath<String>,
    _admin_user: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    let flag = ctx.feature_flag_service.get_flag(&flag_key).await?;
    Ok(Json(flag))
}

/// See [`list_feature_flags`].
pub async fn list_feature_flags(
    State(ctx): State<AdminContext>,
    MatrixQuery(query): MatrixQuery<FeatureFlagListQuery>,
    _admin_user: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    let cursor = decode_feature_flag_cursor(query.from.as_deref());
    if query.from.is_some() && cursor.is_none() {
        return Err(ApiError::bad_request("Invalid from cursor".to_string()));
    }

    let filters = FeatureFlagFilters {
        target_scope: query.target_scope,
        status: query.status,
        limit: synapse_common::pagination::clamp_page_limit(query.limit, 50, 200),
        cursor_updated_ts: cursor.map(|(updated_ts, _)| updated_ts),
        cursor_flag_key: cursor.map(|(_, flag_key)| flag_key.to_string()),
    };
    let (flags, total) = ctx.feature_flag_service.list_flags(filters).await?;
    let next_batch = flags
        .last()
        .map(|flag| encode_feature_flag_cursor(flag.updated_ts, &flag.flag_key))
        .filter(|_| flags.len() as i64 == synapse_common::pagination::clamp_page_limit(query.limit, 50, 200));
    Ok(Json(FeatureFlagListResponse { flags, total, next_batch }))
}

/// See [`create_feature_flags_router`].
pub fn create_feature_flags_router(state: AppState) -> axum::Router<AppState> {
    use axum::routing::*;

    axum::Router::new()
        .route("/_synapse/admin/v1/feature-flags", post(create_feature_flag).get(list_feature_flags))
        .route(
            "/_synapse/admin/v1/feature-flags/{flag_key}",
            get(get_feature_flag).patch(update_feature_flag).delete(delete_feature_flag),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            <crate::routes::context::AdminContext as axum::extract::FromRef<crate::routes::AppState>>::from_ref(&state),
            crate::middleware::admin_auth_middleware,
        ))
        .with_state(state)
}

fn request_id(headers: &HeaderMap) -> String {
    crate::utils::auth::resolve_request_id(headers)
}
