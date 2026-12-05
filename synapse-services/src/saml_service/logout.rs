//! SAML Single Logout (SLO): outbound logout requests and inbound, signed,
//! one-time logout responses.
//!
//! Kept in a submodule of [`super`] so `saml_service.rs` stays under the
//! file-size ratchet. All items still hang off `SamlService`; the child module
//! may access its private fields and helpers because Rust privacy is visible
//! to descendant modules.

use super::*;

impl SamlService {
    /// See [`initiate_logout`].
    pub async fn initiate_logout(&self, session_id: &str, reason: Option<&str>) -> Result<String, ApiError> {
        let session =
            self.storage.get_session(session_id).await?.ok_or_else(|| ApiError::not_found("Session not found"))?;

        let metadata = self.get_idp_metadata().await?;

        let slo_url = metadata.slo_url.ok_or_else(|| ApiError::bad_request("IdP does not support Single Logout"))?;

        let request_id = Self::generate_request_id();
        let ttl_ms = (self.config.logout_request_ttl_secs as i64).saturating_mul(1000);
        let expires_at = current_timestamp_millis().saturating_add(ttl_ms);

        self.storage
            .create_logout_request(CreateSamlLogoutRequestRequest {
                request_id: request_id.clone(),
                session_id: Some(session_id.to_string()),
                user_id: Some(session.user_id.clone()),
                name_id: session.name_id.clone(),
                issuer: Some(metadata.entity_id.clone()),
                idp_entity_id: Some(metadata.entity_id.clone()),
                reason: reason.map(|s| s.to_string()),
                expires_at: Some(expires_at),
            })
            .await?;

        let logout_request = self.build_logout_request(&request_id, &session);

        let redirect_url = self.build_redirect_url(&slo_url, &logout_request, None)?;

        self.storage.invalidate_session(session_id).await?;

        info!(session_id = %session_id, request_id = %request_id, has_reason = reason.is_some(), "Initiated SAML logout");

        Ok(redirect_url)
    }

    /// See [`process_logout_response`].
    ///
    /// Order matters: the Redirect binding signature is verified over the raw
    /// query octets **before** the payload is inflated; the POST binding
    /// signature is verified over the parsed document before any business field
    /// is trusted. Only then are `Issuer` / `StatusCode` / `InResponseTo`
    /// checked, and the pending request is consumed atomically so a replayed
    /// response cannot invalidate a session twice.
    pub async fn process_logout_response(&self, message: SamlLogoutResponseMessage<'_>) -> Result<(), ApiError> {
        let metadata = self.get_idp_metadata().await?;
        let certificate = Self::decode_idp_certificate(&metadata.certificate)?;

        if message.binding == SamlBinding::Redirect {
            self.verify_redirect_binding(&message, &certificate)?;
        }

        let xml = match message.binding {
            SamlBinding::Redirect => Self::decode_redirect_payload(message.saml_response)?,
            SamlBinding::Post => Self::decode_post_payload(message.saml_response)?,
        };

        let response = parse_saml_logout_response(&xml)
            .map_err(|e| ApiError::saml_logout_invalid(format!("Invalid SAML logout response XML: {e}")))?;

        if message.binding == SamlBinding::Post && self.config.want_logout_response_signed {
            let response_id = response.id.as_deref().ok_or_else(|| {
                ApiError::saml_logout_invalid("SAML logout response has no ID to anchor signature verification")
            })?;
            self.signature_verifier.verify_element(&xml, response_id, "LogoutResponse", &certificate).map_err(|e| {
                ApiError::saml_signature_invalid(format!("SAML logout response signature verification failed: {e}"))
            })?;
        }

        let issuer = response
            .issuer
            .as_deref()
            .ok_or_else(|| ApiError::saml_logout_invalid("SAML logout response has no Issuer"))?;
        if issuer != metadata.entity_id {
            tracing::warn!(
                target: "security_audit",
                event = "saml_logout_rejected",
                reason = "issuer_mismatch",
                issuer = %issuer,
                expected = %metadata.entity_id,
            );
            return Err(ApiError::saml_logout_invalid("SAML logout response Issuer does not match the configured IdP"));
        }

        if response.status_code.as_deref() != Some(SAML_SUCCESS_STATUS) {
            info!(
                status_code = response.status_code.as_deref().unwrap_or("<missing>"),
                "SAML logout was not successful; session kept"
            );
            return Ok(());
        }

        match response.in_response_to.as_deref() {
            Some(request_id) => self.complete_requested_logout(request_id, &metadata.entity_id).await,
            None => self.complete_idp_initiated_logout(response.name_id.as_deref(), &metadata.entity_id).await,
        }
    }

