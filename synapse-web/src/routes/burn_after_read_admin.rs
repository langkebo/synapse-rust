// 阅后即焚的管理端运维接口：死信查询、死信重放与失败任务重放。
//
// 与 `burn_after_read.rs` 分文件，避免路由文件随运维接口增长突破体量上限。

use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::routes::{AdminUser, ApiError, AppState};

/// 管理端重放请求：`limit` 为本次最多重排的任务数。
#[derive(Debug, Default, Deserialize)]
pub struct ReplayFailedRedactionsQuery {
    /// 本次最多重排的 `failed` 任务数（默认 100，上限 1000）。
    pub limit: Option<i64>,
}

/// B41：重放是不可逆的运维动作，除管理员鉴权中间件的通用访问审计外，再写
/// 一条业务审计，记录本次实际重放条数与 `limit`。
///
/// 审计写入失败只告警、不改变响应：重放副作用已经发生，返回 500 会诱导运维
/// 重复点击，导致更多任务被重排。
async fn record_replay_audit(
    state: &AppState,
    admin_id: &str,
    headers: &HeaderMap,
    action: &str,
    resource_type: &str,
    limit: i64,
    replayed: u64,
) {
    let request = synapse_services::admin_audit_service::CreateAuditEventRequest {
        actor_id: admin_id.to_owned(),
        action: action.to_owned(),
        resource_type: resource_type.to_owned(),
        resource_id: "bulk".to_owned(),
        result: "success".to_owned(),
        request_id: crate::utils::auth::resolve_request_id(headers),
        details: Some(json!({ "limit": limit, "replayed": replayed })),
    };
    if let Err(e) = state.services.admin.security.admin_audit_service.create_event(request).await {
        ::tracing::warn!(error = %e, action, admin_id, "写入管理端重放审计失败");
    }
}

/// 管理端手动重放失败的阅后即焚撤回任务（P1-4）。
///
/// POST /_synapse/admin/v1/burn/redaction/replay
///
/// 只重排 `state = 'failed'` 的任务：它们已经越过自动重试预算，必须由管理员
/// 确认后才重新执行。返回本次实际重排的条数。
pub async fn replay_failed_burn_redactions(
    admin: AdminUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ReplayFailedRedactionsQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1_000);
    let replayed = state.services.extensions.burn_after_read.replay_failed_redaction_jobs(limit).await?;
    record_replay_audit(
        &state,
        &admin.user_id,
        &headers,
        "burn.redaction.replay",
        "burn_redaction_job",
        limit,
        replayed,
    )
    .await;
    Ok(Json(json!({ "replayed": replayed })))
}

/// 管理端死信查询/重放请求：`limit` 为本次最多返回或重放的条数。
#[derive(Debug, Default, Deserialize)]
pub struct DeadLetterLimitQuery {
    /// 本次最多返回或重放的条数（默认 100，上限 1000）。
    pub limit: Option<i64>,
}

/// 管理端焚毁死信**列表**请求（B40）。
///
/// 分页用 `id` 升序 keyset：把上一页最后一行的 `id` 作为 `after_id` 传回即可。
#[derive(Debug, Default, Deserialize)]
pub struct DeadLetterBurnListQuery {
    /// 本次最多返回的条数（默认 100，上限 1000）。
    pub limit: Option<i64>,
    /// 只返回该会话的死信（可选）。
    pub room_id: Option<String>,
    /// 只返回该用户的死信（可选）。
    pub user_id: Option<String>,
    /// 只返回 `last_error` 包含该子串的死信（可选，按字面量匹配）。
    pub error: Option<String>,
    /// 游标：只返回 `id > after_id` 的行（可选）。
    pub after_id: Option<i64>,
}

/// 管理端媒体死信**列表**请求（B40）。
///
/// 分页用 `(created_at, event_id)` 复合 keyset：把上一页最后一行的这两个字段
/// 分别作为 `after_created_at` / `after_event_id` 传回即可。
#[derive(Debug, Default, Deserialize)]
pub struct DeadLetterMediaListQuery {
    /// 本次最多返回的条数（默认 100，上限 1000）。
    pub limit: Option<i64>,
    /// 只返回该会话的死信（可选）。
    pub room_id: Option<String>,
    /// 只返回该用户（发送者）的死信（可选）。
    pub user_id: Option<String>,
    /// 游标：只返回 `created_at > after_created_at`（或同 `created_at` 且
    /// `event_id > after_event_id`）的行（可选）。
    pub after_created_at: Option<i64>,
    /// 与 `after_created_at` 搭配的复合游标后半段（可选）。
    pub after_event_id: Option<String>,
}

