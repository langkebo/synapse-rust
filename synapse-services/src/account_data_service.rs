use serde_json::Value;
use std::sync::Arc;
use synapse_cache::CacheManager;
use synapse_common::crypto::random_string;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;
use synapse_storage::account_data::AccountDataStoreApi;
use synapse_storage::filter::{CreateFilterRequest, FilterStoreApi};
use synapse_storage::openid_token::{CreateOpenIdTokenRequest, OpenIdToken, OpenIdTokenStoreApi};
use synapse_storage::room_account_data::RoomAccountDataStoreApi;
use tracing::instrument;

type AccountDataWithTimestamp = (Value, Option<i64>);

/// MSC4133 extended-profile account-data type.
///
/// Defined here (and consumed by the HTTP handlers) so the write-time shape
/// guard below and the read path can never disagree about which data type they
/// are talking about.
pub const EXTENDED_PROFILE_DATA_TYPE: &str = "uk.tcpip.msc4133.profile";

/// Cache key for the per-user account-data list served to `/sync`.
pub(crate) fn account_data_cache_key(user_id: &str) -> String {
    format!("account_data:{user_id}")
}

/// Invalidates the cached account data of `user_id`.
///
/// The single delete site for that key: `/sync` reads it through
/// [`account_data_cache_key`], and every account-data write (here, plus
/// `m.direct` in [`crate::friend_room_service`]) goes through this helper, so the
/// key format cannot drift between readers and writers.
///
/// Returns nothing on purpose: a failed L2 delete is handled inside
/// [`CacheManager::delete`], which tombstones the key so the next read falls
/// back to the database. There is nothing useful for a caller to do with the
/// outcome, and surfacing it would fail a write that already succeeded.
pub async fn invalidate_account_data(cache: &CacheManager, user_id: &str) {
    cache.delete(&account_data_cache_key(user_id)).await;
}

/// The `AccountDataService` struct.
pub struct AccountDataService {
    cache: Arc<CacheManager>,
    account_data_storage: Arc<dyn AccountDataStoreApi>,
    room_account_data_storage: Arc<dyn RoomAccountDataStoreApi>,
    filter_storage: Arc<dyn FilterStoreApi>,
    openid_token_storage: Arc<dyn OpenIdTokenStoreApi>,
}

impl AccountDataService {
    /// See [`new`].
    pub fn new(
        cache: Arc<CacheManager>,
        account_data_storage: Arc<dyn AccountDataStoreApi>,
        room_account_data_storage: Arc<dyn RoomAccountDataStoreApi>,
        filter_storage: Arc<dyn FilterStoreApi>,
        openid_token_storage: Arc<dyn OpenIdTokenStoreApi>,
    ) -> Self {
        Self { cache, account_data_storage, room_account_data_storage, filter_storage, openid_token_storage }
    }

