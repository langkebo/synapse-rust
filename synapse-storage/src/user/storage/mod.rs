//! User storage: [`UserStore`] trait and [`UserStorage`] implementation.

use async_trait::async_trait;
use sqlx::{Pool, Postgres};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use synapse_cache::CacheManager;
use synapse_common::constants::USER_PROFILE_CACHE_TTL;
use synapse_common::current_timestamp_millis;

mod admin;
mod admin_mfa;
mod batch;
mod crud;
mod profile;
mod search;
mod stats;

use crate::trigram_ranking::TrigramRanking;

const USER_DIRECTORY_SEARCH_CACHE_TTL_SECS: u64 = 30;
const USER_PROFILE_BATCH_CACHE_TTL: u64 = 300;

pub(crate) fn escape_like_pattern(input: &str) -> String {
    input.replace('\\', "\\\\").replace('%', r"\%").replace('_', r"\_")
}

use super::models::*;

/// Storage trait for user operations.
/// Two adapters justify the seam: Postgres (prod) and in-memory (test).
#[async_trait]
pub trait UserStore: Send + Sync {
    /// Returns a reference to the database connection pool.
    /// Enables consumers previously accessing the concrete
    /// [`UserStorage::pool`] field to work through the trait object.
    fn pool(&self) -> &Arc<Pool<Postgres>>;

    // ---- query methods ----

    /// See [`get_user_by_id`].
    async fn get_user_by_id(&self, user_id: &str) -> Result<Option<User>, sqlx::Error>;

    /// See [`get_user_by_username`].
    async fn get_user_by_username(&self, username: &str) -> Result<Option<User>, sqlx::Error>;

    /// See [`get_user_by_email`].
    async fn get_user_by_email(&self, email: &str) -> Result<Option<User>, sqlx::Error>;

    /// See [`get_user_by_identifier`].
    async fn get_user_by_identifier(&self, identifier: &str) -> Result<Option<User>, sqlx::Error>;

    /// See [`get_users_paginated`].
    async fn get_users_paginated(
        &self,
        limit: i64,
        since_ts: Option<i64>,
        since_user_id: Option<&str>,
    ) -> Result<Vec<User>, sqlx::Error>;

    /// See [`list_users`].
    async fn list_users(
        &self,
        limit: i64,
        from_ts: Option<i64>,
        from_user_id: Option<&str>,
        name_filter: Option<&str>,
    ) -> Result<Vec<User>, sqlx::Error>;

    /// See [`user_exists`].
    ///
    /// Row-existence predicate: `true` for any row in `users`, including
    /// deactivated accounts. Use this for existence/reporting lookups
    /// (username availability, profile fields — upstream #20172).
    /// Authorization paths must use [`Self::active_user_exists`].
    async fn user_exists(&self, user_id: &str) -> Result<bool, sqlx::Error>;

    /// See [`active_user_exists`].
    ///
    /// "May this account act / be acted upon" predicate: `true` only for a row
    /// whose `is_deactivated` is false. Every auth, federation and moderation
    /// call site must go through this one.
    async fn active_user_exists(&self, user_id: &str) -> Result<bool, sqlx::Error>;

    /// See [`filter_existing_users`].
    async fn filter_existing_users(&self, user_ids: &[String]) -> Result<Vec<String>, sqlx::Error>;

    /// See [`get_user_count`].
    async fn get_user_count(&self) -> Result<i64, sqlx::Error>;

    /// B-6 fix: Count users that match an optional substring filter on
    /// `username`. Used by the admin v2 `GET /_synapse/admin/v2/users` route
    /// to compute the `total` field so the client can paginate correctly
    /// when filtering by name. Without this the legacy `get_user_count`
    /// returns the full-table count even when `name=alice` is set, which
    /// makes the returned `total` inconsistent with the page contents.
    ///
    /// `None` ⇒ return the full-table count (equivalent to
    /// [`Self::get_user_count`]).
    async fn count_users_matching(&self, name_filter: Option<&str>) -> Result<i64, sqlx::Error>;

    /// Count users that are NOT deactivated.
    /// Mirrors Synapse's `non_deactivated_user_count` admin statistic.
    async fn count_non_deactivated_users(&self) -> Result<i64, sqlx::Error>;

