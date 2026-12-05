//! `get_config*` 系列（STO-23）。
//!
//! 2026-12-05 从 `federation_blacklist.rs` 拆出。这三个方法目前没有持久化后端
//! （schema 无通用配置表），恒返回调用方默认值，原先是完全静默的空实现。

use super::FederationBlacklistStorage;
use synapse_common::ApiError;

/// STO-23: 三个 `get_config*` 无持久化后端（无通用配置表），恒返回默认值，原先完全静默。
fn warn_config_not_persisted(key: &str) {
    tracing::warn!(config_key = %key, "federation_blacklist config not persisted (STO-23)");
}

impl FederationBlacklistStorage {
    /// See [`get_config`]. STO-23: 原为空实现，恒返回默认值。
    pub fn get_config(&self, k: &str) -> Result<Option<String>, ApiError> {
        warn_config_not_persisted(k);
        Ok(None)
    }
    /// See [`get_config_as_bool`].
    pub fn get_config_as_bool(&self, k: &str, d: bool) -> Result<bool, ApiError> {
        warn_config_not_persisted(k);
        Ok(d)
    }
    /// See [`get_config_as_int`].
    pub fn get_config_as_int(&self, k: &str, d: i32) -> Result<i32, ApiError> {
        warn_config_not_persisted(k);
        Ok(d)
    }
}
