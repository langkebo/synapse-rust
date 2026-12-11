//! SSO — SAML, CAS, OIDC, builtin OIDC.
//!
//! ARCH-07/08 (2026-08-10): The `saml_storage` and `cas_storage` fields are
//! "backing storage" — they are constructed here, injected into the
//! corresponding `*_service`, and also stored on the struct. The stored
//! copies are not accessed via the container after construction.

use std::sync::Arc;

use synapse_common::config::Config;

/// The `SsoServices` struct.
#[derive(Clone)]
pub struct SsoServices {
    #[cfg(feature = "saml-sso")]
    /// The `saml_storage` field.
    pub saml_storage: Arc<synapse_storage::saml::SamlStorage>,
    #[cfg(feature = "saml-sso")]
    /// The `saml_service` field.
    pub saml_service: Arc<crate::saml_service::SamlService>,
    #[cfg(feature = "cas-sso")]
    /// The `cas_storage` field.
    pub cas_storage: Arc<dyn synapse_storage::cas::CasStoreApi>,
    #[cfg(feature = "cas-sso")]
    /// The `cas_service` field.
    pub cas_service: Arc<crate::cas_service::CasService>,
    /// The `oidc_service` field.
    pub oidc_service: Option<Arc<crate::oidc_service::OidcService>>,
    /// The `oidc_user_mapping_service` field.
    pub oidc_user_mapping_service: Arc<crate::oidc_user_mapping_service::OidcUserMappingService>,
    /// The `oidc_session_service` field.
    pub oidc_session_service: Arc<crate::oidc_session_service::OidcSessionService>,
    /// Registered OAuth/OIDC clients, used to validate `client_id` / `redirect_uri`
    /// before the server redirects the user agent to the IdP.
    pub oauth_client_service: Arc<crate::oauth_client_service::OAuthClientService>,
    #[cfg(feature = "builtin-oidc")]
    /// The `builtin_oidc_provider` field.
    pub builtin_oidc_provider: Option<Arc<crate::builtin_oidc_provider::BuiltinOidcProvider>>,
    #[cfg(not(feature = "builtin-oidc"))]
    /// The `builtin_oidc_provider` field.
    pub builtin_oidc_provider: Option<()>,
}

impl SsoServices {
    /// Build SSO from the container's Phase 2 output.
    ///
    /// The SAML account-provisioning adapter reuses the local account seams
    /// (`UserService` + `CredentialAuth`) that Phase 2 already built, so the
    /// container hands the phase over instead of re-deriving them here.
    pub(crate) fn for_storage_phase(
        pool: &Arc<sqlx::PgPool>,
        config: &Config,
        storage: &crate::container::StoragePhase,
    ) -> Self {
        #[cfg(feature = "saml-sso")]
        {
            let provisioner =
                Arc::new(SamlCredentialProvisioner::new(storage.user_service.clone(), storage.credential_auth.clone()));
            Self::new(pool, config, Some(provisioner))
        }
        #[cfg(not(feature = "saml-sso"))]
        {
            let _ = storage;
            Self::new(pool, config)
        }
    }