    /// Count non-deactivated users grouped by `appservice_id`.
    ///
    /// Returns a map from appservice_id to the count of non-deactivated
    /// users registered under that Application Service. Users with
    /// `appservice_id IS NULL` (local users) are grouped under the empty
    /// string key `""`. Groups with zero non-deactivated users are omitted.
    async fn count_non_deactivated_users_by_app_service(&self) -> Result<HashMap<String, i64>, sqlx::Error>;

    /// See [`get_daily_active_users`].
    async fn get_daily_active_users(&self) -> Result<i64, sqlx::Error>;

    /// See [`get_monthly_active_users`].
    async fn get_monthly_active_users(&self) -> Result<i64, sqlx::Error>;

    /// See [`get_r30_users`].
    async fn get_r30_users(&self) -> Result<i64, sqlx::Error>;

    // ---- mutation methods ----

    /// See [`create_user`].
    async fn create_user(
        &self,
        user_id: &str,
        username: &str,
        password_hash: Option<&str>,
        is_admin: bool,
    ) -> Result<User, sqlx::Error>;

    /// 原子地写入一次注册的全部数据（PERF-02）。
    ///
    /// 实现方必须保证 user / displayname / device / access_token / refresh_token
    /// 要么全部成功、要么全部回滚。内存实现没有事务语义，只能按序写入（仅供单测）。
    async fn create_registration(&self, registration: NewRegistration) -> Result<User, sqlx::Error>;

    /// Idempotently create a minimal local record for a remote (federated) user.
    ///
    /// Used when a remote user joins a local room: `room_memberships.user_id`
    /// has a foreign key to `users`, so a placeholder row must exist before the
    /// membership row can be written. The `username` is derived from the
    /// localpart; the insert is a no-op when the user already exists.
    async fn ensure_remote_user(&self, user_id: &str) -> Result<(), sqlx::Error>;

    /// See [`update_password`].
    async fn update_password(&self, user_id: &str, password_hash: &str) -> Result<(), sqlx::Error>;

    /// See [`update_displayname`].
    async fn update_displayname(&self, user_id: &str, displayname: Option<&str>) -> Result<(), sqlx::Error>;

    /// See [`update_avatar_url`].
    async fn update_avatar_url(&self, user_id: &str, avatar_url: Option<&str>) -> Result<(), sqlx::Error>;

    /// MSC4262: Apply a profile update received from a remote homeserver.
    ///
    /// `UPDATE`-only: refreshes `displayname`/`avatar_url` for users that
    /// already exist locally. Returns `true` if a row was updated, `false` if
    /// the user is unknown locally (no `INSERT` — see the concrete impl for why).
    /// Does **not** create a placeholder row for never-seen remote users.
    async fn apply_profile_update_from_federation(
        &self,
        user_id: &str,
        displayname: Option<&str>,
        avatar_url: Option<&str>,
    ) -> Result<bool, sqlx::Error>;

    /// See [`set_deactivation_status`].
    async fn set_deactivation_status(&self, user_id: &str, is_deactivated: bool) -> Result<bool, sqlx::Error>;

    /// B-1.2: Batch counterpart of [`set_deactivation_status`]. Returns the set
    /// of `user_id`s whose `is_deactivated` was actually changed. See
    /// [`UserStorage::set_deactivation_status_batch`] for semantics.
    async fn set_deactivation_status_batch(
        &self,
        user_ids: &[String],
        is_deactivated: bool,
    ) -> Result<HashSet<String>, sqlx::Error>;

    /// See [`set_admin_status`].
    async fn set_admin_status(&self, user_id: &str, is_admin: bool) -> Result<(), sqlx::Error>;

    /// See [`set_shadow_ban`].
    async fn set_shadow_ban(&self, user_id: &str, is_shadow_banned: bool) -> Result<bool, sqlx::Error>;

    /// See [`delete_user`].
    async fn delete_user(&self, user_id: &str) -> Result<(), sqlx::Error>;

    /// See [`set_guest_status`].
    async fn set_guest_status(&self, user_id: &str, is_guest: bool) -> Result<(), sqlx::Error>;

