use super::*;

#[async_trait]
impl BackgroundUpdateStoreApi for BackgroundUpdateStorage {
    async fn create_update(&self, request: CreateBackgroundUpdateRequest) -> Result<BackgroundUpdate, sqlx::Error> {
        self.create_update(request).await
    }
    async fn get_update(&self, job_name: &str) -> Result<Option<BackgroundUpdate>, sqlx::Error> {
        self.get_update(job_name).await
    }
    async fn get_all_updates(
        &self,
        limit: i64,
        from: Option<String>,
    ) -> Result<(Vec<BackgroundUpdate>, Option<String>), sqlx::Error> {
        self.get_all_updates(limit, from).await
    }
    async fn get_pending_updates(&self) -> Result<Vec<BackgroundUpdate>, sqlx::Error> {
        self.get_pending_updates().await
    }
    async fn get_running_updates(&self) -> Result<Vec<BackgroundUpdate>, sqlx::Error> {
        self.get_running_updates().await
    }
    async fn update_status(&self, job_name: &str, status: &str) -> Result<Option<BackgroundUpdate>, sqlx::Error> {
        self.update_status(job_name, status).await
    }
    async fn update_progress(
        &self,
        job_name: &str,
        items_processed: i32,
        total_items: Option<i32>,
    ) -> Result<Option<BackgroundUpdate>, sqlx::Error> {
        self.update_progress(job_name, items_processed, total_items).await
    }
    async fn set_error(&self, job_name: &str, error_message: &str) -> Result<Option<BackgroundUpdate>, sqlx::Error> {
        self.set_error(job_name, error_message).await
    }
    async fn delete_update(&self, job_name: &str) -> Result<bool, sqlx::Error> {
        self.delete_update(job_name).await
    }
    async fn acquire_lock_with_retry(
        &self,
        job_name: &str,
        locked_by: &str,
        lock_duration_ms: i64,
        max_retries: u32,
        max_retry_interval_ms: u64,
    ) -> Result<bool, sqlx::Error> {
        self.acquire_lock_with_retry(job_name, locked_by, lock_duration_ms, max_retries, max_retry_interval_ms).await
    }
    async fn release_lock(&self, job_name: &str) -> Result<(), sqlx::Error> {
        self.release_lock(job_name).await
    }
    async fn is_locked(&self, job_name: &str) -> Result<bool, sqlx::Error> {
        self.is_locked(job_name).await
    }
    async fn cleanup_expired_locks(&self) -> Result<i64, sqlx::Error> {
        self.cleanup_expired_locks().await
    }
    async fn add_history(
        &self,
        job_name: &str,
        status: &str,
        items_processed: i32,
        error_message: Option<&str>,
        metadata: Option<serde_json::Value>,
    ) -> Result<BackgroundUpdateHistory, sqlx::Error> {
        self.add_history(job_name, status, items_processed, error_message, metadata).await
    }
    async fn get_history(&self, job_name: &str, limit: i64) -> Result<Vec<BackgroundUpdateHistory>, sqlx::Error> {
        self.get_history(job_name, limit).await
    }
    async fn retry_failed(&self) -> Result<i64, sqlx::Error> {
        self.retry_failed().await
    }
    async fn count_by_status(&self, status: &str) -> Result<i64, sqlx::Error> {
        self.count_by_status(status).await
    }
    async fn count_all(&self) -> Result<i64, sqlx::Error> {
        self.count_all().await
    }
    async fn get_stats(&self, limit: i32) -> Result<Vec<BackgroundUpdateStats>, sqlx::Error> {
        self.get_stats(limit).await
    }
}