    /// See [`new`].
    pub fn new(
        pool: &Arc<sqlx::PgPool>,
        config: &Config,
        #[cfg(feature = "saml-sso")] saml_user_provisioner: Option<Arc<dyn crate::saml_service::SamlUserProvisioner>>,
    ) -> Self {
        #[cfg(feature = "saml-sso")]
        let saml_storage: Arc<synapse_storage::saml::SamlStorage> =
            Arc::new(synapse_storage::saml::SamlStorage::new(pool));
        #[cfg(feature = "saml-sso")]
        let mut saml_service = crate::saml_service::SamlService::new(
            Arc::new(config.saml.clone()),
            saml_storage.clone(),
            config.server.name.clone(),
        );
        #[cfg(feature = "saml-sso")]
        if let Some(provisioner) = saml_user_provisioner {
            saml_service = saml_service.with_user_provisioner(provisioner);
        }
        #[cfg(feature = "saml-sso")]
        let saml_service = Arc::new(saml_service);

        #[cfg(feature = "cas-sso")]
        let cas_storage: Arc<dyn synapse_storage::cas::CasStoreApi> =
            Arc::new(synapse_storage::cas::CasStorage::new(pool));
        #[cfg(feature = "cas-sso")]
        let cas_service =
            Arc::new(crate::cas_service::CasService::new(cas_storage.clone(), config.server.name.clone()));

        let oidc_service = if config.oidc.is_enabled() {
            Some(Arc::new(crate::oidc_service::OidcService::new(Arc::new(config.oidc.clone()))))
        } else {
            None
        };

        #[cfg(feature = "builtin-oidc")]
        let builtin_oidc_provider = if config.builtin_oidc.is_enabled() {
            match crate::builtin_oidc_provider::BuiltinOidcProvider::new(Arc::new(config.builtin_oidc.clone())) {
                Ok(p) => Some(Arc::new(p)),
                Err(e) => {
                    ::tracing::error!(
                        error = %e,
                        builtin_oidc_enabled = true,
                        issuer = %config.builtin_oidc.issuer,
                        "Failed to initialize BuiltinOidcProvider, disabling"
                    );
                    None
                }
            }
        } else {
            None
        };
        #[cfg(not(feature = "builtin-oidc"))]
        let builtin_oidc_provider: Option<()> = None;

        #[cfg(feature = "builtin-oidc")]
        {
            let external_enabled = oidc_service.is_some();
            let builtin_enabled = builtin_oidc_provider.is_some();
            if external_enabled && builtin_enabled {
                ::tracing::warn!(
                    "Both external OIDC (oidc.issuer) and builtin OIDC provider are enabled. \
                     Builtin OIDC is intended for development/testing only. \
                     In production, use an external IdP and disable builtin OIDC."
                );
            }
        }
        #[cfg(not(feature = "builtin-oidc"))]
        {
            if oidc_service.is_some() {
                ::tracing::info!(
                    external_oidc_enabled = true,
                    builtin_oidc_compiled = false,
                    "External OIDC provider enabled"
                );
            }
        }

        let oidc_mapping_storage: Arc<dyn synapse_storage::oidc_user_mapping::OidcUserMappingStoreApi> =
            Arc::new(synapse_storage::oidc_user_mapping::OidcUserMappingStorage::new(pool.clone()));
        let oidc_user_mapping_service =
            Arc::new(crate::oidc_user_mapping_service::OidcUserMappingService::new(oidc_mapping_storage));
        let oidc_session_storage: Arc<dyn synapse_storage::oidc_session_storage::OidcSessionStoreApi> =
            Arc::new(synapse_storage::oidc_session_storage::OidcSessionStorage::new(pool));
        let oidc_session_service = Arc::new(crate::oidc_session_service::OidcSessionService::new(oidc_session_storage));
        let oauth_client_service = Arc::new(crate::oauth_client_service::OAuthClientService::new(Arc::new(
            synapse_storage::oauth_client_storage::OAuthClientStorage::new(pool),
        )));

        Self {
            #[cfg(feature = "saml-sso")]
            saml_storage,
            #[cfg(feature = "saml-sso")]
            saml_service,
            #[cfg(feature = "cas-sso")]
            cas_storage,
            #[cfg(feature = "cas-sso")]
            cas_service,
            oidc_service,
            builtin_oidc_provider,
            oidc_user_mapping_service,
            oidc_session_service,
            oauth_client_service,
        }
    }
}

/// Adapter connecting SAML's account-provisioning seam to the local account
/// lifecycle. SAML users are created **without** a local password: they always
/// authenticate through the IdP, and account binding challenges verify an
/// existing local password through `CredentialAuth`.
#[cfg(feature = "saml-sso")]
pub struct SamlCredentialProvisioner {
    user_service: Arc<crate::user_service::UserService>,
    credential_auth: Arc<dyn crate::auth::CredentialAuth>,
}

#[cfg(feature = "saml-sso")]
impl SamlCredentialProvisioner {
    /// See [`new`].
    pub fn new(
        user_service: Arc<crate::user_service::UserService>,
        credential_auth: Arc<dyn crate::auth::CredentialAuth>,
    ) -> Self {
        Self { user_service, credential_auth }
    }
}

#[cfg(feature = "saml-sso")]
#[async_trait::async_trait]
impl crate::saml_service::SamlUserProvisioner for SamlCredentialProvisioner {
    async fn user_exists(&self, user_id: &str) -> Result<bool, synapse_common::error::ApiError> {
        self.user_service.user_exists(user_id).await
    }

    async fn create_sso_user(
        &self,
        localpart: &str,
        displayname: Option<&str>,
    ) -> Result<String, synapse_common::error::ApiError> {
        let user = self.credential_auth.register_without_login(localpart, displayname).await?;
        Ok(user.user_id)
    }
}
