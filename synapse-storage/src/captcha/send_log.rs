use super::*;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
impl CaptchaStorage {
    /// See [`create_send_log`].
    pub async fn create_send_log(&self, request: CreateSendLogRequest) -> Result<CaptchaSendLog, ApiError> {
        let sent_ts = current_timestamp_millis();
        let row = sqlx::query_as!(
            CaptchaSendLog,
            r"
            INSERT INTO captcha_send_log (
                captcha_id, captcha_type, target, sent_ts, ip_address, user_agent,
                is_success, error_message, provider, provider_response
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            RETURNING id, captcha_id, captcha_type, target, sent_ts, ip_address,
                user_agent, is_success, error_message, provider, provider_response
            ",
            request.captcha_id.as_deref(),
            &request.captcha_type,
            &request.target,
            sent_ts,
            request.ip_address.as_deref(),
            request.user_agent.as_deref(),
            request.is_success,
            request.error_message.as_deref(),
            request.provider.as_deref(),
            request.provider_response.as_deref(),
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create send log", e))?;

        Ok(row)
    }

    /// See [`check_rate_limit`].
    pub async fn check_rate_limit(
        &self,
        target: &str,
        captcha_type: &str,
        max_per_hour: i32,
    ) -> Result<bool, ApiError> {
        let one_hour_ago_ts = current_timestamp_millis() - chrono::Duration::hours(1).num_milliseconds();

        let count = sqlx::query_scalar!(
            r"
            SELECT COUNT(*) FROM captcha_send_log
            WHERE target = $1 AND captcha_type = $2 AND sent_ts > $3
            ",
            target,
            captcha_type,
            one_hour_ago_ts,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to check rate limit", e))?
        // `COUNT(*)` 无 relation origin ⇒ 宏判可空（C19a 同型）；计数语义上恒非空。
        .unwrap_or(0);

        Ok(count < max_per_hour as i64)
    }

    /// See [`check_ip_rate_limit`].
    pub async fn check_ip_rate_limit(&self, ip_address: &str, max_per_hour: i32) -> Result<bool, ApiError> {
        let one_hour_ago_ts = current_timestamp_millis() - chrono::Duration::hours(1).num_milliseconds();

        let count = sqlx::query_scalar!(
            r"
            SELECT COUNT(*) FROM captcha_send_log
            WHERE ip_address = $1 AND sent_ts > $2
            ",
            ip_address,
            one_hour_ago_ts,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to check IP rate limit", e))?
        .unwrap_or(0);

        Ok(count < max_per_hour as i64)
    }
}
