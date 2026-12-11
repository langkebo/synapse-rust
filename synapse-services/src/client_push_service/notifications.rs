//! 通知收件箱与单房间通知的分页、`only` 过滤与 ack。

use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;
use synapse_storage::push::{NotificationPageQuery, NotificationRow};

use super::{
    ClientPushService, NotificationFilters, NotificationsPage, RoomNotificationsPage, DEFAULT_NOTIFICATIONS_LIMIT,
    MAX_NOTIFICATIONS_LIMIT,
};

/// Normalises the `limit` of a notifications request.
fn normalize_notifications_limit(limit: Option<i64>) -> Result<i64, ApiError> {
    match limit {
        None => Ok(DEFAULT_NOTIFICATIONS_LIMIT),
        Some(limit) if limit < 0 => Err(ApiError::invalid_param("`limit` must not be negative")),
        Some(limit) => Ok(limit.min(MAX_NOTIFICATIONS_LIMIT)),
    }
}

/// Parses a `from` cursor produced by [`NotificationsPage::next_token`].
fn parse_notification_cursor(from: &str) -> Result<(i64, i64), ApiError> {
    let invalid = || {
        ApiError::invalid_param(format!("invalid `from` token `{from}`; pass back the `next_token` of a previous page"))
    };
    let (ts, id) = from.split_once('_').ok_or_else(invalid)?;
    let ts = ts.parse::<i64>().map_err(|_| invalid())?;
    let id = id.parse::<i64>().map_err(|_| invalid())?;
    Ok((ts, id))
}

/// Serialises one inbox row as the Matrix notification object.
fn notification_json(row: &NotificationRow) -> Value {
    json!({
        "notification_id": row.id,
        "event_id": row.event_id,
        "room_id": row.room_id,
        "ts": row.ts,
        // D-62 修法①：`profile_tag` 取自同名真列（规范语义："命中的推送规则的
        // profile tag"），`notification_type` 作为**独立键**并列暴露 —— 信息是
        // 旧形状的超集，不再用错了语义的键承载通知类型。
        "profile_tag": row.profile_tag,
        "notification_type": row.notification_type,
        "read": row.is_read.unwrap_or(false)
    })
}

impl ClientPushService {
    /// One page of `GET /_matrix/client/v3/notifications`.
    ///
    /// `from` is the opaque `next_token` of a previous page; an absent or empty
    /// value starts at the newest row. `filters` comes from
    /// [`NotificationFilters::from_only_params`].
    ///
    /// The response cursor is derived from one extra probe row: the store is
    /// asked for `limit + 1` rows and the extra row is dropped, so `next_token`
    /// is `Some` exactly when another page exists. A caller that loops until it
    /// sees `null` therefore never misses rows, and never loops forever.
    pub async fn get_notifications_page(
        &self,
        user_id: &str,
        limit: Option<i64>,
        from: Option<&str>,
        filters: NotificationFilters,
    ) -> Result<NotificationsPage, ApiError> {
        let limit = normalize_notifications_limit(limit)?;
        let cursor = match from {
            Some(from) if !from.is_empty() => Some(parse_notification_cursor(from)?),
            _ => None,
        };

        let query = NotificationPageQuery {
            // Clamped to <= MAX_NOTIFICATIONS_LIMIT above, so `+ 1` cannot overflow.
            limit: limit + 1,
            cursor,
            room_ids: filters.room_ids,
            event_types: filters.event_types,
            senders: filters.senders,
        };

        let mut rows = self
            .push_storage
            .get_notifications(user_id, &query)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        let has_more = i64::try_from(rows.len()).unwrap_or(i64::MAX) > limit;
        rows.truncate(usize::try_from(limit).unwrap_or(0));
        let next_token = if has_more { rows.last().map(|row| format!("{}_{}", row.ts, row.id)) } else { None };

        Ok(NotificationsPage { notifications: rows.iter().map(notification_json).collect(), next_token })
    }

    /// See [`get_notifications_page`].
    ///
    /// Convenience wrapper for internal callers that want the first page with no
    /// filters and do not paginate.
    pub async fn get_notifications(&self, user_id: &str, limit: i64) -> Result<Vec<Value>, ApiError> {
        Ok(self.get_notifications_page(user_id, Some(limit), None, NotificationFilters::default()).await?.notifications)
    }

    /// One page of a **single room's** notifications, with the same `only`
    /// filters and keyset cursor as the global inbox.
    ///
    /// The legacy room query could only order by `ts`, so `only=type:` /
    /// `only=sender:` had nothing to match against (`notifications` has no event
    /// type); reusing the inbox query gives those filters the backing event.
    /// A `room_id:` filter that does not include `room_id` yields an empty page
    /// instead of leaking other rooms into a room-scoped endpoint.
    pub async fn get_room_notifications_page(
        &self,
        user_id: &str,
        room_id: &str,
        limit: i64,
        from: Option<&str>,
        filters: NotificationFilters,
    ) -> Result<RoomNotificationsPage, ApiError> {
        if !filters.room_ids.is_empty() && !filters.room_ids.iter().any(|id| id == room_id) {
            return Ok(RoomNotificationsPage { notifications: Vec::new(), next_token: None });
        }

        let limit = limit.clamp(1, MAX_NOTIFICATIONS_LIMIT);
        let cursor = match from {
            Some(from) if !from.is_empty() => Some(parse_notification_cursor(from)?),
            _ => None,
        };

        let query = NotificationPageQuery {
            // Clamped above, so `+ 1` cannot overflow.
            limit: limit + 1,
            cursor,
            room_ids: vec![room_id.to_owned()],
            event_types: filters.event_types,
            senders: filters.senders,
        };

        let mut rows = self
            .push_storage
            .get_notifications(user_id, &query)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        let has_more = i64::try_from(rows.len()).unwrap_or(i64::MAX) > limit;
        rows.truncate(usize::try_from(limit).unwrap_or(0));
        let next_token = if has_more { rows.last().map(|row| format!("{}_{}", row.ts, row.id)) } else { None };

        let notifications = rows
            .iter()
            .map(|row| {
                json!({
                    "event_id": row.event_id,
                    "room_id": row.room_id,
                    "ts": row.ts,
                    "profile_tag": row.profile_tag,
                    "notification_type": row.notification_type,
                    "read": row.is_read.unwrap_or(false),
                    "room_name": Value::Null,
                    "sender": Value::Null,
                    "prio": "high",
                    "client_action": "notify"
                })
            })
            .collect();

        Ok(RoomNotificationsPage { notifications, next_token })
    }

    /// See [`ack_notification`].
    pub async fn ack_notification(&self, notification_id: i64, user_id: &str) -> Result<bool, ApiError> {
        let result = self
            .push_storage
            .ack_notification(notification_id, user_id, current_timestamp_millis())
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to ack notification", e))?;
        let success = result.is_some();
        // OBS-01 (P1): 通知 ack 留痕（仅当成功时记录，避免失败噪声日志）。
        if success {
            ::tracing::info!(
                target: "security_audit",
                event = "notification_acked",
                user_id = %user_id,
                notification_id = notification_id,
                "Notification acknowledged"
            );
        }
        Ok(success)
    }
}
