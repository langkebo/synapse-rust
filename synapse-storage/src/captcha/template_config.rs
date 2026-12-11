use super::*;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use tracing::info;
impl CaptchaStorage {
    /// See [`get_template`].
    pub async fn get_template(&self, template_name: &str) -> Result<Option<CaptchaTemplate>, ApiError> {
        let row = sqlx::query_as!(
            CaptchaTemplate,
            r#"SELECT id, template_name, captcha_type, subject, content, variables AS "variables!", is_default AS "is_default!", is_enabled AS "is_enabled!", created_ts, updated_ts FROM captcha_template WHERE template_name = $1 AND is_enabled = true"#,
            template_name,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get template", e))?;

        Ok(row)
    }

    /// See [`get_default_template`].
    pub async fn get_default_template(&self, captcha_type: &str) -> Result<Option<CaptchaTemplate>, ApiError> {
        let row = sqlx::query_as!(
            CaptchaTemplate,
            r#"SELECT id, template_name, captcha_type, subject, content, variables AS "variables!", is_default AS "is_default!", is_enabled AS "is_enabled!", created_ts, updated_ts FROM captcha_template WHERE captcha_type = $1 AND is_default = true AND is_enabled = true"#,
            captcha_type,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get default template", e))?;

        Ok(row)
    }

    /// See [`get_config`].
    pub async fn get_config(&self, config_key: &str) -> Result<Option<String>, ApiError> {
        sqlx::query_scalar!("SELECT config_value FROM captcha_config WHERE config_key = $1", config_key)
            .fetch_optional(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get config", e))
    }

    /// See [`get_config_as_int`].
    pub async fn get_config_as_int(&self, config_key: &str, default: i32) -> Result<i32, ApiError> {
        let value = self.get_config(config_key).await?;

        Ok(match value {
            Some(v) => v.parse().unwrap_or(default),
            None => default,
        })
    }

    /// See [`cleanup_expired_captchas`].
    pub async fn cleanup_expired_captchas(&self) -> Result<u64, ApiError> {
        let now = current_timestamp_millis();
        let result = sqlx::query!("DELETE FROM registration_captcha WHERE expires_at < $1 AND status = 'pending'", now)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to cleanup captchas", e))?;

        info!("Cleaned up {} expired captchas", result.rows_affected());
        Ok(result.rows_affected())
    }
}
