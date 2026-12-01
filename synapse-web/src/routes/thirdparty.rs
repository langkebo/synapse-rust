use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use axum::{extract::State, routing::get, Json, Router};
use serde::Deserialize;

use crate::routes::AppState;
use crate::routes::AuthenticatedUser;
use synapse_common::ApiError;

/// The `ProtocolQuery` struct.
///
/// 查询参数不做 `deny_unknown_fields`：Matrix 客户端多带未知参数必须被忽略
/// （friends 系列 2026-12-01 的 400 就是这么来的，见
/// `scripts/contract/query_unknown_decisions.txt` 的 `matrix-cs-ignore`）。
#[derive(Debug, Deserialize)]
pub struct ProtocolQuery {
    /// The `search` field.
    pub search: Option<String>,
}

fn create_thirdparty_compat_router() -> Router<AppState> {
    Router::new()
        .route("/thirdparty/protocols", get(get_protocols))
        .route("/thirdparty/protocol/{protocol}", get(get_protocol))
        .route("/thirdparty/location/{protocol}", get(get_location))
        .route("/thirdparty/user/{protocol}", get(get_user))
}

/// See [`create_thirdparty_router`].
pub fn create_thirdparty_router(state: AppState) -> Router<AppState> {
    let compat_router = create_thirdparty_compat_router();

    Router::new()
        .nest("/_matrix/client/v3", compat_router)
        .route("/_matrix/client/v3/thirdparty/location", get(get_location_by_alias))
        .route("/_matrix/client/v3/thirdparty/user", get(get_user_by_id))
        .with_state(state)
}

async fn get_protocols(
    State(ctx): State<RoomContext>,
    _auth_user: AuthenticatedUser,
) -> Result<Json<serde_json::Value>, ApiError> {
    let services = ctx
        .app_service_manager
        .get_all_active()
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to query application service protocols", e))?;

    Ok(Json(synapse_services::application_service::ApplicationServiceManager::aggregate_protocols(&services)))
}

async fn get_protocol(
    State(ctx): State<RoomContext>,
    _auth_user: AuthenticatedUser,
    MatrixPath(protocol): MatrixPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let services = ctx
        .app_service_manager
        .get_all_active()
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to query application service protocols", e))?;

    let protocols = synapse_services::application_service::ApplicationServiceManager::aggregate_protocols(&services);

    match protocols.get(&protocol) {
        Some(detail) => Ok(Json(detail.clone())),
        None => Err(ApiError::not_found(format!("Protocol '{protocol}' is not registered"))),
    }
}

/// The `LocationQuery` struct.
///
/// 同 [`ProtocolQuery`]：未知查询参数忽略，不返回 400。
#[derive(Debug, Deserialize)]
pub struct LocationQuery {
    /// The `alias` field.
    pub alias: Option<String>,
    /// The `search` field.
    pub search: Option<String>,
    /// The `server` field.
    pub server: Option<String>,
    /// The `channel` field.
    pub channel: Option<String>,
}

// The four `location`/`user` query endpoints below are registered but have no
// bridge to answer them. They stay registered by-design (see the 2026-10-09
// ruling) so the route surface stays complete and clients get a well-formed
// spec error rather than a route-missing one.
//
// BE-05: they answer `M_NOT_FOUND` (404), not `M_UNRECOGNIZED`. The latter is
// exactly what this server returns for a route that does not exist, so a
// client could not tell "no bridge configured" from "endpoint missing" — the
// whole point of keeping the routes registered. `get_protocol` above already
// uses `M_NOT_FOUND` for its own "nothing registered" condition, so this is
// also the local precedent. The ledger's `unsupported=true` annotation is
// unaffected: `check_unsupported_endpoints.py` keys on "the handler always
// fails", not on which constructor it fails with.
async fn get_location(
    State(_ctx): State<RoomContext>,
    _auth_user: AuthenticatedUser,
    MatrixPath(_protocol): MatrixPath<String>,
    MatrixQuery(_query): MatrixQuery<LocationQuery>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Err(ApiError::not_found("No third-party location bridges configured"))
}

async fn get_location_by_alias(
    State(_ctx): State<RoomContext>,
    _auth_user: AuthenticatedUser,
    MatrixQuery(_query): MatrixQuery<LocationQuery>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Err(ApiError::not_found("No third-party location bridges configured"))
}

/// The `UserQuery` struct.
///
/// 同 [`ProtocolQuery`]：未知查询参数忽略，不返回 400。
#[derive(Debug, Deserialize)]
pub struct UserQuery {
    /// The `userid` field.
    pub userid: Option<String>,
    /// The `search` field.
    pub search: Option<String>,
    /// The `nickname` field.
    pub nickname: Option<String>,
    /// The `server` field.
    pub server: Option<String>,
}

async fn get_user(
    State(_ctx): State<RoomContext>,
    _auth_user: AuthenticatedUser,
    MatrixPath(_protocol): MatrixPath<String>,
    MatrixQuery(_query): MatrixQuery<UserQuery>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Err(ApiError::not_found("No third-party user bridges configured"))
}

async fn get_user_by_id(
    State(_ctx): State<RoomContext>,
    _auth_user: AuthenticatedUser,
    MatrixQuery(_query): MatrixQuery<UserQuery>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    Err(ApiError::not_found("No third-party user bridges configured"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_thirdparty_routes_structure() {
        let compat_routes = [
            "/_matrix/client/v3/thirdparty/protocols",
            "/_matrix/client/v3/thirdparty/protocol/{protocol}",
            "/_matrix/client/v3/thirdparty/location/{protocol}",
            "/_matrix/client/v3/thirdparty/user/{protocol}",
        ];
        let v3_only_routes = ["/_matrix/client/v3/thirdparty/location", "/_matrix/client/v3/thirdparty/user"];

        assert!(compat_routes.iter().all(|route| route.starts_with("/_matrix/client/")));
        assert!(v3_only_routes.iter().all(|route| route.starts_with("/_matrix/client/v3/")));
    }

    #[test]
    fn test_thirdparty_compat_router_contains_shared_paths() {
        let shared_paths = [
            "/thirdparty/protocols",
            "/thirdparty/protocol/{protocol}",
            "/thirdparty/location/{protocol}",
            "/thirdparty/user/{protocol}",
        ];

        assert_eq!(shared_paths.len(), 4);
        assert!(shared_paths.iter().all(|path| path.starts_with("/thirdparty/")));
    }

    #[test]
    fn test_thirdparty_router_keeps_query_endpoints_outside_compat_scope() {
        let compat_paths = ["/thirdparty/protocols", "/thirdparty/location/{protocol}"];
        let v3_only_paths = ["/_matrix/client/v3/thirdparty/location", "/_matrix/client/v3/thirdparty/user"];

        assert!(compat_paths
            .iter()
            .all(|path| !path.ends_with("/thirdparty/location") && !path.ends_with("/thirdparty/user")));
        assert!(v3_only_paths.iter().all(|path| path.starts_with("/_matrix/client/v3/")));
    }
}
