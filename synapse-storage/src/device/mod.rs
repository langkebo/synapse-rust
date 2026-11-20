use async_trait::async_trait;
use sqlx::{Pool, Postgres};
use std::collections::HashMap;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

mod crud;
mod delete;
mod device_list;
mod queries;

// ── Trait ───────────────────────────────────────────────────────────────

/// Focused trait for the device-list methods used by
/// [`AccountDeviceListService`](synapse_services::account_device_list_service::AccountDeviceListService).
#[async_trait]
pub trait DeviceListStoreApi: Send + Sync {
    /// See [`DeviceStorage::record_device_list_change`].
    ///
    /// **刻意不接收 `stream_id`**：调用方给不出一个本地可用的序号。联邦 EDU 带来的是
    /// **对端的** `stream_id`（毫秒时间戳，量级 1e12），而本表的所有读取都用本地序列
    /// （量级 1e3）做 `stream_id <= to` 的范围过滤 —— 把对端的值存进来，这一行就落在
    /// 每个读取之外（审计 NEW-07）。序号由存储层分配。
    async fn record_device_list_change(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        change_type: &str,
    ) -> Result<i64, sqlx::Error>;

    /// See [`create_device`].
    async fn create_device(
        &self,
        device_id: &str,
        user_id: &str,
        display_name: Option<&str>,
    ) -> Result<Device, sqlx::Error>;

    /// See [`DeviceStorage::delete_user_device`].
    ///
    /// D20：`device_id` 只在**用户内**唯一（`devices` 的主键是 `(user_id, device_id)`），
    /// 所以任何单设备操作都必须带 `user_id`，否则会误伤其他用户的同名设备
    /// （`WEB` / `DESKTOP` 这类固定 id 在不同账号间很常见）。
    async fn delete_device(&self, user_id: &str, device_id: &str) -> Result<(), sqlx::Error>;

    /// See [`get_user_devices`].
    async fn get_user_devices(&self, user_id: &str) -> Result<Vec<Device>, sqlx::Error>;

    /// See [`DeviceStorage::get_user_device`].
    ///
    /// D20：按 `(user_id, device_id)` 定位，不能只按 `device_id`。
    async fn get_device(&self, user_id: &str, device_id: &str) -> Result<Option<Device>, sqlx::Error>;

    /// 跨用户查找同名 `device_id` 的所有设备。
    ///
    /// 只给「按房间 + device_id 反查设备」这类**本身就跨用户**的旧接口使用；
    /// 常规路径请用 [`get_device`](Self::get_device)。
    async fn get_devices_by_id(&self, device_id: &str) -> Result<Vec<Device>, sqlx::Error>;

    /// See [`update_user_device_display_name`].
    async fn update_user_device_display_name(
        &self,
        user_id: &str,
        device_id: &str,
        display_name: &str,
    ) -> Result<u64, sqlx::Error>;

    /// See [`get_max_device_list_stream_id`].
    async fn get_max_device_list_stream_id(&self) -> Result<i64, sqlx::Error>;

    /// See [`get_max_device_list_stream_id_for_user`].
    async fn get_max_device_list_stream_id_for_user(&self, user_id: &str) -> Result<i64, sqlx::Error>;

    /// See [`get_device_list_changed_users`].
    async fn get_device_list_changed_users(
        &self,
        from: i64,
        to: i64,
        requester_id: &str,
    ) -> Result<Vec<String>, sqlx::Error>;

    /// See [`get_device_list_left_users`].
    async fn get_device_list_left_users(
        &self,
        from: i64,
        to: i64,
        requester_id: &str,
    ) -> Result<Vec<String>, sqlx::Error>;

