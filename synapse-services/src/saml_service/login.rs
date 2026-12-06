//! SAML login callback handling: identity mapping, account provisioning,
//! collision detection, and the explicit account-binding challenge.
//!
//! Kept in a submodule of [`super`] so `saml_service.rs` stays under the
//! file-size ratchet. All items still hang off `SamlService`; the child module
//! may access its private fields and helpers because Rust privacy is visible
//! to descendant modules.

use sha2::{Digest, Sha256};

use super::*;

impl SamlService {
    /// See [`process_auth_response`].
    ///
    /// Never infers account ownership from the asserted `NameID`: an assertion
    /// whose derived localpart matches an existing account without an
    /// established mapping is rejected, optionally with a one-time binding
    /// challenge for the legitimate owner.
    pub async fn process_auth_response(
        &self,
        saml_response: &str,
        relay_state: Option<&str>,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<SamlAuthOutcome, ApiError> {
        let decoded = Self::decode_saml_response(saml_response)?;

        // XSW (XML Signature Wrapping) protection: verify the SAML signature BEFORE
        // parsing assertion data. Previously, parse_saml_assertion was called before
        // validate_response, allowing an attacker to extract data from an unsigned
        // assertion while the signature on a different (wrapped) element validates.
        let issuer = Self::parse_response_envelope(&decoded)?
            .response_issuer
            .ok_or_else(|| ApiError::bad_request("No issuer in SAML response"))?;

        let expected_in_response_to = self.consume_pending_request(relay_state).await?;

        // Resolve the IdP certificate before consuming runtime state: a metadata
        // outage must not burn the relay state, and the verifier needs the key.
        let metadata = self.get_idp_metadata().await?;
        let idp_certificate = Self::decode_idp_certificate(&metadata.certificate)?;

        // Validate (including signature verification) before trusting any assertion data.
        self.validate_response(&issuer, &decoded, expected_in_response_to.as_deref(), &idp_certificate)?;

        // Only parse the assertion after signature verification has passed.
        let (name_id, parsed_issuer, attributes, session_index) = Self::parse_saml_assertion(&decoded)?;

        // Defense in depth: verify the assertion issuer matches the response issuer.
        // In an XSW attack, the wrapped (unsigned) assertion may have a different issuer.
        if parsed_issuer != issuer {
            return Err(ApiError::saml_signature_invalid(
                "SAML assertion issuer does not match response issuer (possible XSW attack)",
            ));
        }

        let user = self.map_user(&name_id, &issuer, &attributes)?;

        let existing_mapping = self.storage.get_user_mapping_by_name_id(&name_id, &issuer).await?;

        if let Some(mapping) = existing_mapping {
            if !self.config.allow_existing_users {
                self.record_auth_event(
                    None,
                    Some(&mapping.user_id),
                    Some(&name_id),
                    Some(&issuer),
                    "login",
                    "rejected",
                    Some("existing_users_not_allowed"),
                    ip_address,
                    user_agent,
                    relay_state,
                    &attributes,
                )
                .await;
                return Err(ApiError::forbidden("Existing users not allowed"));
            }

            let response = self
                .finish_login(
                    mapping.user_id,
                    name_id,
                    issuer,
                    attributes,
                    session_index,
                    relay_state,
                    ip_address,
                    user_agent,
                    false,
                )
                .await?;
            return Ok(SamlAuthOutcome::Authenticated(response));
        }

        let provisioner = self
            .user_provisioner
            .as_ref()
            .ok_or_else(|| ApiError::internal("SAML user provisioning is not configured"))?;
        let candidate_user_id = format!("@{}:{}", user.localpart, self.server_name);

        // A localpart collision is never resolved by guessing ownership: the
        // asserted NameID is an external identity, not proof of local account
        // ownership. The legitimate owner must bind explicitly.
        if provisioner.user_exists(&candidate_user_id).await? {
            self.record_auth_event(
                None,
                Some(&candidate_user_id),
                Some(&name_id),
                Some(&issuer),
                "binding_required",
                "rejected",
                Some("account_conflict"),
                ip_address,
                user_agent,
                relay_state,
                &attributes,
            )
            .await;

            if self.config.require_explicit_binding {
                if let Some(binding_url) = self.config.binding_url.as_deref().filter(|url| !url.is_empty()) {
                    let token = self
                        .issue_binding_token(&candidate_user_id, &name_id, &issuer, ip_address, user_agent, relay_state)
                        .await?;
                    return Ok(SamlAuthOutcome::BindingRequired { binding_url: binding_url.to_string(), token });
                }
            }

            return Err(ApiError::saml_account_conflict(
                "SAML identity collides with an existing local account and requires explicit binding",
            ));
        }

        if self.config.block_unknown_users {
            self.record_auth_event(
                None,
                Some(&candidate_user_id),
                Some(&name_id),
                Some(&issuer),
                "login",
                "rejected",
                Some("unknown_user_blocked"),
                ip_address,
                user_agent,
                relay_state,
                &attributes,
            )
            .await;
            return Err(ApiError::forbidden("Unknown user blocked"));
        }

        if !self.config.auto_create_users {
            self.record_auth_event(
                None,
                Some(&candidate_user_id),
                Some(&name_id),
                Some(&issuer),
                "login",
                "rejected",
                Some("user_not_found"),
                ip_address,
                user_agent,
                relay_state,
                &attributes,
            )
            .await;
            return Err(ApiError::saml_user_not_found(
                "No local account matches this SAML identity and auto-creation is disabled",
            ));
        }

        let user_id = provisioner.create_sso_user(&user.localpart, user.displayname.as_deref()).await?;
        let response = self
            .finish_login(
                user_id,
                name_id,
                issuer,
                attributes,
                session_index,
                relay_state,
                ip_address,
                user_agent,
                false,
            )
            .await?;
        Ok(SamlAuthOutcome::Authenticated(response))
    }

    /// Resolves an active binding challenge to its target user id without
    /// consuming it. Returns `None` for unknown, expired, or consumed tokens.
    pub async fn peek_binding(&self, token: &str) -> Result<Option<String>, ApiError> {
        let token_hash = Self::hash_binding_token(token);
        Ok(self.storage.get_active_pending_binding(&token_hash).await?.map(|binding| binding.user_id))
    }

    /// Completes an account-binding challenge after the caller has verified the
    /// local password of `user_id`.
    ///
    /// The token is consumed atomically. A token that is unknown, expired,
    /// already used, or bound to a different local account is rejected.
    pub async fn complete_account_binding(
        &self,
        token: &str,
        user_id: &str,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<SamlAuthResponse, ApiError> {
        let token_hash = Self::hash_binding_token(token);

        let active = self
            .storage
            .get_active_pending_binding(&token_hash)
            .await?
            .ok_or_else(|| ApiError::forbidden("SAML binding token is invalid or expired"))?;
        if active.user_id != user_id {
            self.record_auth_event(
                None,
                Some(user_id),
                Some(&active.name_id),
                Some(&active.issuer),
                "binding_rejected",
                "rejected",
                Some("user_mismatch"),
                ip_address,
                user_agent,
                None,
                &HashMap::new(),
            )
            .await;
            return Err(ApiError::forbidden("SAML binding token is invalid or expired"));
        }

        let Some(binding) = self.storage.consume_pending_binding(&token_hash).await? else {
            return Err(ApiError::forbidden("SAML binding token is invalid or expired"));
        };
        if binding.user_id != user_id {
            return Err(ApiError::saml_account_conflict(
                "This SAML identity is already bound to a different local account",
            ));
        }

        self.record_auth_event(
            None,
            Some(&binding.user_id),
            Some(&binding.name_id),
            Some(&binding.issuer),
            "binding_success",
            "success",
            None,
            ip_address,
            user_agent,
            None,
            &HashMap::new(),
        )
        .await;

        self.finish_login(
            binding.user_id,
            binding.name_id,
            binding.issuer,
            HashMap::new(),
            None,
            None,
            ip_address,
            user_agent,
            true,
        )
        .await
    }

    /// Persists the session/mapping/audit trio for an established identity and
    /// returns the login response the caller can exchange for Matrix tokens.
    #[allow(
        clippy::too_many_arguments,
        reason = "session/mapping/audit 三组字段逐个来自调用方，打包成结构体只是把同一份字段列表抄两遍"
    )]
    async fn finish_login(
        &self,
        user_id: String,
        name_id: String,
        issuer: String,
        attributes: HashMap<String, Vec<String>>,
        session_index: Option<String>,
        request_id: Option<&str>,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
        confirmed_binding: bool,
    ) -> Result<SamlAuthResponse, ApiError> {
        let session_id = Self::generate_session_id();

        let session = self
            .storage
            .create_session(CreateSamlSessionRequest {
                session_id: session_id.clone(),
                user_id: user_id.clone(),
                name_id: Some(name_id.clone()),
                issuer: Some(issuer.clone()),
                session_index,
                attributes: attributes.clone(),
                expires_in_seconds: self.config.session_lifetime as i64,
            })
            .await?;

        let mapping_request = CreateSamlUserMappingRequest {
            name_id: name_id.clone(),
            user_id: user_id.clone(),
            issuer: issuer.clone(),
            attributes: attributes.clone(),
        };
        if confirmed_binding {
            self.storage.confirm_user_mapping(mapping_request).await?;
        } else {
            self.storage.create_user_mapping(mapping_request).await?;
        }

        self.record_auth_event(
            Some(&session_id),
            Some(&user_id),
            Some(&name_id),
            Some(&issuer),
            "login",
            "success",
            None,
            ip_address,
            user_agent,
            request_id,
            &attributes,
        )
        .await;

        info!(user_id = %user_id, session_id = %session_id, issuer = %issuer, "SAML authentication successful");

        Ok(SamlAuthResponse { session_id, user_id, name_id, issuer, attributes, expires_at: session.expires_at })
    }

