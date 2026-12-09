use base64::{engine::general_purpose, Engine as _};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use synapse_common::config::SamlConfig;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use synapse_common::xml_parser::{
    parse_saml_logout_response, parse_saml_metadata, parse_saml_response, parse_saml_response_envelope,
    SamlResponseEnvelope,
};
use synapse_storage::saml::*;
use tracing::info;

use crate::error::ServiceError;
use crate::saml_signature::{SamlSignaturePolicy, SamlSignatureVerifier, XmlSecSamlSignatureVerifier};
pub use synapse_storage::saml::SamlUserMapping;

const SAML_REQUEST_TTL_SECONDS: u64 = 600;
/// Upper bound for any decoded inbound SAML protocol message.
///
/// Applied **after** signature verification and enforced while inflating the
/// Redirect binding, so a compression bomb cannot allocate unbounded memory.
const SAML_MAX_MESSAGE_BYTES: usize = 1024 * 1024;
const SAML_SUCCESS_STATUS: &str = "urn:oasis:names:tc:SAML:2.0:status:Success";

/// HTTP binding that carried an inbound SAML protocol message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SamlBinding {
    /// `HTTP-POST`: the XML signature is enveloped inside the message.
    Post,
    /// `HTTP-Redirect`: a detached signature covers the raw query octets.
    Redirect,
}

/// One inbound SAML logout response plus the transport evidence needed to verify it.
#[derive(Debug, Clone, Copy)]
pub struct SamlLogoutResponseMessage<'a> {
    /// `SAMLResponse` parameter: base64 (POST) or DEFLATE+base64 (Redirect) encoded.
    pub saml_response: &'a str,
    /// Binding that delivered the message.
    pub binding: SamlBinding,
    /// Redirect binding `SigAlg` parameter.
    pub sig_alg: Option<&'a str>,
    /// Redirect binding `Signature` parameter (base64).
    pub signature: Option<&'a str>,
    /// Raw, still percent-encoded query string including `Signature`.
    pub raw_query: Option<&'a str>,
}

/// The `SamlAuthRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SamlAuthRequest {
    /// The `request_id` field.
    pub request_id: String,
    /// The `redirect_url` field.
    pub redirect_url: String,
    /// The `relay_state` field.
    pub relay_state: Option<String>,
}

/// The `SamlAuthResponse` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SamlAuthResponse {
    /// The `session_id` field.
    pub session_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `name_id` field.
    pub name_id: String,
    /// The `issuer` field.
    pub issuer: String,
    /// The `attributes` field.
    pub attributes: HashMap<String, Vec<String>>,
    /// The `expires_at` field.
    pub expires_at: i64,
}

/// The `SamlUser` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SamlUser {
    /// The `name_id` field.
    pub name_id: String,
    /// The `localpart` field.
    pub localpart: String,
    /// The `displayname` field.
    pub displayname: Option<String>,
    /// The `email` field.
    pub email: Option<String>,
    /// The `issuer` field.
    pub issuer: String,
}

/// Outcome of a SAML authentication callback.
#[derive(Debug, Clone)]
pub enum SamlAuthOutcome {
    /// The identity resolved to an established mapping (or a freshly
    /// created SSO account); the caller may issue Matrix login tokens.
    Authenticated(SamlAuthResponse),
    /// The asserted identity collides with an existing local account and
    /// explicit binding is required. The caller must redirect the browser
    /// to `binding_url` with `#token=<token>`; no Matrix token is issued.
    BindingRequired {
        /// Frontend route that collects the local password challenge.
        binding_url: String,
        /// One-time binding token (sent in the URL fragment, never logged).
        token: String,
    },
}

/// Local account operations the SAML service needs for provisioning and
/// collision detection, injected to keep the service free of storage-layer
/// user concerns.
#[async_trait::async_trait]
pub trait SamlUserProvisioner: Send + Sync {
    /// Returns `true` when a local account with `user_id` already exists.
    async fn user_exists(&self, user_id: &str) -> Result<bool, ApiError>;
    /// Creates a local SSO account for `localpart` and returns its full
    /// `@localpart:server` user id.
    async fn create_sso_user(&self, localpart: &str, displayname: Option<&str>) -> Result<String, ApiError>;
}
/// The `SamlMetadata` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SamlMetadata {
    /// The `entity_id` field.
    pub entity_id: String,
    /// The `sso_url` field.
    pub sso_url: String,
    /// The `slo_url` field.
    pub slo_url: Option<String>,
    /// The `certificate` field.
    pub certificate: String,
    /// The `valid_until` field.
    pub valid_until: Option<DateTime<Utc>>,
}

/// The `SamlService` struct.
pub struct SamlService {
    config: Arc<SamlConfig>,
    storage: Arc<synapse_storage::saml::SamlStorage>,
    http_client: reqwest::Client,
    server_name: String,
    metadata_cache: RwLock<Option<(SamlMetadata, DateTime<Utc>)>>,
    runtime_overrides: Arc<Mutex<serde_json::Map<String, serde_json::Value>>>,
    signature_verifier: Arc<dyn SamlSignatureVerifier>,
    user_provisioner: Option<Arc<dyn SamlUserProvisioner>>,
}