    /// See [`get_users_devices_batch`].
    async fn get_users_devices_batch(
        &self,
        users: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<Device>>, sqlx::Error>;

    /// See [`get_device_list_changes`].
    async fn get_device_list_changes(
        &self,
        since: i64,
        to: i64,
        users: &[String],
    ) -> Result<Vec<(String, Option<String>, String, i64)>, sqlx::Error>;

    /// See [`get_devices_by_user_device_pairs`].
    async fn get_devices_by_user_device_pairs(
        &self,
        user_ids: &[&str],
        device_ids: &[&str],
    ) -> Result<Vec<(String, String, Option<String>, Option<i64>)>, sqlx::Error>;

    /// See [`filter_existing_users`].
    async fn filter_existing_users(&self, users: &[String]) -> Result<Vec<String>, sqlx::Error>;

    // ── incremental device-list polling ──────────────────────────────────

    /// See [`has_device_list_updates_since`].
    async fn has_device_list_updates_since(&self, since_stream_id: i64) -> Result<bool, sqlx::Error>;

    /// See [`get_device_lists_since_with_shared_rooms`].
    async fn get_device_lists_since_with_shared_rooms(
        &self,
        since_stream_id: i64,
        exclude_user_id: &str,
    ) -> Result<(Vec<String>, Vec<String>), sqlx::Error>;

    // ── lazy-loaded members ──────────────────────────────────────────────

    /// See [`get_lazy_loaded_members`].
    async fn get_lazy_loaded_members(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
    ) -> Result<Vec<LazyLoadedMemberRow>, sqlx::Error>;

    /// See [`upsert_lazy_loaded_members`].
    async fn upsert_lazy_loaded_members(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        members: &[LazyLoadedMemberRow],
    ) -> Result<u64, sqlx::Error>;

    // ── device management (widened set) ────────────────────────────────────

    /// See [`delete_user_devices_batch`].
    async fn delete_user_devices_batch(&self, user_id: &str, device_ids: &[String]) -> Result<u64, sqlx::Error>;

    /// See [`get_device_by_id`].
    async fn get_device_by_id(&self, device_id: &str) -> Result<Option<Device>, sqlx::Error>;

    /// See [`delete_device_returning_count`].
    async fn delete_device_returning_count(&self, user_id: &str, device_id: &str) -> Result<u64, sqlx::Error>;

    /// See [`delete_all_devices`].
    async fn delete_all_devices(&self, user_id: &str) -> Result<(), sqlx::Error>;

    /// See [`get_device_count`].
    async fn get_device_count(&self, user_id: &str) -> Result<i64, sqlx::Error>;
}

/// The `Device` struct.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Device {
    /// The `device_id` field.
    pub device_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `display_name` field.
    pub display_name: Option<String>,
    /// The `device_key` field.
    pub device_key: Option<serde_json::Value>,
    /// The `last_seen_ts` field.
    pub last_seen_ts: Option<i64>,
    /// The `last_seen_ip` field.
    pub last_seen_ip: Option<String>,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `first_seen_ts` field.
    pub first_seen_ts: i64,
    /// The `user_agent` field.
    pub user_agent: Option<String>,
    /// The `appservice_id` field.
    pub appservice_id: Option<String>,
    /// The `ignored_user_list` field.
    pub ignored_user_list: Option<String>,
}

/// One persisted lazy-load entry: a member we have already sent to a
/// lazy-loading device, plus the position of the `/sync` response that carried
/// them.
///
/// The position is what makes the persisted suppression sound (upstream #20289
/// has the same field in memory): a client only comes back with a token at or
/// past the position of a response it actually *processed*, so an entry whose
/// position is newer than the request's `since` describes a response the client
/// never received and must not suppress that member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LazyLoadedMemberRow {
    /// `member_user_id`.
    pub member_user_id: String,
    /// `last_sent_position`: the `next_batch` position of the response that
    /// carried this membership. `None` means "not recorded" (a row written
    /// before this column existed) and is treated as "possibly not delivered",
    /// so it never suppresses. `Some(0)` is a *real* position: a quiet room can
    /// legitimately have `next_batch == 0`, which is why the column is nullable
    /// instead of defaulting to 0.
    pub last_sent_position: Option<i64>,
}

/// The `DeviceStorage` struct.
#[derive(Clone)]
pub struct DeviceStorage {
    /// The `pool` field.
    pub pool: Arc<Pool<Postgres>>,
}

impl DeviceStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<Pool<Postgres>>) -> Self {
        Self { pool: pool.clone() }
    }
}

// ── Trait delegation ────────────────────────────────────────────────────

#[async_trait]
impl DeviceListStoreApi for DeviceStorage {
    async fn record_device_list_change(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        change_type: &str,
    ) -> Result<i64, sqlx::Error> {
        // 显式走固有方法：`self.record_device_list_change(..)` 在 trait impl 内部
        // 会解析到 trait 自身（无限递归），即使固有方法通常优先。
        DeviceStorage::record_device_list_change(self, user_id, device_id, change_type).await
    }

    async fn create_device(
        &self,
        device_id: &str,
        user_id: &str,
        display_name: Option<&str>,
    ) -> Result<Device, sqlx::Error> {
        self.create_device(device_id, user_id, display_name).await
    }

