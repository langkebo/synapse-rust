//! 管理员 per-user TOTP 密钥与重放保护计数（SEC-02）。
//!
//! 密钥刻意**不**进 `User` 模型：`get_user` 的调用方遍布认证、同步、联邦等
//! 各处，把 2FA 种子放进通用模型等于把它扩散到每一个读用户的地方。只有
//! 验证 TOTP 的代码路径通过本模块按需读取。

use super::*;

impl UserStorage {
    /// 读取管理员的个人 TOTP 密钥；未配置时返回 `None`（调用方回落共享密钥）。
    pub async fn get_admin_totp_secret(&self, user_id: &str) -> Result<Option<String>, sqlx::Error> {
        let row = sqlx::query!(r#"SELECT admin_totp_secret FROM users WHERE user_id = $1"#, user_id)
            .fetch_optional(&*self.pool)
            .await?;

        Ok(row.and_then(|row| row.admin_totp_secret))
    }

    /// 以**单调递增**的方式认领一个 TOTP 时间步，返回是否认领成功。
    ///
    /// `true` 表示 `step` 比此前记录的都新（首次使用也算），调用方可以放行；
    /// `false` 表示该时间步（或更早的）已经被用过，属于重放。
    ///
    /// 用单条 `UPDATE ... WHERE` 而不是"先读再写"：并发下两次相同请求只有一次能
    /// 让 `rows_affected() == 1`，不需要额外的锁或 Redis 键。
    pub async fn claim_admin_totp_step(&self, user_id: &str, step: i64) -> Result<bool, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            UPDATE users
            SET admin_totp_last_used_step = $1
            WHERE user_id = $2
              AND (admin_totp_last_used_step IS NULL OR admin_totp_last_used_step < $1)
            "#,
            step,
            user_id
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() == 1)
    }
}