impl SamlService {
    /// See [`new`].
    pub fn new(config: Arc<SamlConfig>, storage: Arc<synapse_storage::saml::SamlStorage>, server_name: String) -> Self {
        let http_client =
            reqwest::Client::builder().timeout(Duration::from_secs(config.timeout)).build().unwrap_or_else(|e| {
                // F-1: builder 失败不再静默退化，记录 warn 并回退共享默认 client
                tracing::warn!(error = %e, "Failed to build SAML HTTP client, using shared default");
                synapse_common::http_client::default_client()
            });

        Self {
            config,
            storage,
            http_client,
            server_name,
            metadata_cache: RwLock::new(None),
            runtime_overrides: Arc::new(Mutex::new(serde_json::Map::new())),
            signature_verifier: Arc::new(XmlSecSamlSignatureVerifier),
            user_provisioner: None,
        }
    }

    /// Replaces the XML-DSig verifier used for inbound SAML protocol messages.
    ///
    /// Production always uses [`XmlSecSamlSignatureVerifier`]. The seam exists so
    /// that tests can exercise the post-signature field validation without
    /// synthesizing a CA-signed IdP certificate.
    pub fn with_signature_verifier(mut self, verifier: Arc<dyn SamlSignatureVerifier>) -> Self {
        self.signature_verifier = verifier;
        self
    }

    /// Injects the local-account provisioner used by the login path to detect
    /// collisions and create SSO accounts. Without it, SAML login fails closed.
    pub fn with_user_provisioner(mut self, provisioner: Arc<dyn SamlUserProvisioner>) -> Self {
        self.user_provisioner = Some(provisioner);
        self
    }

    /// See [`is_enabled`].
    pub fn is_enabled(&self) -> bool {
        self.config.is_enabled()
    }

