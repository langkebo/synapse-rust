//! `get_config*` 系列（STO-23）。
//!
//! 2026-12-05 从 `federation_blacklist.rs` 拆出；2026-12-06 接入持久化后端。
//! 此前 schema 没有配置表，三个方法恒返回调用方默认值，`enable_auto_blacklist`
//! 因而永远为真——自动拉黑关不掉。

use super::FederationBlacklistStorage;
use synapse_common::ApiError;

impl FederationBlacklistStorage {
    /// 读取 `federation_blacklist_config` 的原始配置值；未配置返回 `None`。
    pub async fn get_config(&self, config_key: &str) -> Result<Option<String>, ApiError> {
        let value = sqlx::query_scalar!(
            "SELECT config_value FROM federation_blacklist_config WHERE config_key = $1",
            config_key
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get federation blacklist config", e))?;

        Ok(value)
    }

    /// 布尔配置：大小写不敏感的 `"true"` 为真，未配置时返回调用方默认值。
    pub async fn get_config_as_bool(&self, config_key: &str, default: bool) -> Result<bool, ApiError> {
        let value = self.get_config(config_key).await?;

        Ok(match value {
            Some(v) => v.to_lowercase() == "true",
            None => default,
        })
    }

    /// 整数配置：未配置或不可解析时返回调用方默认值（与 `push_config` 同语义）。
    pub async fn get_config_as_int(&self, config_key: &str, default: i32) -> Result<i32, ApiError> {
        let value = self.get_config(config_key).await?;

        Ok(match value {
            Some(v) => v.parse().unwrap_or(default),
            None => default,
        })
    }
}