    /// See [`set_user_type`].
    async fn set_user_type(&self, user_id: &str, user_type: Option<&str>) -> Result<(), sqlx::Error>;

    /// See [`get_admin_totp_secret`].
    async fn get_admin_totp_secret(&self, user_id: &str) -> Result<Option<String>, sqlx::Error>;

    /// See [`claim_admin_totp_step`].
    async fn claim_admin_totp_step(&self, user_id: &str, step: i64) -> Result<bool, sqlx::Error>;

    /// See [`upgrade_guest_account`].
    async fn upgrade_guest_account(
        &self,
        user_id: &str,
        username: &str,
        password_hash: &str,
    ) -> Result<(), sqlx::Error>;

    // ---- stats / search methods ----

    /// See [`get_user_stats_summary`].
    async fn get_user_stats_summary(&self) -> Result<UserStatsSummary, sqlx::Error>;

    /// See [`count_sent_messages`].
    async fn count_sent_messages(&self, user_id: &str) -> Result<i64, sqlx::Error>;

    /// See [`search_users`].
    async fn search_users(&self, query: &str, limit: i64) -> Result<Vec<UserSearchResult>, sqlx::Error>;

    /// See [`search_directory_users`].
    async fn search_directory_users(
        &self,
        query: &str,
        limit: i64,
        exact_only: bool,
    ) -> Result<Vec<UserDirectorySearchResult>, sqlx::Error>;

    /// See [`get_user_profile`].
    async fn get_user_profile(&self, user_id: &str) -> Result<Option<UserProfile>, sqlx::Error>;

    /// See [`get_user_profiles_batch`].
    async fn get_user_profiles_batch(&self, user_ids: &[String]) -> Result<Vec<UserProfile>, sqlx::Error>;

    /// See [`get_user_profiles_map`].
    async fn get_user_profiles_map(&self, user_ids: &[String]) -> Result<HashMap<String, UserProfile>, sqlx::Error>;

    /// B-4204: Get user profiles that have been updated since the given timestamp.
    /// Returns a map from user_id to UserProfile for users whose `updated_ts > since_ts`.
    /// This is used by the sliding sync profile_updates extension to notify other users
    /// in shared rooms of profile changes.
    async fn get_user_profiles_updated_since(
        &self,
        user_ids: &[String],
        since_ts: i64,
    ) -> Result<HashMap<String, UserProfile>, sqlx::Error>;

    /// See [`get_users_batch`].
    async fn get_users_batch(&self, user_ids: &[String]) -> Result<Vec<User>, sqlx::Error>;

    /// See [`get_users_map`].
    async fn get_users_map(&self, user_ids: &[String]) -> Result<HashMap<String, User>, sqlx::Error>;
}

/// 一次注册需要原子写入的全部数据（PERF-02）。
///
/// 字段全部 owned，以便作为单次调用的入参跨越 `async_trait` 边界；
/// 访问令牌与刷新令牌的**明文/哈希**由调用方在进入事务前生成。
#[derive(Debug, Clone)]
pub struct NewRegistration {
    /// 完整用户 ID（`@localpart:server_name`）。
    pub user_id: String,
    /// 本地部分（唯一约束字段）。
    pub username: String,
    /// 已哈希的密码；为 `None` 时创建无密码账号。
    pub password_hash: Option<String>,
    /// 是否授予管理员权限。
    pub is_admin: bool,
    /// 展示名；为 `None` 时不写 displayname。
    pub displayname: Option<String>,
    /// 初始设备 ID。
    pub device_id: String,
    /// 设备展示名。
    pub device_display_name: Option<String>,
    /// 已签发的访问令牌明文。
    pub access_token: String,
    /// 访问令牌过期时间（毫秒时间戳）。
    pub access_token_expires_at: Option<i64>,
    /// 刷新令牌的哈希值。
    pub refresh_token_hash: String,
    /// 刷新令牌过期时间（毫秒时间戳）。
    pub refresh_token_expires_at: i64,
}

#[derive(Clone)]
/// Handles database operations for user management.
pub struct UserStorage {
    /// The database connection pool
    pub pool: Arc<Pool<Postgres>>,
    /// The cache manager
    pub cache: Arc<CacheManager>,
}

