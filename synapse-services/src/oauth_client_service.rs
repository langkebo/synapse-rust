//! Registered OAuth/OIDC clients (`oauth_clients`).
//!
//! The authorize endpoint only needs two facts: is this `client_id` registered,
//! and does the requested `redirect_uri` belong to it. The route consumes this
//! narrow service instead of holding the storage type (ARC-02), mirroring the
//! `OidcUserMappingService` seam.

use std::sync::Arc;

use synapse_common::error::ApiError;
use synapse_storage::oauth_client_storage::OAuthClientStorage;

/// Service over the `oauth_clients` table.
pub struct OAuthClientService {
    storage: Arc<OAuthClientStorage>,
}

impl OAuthClientService {
    /// See [`new`].
    pub fn new(storage: Arc<OAuthClientStorage>) -> Self {
        Self { storage }
    }

    /// Whether `redirect_uri` is one of the URIs registered for `client_id`.
    ///
    /// `Ok(None)` means the client is unknown; the caller then applies its
    /// unknown-client fallback (own callback / allowlisted origin).
    pub async fn is_registered_redirect_uri(
        &self,
        client_id: &str,
        redirect_uri: &str,
    ) -> Result<Option<bool>, ApiError> {
        let client = self
            .storage
            .get_client(client_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to look up OAuth client", e))?;

        Ok(client.map(|client| client.redirect_uris_vec().iter().any(|uri| uri == redirect_uri)))
    }
}