/// 管理端手动重放阅后即焚死信行（B31）。
///
/// POST /_synapse/admin/v1/burn/pending/replay
///
/// 只重放未进入终态的死信行：清零重试预算并立即到期，下一轮 sweep 会重新
/// 解析原作者。返回本次实际重放条数。
pub async fn replay_dead_letter_burns(
    admin: AdminUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DeadLetterLimitQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1_000);
    let replayed = state.services.extensions.burn_after_read.replay_dead_letter_burns(limit).await?;
    record_replay_audit(&state, &admin.user_id, &headers, "burn.pending.replay", "burn_pending_row", limit, replayed)
        .await;
    Ok(Json(json!({ "replayed": replayed })))
}

/// 管理端查询焚毁死信行（B36）。
///
/// GET /_synapse/admin/v1/burn/pending/dead-letters
///
/// 只列未进入终态的行：`is_processed = FALSE AND is_dead_letter = TRUE`。
pub async fn list_dead_letter_burns(
    _admin: AdminUser,
    State(state): State<AppState>,
    Query(query): Query<DeadLetterBurnListQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1_000);
    // 负数游标没有意义：当作「从头开始」，避免非法输入让 SQL 少返回一页。
    let after_id = query.after_id.filter(|v| *v >= 0);
    let rows = state
        .services
        .extensions
        .burn_after_read
        .list_dead_letter_burns(
            limit,
            query.room_id.as_deref(),
            query.user_id.as_deref(),
            query.error.as_deref(),
            after_id,
        )
        .await?;
    let dead_letters: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "user_id": r.user_id,
                "room_id": r.room_id,
                "event_id": r.event_id,
                "created_ts": r.created_ts,
                "delete_ts": r.delete_ts,
                "retry_count": r.retry_count,
                "last_error": r.last_error,
            })
        })
        .collect();
    Ok(Json(json!({ "dead_letters": dead_letters })))
}

/// 管理端查询媒体清理死信（B36 / B40）。
///
/// 每行带 `room_id`、`user_id` 与 `created_at`，运维可定位死信所属会话、
/// 发送者与登记时间；登记行已被并发清理的死信不再出现在列表中。
///
/// GET /_synapse/admin/v1/burn/media/dead-letters
pub async fn list_dead_letter_media(
    _admin: AdminUser,
    State(state): State<AppState>,
    Query(query): Query<DeadLetterMediaListQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1_000);
    // 负数游标过滤掉，避免非法输入导致分页从负数区间开始。
    let after_created_at = query.after_created_at.filter(|v| *v >= 0);
    // R3：复合游标必须成对出现。只给 `after_event_id` 时 SQL 里的
    // `after_created_at IS NULL` 会把整个游标条件短路，静默回到第一页，
    // 客户端会在同一页上无限循环。
    if after_created_at.is_none() && query.after_event_id.is_some() {
        return Err(ApiError::invalid_param(
            "after_event_id requires after_created_at; pass both cursor fields or neither",
        ));
    }
    let (rows, skipped) = state
        .services
        .extensions
        .burn_after_read
        .list_dead_letter_media(
            limit,
            query.room_id.as_deref(),
            query.user_id.as_deref(),
            after_created_at,
            query.after_event_id.as_deref(),
        )
        .await?;
    let dead_letters: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "event_id": r.event_id,
                "room_id": r.room_id,
                "user_id": r.user_id,
                "created_at": r.created_at,
            })
        })
        .collect();
    // B46: keep the pre-`dead_letters` field so existing admin tooling that
    // reads `event_ids` keeps working; the richer `dead_letters` rows are
    // additive.
    let event_ids: Vec<&str> = rows.iter().map(|row| row.event_id.as_str()).collect();
    // R4：登记行被并发清理时会跳过，响应条数可能少于 limit；`skipped` 让运维
    // 知道这一页不完整，而不是误判已到末页。
    Ok(Json(json!({ "dead_letters": dead_letters, "event_ids": event_ids, "skipped": skipped })))
}

/// 管理端手动重放媒体清理死信（B36）。
///
/// POST /_synapse/admin/v1/burn/media/replay
pub async fn replay_dead_letter_media(
    admin: AdminUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DeadLetterLimitQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1_000);
    let replayed = state.services.extensions.burn_after_read.replay_dead_letter_media(limit).await?;
    record_replay_audit(
        &state,
        &admin.user_id,
        &headers,
        "burn.media.replay",
        "burn_media_dead_letter",
        limit,
        replayed,
    )
    .await;
    Ok(Json(json!({ "replayed": replayed })))
}