impl UserStorage {
    /// Creates a new `UserStorage` instance.
    pub fn new(pool: &Arc<Pool<Postgres>>, cache: Arc<CacheManager>) -> Self {
        Self { pool: pool.clone(), cache }
    }
}

#[async_trait]
impl UserStore for UserStorage {
    fn pool(&self) -> &Arc<Pool<Postgres>> {
        &self.pool
    }

    // ---- query methods ----

    async fn get_user_by_id(&self, user_id: &str) -> Result<Option<User>, sqlx::Error> {
        self.get_user_by_id(user_id).await
    }

    async fn get_user_by_username(&self, username: &str) -> Result<Option<User>, sqlx::Error> {
        self.get_user_by_username(username).await
    }

    async fn get_user_by_email(&self, email: &str) -> Result<Option<User>, sqlx::Error> {
        self.get_user_by_email(email).await
    }

    async fn get_user_by_identifier(&self, identifier: &str) -> Result<Option<User>, sqlx::Error> {
        self.get_user_by_identifier(identifier).await
    }

    async fn get_users_paginated(
        &self,
        limit: i64,
        since_ts: Option<i64>,
        since_user_id: Option<&str>,
    ) -> Result<Vec<User>, sqlx::Error> {
        self.get_users_paginated(limit, since_ts, since_user_id).await
    }

    async fn list_users(
        &self,
        limit: i64,
        from_ts: Option<i64>,
        from_user_id: Option<&str>,
        name_filter: Option<&str>,
    ) -> Result<Vec<User>, sqlx::Error> {
        self.list_users(limit, from_ts, from_user_id, name_filter).await
    }

    async fn user_exists(&self, user_id: &str) -> Result<bool, sqlx::Error> {
        self.user_exists(user_id).await
    }

    async fn active_user_exists(&self, user_id: &str) -> Result<bool, sqlx::Error> {
        self.active_user_exists(user_id).await
    }

    async fn filter_existing_users(&self, user_ids: &[String]) -> Result<Vec<String>, sqlx::Error> {
        self.filter_existing_users(user_ids).await
    }

    async fn get_user_count(&self) -> Result<i64, sqlx::Error> {
        self.get_user_count().await
    }

    async fn count_users_matching(&self, name_filter: Option<&str>) -> Result<i64, sqlx::Error> {
        self.count_users_matching(name_filter).await
    }

    async fn count_non_deactivated_users(&self) -> Result<i64, sqlx::Error> {
        self.count_non_deactivated_users().await
    }

    async fn count_non_deactivated_users_by_app_service(&self) -> Result<HashMap<String, i64>, sqlx::Error> {
        self.count_non_deactivated_users_by_app_service().await
    }

    async fn get_daily_active_users(&self) -> Result<i64, sqlx::Error> {
        self.get_daily_active_users().await
    }

    async fn get_monthly_active_users(&self) -> Result<i64, sqlx::Error> {
        self.get_monthly_active_users().await
    }

    async fn get_r30_users(&self) -> Result<i64, sqlx::Error> {
        self.get_r30_users().await
    }

    // ---- mutation methods ----

    async fn create_user(
        &self,
        user_id: &str,
        username: &str,
        password_hash: Option<&str>,
        is_admin: bool,
    ) -> Result<User, sqlx::Error> {
        self.create_user(user_id, username, password_hash, is_admin).await
    }

    async fn create_registration(&self, registration: NewRegistration) -> Result<User, sqlx::Error> {
        UserStorage::create_registration(self, registration).await
    }

    async fn ensure_remote_user(&self, user_id: &str) -> Result<(), sqlx::Error> {
        self.ensure_remote_user(user_id).await
    }

    async fn update_password(&self, user_id: &str, password_hash: &str) -> Result<(), sqlx::Error> {
        self.update_password(user_id, password_hash).await
    }

    async fn update_displayname(&self, user_id: &str, displayname: Option<&str>) -> Result<(), sqlx::Error> {
        self.update_displayname(user_id, displayname).await
    }

    async fn update_avatar_url(&self, user_id: &str, avatar_url: Option<&str>) -> Result<(), sqlx::Error> {
        self.update_avatar_url(user_id, avatar_url).await
    }