    /// Whitelist of SAML config fields that can be mutated at runtime via
    /// `PUT /_synapse/admin/v1/saml/config`. Fields outside this list are
    /// rejected — secrets (`sp_private_key*`, `sp_certificate*`) and path
    /// references cannot be hot-reloaded safely.
    pub const MUTABLE_CONFIG_FIELDS: &'static [&'static str] = &[
        "enabled",
        "metadata_url",
        "attribute_mapping",
        "nameid_format",
        "allow_existing_users",
        "auto_create_users",
        "require_explicit_binding",
        "binding_token_ttl_secs",
        "binding_url",
        "block_unknown_users",
        "user_id_template",
        "use_name_id_for_user_id",
        "sign_requests",
        "want_response_signed",
        "want_assertions_signed",
        "want_assertions_encrypted",
        "want_logout_response_signed",
        "allow_idp_initiated_logout",
        "logout_request_ttl_secs",
        "clock_skew_secs",
        "authn_context_class_ref",
        "session_lifetime",
        "metadata_refresh_interval",
        "allowed_idp_entity_ids",
        "timeout",
        "sp_entity_id",
        "sp_acs_url",
        "sp_sls_url",
    ];

    /// Serialize the static base config into a sanitized JSON view,
    /// stripping every secret / path field that would expose private
    /// key material or filesystem details.
    pub fn sanitized_base_config(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.config.enabled,
            "metadata_url": self.config.metadata_url,
            "has_metadata_xml": self.config.metadata_xml.is_some(),
            "sp_entity_id": self.config.sp_entity_id,
            "sp_acs_url": self.config.sp_acs_url,
            "sp_sls_url": self.config.sp_sls_url,
            "has_sp_private_key": self.config.sp_private_key.is_some()
                || self.config.sp_private_key_path.is_some(),
            "has_sp_certificate": self.config.sp_certificate.is_some()
                || self.config.sp_certificate_path.is_some(),
            "attribute_mapping": {
                "uid": self.config.attribute_mapping.uid,
                "displayname": self.config.attribute_mapping.displayname,
                "email": self.config.attribute_mapping.email,
            },
            "nameid_format": self.config.nameid_format,
            "allow_existing_users": self.config.allow_existing_users,
            "auto_create_users": self.config.auto_create_users,
            "require_explicit_binding": self.config.require_explicit_binding,
            "binding_token_ttl_secs": self.config.binding_token_ttl_secs,
            "binding_url": self.config.binding_url,
            "block_unknown_users": self.config.block_unknown_users,
            "user_id_template": self.config.user_id_template,
            "use_name_id_for_user_id": self.config.use_name_id_for_user_id,
            "sign_requests": self.config.sign_requests,
            "want_response_signed": self.config.want_response_signed,
            "want_assertions_signed": self.config.want_assertions_signed,
            "want_assertions_encrypted": self.config.want_assertions_encrypted,
            "want_logout_response_signed": self.config.want_logout_response_signed,
            "allow_idp_initiated_logout": self.config.allow_idp_initiated_logout,
            "logout_request_ttl_secs": self.config.logout_request_ttl_secs,
            "clock_skew_secs": self.config.clock_skew_secs,
            "authn_context_class_ref": self.config.authn_context_class_ref,
            "session_lifetime": self.config.session_lifetime,
            "metadata_refresh_interval": self.config.metadata_refresh_interval,
            "allowed_idp_entity_ids": self.config.allowed_idp_entity_ids,
            "timeout": self.config.timeout,
        })
    }

    /// Snapshot the full effective config = base sanitized view with any
    /// runtime overrides applied on top. Result is JSON-ready.
    pub fn effective_config(&self) -> serde_json::Value {
        let mut base = self.sanitized_base_config();
        let overrides = self.runtime_overrides.lock().map(|g| g.clone()).unwrap_or_default();
        if let serde_json::Value::Object(ref mut map) = base {
            for (k, v) in overrides {
                map.insert(k, v);
            }
        }
        base
    }

    /// Apply a runtime override patch. Fields not in
    /// [`Self::MUTABLE_CONFIG_FIELDS`] cause a 400 error. Validation
    /// is intentionally light: types are not re-checked against
    /// `SamlConfig`'s Rust types — callers trust the admin UI.
    /// Returns the effective config after applying.
    ///
    /// Persisted to `saml_config_overrides` so admin edits survive
    /// process restarts. The in-memory `runtime_overrides` cache is
    /// updated after the DB write succeeds, so `effective_config()`
    /// can remain sync for synchronous read paths.
    pub async fn apply_runtime_overrides(&self, patch: serde_json::Value) -> Result<serde_json::Value, ApiError> {
        let patch_map = match patch {
            serde_json::Value::Object(map) => map,
            _ => {
                return Err(ApiError::bad_request("SAML config body must be a JSON object"));
            }
        };

        let mut rejected: Vec<&str> = Vec::new();
        for key in patch_map.keys() {
            if !Self::MUTABLE_CONFIG_FIELDS.contains(&key.as_str()) {
                rejected.push(key.as_str());
            }
        }
        if !rejected.is_empty() {
            return Err(ApiError::bad_request(format!(
                "SAML config fields not mutable at runtime: {}",
                rejected.join(", ")
            )));
        }

        for (k, v) in &patch_map {
            self.storage.upsert_config_override(k, v).await?;
        }

        {
            let mut guard = self
                .runtime_overrides
                .lock()
                .map_err(|e| ApiError::internal_with_context("SAML runtime overrides lock poisoned", &e))?;
            for (k, v) in patch_map {
                guard.insert(k, v);
            }
        }

        Ok(self.effective_config())
    }

    /// Hydrate the in-memory runtime-override cache from persistent storage.
    ///
    /// Called once at server boot (see `SynapseServer::warmup`) so the
    /// first synchronous `effective_config()` call observes any overrides
    /// that were written by a previous process.
    pub async fn hydrate_runtime_overrides(&self) -> Result<(), ApiError> {
        let persisted = self.storage.get_all_config_overrides().await?;
        let mut guard = self
            .runtime_overrides
            .lock()
            .map_err(|e| ApiError::internal_with_context("SAML runtime overrides lock poisoned", &e))?;
        guard.clear();
        for (k, v) in persisted {
            guard.insert(k, v);
        }
        Ok(())
    }

    /// See [`get_auth_redirect`].
    pub async fn get_auth_redirect(&self, relay_state: Option<&str>) -> Result<SamlAuthRequest, ApiError> {
        let request_id = Self::generate_request_id();

        // C8: always correlate the outgoing AuthnRequest with its response. When the caller
        // supplies no RelayState we generate one server-side so that the pending request is
        // always persisted and the response's InResponseTo can be enforced unconditionally.
        let relay_state = match relay_state {
            Some(state) => state.to_string(),
            None => format!("saml_{}", uuid::Uuid::new_v4().as_simple()),
        };

        self.store_pending_request(&request_id, Some(&relay_state)).await?;

        let metadata = self.get_idp_metadata().await?;

        let sso_url = metadata.sso_url;

        let sp_entity_id = &self.config.sp_entity_id;
        let acs_url = self.config.get_sp_acs_url(&self.server_name);

        let authn_request = self.build_authn_request(&request_id, sp_entity_id, &acs_url);

        let redirect_url = self.build_redirect_url(&sso_url, &authn_request, Some(&relay_state))?;

        info!(request_id = %request_id, "Generated SAML auth redirect");

        Ok(SamlAuthRequest { request_id, redirect_url, relay_state: Some(relay_state) })
    }

    /// See [`get_session`].
    pub async fn get_session(&self, session_id: &str) -> Result<Option<SamlSession>, ApiError> {
        let session = self.storage.get_session(session_id).await?;

        if let Some(ref session) = session {
            if session.expires_at < current_timestamp_millis() {
                self.storage.invalidate_session(session_id).await?;
                return Ok(None);
            }
            self.storage.update_session_last_used(session_id).await?;
        }

        Ok(session)
    }

    /// See [`get_user_mapping`].
    pub async fn get_user_mapping(&self, user_id: &str) -> Result<Option<SamlUserMapping>, ApiError> {
        self.storage.get_user_mapping_by_user_id(user_id).await
    }

    /// See [`get_session_by_user`].
    pub async fn get_session_by_user(&self, user_id: &str) -> Result<Option<SamlSession>, ApiError> {
        self.storage.get_session_by_user(user_id).await
    }

    /// See [`list_user_mappings`].
    pub async fn list_user_mappings(&self, limit: i64, after: Option<&str>) -> Result<Vec<SamlUserMapping>, ApiError> {
        self.storage.list_user_mappings(limit, after).await
    }

    /// See [`get_user_mapping_any_issuer`].
    pub async fn get_user_mapping_any_issuer(&self, name_id: &str) -> Result<Option<SamlUserMapping>, ApiError> {
        self.storage.get_user_mapping_any_issuer(name_id).await
    }

    /// See [`update_user_mapping_by_name_id`].
    pub async fn update_user_mapping_by_name_id(
        &self,
        name_id: &str,
        new_user_id: Option<&str>,
        attributes: Option<&serde_json::Value>,
    ) -> Result<Option<SamlUserMapping>, ApiError> {
        self.storage.update_user_mapping_by_name_id(name_id, new_user_id, attributes).await
    }

    /// See [`delete_user_mapping_by_name_id`].
    pub async fn delete_user_mapping_by_name_id(&self, name_id: &str) -> Result<u64, ApiError> {
        self.storage.delete_user_mapping_by_name_id(name_id).await
    }

    /// See [`get_idp_metadata`].
    ///
    /// Cached for `metadata_refresh_interval` seconds. The cache matters for
    /// signature verification: the IdP certificate and `entity_id` must be
    /// available on every inbound login/logout response without a metadata
    /// round-trip, and both callers now pass the resolved certificate down.
    pub async fn get_idp_metadata(&self) -> Result<SamlMetadata, ApiError> {
        let cached = self.metadata_cache.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        if let Some((metadata, refreshed_at)) = cached {
            let refresh_interval = chrono::Duration::seconds(self.config.metadata_refresh_interval as i64);
            if Utc::now() - refreshed_at < refresh_interval {
                return Ok(metadata);
            }
        }

        let metadata = self.fetch_idp_metadata().await?;
        *self.metadata_cache.write().unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some((metadata.clone(), Utc::now()));
        Ok(metadata)
    }

    async fn fetch_idp_metadata(&self) -> Result<SamlMetadata, ApiError> {
        let metadata_xml = if let Some(ref url) = self.config.metadata_url {
            let response = self
                .http_client
                .get(url)
                .send()
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to fetch IdP metadata", e))?;

            if !response.status().is_success() {
                return Err(ApiError::internal_with_context("IdP metadata request failed", &response.status()));
            }

            response.text().await.map_err(|e| ApiError::internal_with_cause("Failed to read IdP metadata", e))?
        } else if let Some(ref xml) = self.config.metadata_xml {
            xml.clone()
        } else {
            return Err(ApiError::internal("No IdP metadata configured"));
        };

        let metadata = Self::parse_metadata_xml(&metadata_xml)?;

        info!(entity_id = %metadata.entity_id, has_slo_url = metadata.slo_url.is_some(), "Fetched SAML IdP metadata");

        Ok(metadata)
    }

    fn map_user(
        &self,
        name_id: &str,
        issuer: &str,
        attributes: &HashMap<String, Vec<String>>,
    ) -> Result<SamlUser, ApiError> {
        let mapping = &self.config.attribute_mapping;

        let localpart = if self.config.use_name_id_for_user_id {
            name_id.to_string()
        } else if let Some(uid_attr) = &mapping.uid {
            attributes
                .get(uid_attr)
                .and_then(|v| v.first())
                .map_or_else(|| name_id.to_string(), |s| self.config.user_id_template.replace("{uid}", s))
        } else {
            name_id.to_string()
        };

        // SSO-AUDIT: Validate the derived localpart against the Matrix username
        // character set before it reaches the registration or binding logic.
        // A malicious IdP could inject newlines, colons, or other characters
        // via the uid SAML attribute or the NameID, which could otherwise be
        // used to forge Matrix user IDs or bypass collision checks.
        // Matrix localpart: [a-z0-9._=-]+  (1-255 chars)
        if !localpart
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '=' | '-'))
            || localpart.len() > 255
        {
            ::tracing::warn!(
                target: "security_audit",
                event = "saml_localpart_rejected_invalid_chars",
                localpart_chars = format!("{}", localpart.escape_debug()),
                "SAML-derived localpart contains characters outside Matrix's [a-z0-9._=-] set — rejecting",
            );
            return Err(synapse_common::error::ApiError::bad_request(
                "SAML username attribute produces an invalid Matrix localpart".to_string(),
            ));
        }

        let displayname = mapping
            .displayname
            .as_ref()
            .and_then(|attr| attributes.get(attr))
            .and_then(|v| v.first())
            .map(|s| s.to_string());

        let email =
            mapping.email.as_ref().and_then(|attr| attributes.get(attr)).and_then(|v| v.first()).map(|s| s.to_string());

        Ok(SamlUser { name_id: name_id.to_string(), localpart, displayname, email, issuer: issuer.to_string() })
    }

    fn validate_response(
        &self,
        issuer: &str,
        response: &str,
        expected_in_response_to: Option<&str>,
        idp_certificate: &[u8],
    ) -> Result<(), ApiError> {
        // Signature verification comes first: no field of an unsigned (or
        // incorrectly signed) message is trusted, not even the Issuer used for
        // the IdP allow-list check below.
        if let Err(e) = self.verify_saml_signature(response, idp_certificate) {
            tracing::warn!(
                error = %e,
                issuer = %issuer,
                want_response_signed = self.config.want_response_signed,
                want_assertions_signed = self.config.want_assertions_signed,
                "SAML signature verification failed — rejecting login (fail-closed)"
            );
            return Err(ApiError::unauthorized(format!("SAML signature verification failed: {}", e)));
        }

        if !self.config.allowed_idp_entity_ids.is_empty()
            && !self.config.allowed_idp_entity_ids.iter().any(|id| id == issuer)
        {
            return Err(ApiError::unauthorized("IdP not allowed"));
        }

        self.validate_response_time_window(response)?;
        Self::validate_response_audience(response, &self.config.sp_entity_id)?;
        Self::validate_response_status(response)?;
        Self::validate_response_destination(response, &self.config.get_sp_acs_url(&self.server_name))?;
        Self::validate_response_recipient(response, &self.config.get_sp_acs_url(&self.server_name))?;
        Self::validate_response_issuer(response, issuer)?;

        let in_response_to = Self::extract_in_response_to(response)?;
        // C8: enforce request correlation unconditionally (fail-closed). A response whose
        // InResponseTo cannot be tied back to a pending request is treated as a replay /
        // unsolicited response and rejected.
        let expected_in_response_to = expected_in_response_to.ok_or_else(|| {
            ApiError::unauthorized(
                "SAML response has no matching pending request (unexpected or replayed InResponseTo)",
            )
        })?;
        if in_response_to != expected_in_response_to {
            return Err(ApiError::unauthorized("Unexpected InResponseTo"));
        }

        Ok(())
    }

    fn verify_saml_signature(&self, xml: &str, idp_certificate: &[u8]) -> Result<(), ServiceError> {
        self.signature_verifier.verify(
            xml,
            idp_certificate,
            SamlSignaturePolicy {
                want_response_signed: self.config.want_response_signed,
                want_assertions_signed: self.config.want_assertions_signed,
            },
        )
    }

    fn build_authn_request(&self, request_id: &str, sp_entity_id: &str, acs_url: &str) -> String {
        let nameid_format = &self.config.nameid_format;

        let request = format!(
            r#"<samlp:AuthnRequest xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol"
   ID="{}"
   Version="2.0"
   ProtocolBinding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST"
   AssertionConsumerServiceURL="{}"
   IssueInstant="{}">
   <saml:Issuer xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">{}</saml:Issuer>
   <samlp:NameIDPolicy Format="{}" AllowCreate="true"/>
</samlp:AuthnRequest>"#,
            request_id,
            acs_url,
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
            sp_entity_id,
            nameid_format
        );

        general_purpose::STANDARD.encode(request.as_bytes())
    }

    fn build_logout_request(&self, request_id: &str, session: &SamlSession) -> String {
        let name_id = session.name_id.as_deref().unwrap_or("");
        let sp_entity_id = &self.config.sp_entity_id;

        let request = format!(
            r#"<samlp:LogoutRequest xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol"
   ID="{}"
   Version="2.0"
   IssueInstant="{}">
   <saml:Issuer xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">{}</saml:Issuer>
   <saml:NameID xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">{}</saml:NameID>
   <samlp:SessionIndex>{}</samlp:SessionIndex>
</samlp:LogoutRequest>"#,
            request_id,
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
            sp_entity_id,
            name_id,
            session.session_index.as_deref().unwrap_or("")
        );

        general_purpose::STANDARD.encode(request.as_bytes())
    }

    fn build_redirect_url(
        &self,
        base_url: &str,
        saml_request: &str,
        relay_state: Option<&str>,
    ) -> Result<String, ApiError> {
        let mut url =
            url::Url::parse(base_url).map_err(|e| ApiError::internal_with_cause("Invalid SAML base URL", e))?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("SAMLRequest", saml_request);
            if let Some(state) = relay_state {
                query.append_pair("RelayState", state);
            }
        }

        if self.config.sign_requests {
            if let Some(ref key_pem) = self.config.sp_private_key {
                match self.sign_redirect_url(&url, key_pem) {
                    Ok(signed_url) => return Ok(signed_url),
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            base_url = %base_url,
                            has_relay_state = relay_state.is_some(),
                            sign_requests = self.config.sign_requests,
                            "Failed to sign SAML redirect request"
                        );
                    }
                }
            } else {
                tracing::warn!(
                    base_url = %base_url,
                    has_relay_state = relay_state.is_some(),
                    sign_requests = self.config.sign_requests,
                    has_sp_private_key = self.config.sp_private_key.is_some(),
                    "SAML sign_requests is enabled but sp_private_key is not configured"
                );
            }
        }

        Ok(url.to_string())
    }

    fn sign_redirect_url(&self, url: &url::Url, private_key_pem: &str) -> Result<String, ServiceError> {
        let query = url.query().unwrap_or("");
        let sig_alg = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256";

        let private_key = pem_to_rsa_private_key(private_key_pem)?;

        let signing_key = ring::signature::RsaKeyPair::from_der(&private_key)
            .map_err(|e| ServiceError::SamlError { message: format!("Invalid RSA private key: {}", e) })?;

        let mut signature = vec![0u8; signing_key.public().modulus_len()];
        signing_key
            .sign(
                &ring::signature::RSA_PKCS1_SHA256,
                &ring::rand::SystemRandom::new(),
                query.as_bytes(),
                &mut signature,
            )
            .map_err(|e| ServiceError::SamlError { message: format!("Failed to sign SAML request: {}", e) })?;

        let sig_b64 = general_purpose::STANDARD.encode(&signature);

        let mut signed_url = url.clone();
        {
            let mut query = signed_url.query_pairs_mut();
            query.append_pair("SigAlg", sig_alg);
            query.append_pair("Signature", &sig_b64);
        }

        Ok(signed_url.to_string())
    }

    fn decode_saml_response(response: &str) -> Result<String, ApiError> {
        general_purpose::STANDARD
            .decode(response)
            .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
            .map_err(|e| ApiError::bad_request(format!("Invalid SAML response encoding: {}", e)))
    }

    /// Decodes the IdP signing certificate advertised in metadata (base64 DER).
    ///
    /// An empty certificate yields an empty buffer; the verifier then fails
    /// closed instead of silently trusting the message.
    fn decode_idp_certificate(value: &str) -> Result<Vec<u8>, ApiError> {
        if value.trim().is_empty() {
            return Ok(Vec::new());
        }
        general_purpose::STANDARD
            .decode(value.trim())
            .map_err(|e| ApiError::internal_with_cause("Invalid IdP certificate encoding", e))
    }

    /// Decodes standard or URL-safe base64, tolerating missing padding and the
    /// `+` → space corruption seen when an IdP forgets to percent-encode it.
    fn decode_base64(encoded: &str) -> Result<Vec<u8>, base64::DecodeError> {
        let compact: String = encoded.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        let normalized = compact.replace(' ', "+");
        let trimmed = normalized.trim_end_matches('=');
        general_purpose::STANDARD_NO_PAD.decode(trimmed).or_else(|_| general_purpose::URL_SAFE_NO_PAD.decode(trimmed))
    }

    /// Decodes an HTTP-POST binding `SAMLResponse` (standard base64 XML).
    fn decode_post_payload(encoded: &str) -> Result<String, ApiError> {
        let bytes = Self::decode_base64(encoded)
            .map_err(|e| ApiError::saml_logout_invalid(format!("Invalid SAML logout response encoding: {e}")))?;
        if bytes.len() > SAML_MAX_MESSAGE_BYTES {
            return Err(ApiError::saml_logout_invalid("SAML logout response exceeds the maximum message size"));
        }
        String::from_utf8(bytes)
            .map_err(|e| ApiError::saml_logout_invalid(format!("SAML logout response is not valid UTF-8: {e}")))
    }

    /// Decodes an HTTP-Redirect binding `SAMLResponse` (base64 + DEFLATE).
    ///
    /// Inflation is bounded to [`SAML_MAX_MESSAGE_BYTES`] so a compression bomb
    /// cannot exhaust memory; callers verify the raw-query signature first.
    fn decode_redirect_payload(encoded: &str) -> Result<String, ApiError> {
        let compressed = Self::decode_base64(encoded)
            .map_err(|e| ApiError::saml_logout_invalid(format!("Invalid SAML logout response encoding: {e}")))?;
        let decoder = flate2::read::DeflateDecoder::new(compressed.as_slice());
        let mut xml = Vec::new();
        decoder
            .take((SAML_MAX_MESSAGE_BYTES + 1) as u64)
            .read_to_end(&mut xml)
            .map_err(|e| ApiError::saml_logout_invalid(format!("Invalid SAML logout response compression: {e}")))?;
        if xml.len() > SAML_MAX_MESSAGE_BYTES {
            return Err(ApiError::saml_logout_invalid("SAML logout response exceeds the maximum message size"));
        }
        String::from_utf8(xml)
            .map_err(|e| ApiError::saml_logout_invalid(format!("SAML logout response is not valid UTF-8: {e}")))
    }

    /// Returns the raw query octets minus the `Signature` parameter, or `None`
    /// when no `Signature` parameter is present.
    fn strip_signature_parameter(raw_query: &str) -> Option<String> {
        let mut kept = Vec::new();
        let mut removed = false;
        for pair in raw_query.split('&') {
            let name = pair.split('=').next().unwrap_or_default();
            if name.eq_ignore_ascii_case("Signature") {
                removed = true;
                continue;
            }
            kept.push(pair);
        }
        removed.then(|| kept.join("&"))
    }

    // reason: SAML 断言解析出 4 个字段，调用点一次性解构；命名结构体没有第二个使用者
    #[allow(clippy::type_complexity)]
    fn parse_saml_assertion(
        xml: &str,
    ) -> Result<(String, String, HashMap<String, Vec<String>>, Option<String>), ApiError> {
        let data = parse_saml_response(xml)
            .map_err(|e| ApiError::bad_request(format!("Failed to parse SAML assertion: {}", e)))?;

        Ok((data.name_id, data.issuer, data.attributes, data.session_index))
    }

    fn parse_metadata_xml(xml: &str) -> Result<SamlMetadata, ApiError> {
        let parsed =
            parse_saml_metadata(xml).map_err(|e| ApiError::internal_with_cause("Failed to parse SAML metadata", e))?;

        Ok(SamlMetadata {
            entity_id: parsed.entity_id,
            sso_url: parsed.sso_url,
            slo_url: parsed.slo_url,
            certificate: parsed.certificate,
            valid_until: None,
        })
    }

    /// Parses the decoded SAML response into its non-signature envelope fields
    /// using a real XML reader.
    ///
    /// C11: this replaces the previous ad-hoc string/regex scraping, whose
    /// extraction could be confused by attribute order, element nesting, or XML
    /// entity references. Malformed XML is now rejected explicitly instead of
    /// silently degrading to "field absent".
    fn parse_response_envelope(xml: &str) -> Result<SamlResponseEnvelope, ApiError> {
        parse_saml_response_envelope(xml).map_err(|e| ApiError::bad_request(format!("Invalid SAML response XML: {e}")))
    }

    fn extract_in_response_to(xml: &str) -> Result<String, ApiError> {
        Self::parse_response_envelope(xml)?
            .in_response_to
            .ok_or_else(|| ApiError::bad_request("No InResponseTo in SAML response"))
    }

    fn parse_saml_timestamp(value: &str) -> Result<DateTime<Utc>, ApiError> {
        DateTime::parse_from_rfc3339(value)
            .map(|value| value.with_timezone(&Utc))
            .map_err(|_| ApiError::unauthorized(format!("Invalid SAML timestamp: {}", value)))
    }

    fn validate_response_time_window(&self, response: &str) -> Result<(), ApiError> {
        let envelope = Self::parse_response_envelope(response)?;
        let now = Utc::now();
        let skew = chrono::Duration::seconds(self.config.clock_skew_secs as i64);

        for not_before in &envelope.not_before {
            let not_before = Self::parse_saml_timestamp(not_before)?;
            if now + skew < not_before {
                return Err(ApiError::unauthorized("SAML response is not yet valid"));
            }
        }

        for not_on_or_after in &envelope.not_on_or_after {
            let not_on_or_after = Self::parse_saml_timestamp(not_on_or_after)?;
            if now - skew >= not_on_or_after {
                return Err(ApiError::unauthorized("SAML response has expired"));
            }
        }

        Ok(())
    }

    fn validate_response_audience(response: &str, expected_audience: &str) -> Result<(), ApiError> {
        let audiences = Self::parse_response_envelope(response)?.audiences;
        if audiences.is_empty() {
            return Err(ApiError::unauthorized("Missing SAML audience"));
        }
        if audiences.iter().any(|audience| audience == expected_audience) {
            return Ok(());
        }
        Err(ApiError::unauthorized("SAML audience mismatch"))
    }

    fn validate_response_status(response: &str) -> Result<(), ApiError> {
        let status_codes = Self::parse_response_envelope(response)?.status_codes;
        if status_codes.is_empty() {
            return Err(ApiError::unauthorized("Missing SAML status code"));
        }
        if status_codes.iter().any(|status| status.ends_with(":Success")) {
            return Ok(());
        }
        Err(ApiError::unauthorized("SAML status is not success"))
    }

    fn validate_response_destination(response: &str, expected_destination: &str) -> Result<(), ApiError> {
        if let Some(destination) = Self::parse_response_envelope(response)?.destination {
            if destination != expected_destination {
                return Err(ApiError::unauthorized("SAML destination mismatch"));
            }
        }
        Ok(())
    }

    fn validate_response_recipient(response: &str, expected_recipient: &str) -> Result<(), ApiError> {
        let recipients = Self::parse_response_envelope(response)?.subject_confirmation_recipients;
        if recipients.is_empty() {
            return Ok(());
        }
        if recipients.iter().any(|recipient| recipient == expected_recipient) {
            return Ok(());
        }
        Err(ApiError::unauthorized("SAML recipient mismatch"))
    }

    fn validate_response_issuer(response: &str, expected_issuer: &str) -> Result<(), ApiError> {
        let Some(response_issuer) = Self::parse_response_envelope(response)?.response_issuer else {
            return Ok(());
        };
        if response_issuer == expected_issuer {
            return Ok(());
        }
        Err(ApiError::unauthorized("SAML response issuer mismatch"))
    }

    async fn store_pending_request(&self, request_id: &str, relay_state: Option<&str>) -> Result<(), ApiError> {
        let Some(relay_state) = relay_state else {
            return Ok(());
        };

        let expires_at = current_timestamp_millis() + (SAML_REQUEST_TTL_SECONDS as i64) * 1000;
        self.storage.save_pending_request(relay_state, request_id, expires_at).await?;
        Ok(())
    }

    async fn consume_pending_request(&self, relay_state: Option<&str>) -> Result<Option<String>, ApiError> {
        let Some(relay_state) = relay_state else {
            return Ok(None);
        };

        let request = self
            .storage
            .get_and_delete_pending_request(relay_state)
            .await?
            .ok_or_else(|| ApiError::unauthorized("Unknown or expired RelayState"))?;
        let now_ms = current_timestamp_millis();
        if request.expires_at < now_ms {
            return Err(ApiError::unauthorized("Expired SAML request"));
        }
        Ok(Some(request.request_id))
    }

    fn generate_request_id() -> String {
        format!("id_{}", uuid::Uuid::new_v4().to_string().replace("-", ""))
    }

    fn generate_session_id() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    /// See [`get_config`].
    pub fn get_config(&self) -> &SamlConfig {
        &self.config
    }

    /// See [`cleanup_expired_sessions`].
    pub async fn cleanup_expired_sessions(&self) -> Result<u64, ApiError> {
        self.storage.cleanup_expired_sessions().await
    }

    /// See [`cleanup_old_auth_events`].
    pub async fn cleanup_old_auth_events(&self, days: i64) -> Result<u64, ApiError> {
        self.storage.cleanup_old_auth_events(days).await
    }
}

