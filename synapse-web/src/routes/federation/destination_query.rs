//! `GET /_matrix/federation/v1/query/destination` — 本机对某目标的联邦发送状态。
//!
//! 从 `events.rs` 抽出：该端点从「公共路由 + 常量 0」改成「联邦鉴权 + 真实状态」后
//! 逻辑自成一类，独立成文件也便于 `events.rs` 继续待在行数棘轮之下。

use crate::middleware::FederationRequestAuth;
use crate::routes::context::FederationContext;
use crate::routes::extractors::MatrixQuery;
use axum::extract::{Extension, Json, State};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::*;

/// Query parameters accepted by [`query_destination`].
///
/// `destination` selects the remote server whose send/retry state is reported;
/// it defaults to this server. Unknown keys are ignored (the endpoint has
/// always been tolerant), but the key set is typed so the contract can see it.
#[derive(Debug, Default, Deserialize)]
pub(super) struct QueryDestinationQuery {
    #[serde(default)]
    destination: Option<String>,
}

/// See [`query_destination`].
///
/// 这个端点回答的是「本机对 `destination` 的联邦发送现在处于什么状态」。此前它
/// 挂在公共路由上、`retry_*` 又是常量 0：任何匿名请求都拿到一组**看起来像真实
/// 探测结果**的数字，对端据此判断"本机到该目标的链路正常"，运维据此排查时也
/// 只会看到 0。现在两条都改掉：
///
/// * 走联邦鉴权（与 `mod.rs` 里其余联邦读端点一致，未签名请求 401）；
/// * 数值取自 `federation_servers` 的真实连接状态 —— 从未记录过该目标时才是 0，
///   那正是"本机没探测过它"的准确含义。
pub(super) async fn query_destination(
    State(ctx): State<FederationContext>,
    Extension(_auth): Extension<FederationRequestAuth>,
    MatrixQuery(params): MatrixQuery<QueryDestinationQuery>,
) -> Result<Json<Value>, ApiError> {
    // Spec shape `{default, available}` — the builder already carries `default`.
    let room_versions = federation_room_versions_capability();
    let destination = params.destination.filter(|d| !d.is_empty()).unwrap_or_else(|| ctx.server_name.clone());

    let state = ctx.admin_federation_service.get_destination(&destination).await?;
    let retry_last_ts = state.as_ref().and_then(|info| info.retry_last_ts).unwrap_or(0);
    let last_successful_ts = state.as_ref().and_then(|info| info.last_successful_ts).unwrap_or(0);

    Ok(Json(json!({
        "server_name": ctx.server_name,
        "destination": destination,
        "retry_last_ts": retry_last_ts,
        "last_successful_ts": last_successful_ts,
        "capabilities": {
            "m.change_password": crate::routes::handlers::versions::change_password_capability_enabled(&ctx.config),
            "m.room_versions": room_versions
        }
    })))
}