    async fn delete_device(&self, user_id: &str, device_id: &str) -> Result<(), sqlx::Error> {
        // 显式走固有方法：同名的固有 `delete_device(device_id)` 是**跨用户**的旧入口，
        // 直接 `self.delete_device(...)` 会解析到它（D20）。
        DeviceStorage::delete_user_device(self, user_id, device_id).await.map(|_| ())
    }

    async fn get_user_devices(&self, user_id: &str) -> Result<Vec<Device>, sqlx::Error> {
        self.get_user_devices(user_id).await
    }

    async fn get_device(&self, user_id: &str, device_id: &str) -> Result<Option<Device>, sqlx::Error> {
        DeviceStorage::get_user_device(self, user_id, device_id).await
    }

    async fn get_devices_by_id(&self, device_id: &str) -> Result<Vec<Device>, sqlx::Error> {
        DeviceStorage::get_devices_batch(self, &[device_id.to_string()]).await
    }

    async fn update_user_device_display_name(
        &self,
        user_id: &str,
        device_id: &str,
        display_name: &str,
    ) -> Result<u64, sqlx::Error> {
        self.update_user_device_display_name(user_id, device_id, display_name).await
    }

    async fn get_max_device_list_stream_id(&self) -> Result<i64, sqlx::Error> {
        self.get_max_device_list_stream_id().await
    }

    async fn get_max_device_list_stream_id_for_user(&self, user_id: &str) -> Result<i64, sqlx::Error> {
        self.get_max_device_list_stream_id_for_user(user_id).await
    }

    async fn get_device_list_changed_users(
        &self,
        from: i64,
        to: i64,
        requester_id: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        self.get_device_list_changed_users(from, to, requester_id).await
    }

    async fn get_device_list_left_users(
        &self,
        from: i64,
        to: i64,
        requester_id: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        self.get_device_list_left_users(from, to, requester_id).await
    }

    async fn get_users_devices_batch(
        &self,
        users: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<Device>>, sqlx::Error> {
        self.get_users_devices_batch(users).await
    }

    async fn get_device_list_changes(
        &self,
        since: i64,
        to: i64,
        users: &[String],
    ) -> Result<Vec<(String, Option<String>, String, i64)>, sqlx::Error> {
        self.get_device_list_changes(since, to, users).await
    }

    async fn get_devices_by_user_device_pairs(
        &self,
        user_ids: &[&str],
        device_ids: &[&str],
    ) -> Result<Vec<(String, String, Option<String>, Option<i64>)>, sqlx::Error> {
        self.get_devices_by_user_device_pairs(user_ids, device_ids).await
    }

    async fn filter_existing_users(&self, users: &[String]) -> Result<Vec<String>, sqlx::Error> {
        self.filter_existing_users(users).await
    }

    // ── incremental device-list polling ──────────────────────────────────

    async fn has_device_list_updates_since(&self, since_stream_id: i64) -> Result<bool, sqlx::Error> {
        self.has_device_list_updates_since(since_stream_id).await
    }

    async fn get_device_lists_since_with_shared_rooms(
        &self,
        since_stream_id: i64,
        exclude_user_id: &str,
    ) -> Result<(Vec<String>, Vec<String>), sqlx::Error> {
        self.get_device_lists_since_with_shared_rooms(since_stream_id, exclude_user_id).await
    }

    // ── lazy-loaded members ──────────────────────────────────────────────

    async fn get_lazy_loaded_members(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
    ) -> Result<Vec<LazyLoadedMemberRow>, sqlx::Error> {
        self.get_lazy_loaded_members(user_id, device_id, room_id).await
    }

    async fn upsert_lazy_loaded_members(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        members: &[LazyLoadedMemberRow],
    ) -> Result<u64, sqlx::Error> {
        self.upsert_lazy_loaded_members(user_id, device_id, room_id, members).await
    }

    async fn delete_user_devices_batch(&self, user_id: &str, device_ids: &[String]) -> Result<u64, sqlx::Error> {
        self.delete_user_devices_batch(user_id, device_ids).await
    }

    async fn get_device_by_id(&self, device_id: &str) -> Result<Option<Device>, sqlx::Error> {
        self.get_device_by_id(device_id).await
    }

    async fn delete_device_returning_count(&self, user_id: &str, device_id: &str) -> Result<u64, sqlx::Error> {
        self.delete_device_returning_count(user_id, device_id).await
    }

    async fn delete_all_devices(&self, user_id: &str) -> Result<(), sqlx::Error> {
        self.delete_all_devices(user_id).await
    }

    async fn get_device_count(&self, user_id: &str) -> Result<i64, sqlx::Error> {
        self.get_device_count(user_id).await
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod db_tests;
