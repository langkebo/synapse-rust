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

    /// 以**单调不减**的方式记录最近使用的 TOTP 时间步，返回是否允许放行。
    ///
    /// `true` 表示 `step` 不早于最近使用的时间步（首次使用、或同一 30 秒窗口内
    /// 复用刚输入过的验证码），调用方可以放行；`false` 表示该时间步早于最近使用
    /// 的步骤，属于旧码重放。
    ///
    /// O-17 后续优化：登录和后续敏感操作会在同一 30 秒窗口内复用同一个验证码，
    /// 因此同一 `step` 允许重复认领；代价是同一时间步的码在有效窗口内可被重放，
    /// 但仍拒绝早于最近使用时间步的旧码，且下一步的时间步仍可正常推进。
    ///
    /// 用单条 `UPDATE ... WHERE` 而不是"先读再写"：并发下同一时间步的请求均可
    /// 放行，更早时间步的请求不会覆盖已记录的较新时间步，不需要额外的锁或 Redis 键。
    pub async fn claim_admin_totp_step(&self, user_id: &str, step: i64) -> Result<bool, sqlx::Error> {
        let result = sqlx::query!(
            r#"
            UPDATE users
            SET admin_totp_last_used_step = $1
            WHERE user_id = $2
              AND (admin_totp_last_used_step IS NULL OR admin_totp_last_used_step <= $1)
            "#,
            step,
            user_id
        )
        .execute(&*self.pool)
        .await?;

        Ok(result.rows_affected() == 1)
    }
}
