//! Thread storage: [`ThreadStorage`] pool methods, the [`ThreadStoreApi`] trait
//! and its implementation.

use async_trait::async_trait;
use sqlx::{Pool, Postgres};
use std::sync::Arc;

use super::models::{
    CreateThreadReplyParams, CreateThreadRootParams, ThreadListParams, ThreadReadReceipt, ThreadRelation, ThreadReply,
    ThreadRoot, ThreadSearchParams, ThreadSearchRow, ThreadStatistics, ThreadSubscription, ThreadSummary,
};

// CQ-04（2026-12-11）：原文件的 `impl ThreadStorage` 约 1200 行，按读写职责拆到下列
// 子模块；本文件保留类型、构造函数、`ThreadStoreApi` 声明与转发实现。行为不变。
mod receipts;
mod relations;
mod replies;
mod roots;
mod search;
mod subscriptions;
mod summaries;

/// The `ThreadStorage` struct.
#[derive(Clone)]
pub struct ThreadStorage {
    /// The `pool` field.
    pub pool: Arc<Pool<Postgres>>,
}

impl ThreadStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<Pool<Postgres>>) -> Self {
        Self { pool: pool.clone() }
    }
}

/// The `ThreadStoreApi` trait.
#[async_trait]
pub trait ThreadStoreApi: Send + Sync {
    /// See [`create_thread_root`].
    async fn create_thread_root(&self, params: CreateThreadRootParams) -> Result<ThreadRoot, sqlx::Error>;
    /// See [`get_thread_root`].
    async fn get_thread_root(&self, room_id: &str, thread_id: &str) -> Result<Option<ThreadRoot>, sqlx::Error>;
    /// See [`get_thread_root_by_event`].
    async fn get_thread_root_by_event(
        &self,
        room_id: &str,
        root_event_id: &str,
    ) -> Result<Option<ThreadRoot>, sqlx::Error>;
    /// See [`list_thread_roots`].
    async fn list_thread_roots(&self, params: ThreadListParams) -> Result<Vec<ThreadRoot>, sqlx::Error>;
    /// See [`list_all_thread_roots`].
    async fn list_all_thread_roots(
        &self,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<Vec<ThreadRoot>, sqlx::Error>;
    /// See [`create_thread_reply`].
    async fn create_thread_reply(&self, params: CreateThreadReplyParams) -> Result<ThreadReply, sqlx::Error>;
    /// See [`get_thread_replies`].
    async fn get_thread_replies(
        &self,
        room_id: &str,
        thread_id: &str,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<Vec<ThreadReply>, sqlx::Error>;
    /// See [`get_thread_replies_page`].
    async fn get_thread_replies_page(
        &self,
        room_id: &str,
        thread_id: &str,
        direction: &str,
        limit: Option<i32>,
        from: Option<&str>,
    ) -> Result<Option<Vec<ThreadReply>>, sqlx::Error>;
    /// See [`get_reply_count`].
    async fn get_reply_count(&self, room_id: &str, thread_id: &str) -> Result<i32, sqlx::Error>;
    /// See [`get_thread_participants`].
    async fn get_thread_participants(&self, room_id: &str, thread_id: &str) -> Result<Vec<String>, sqlx::Error>;
    /// See [`subscribe_to_thread`].
    async fn subscribe_to_thread(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
        notification_level: &str,
    ) -> Result<ThreadSubscription, sqlx::Error>;
    /// See [`unsubscribe_from_thread`].
    async fn unsubscribe_from_thread(&self, room_id: &str, thread_id: &str, user_id: &str) -> Result<(), sqlx::Error>;
    /// See [`mute_thread`].
    async fn mute_thread(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<ThreadSubscription, sqlx::Error>;
    /// See [`get_thread_subscription`].
    async fn get_thread_subscription(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<Option<ThreadSubscription>, sqlx::Error>;
    /// See [`get_user_thread_subscriptions`].
    async fn get_user_thread_subscriptions(
        &self,
        user_id: &str,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<Vec<ThreadSubscription>, sqlx::Error>;
    /// See [`update_read_receipt`].
    async fn update_read_receipt(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
        event_id: &str,
        origin_server_ts: i64,
    ) -> Result<ThreadReadReceipt, sqlx::Error>;
    /// See [`get_read_receipt`].
    async fn get_read_receipt(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<Option<ThreadReadReceipt>, sqlx::Error>;
    /// See [`increment_unread_count`].
    async fn increment_unread_count(&self, room_id: &str, thread_id: &str, user_id: &str) -> Result<(), sqlx::Error>;
    /// See [`create_thread_relation`].
    async fn create_thread_relation(
        &self,
        room_id: &str,
        event_id: &str,
        relates_to_event_id: &str,
        relation_type: &str,
        thread_id: Option<&str>,
        is_falling_back: bool,
    ) -> Result<ThreadRelation, sqlx::Error>;
    /// See [`mark_reply_edited`].
    async fn mark_reply_edited(&self, room_id: &str, event_id: &str) -> Result<(), sqlx::Error>;
    /// See [`mark_reply_redacted`].
    async fn mark_reply_redacted(&self, room_id: &str, event_id: &str, reason: Option<&str>)
        -> Result<(), sqlx::Error>;
    /// See [`delete_thread`].
    async fn delete_thread(&self, room_id: &str, thread_id: &str) -> Result<(), sqlx::Error>;
    /// See [`get_threads_with_unread`].
    async fn get_threads_with_unread(
        &self,
        user_id: &str,
        room_id: Option<&str>,
    ) -> Result<Vec<ThreadReadReceipt>, sqlx::Error>;
    /// See [`get_thread_summary`].
    async fn get_thread_summary(&self, room_id: &str, thread_id: &str) -> Result<Option<ThreadSummary>, sqlx::Error>;
    /// See [`get_thread_summaries`].
    async fn get_thread_summaries(
        &self,
        room_id: &str,
        thread_ids: &[String],
    ) -> Result<Vec<ThreadSummary>, sqlx::Error>;
    /// See [`get_thread_statistics`].
    async fn get_thread_statistics(
        &self,
        room_id: &str,
        thread_id: &str,
    ) -> Result<Option<ThreadStatistics>, sqlx::Error>;
    /// See [`search_threads`].
    async fn search_threads(&self, params: ThreadSearchParams) -> Result<Vec<ThreadSearchRow>, sqlx::Error>;
    /// See [`freeze_thread`].
    async fn freeze_thread(&self, room_id: &str, thread_id: &str) -> Result<(), sqlx::Error>;
    /// See [`unfreeze_thread`].
    async fn unfreeze_thread(&self, room_id: &str, thread_id: &str) -> Result<(), sqlx::Error>;
}

#[async_trait]
impl ThreadStoreApi for ThreadStorage {
    async fn create_thread_root(&self, params: CreateThreadRootParams) -> Result<ThreadRoot, sqlx::Error> {
        self.create_thread_root(params).await
    }

    async fn get_thread_root(&self, room_id: &str, thread_id: &str) -> Result<Option<ThreadRoot>, sqlx::Error> {
        self.get_thread_root(room_id, thread_id).await
    }

    async fn get_thread_root_by_event(
        &self,
        room_id: &str,
        root_event_id: &str,
    ) -> Result<Option<ThreadRoot>, sqlx::Error> {
        self.get_thread_root_by_event(room_id, root_event_id).await
    }

    async fn list_thread_roots(&self, params: ThreadListParams) -> Result<Vec<ThreadRoot>, sqlx::Error> {
        self.list_thread_roots(params).await
    }

    async fn list_all_thread_roots(
        &self,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<Vec<ThreadRoot>, sqlx::Error> {
        self.list_all_thread_roots(limit, from).await
    }

    async fn create_thread_reply(&self, params: CreateThreadReplyParams) -> Result<ThreadReply, sqlx::Error> {
        self.create_thread_reply(params).await
    }

    async fn get_thread_replies(
        &self,
        room_id: &str,
        thread_id: &str,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<Vec<ThreadReply>, sqlx::Error> {
        self.get_thread_replies(room_id, thread_id, limit, from).await
    }

    async fn get_thread_replies_page(
        &self,
        room_id: &str,
        thread_id: &str,
        direction: &str,
        limit: Option<i32>,
        from: Option<&str>,
    ) -> Result<Option<Vec<ThreadReply>>, sqlx::Error> {
        self.get_thread_replies_page(room_id, thread_id, direction, limit, from).await
    }

    async fn get_reply_count(&self, room_id: &str, thread_id: &str) -> Result<i32, sqlx::Error> {
        self.get_reply_count(room_id, thread_id).await
    }

    async fn get_thread_participants(&self, room_id: &str, thread_id: &str) -> Result<Vec<String>, sqlx::Error> {
        self.get_thread_participants(room_id, thread_id).await
    }

    async fn subscribe_to_thread(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
        notification_level: &str,
    ) -> Result<ThreadSubscription, sqlx::Error> {
        self.subscribe_to_thread(room_id, thread_id, user_id, notification_level).await
    }

    async fn unsubscribe_from_thread(&self, room_id: &str, thread_id: &str, user_id: &str) -> Result<(), sqlx::Error> {
        self.unsubscribe_from_thread(room_id, thread_id, user_id).await
    }

    async fn mute_thread(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<ThreadSubscription, sqlx::Error> {
        self.mute_thread(room_id, thread_id, user_id).await
    }

    async fn get_thread_subscription(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<Option<ThreadSubscription>, sqlx::Error> {
        self.get_thread_subscription(room_id, thread_id, user_id).await
    }

    async fn get_user_thread_subscriptions(
        &self,
        user_id: &str,
        limit: Option<i32>,
        from: Option<String>,
    ) -> Result<Vec<ThreadSubscription>, sqlx::Error> {
        self.get_user_thread_subscriptions(user_id, limit, from).await
    }

    async fn update_read_receipt(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
        event_id: &str,
        origin_server_ts: i64,
    ) -> Result<ThreadReadReceipt, sqlx::Error> {
        self.update_read_receipt(room_id, thread_id, user_id, event_id, origin_server_ts).await
    }

    async fn get_read_receipt(
        &self,
        room_id: &str,
        thread_id: &str,
        user_id: &str,
    ) -> Result<Option<ThreadReadReceipt>, sqlx::Error> {
        self.get_read_receipt(room_id, thread_id, user_id).await
    }

    async fn increment_unread_count(&self, room_id: &str, thread_id: &str, user_id: &str) -> Result<(), sqlx::Error> {
        self.increment_unread_count(room_id, thread_id, user_id).await
    }

    async fn create_thread_relation(
        &self,
        room_id: &str,
        event_id: &str,
        relates_to_event_id: &str,
        relation_type: &str,
        thread_id: Option<&str>,
        is_falling_back: bool,
    ) -> Result<ThreadRelation, sqlx::Error> {
        self.create_thread_relation(room_id, event_id, relates_to_event_id, relation_type, thread_id, is_falling_back)
            .await
    }

    async fn mark_reply_edited(&self, room_id: &str, event_id: &str) -> Result<(), sqlx::Error> {
        self.mark_reply_edited(room_id, event_id).await
    }

    async fn mark_reply_redacted(
        &self,
        room_id: &str,
        event_id: &str,
        reason: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        self.mark_reply_redacted(room_id, event_id, reason).await
    }

    async fn delete_thread(&self, room_id: &str, thread_id: &str) -> Result<(), sqlx::Error> {
        self.delete_thread(room_id, thread_id).await
    }

    async fn get_threads_with_unread(
        &self,
        user_id: &str,
        room_id: Option<&str>,
    ) -> Result<Vec<ThreadReadReceipt>, sqlx::Error> {
        self.get_threads_with_unread(user_id, room_id).await
    }

    async fn get_thread_summary(&self, room_id: &str, thread_id: &str) -> Result<Option<ThreadSummary>, sqlx::Error> {
        self.get_thread_summary(room_id, thread_id).await
    }

    async fn get_thread_summaries(
        &self,
        room_id: &str,
        thread_ids: &[String],
    ) -> Result<Vec<ThreadSummary>, sqlx::Error> {
        self.get_thread_summaries(room_id, thread_ids).await
    }

    async fn get_thread_statistics(
        &self,
        room_id: &str,
        thread_id: &str,
    ) -> Result<Option<ThreadStatistics>, sqlx::Error> {
        self.get_thread_statistics(room_id, thread_id).await
    }

    async fn search_threads(&self, params: ThreadSearchParams) -> Result<Vec<ThreadSearchRow>, sqlx::Error> {
        self.search_threads(params).await
    }

    async fn freeze_thread(&self, room_id: &str, thread_id: &str) -> Result<(), sqlx::Error> {
        self.freeze_thread(room_id, thread_id).await
    }

    async fn unfreeze_thread(&self, room_id: &str, thread_id: &str) -> Result<(), sqlx::Error> {
        self.unfreeze_thread(room_id, thread_id).await
    }
}