    async fn apply_profile_update_from_federation(
        &self,
        user_id: &str,
        displayname: Option<&str>,
        avatar_url: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        self.apply_profile_update_from_federation(user_id, displayname, avatar_url).await
    }

    async fn set_deactivation_status(&self, user_id: &str, is_deactivated: bool) -> Result<bool, sqlx::Error> {
        self.set_deactivation_status(user_id, is_deactivated).await
    }

    async fn set_deactivation_status_batch(
        &self,
        user_ids: &[String],
        is_deactivated: bool,
    ) -> Result<HashSet<String>, sqlx::Error> {
        self.set_deactivation_status_batch(user_ids, is_deactivated).await
    }

    async fn set_admin_status(&self, user_id: &str, is_admin: bool) -> Result<(), sqlx::Error> {
        self.set_admin_status(user_id, is_admin).await
    }

    async fn set_shadow_ban(&self, user_id: &str, is_shadow_banned: bool) -> Result<bool, sqlx::Error> {
        self.set_shadow_ban(user_id, is_shadow_banned).await
    }

    async fn delete_user(&self, user_id: &str) -> Result<(), sqlx::Error> {
        self.delete_user(user_id).await
    }

    async fn set_guest_status(&self, user_id: &str, is_guest: bool) -> Result<(), sqlx::Error> {
        self.set_guest_status(user_id, is_guest).await
    }

    async fn set_user_type(&self, user_id: &str, user_type: Option<&str>) -> Result<(), sqlx::Error> {
        self.set_user_type(user_id, user_type).await
    }

    async fn get_admin_totp_secret(&self, user_id: &str) -> Result<Option<String>, sqlx::Error> {
        self.get_admin_totp_secret(user_id).await
    }

    async fn claim_admin_totp_step(&self, user_id: &str, step: i64) -> Result<bool, sqlx::Error> {
        self.claim_admin_totp_step(user_id, step).await
    }

    async fn upgrade_guest_account(
        &self,
        user_id: &str,
        username: &str,
        password_hash: &str,
    ) -> Result<(), sqlx::Error> {
        self.upgrade_guest_account(user_id, username, password_hash).await
    }

    // ---- stats / search methods ----

    async fn get_user_stats_summary(&self) -> Result<UserStatsSummary, sqlx::Error> {
        self.get_user_stats_summary().await
    }

    async fn count_sent_messages(&self, user_id: &str) -> Result<i64, sqlx::Error> {
        self.count_sent_messages(user_id).await
    }

    async fn search_users(&self, query: &str, limit: i64) -> Result<Vec<UserSearchResult>, sqlx::Error> {
        self.search_users(query, limit).await
    }

    async fn search_directory_users(
        &self,
        query: &str,
        limit: i64,
        exact_only: bool,
    ) -> Result<Vec<UserDirectorySearchResult>, sqlx::Error> {
        self.search_directory_users(query, limit, exact_only).await
    }

    async fn get_user_profile(&self, user_id: &str) -> Result<Option<UserProfile>, sqlx::Error> {
        self.get_user_profile(user_id).await
    }

    async fn get_user_profiles_batch(&self, user_ids: &[String]) -> Result<Vec<UserProfile>, sqlx::Error> {
        self.get_user_profiles_batch(user_ids).await
    }

    async fn get_user_profiles_map(&self, user_ids: &[String]) -> Result<HashMap<String, UserProfile>, sqlx::Error> {
        self.get_user_profiles_map(user_ids).await
    }

    async fn get_user_profiles_updated_since(
        &self,
        user_ids: &[String],
        since_ts: i64,
    ) -> Result<HashMap<String, UserProfile>, sqlx::Error> {
        self.get_user_profiles_updated_since(user_ids, since_ts).await
    }

    async fn get_users_batch(&self, user_ids: &[String]) -> Result<Vec<User>, sqlx::Error> {
        self.get_users_batch(user_ids).await
    }

    async fn get_users_map(&self, user_ids: &[String]) -> Result<HashMap<String, User>, sqlx::Error> {
        self.get_users_map(user_ids).await
    }
}
