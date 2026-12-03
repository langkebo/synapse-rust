//! `GET /rooms/{room_id}/summary/members` 分页成员查询（BE-02）。
//!
//! 原实现把房间全量成员一次性返回；这里接 `?limit/?from`，上限收敛在
//! [`RoomSummaryService::get_members_page`] 内完成。

use axum::{extract::State, response::IntoResponse};
use serde::Deserialize;

use crate::routes::context::RoomContext;
use crate::routes::extractors::{MatrixPath, MatrixQuery, RoomId};
use crate::routes::response_helpers::json_vec_from;
use crate::routes::AuthenticatedUser;
use synapse_common::ApiError;
use synapse_services::room::summary::RoomSummaryMember;

use super::{ensure_room_summary_read_access, MemberResponse};

/// `limit` / `from` 查询参数；未知参数拒绝。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MembersPageQuery {
    /// 单页条数（缺省 100，clamp 到 1..=500）。
    pub limit: Option<i64>,
    /// 起始偏移（负数按 0 处理）。
    pub from: Option<i64>,
}

/// See [`get_members`].
pub async fn get_members(
    State(ctx): State<RoomContext>,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<MembersPageQuery>,
    auth_user: AuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    ensure_room_summary_read_access(&ctx, &auth_user, &room_id).await?;

    let members: Vec<RoomSummaryMember> =
        ctx.room_service.room_summary_service().get_members_page(&room_id, query.limit, query.from).await?;

    Ok(json_vec_from::<_, MemberResponse>(members))
}
