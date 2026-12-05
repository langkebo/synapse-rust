//! 后台更新的锁释放（STO-19）。
//!
//! 原 `release_lock` 只按 `lock_name` 删除——A 的锁过期、B 重新抢到后，A 的收尾
//! 仍会删掉 B 的锁，同一 job 被并发执行。

use super::BackgroundUpdateStorage;

impl BackgroundUpdateStorage {
    /// See [`release_lock`].
    pub async fn release_lock(&self, job_name: &str) -> Result<(), sqlx::Error> {
        self.release_lock_owned(job_name, None).await
    }

    /// STO-19: `owner = Some` 时只在仍持有时删除（原先按 name 删会误删他人重新抢到的锁）。
    pub async fn release_lock_owned(&self, job_name: &str, owner: Option<&str>) -> Result<(), sqlx::Error> {
        // 一条 SQL 同时覆盖两种情形：`$2 IS NULL` 退化为旧语义（按名字删）。
        let affected = sqlx::query!(
            "DELETE FROM background_update_locks WHERE lock_name = $1 AND ($2::TEXT IS NULL OR owner = $2)",
            job_name,
            owner
        )
        .execute(&*self.pool)
        .await?
        .rows_affected();
        if owner.is_some() && affected == 0 {
            tracing::warn!(job_name = %job_name, "lock no longer held by this owner");
        }

        Ok(())
    }
}
