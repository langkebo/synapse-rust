use super::*;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use tracing::info;
use uuid::Uuid;
impl CaptchaStorage {
    /// See [`create_captcha`].
    pub async fn create_captcha(&self, request: CreateCaptchaRequest) -> Result<RegistrationCaptcha, ApiError> {
        let captcha_id = Uuid::new_v4().to_string();
        let now = current_timestamp_millis();
        let expires_at = now + (request.expires_in_seconds * 1000);
        let metadata = request.metadata.unwrap_or(serde_json::json!({}));
        // 只落库 keyed hash：6 位数字验证码用裸 SHA-256 可被穷举，明文更是直接泄露。
        let code_hash = synapse_common::crypto::hash_token(&request.code);

        let row = sqlx::query_as!(
            RegistrationCaptcha,
            r#"
            INSERT INTO registration_captcha (
                captcha_id, captcha_type, target, code, created_ts, expires_at,
                ip_address, user_agent, max_attempts, metadata
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            RETURNING id, captcha_id, captcha_type, target, code, created_ts, expires_at,
                used_at AS "used_ts", verified_at AS "verified_ts",
                ip_address, user_agent,
                attempt_count AS "attempt_count!", max_attempts AS "max_attempts!",
                status AS "status!", metadata AS "metadata!"
            "#,
            &captcha_id,
            &request.captcha_type,
            &request.target,
            &code_hash,
            now,
            expires_at,
            request.ip_address.as_deref(),
            request.user_agent.as_deref(),
            request.max_attempts,
            &metadata,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create captcha", e))?;

        info!("Created captcha: {} for target: {}", captcha_id, request.target);
        Ok(row)
    }

    /// See [`get_captcha`].
    pub async fn get_captcha(&self, captcha_id: &str) -> Result<Option<RegistrationCaptcha>, ApiError> {
        let row = sqlx::query_as!(
            RegistrationCaptcha,
            r#"SELECT id, captcha_id, captcha_type, target, code, created_ts, expires_at, used_at AS "used_ts", verified_at AS "verified_ts", ip_address, user_agent, attempt_count AS "attempt_count!", max_attempts AS "max_attempts!", status AS "status!", metadata AS "metadata!" FROM registration_captcha WHERE captcha_id = $1"#,
            captcha_id,
        )
        .fetch_optional(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get captcha", e))?;

        Ok(row)
    }

    /// See [`get_latest_captcha`].
    pub async fn get_latest_captcha(
        &self,
        target: &str,
        captcha_type: &str,
    ) -> Result<Option<RegistrationCaptcha>, ApiError> {
        let now = current_timestamp_millis();
        let row = sqlx::query_as!(
            RegistrationCaptcha,
            r#"
            SELECT id, captcha_id, captcha_type, target, code, created_ts, expires_at, used_at AS "used_ts", verified_at AS "verified_ts", ip_address, user_agent, attempt_count AS "attempt_count!", max_attempts AS "max_attempts!", status AS "status!", metadata AS "metadata!" FROM registration_captcha
            WHERE target = $1 AND captcha_type = $2 AND status = 'pending' AND expires_at > $3
            ORDER BY created_ts DESC, id DESC
            LIMIT 1
            "#,
            target,
            captcha_type,
            now,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get latest captcha", e))?;

        Ok(row)
    }

    /// See [`verify_captcha`].
    pub async fn verify_captcha(&self, captcha_id: &str, code: &str) -> Result<bool, ApiError> {
        let now = current_timestamp_millis();
        // 原子占用一次尝试：状态/过期/次数条件与自增在同一条 UPDATE 中求值，
        // 并发请求不会各自读到旧 attempt_count 再一起 +1 而突破 max_attempts。
        let attempt = sqlx::query!(
            r#"
            UPDATE registration_captcha
            SET attempt_count = COALESCE(attempt_count, 0) + 1
            WHERE captcha_id = $1 AND status = 'pending' AND expires_at >= $2
              AND COALESCE(attempt_count, 0) < COALESCE(max_attempts, 3)
            RETURNING code, attempt_count AS "attempt_count!", COALESCE(max_attempts, 3) AS "max_attempts!"
            "#,
            captcha_id,
            now,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to increment attempt count", e))?;

        let Some(attempt) = attempt else {
            // 未占到位：不存在、已结束、已过期或次数耗尽。终态更新带 status='pending'
            // 守卫，避免覆盖并发请求刚刚写入的 'verified'。
            let captcha =
                self.get_captcha(captcha_id).await?.ok_or_else(|| ApiError::bad_request("Captcha not found"))?;
            if captcha.status == "pending" {
                let status = if captcha.expires_at < now { "expired" } else { "exhausted" };
                sqlx::query!(
                    "UPDATE registration_captcha SET status = $1 WHERE captcha_id = $2 AND status = 'pending'",
                    status,
                    captcha_id
                )
                .execute(&*self.pool)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to update captcha", e))?;
            }
            return Ok(false);
        };

        if synapse_common::crypto::verify_token_hash(code, &attempt.code) {
            let updated = sqlx::query!(
                "UPDATE registration_captcha SET status = 'verified', verified_at = $1, used_at = $1 WHERE captcha_id = $2 AND status = 'pending'",
                now,
                captcha_id,
            )
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to verify captcha", e))?;
            if updated.rows_affected() == 1 {
                info!("Captcha verified: {}", captcha_id);
                return Ok(true);
            }
            return Ok(false);
        }

        if attempt.attempt_count >= attempt.max_attempts {
            sqlx::query!(
                "UPDATE registration_captcha SET status = 'exhausted' WHERE captcha_id = $1 AND status = 'pending'",
                captcha_id
            )
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update captcha", e))?;
        }
        Ok(false)
    }

    /// See [`invalidate_captcha`].
    pub async fn invalidate_captcha(&self, captcha_id: &str) -> Result<(), ApiError> {
        let now = current_timestamp_millis();

        sqlx::query!(
            "UPDATE registration_captcha SET status = 'used', used_at = $1 WHERE captcha_id = $2",
            now,
            captcha_id
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to invalidate captcha", e))?;

        info!("Captcha invalidated: {}", captcha_id);
        Ok(())
    }
}