    /// See [`list_account_data`].
    #[instrument(skip(self))]
    pub async fn list_account_data(&self, user_id: &str) -> Result<serde_json::Map<String, Value>, ApiError> {
        let result = self
            .account_data_storage
            .list_account_data(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to list account data", e))?;
        Ok(result.into_iter().map(|row| (row.data_type, row.content)).collect())
    }

    /// See [`set_account_data`].
    #[instrument(skip(self, body))]
    pub async fn set_account_data(&self, user_id: &str, data_type: &str, body: &Value) -> Result<(), ApiError> {
        validate_account_data_payload(data_type, body)?;
        self.account_data_storage.upsert_account_data(user_id, data_type, body.clone()).await?;

        // Invalidate the account-data cache for this user so the next /sync
        // will re-read the fresh data (OPT-015-b, audit 04 §5).
        invalidate_account_data(&self.cache, user_id).await;

        Ok(())
    }

    /// See [`get_account_data`].
    #[instrument(skip(self))]
    pub async fn get_account_data(&self, user_id: &str, data_type: &str) -> Result<Option<Value>, ApiError> {
        self.account_data_storage.get_account_data_content(user_id, data_type).await
    }

    /// See [`delete_account_data`].
    #[instrument(skip(self))]
    pub async fn delete_account_data(&self, user_id: &str, data_type: &str) -> Result<bool, ApiError> {
        let result = self
            .account_data_storage
            .delete_account_data(user_id, data_type)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete account data", e))?;

        // Invalidate the account-data cache for this user so the next /sync
        // will re-read the fresh data (OPT-015-b, audit 04 §5).
        invalidate_account_data(&self.cache, user_id).await;

        Ok(result)
    }

    /// See [`set_room_account_data`].
    #[instrument(skip(self, body))]
    pub async fn set_room_account_data(
        &self,
        user_id: &str,
        room_id: &str,
        data_type: &str,
        body: &Value,
    ) -> Result<(), ApiError> {
        validate_account_data_payload(data_type, body)?;
        let now = current_timestamp_millis();
        self.room_account_data_storage
            .upsert_room_account_data(user_id, room_id, data_type, body, now)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to save room account data", e))
    }

    /// See [`get_room_account_data`].
    #[instrument(skip(self))]
    pub async fn get_room_account_data(
        &self,
        user_id: &str,
        room_id: &str,
        data_type: &str,
    ) -> Result<Option<Value>, ApiError> {
        self.room_account_data_storage.get_room_account_data_content(user_id, room_id, data_type).await
    }

    /// See [`get_room_account_data_with_ts`].
    #[instrument(skip(self))]
    pub async fn get_room_account_data_with_ts(
        &self,
        user_id: &str,
        room_id: &str,
        data_type: &str,
    ) -> Result<Option<AccountDataWithTimestamp>, ApiError> {
        self.room_account_data_storage.get_room_account_data_with_ts(user_id, room_id, data_type).await
    }

    /// See [`delete_room_account_data`].
    #[instrument(skip(self))]
    pub async fn delete_room_account_data(
        &self,
        user_id: &str,
        room_id: &str,
        data_type: &str,
    ) -> Result<bool, ApiError> {
        self.room_account_data_storage.delete_room_account_data(user_id, room_id, data_type).await
    }

    /// 按 `(user_id, data_type)` 跨房间列出一类房间账号数据（如 `m.tag`）。
    ///
    /// 见 [`synapse_storage::room_account_data::RoomAccountDataStorage::list_room_account_data_by_type`]。
    #[instrument(skip(self))]
    pub async fn list_room_account_data_by_type(
        &self,
        user_id: &str,
        data_type: &str,
    ) -> Result<Vec<synapse_storage::room_account_data::RoomAccountDataRecord>, ApiError> {
        self.room_account_data_storage.list_room_account_data_by_type(user_id, data_type).await
    }

    /// See [`create_filter`].
    #[instrument(skip(self, content))]
    pub async fn create_filter(&self, user_id: &str, content: Value) -> Result<String, ApiError> {
        let filter_id = random_string(16);
        self.filter_storage
            .create_filter(CreateFilterRequest { user_id: user_id.to_string(), filter_id: filter_id.clone(), content })
            .await?;
        Ok(filter_id)
    }

    /// See [`get_filter`].
    #[instrument(skip(self))]
    pub async fn get_filter(&self, user_id: &str, filter_id: &str) -> Result<Option<Value>, ApiError> {
        Ok(self.filter_storage.get_filter(user_id, filter_id).await?.map(|filter| filter.content))
    }

    /// See [`delete_filter`].
    #[instrument(skip(self))]
    pub async fn delete_filter(&self, user_id: &str, filter_id: &str) -> Result<bool, ApiError> {
        self.filter_storage.delete_filter(user_id, filter_id).await
    }

    /// See [`create_openid_token`].
    #[instrument(skip(self))]
    pub async fn create_openid_token(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        expires_in_seconds: i64,
    ) -> Result<(String, i64), ApiError> {
        let now = current_timestamp_millis();
        let token = random_string(32);
        let expires_at = now + expires_in_seconds * 1000;
        self.openid_token_storage
            .create_token(CreateOpenIdTokenRequest {
                token: token.clone(),
                user_id: user_id.to_string(),
                device_id: device_id.map(str::to_owned),
                expires_at,
            })
            .await?;
        Ok((token, expires_in_seconds))
    }

    /// See [`validate_openid_token`].
    #[instrument(skip(self, token))]
    pub async fn validate_openid_token(&self, token: &str) -> Result<Option<OpenIdToken>, ApiError> {
        self.openid_token_storage.validate_token(token).await
    }
}

const MAX_ACCOUNT_DATA_TYPE_LEN: usize = 128;
const MAX_ACCOUNT_DATA_BODY_BYTES: usize = 65536;

/// Validates the `type` path segment of an account-data request.
///
/// The type is used verbatim as an opaque identifier and as part of cache /
/// storage keys, so it must be a single non-empty path segment made of a
/// conservative ASCII charset. This rejects path traversal (`.`/`..`, `/`, `\`,
/// percent-decoded dot segments), control characters and whitespace.
fn validate_account_data_type(data_type: &str) -> Result<(), ApiError> {
    if data_type.is_empty() {
        return Err(ApiError::invalid_param("data_type must not be empty".to_string()));
    }
    if data_type.len() > MAX_ACCOUNT_DATA_TYPE_LEN {
        return Err(ApiError::invalid_param(format!(
            "data_type too long (max {MAX_ACCOUNT_DATA_TYPE_LEN} characters)"
        )));
    }
    if data_type == "." || data_type == ".." || data_type.contains("..") {
        return Err(ApiError::invalid_param("Invalid data_type: path traversal is not allowed".to_string()));
    }
    if !data_type.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
        return Err(ApiError::invalid_param(
            "Invalid data_type: only ASCII alphanumerics and . _ - are allowed".to_string(),
        ));
    }
    Ok(())
}

