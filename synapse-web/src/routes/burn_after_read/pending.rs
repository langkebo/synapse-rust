//! Pending-burn listing: cursor pagination and the legacy `events` alias (B29).

use serde::Deserialize;
use serde_json::{json, Value};

use crate::routes::PaginatedResponse;
use synapse_common::ApiError;
use synapse_services::burn_after_read_service::BurnEvent;

/// 分页参数：`limit` 单页条数，`from` 为上一页返回的 `next_batch` 游标。
///
/// 游标格式 `{delete_ts}:{id}`，与列表排序键 `(delete_ts, id)` 一致；相比
/// offset 分页，持续焚毁导致的列表收缩不会让翻页重复或漏项。
#[derive(Debug, Deserialize)]
pub struct PendingBurnsQuery {
    /// 单页条数，默认 200，上限 1000。
    pub limit: Option<i64>,
    /// 上一页响应里的 `next_batch`。
    pub from: Option<String>,
}

const BURN_PENDING_DEFAULT_LIMIT: i64 = 200;
const BURN_PENDING_MAX_LIMIT: i64 = 1_000;

/// 解析 `{delete_ts}:{id}` 游标；缺省或格式错误都按「从头开始」处理。
fn parse_pending_cursor(from: Option<&str>) -> Option<(i64, i64)> {
    let (ts, id) = from?.split_once(':')?;
    Some((ts.parse().ok()?, id.parse().ok()?))
}

fn pending_burn_json(p: &BurnEvent) -> Value {
    json!({
        "event_id": p.event_id,
        "created_at": p.created_ts,
        "delete_ts": p.delete_ts,
        // Processed rows stay listed for a retention window so an
        // offline client can still learn that the message burned.
        "is_processed": p.is_processed,
        "is_dead_letter": p.is_dead_letter,
        // B30: `cancelled` 表示服务端因房间失格放弃了撤回，客户端应立即清理本地
        // 副本；`null` 表示登记行缺失（老明文数据），按非取消处理。
        "state": p.state,
    })
}

/// 把服务层返回的 pending 行组装成分页响应体。
///
/// B29：`events` 是分页引入前就存在的兼容字段，老客户端不会读 `next_batch`。
/// 因此**不带任何分页参数**的调用（`from`、`limit` 都缺省）必须在 `events` 里
/// 一次拿到全量，否则超出首页的行永远不会被客户端清理。显式分页的客户端读
/// `items` + `next_batch`，此时 `events` 与 `items` 保持一致。
pub(super) fn build_pending_burns_body(pending: Vec<BurnEvent>, query: &PendingBurnsQuery) -> Result<Value, ApiError> {
    let total = pending.len() as i64;
    let limit =
        synapse_common::pagination::clamp_page_limit(query.limit, BURN_PENDING_DEFAULT_LIMIT, BURN_PENDING_MAX_LIMIT);
    let cursor = parse_pending_cursor(query.from.as_deref());
    let legacy = query.from.is_none() && query.limit.is_none();
    let all_events: Vec<Value> = if legacy { pending.iter().map(pending_burn_json).collect() } else { Vec::new() };

    let mut matching: Vec<_> = match cursor {
        Some(c) => pending.into_iter().filter(|p| (p.delete_ts, p.id) > c).collect(),
        None => pending,
    };
    let has_more = matching.len() as i64 > limit;
    matching.truncate(limit as usize);
    let next_batch = has_more.then(|| matching.last().map(|p| format!("{}:{}", p.delete_ts, p.id))).flatten();

    let items: Vec<Value> = matching.into_iter().map(|p| pending_burn_json(&p)).collect();
    let events = if legacy { all_events } else { items.clone() };

    // 复用 `PaginatedResponse` 作为分页信封；同时保留既有 `events` 字段，
    // 避免已有客户端因键名从 `events` 变成 `items` 而失效。
    let page = PaginatedResponse::<Value> { items, total: Some(total), limit, next_batch };
    let mut body = serde_json::to_value(page)
        .map_err(|e| ApiError::internal_with_cause("Failed to serialize pending burns", e))?;
    if let Some(obj) = body.as_object_mut() {
        obj.insert("events".to_string(), Value::Array(events));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending_event(id: i64) -> BurnEvent {
        BurnEvent {
            id,
            event_id: format!("$e{id}:example.com"),
            room_id: "!room:example.com".into(),
            user_id: "@alice:example.com".into(),
            created_ts: 0,
            delete_ts: id,
            is_processed: false,
            is_dead_letter: false,
            state: None,
        }
    }

    /// B29：不传分页参数的老客户端不会翻页，`events` 必须保持分页前的全量语义。
    #[test]
    fn legacy_pending_request_returns_the_full_events_alias() {
        let pending: Vec<_> = (1..=250).map(pending_event).collect();
        let body = build_pending_burns_body(pending, &PendingBurnsQuery { limit: None, from: None }).unwrap();

        assert_eq!(body["items"].as_array().unwrap().len(), 200, "items stays capped by the default page size");
        assert_eq!(body["events"].as_array().unwrap().len(), 250, "legacy clients must not lose rows beyond page one");
        assert_eq!(body["total"].as_i64(), Some(250));
        assert_eq!(body["next_batch"].as_str(), Some("200:200"));
    }

    /// B29：显式分页的客户端读 items + next_batch，events 与 items 保持一致。
    #[test]
    fn paginated_pending_request_keeps_events_in_sync_with_items() {
        let pending: Vec<_> = (1..=250).map(pending_event).collect();
        let body = build_pending_burns_body(pending, &PendingBurnsQuery { limit: Some(10), from: None }).unwrap();

        assert_eq!(body["items"].as_array().unwrap().len(), 10);
        assert_eq!(body["events"], body["items"], "an explicitly paginated response must not inline the full list");
    }

    /// 游标按 `(delete_ts, id)` 续页，且返回的游标能接上最后一行的位置。
    #[test]
    fn pending_cursor_continues_after_the_last_seen_row() {
        let pending: Vec<_> = (1..=25).map(pending_event).collect();
        let body =
            build_pending_burns_body(pending, &PendingBurnsQuery { limit: Some(10), from: Some("10:10".into()) })
                .unwrap();

        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 10);
        assert_eq!(items[0]["event_id"], "$e11:example.com");
        assert_eq!(body["next_batch"].as_str(), Some("20:20"));
    }

    /// B30：取消终态必须随 pending 行下发，客户端才能与「已焚毁」区分。
    #[test]
    fn cancelled_pending_row_exposes_its_registry_state() {
        let mut event = pending_event(3);
        event.is_processed = true;
        event.state = Some("cancelled".into());

        let body = build_pending_burns_body(vec![event], &PendingBurnsQuery { limit: None, from: None }).unwrap();

        assert_eq!(body["items"][0]["state"], "cancelled");
        assert_eq!(body["events"][0]["state"], "cancelled");
    }
}