/// The `SamlIdpManager` struct.
pub struct SamlIdpManager {
    storage: Arc<synapse_storage::saml::SamlStorage>,
}

impl SamlIdpManager {
    /// See [`new`].
    pub fn new(storage: Arc<synapse_storage::saml::SamlStorage>) -> Self {
        Self { storage }
    }

    /// See [`register_idp`].
    pub async fn register_idp(
        &self,
        request: CreateSamlIdentityProviderRequest,
    ) -> Result<SamlIdentityProvider, ApiError> {
        self.storage.create_identity_provider(request).await
    }

    /// See [`get_idp`].
    pub async fn get_idp(&self, entity_id: &str) -> Result<Option<SamlIdentityProvider>, ApiError> {
        self.storage.get_identity_provider(entity_id).await
    }

    /// See [`list_idps`].
    pub async fn list_idps(&self) -> Result<Vec<SamlIdentityProvider>, ApiError> {
        self.storage.get_all_identity_providers().await
    }

    /// See [`list_enabled_idps`].
    pub async fn list_enabled_idps(&self) -> Result<Vec<SamlIdentityProvider>, ApiError> {
        self.storage.get_enabled_identity_providers().await
    }

    /// See [`delete_idp`].
    pub async fn delete_idp(&self, entity_id: &str) -> Result<(), ApiError> {
        self.storage.delete_identity_provider(entity_id).await
    }
}

fn pem_to_rsa_private_key(pem: &str) -> Result<Vec<u8>, ServiceError> {
    let der = pem.lines().filter(|line| !line.starts_with("-----")).fold(String::new(), |mut acc, line| {
        acc.push_str(line.trim());
        acc
    });
    general_purpose::STANDARD
        .decode(&der)
        .map_err(|e| ServiceError::SamlError { message: format!("Failed to decode PEM base64: {}", e) })
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut acc, byte| {
        let _unused = write!(acc, "{byte:02x}");
        acc
    })
}

mod login;
mod logout;

// 内联测试外移：`saml_service.rs` 已贴住行数棘轮的历史上限（基线 1605），
// 再往里加测试就会让 `check_file_size_ratchet.py` 判红。`#[path]` 让测试留在同一模块树里
// （`use super::*` 仍能访问私有项），但按**另一个文件**计行数。
#[cfg(test)]
#[path = "saml_service/test_support.rs"]
mod test_support;

#[cfg(test)]
#[path = "saml_service/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "saml_service/logout_tests.rs"]
mod logout_tests;

#[cfg(test)]
#[path = "saml_service/binding_tests.rs"]
mod binding_tests;