    /// Finishes a logout the SP asked for, consuming its pending request exactly once.
    async fn complete_requested_logout(&self, request_id: &str, issuer: &str) -> Result<(), ApiError> {
        let clock_skew_ms = (self.config.clock_skew_secs as i64).saturating_mul(1000);
        let Some(request) = self.storage.consume_logout_request(request_id, issuer, clock_skew_ms).await? else {
            tracing::warn!(
                target: "security_audit",
                event = "saml_logout_rejected",
                reason = "unknown_or_expired_request",
                request_id = %request_id,
            );
            return Err(ApiError::saml_logout_invalid(
                "SAML logout response does not match a pending, unexpired logout request",
            ));
        };

        if let Some(session_id) = request.session_id {
            if let Err(e) = self.storage.invalidate_session(&session_id).await {
                tracing::warn!(session_id = %session_id, error = %e, "Failed to invalidate SAML session during logout");
            }
        }

        info!(request_id = %request_id, "Processed SAML logout response");
        Ok(())
    }

    /// Finishes an unsolicited (IdP-initiated) logout, gated by configuration.
    async fn complete_idp_initiated_logout(&self, name_id: Option<&str>, issuer: &str) -> Result<(), ApiError> {
        if !self.config.allow_idp_initiated_logout {
            tracing::warn!(
                target: "security_audit",
                event = "saml_logout_rejected",
                reason = "unsolicited_not_allowed",
            );
            return Err(ApiError::saml_logout_invalid("Unsolicited SAML logout response is not allowed"));
        }

        let Some(name_id) = name_id else {
            return Err(ApiError::saml_logout_invalid("IdP-initiated SAML logout response has no NameID"));
        };
        let Some(mapping) = self.storage.get_user_mapping_by_name_id(name_id, issuer).await? else {
            info!(name_id = %name_id, "IdP-initiated SAML logout for an unmapped NameID; nothing to do");
            return Ok(());
        };
        if let Some(session) = self.storage.get_session_by_user(&mapping.user_id).await? {
            self.storage.invalidate_session(&session.session_id).await?;
        }

        info!(user_id = %mapping.user_id, "Processed IdP-initiated SAML logout");
        Ok(())
    }

    /// Verifies the Redirect binding detached signature when required by config.
    fn verify_redirect_binding(
        &self,
        message: &SamlLogoutResponseMessage<'_>,
        certificate: &[u8],
    ) -> Result<(), ApiError> {
        if !self.config.want_logout_response_signed {
            return Ok(());
        }

        let sig_alg = message
            .sig_alg
            .ok_or_else(|| ApiError::saml_signature_invalid("Signed SAML logout response is missing SigAlg"))?;
        let signature = message
            .signature
            .ok_or_else(|| ApiError::saml_signature_invalid("Signed SAML logout response is missing Signature"))?;
        let raw_query = message
            .raw_query
            .ok_or_else(|| ApiError::saml_signature_invalid("SAML redirect logout response has no raw query"))?;

        let signature = Self::decode_base64(signature)
            .map_err(|e| ApiError::saml_signature_invalid(format!("Invalid SAML redirect Signature encoding: {e}")))?;
        let signed_query = Self::strip_signature_parameter(raw_query).ok_or_else(|| {
            ApiError::saml_signature_invalid("SAML redirect query string does not contain a Signature parameter")
        })?;

        self.signature_verifier
            .verify_redirect(&signed_query, sig_alg, &signature, certificate)
            .map_err(|e| ApiError::saml_signature_invalid(format!("SAML redirect signature verification failed: {e}")))
    }
}