    /// Issues (or rotates) the one-time binding challenge for `user_id` and
    /// returns the plaintext token. Only its SHA-256 digest is persisted.
    #[allow(
        clippy::too_many_arguments,
        reason = "binding token 签发需身份三元组 + 请求上下文，逐参传入，避免为单次调用定义只读结构体"
    )]
    async fn issue_binding_token(
        &self,
        user_id: &str,
        name_id: &str,
        issuer: &str,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
        request_id: Option<&str>,
    ) -> Result<String, ApiError> {
        let token = Self::generate_binding_token()?;
        let token_hash = Self::hash_binding_token(&token);
        let ttl_ms = (self.config.binding_token_ttl_secs as i64).saturating_mul(1000);
        let expires_at = current_timestamp_millis().saturating_add(ttl_ms);

        self.storage.upsert_pending_binding(&token_hash, user_id, name_id, issuer, None, expires_at).await?;

        self.record_auth_event(
            None,
            Some(user_id),
            Some(name_id),
            Some(issuer),
            "binding_required",
            "pending",
            None,
            ip_address,
            user_agent,
            request_id,
            &HashMap::new(),
        )
        .await;

        Ok(token)
    }

    /// Records a SAML auth audit event. Audit failures never change the
    /// authentication decision, so they are logged and swallowed.
    #[allow(clippy::too_many_arguments, reason = "审计事件字段与审计表列一一对应，直传可避免调用点逐字段拆包")]
    async fn record_auth_event(
        &self,
        session_id: Option<&str>,
        user_id: Option<&str>,
        name_id: Option<&str>,
        issuer: Option<&str>,
        event_type: &str,
        status: &str,
        error_message: Option<&str>,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
        request_id: Option<&str>,
        attributes: &HashMap<String, Vec<String>>,
    ) {
        let request = CreateSamlAuthEventRequest {
            session_id: session_id.map(str::to_string),
            user_id: user_id.map(str::to_string),
            name_id: name_id.map(str::to_string),
            issuer: issuer.map(str::to_string),
            event_type: event_type.to_string(),
            status: status.to_string(),
            error_message: error_message.map(str::to_string),
            ip_address: ip_address.map(str::to_string),
            user_agent: user_agent.map(str::to_string),
            request_id: request_id.map(str::to_string),
            attributes: attributes.clone(),
        };
        if let Err(e) = self.storage.create_auth_event(request).await {
            tracing::warn!(error = %e, event_type, status, "Failed to record SAML auth event");
        }
    }

    /// Generates a 32-byte URL-safe one-time binding token (hex encoded).
    fn generate_binding_token() -> Result<String, ApiError> {
        use ring::rand::{SecureRandom, SystemRandom};
        let mut bytes = [0u8; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| ApiError::internal("Failed to generate SAML binding token"))?;
        Ok(hex_encode(&bytes))
    }

    /// SHA-256 digest of the binding token, hex encoded. Only this form is
    /// persisted, so a database leak does not expose usable binding tokens.
    pub(super) fn hash_binding_token(token: &str) -> String {
        hex_encode(&Sha256::digest(token.as_bytes()))
    }
}