fn validate_account_data_payload(data_type: &str, body: &Value) -> Result<(), ApiError> {
    validate_account_data_type(data_type)?;

    let body_str = serde_json::to_string(body).map_err(|e| ApiError::bad_request(format!("Invalid JSON: {e}")))?;
    if body_str.len() > MAX_ACCOUNT_DATA_BODY_BYTES {
        return Err(ApiError::too_large(format!(
            "Account data too large (max {}KB)",
            MAX_ACCOUNT_DATA_BODY_BYTES / 1024
        )));
    }

    // Validate the shape of `m.ignored_user_list` per the Matrix spec:
    // content MUST be an object with an `ignored_users` object whose keys
    // are Matrix user IDs.
    if data_type == "m.ignored_user_list" {
        let Some(obj) = body.as_object() else {
            return Err(ApiError::bad_request("m.ignored_user_list content must be a JSON object".to_string()));
        };
        let Some(ignored_users) = obj.get("ignored_users") else {
            return Err(ApiError::bad_request("m.ignored_user_list content must contain 'ignored_users'".to_string()));
        };
        let Some(users_map) = ignored_users.as_object() else {
            return Err(ApiError::bad_request("'ignored_users' must be a JSON object".to_string()));
        };
        // Keys must look like Matrix user IDs (`@localpart:server`).
        for key in users_map.keys() {
            if !key.starts_with('@') || !key.contains(':') {
                return Err(ApiError::bad_request(format!(
                    "Invalid user ID in ignored_users: '{key}' (must be @localpart:server)"
                )));
            }
        }
    }

    // Validate the shape of `m.invite_permission_config` (MSC4155): the invite
    // gate reads `default_action` and the two exception arrays, so a payload
    // that cannot be read that way must be rejected at write time rather than
    // silently degrading to "no policy" on every later invite.
    // Validate the shape of the MSC4133 extended-profile document: the
    // per-field accessors read it as an object, so a scalar/array written here
    // would make every later read fail.  Reject it at write time with a 400
    // instead of letting a bad row turn reads into 500s.
    if data_type == EXTENDED_PROFILE_DATA_TYPE && !body.is_object() {
        return Err(ApiError::bad_request("uk.tcpip.msc4133.profile content must be a JSON object".to_string()));
    }

    if data_type == crate::invite_blocklist_service::INVITE_PERMISSION_CONFIG_TYPE {
        let Some(obj) = body.as_object() else {
            return Err(ApiError::bad_request("m.invite_permission_config content must be a JSON object".to_string()));
        };
        if let Some(default_action) = obj.get("default_action") {
            match default_action.as_str() {
                Some("allow") | Some("block") => {}
                _ => {
                    return Err(ApiError::bad_request("'default_action' must be either 'allow' or 'block'".to_string()))
                }
            }
        }
        for field in ["user_exceptions", "server_exceptions"] {
            let Some(value) = obj.get(field) else {
                continue;
            };
            let Some(entries) = value.as_array() else {
                return Err(ApiError::bad_request(format!("'{field}' must be an array of strings")));
            };
            if entries.iter().any(|entry| entry.as_str().is_none()) {
                return Err(ApiError::bad_request(format!("'{field}' must be an array of strings")));
            }
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "account_data_service_tests.rs"]
mod tests;
