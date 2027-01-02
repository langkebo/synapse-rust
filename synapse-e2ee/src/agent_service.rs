//! In-memory server-side store for AI agent capabilities and provenance (Top 10 #10).
//!
//! The store keeps only signed capability tokens and digest-only provenance
//! statements; it never accepts prompts, E2EE context or model outputs. The
//! issuer's device key is verified at registration and re-checked on every
//! authorization. State is single-process PoC state and is lost on restart or
//! when multiple workers are deployed.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use ed25519_dalek::VerifyingKey;
use thiserror::Error;

use crate::agent_capability::{
    authorize_capability, verify_capability, verify_provenance, AgentAction, AgentError, SignedAgentCapability,
    SignedProvenance,
};

/// Errors returned by [`AgentService`]. Every failure is fail-closed.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AgentServiceError {
    /// A required request field was empty.
    #[error("missing required field: {0}")]
    EmptyField(&'static str),
    /// Only the granting user may register or revoke a capability token.
    #[error("caller is not the capability issuer")]
    NotIssuer,
    /// The caller is not the agent identity bound to the capability/provenance.
    #[error("caller is not the agent identity")]
    NotAgent,
    /// The caller is neither the issuer nor the agent of the capability token.
    #[error("caller is not allowed to read this capability")]
    NotAuthorizedReader,
    /// The capability token id is already registered.
    #[error("agent capability already registered: {0}")]
    DuplicateCapability(String),
    /// No capability token is stored under the requested id.
    #[error("agent capability not found")]
    CapabilityNotFound,
    /// The capability token was revoked by its issuer.
    #[error("agent capability has been revoked")]
    CapabilityRevoked,
    /// The caller device does not match the agent device bound to the token.
    #[error("agent device does not match the capability binding")]
    AgentIdentityMismatch,
    /// The capability signature, claims or scope were rejected.
    #[error("agent capability rejected: {0}")]
    InvalidCapability(AgentError),
    /// The provenance signature or claims were rejected.
    #[error("agent provenance rejected: {0}")]
    InvalidProvenance(AgentError),
    /// A different provenance statement is already stored for the output digest.
    #[error("agent provenance already exists for this output digest")]
    DuplicateProvenance,
    /// No provenance statement is stored for the requested output digest.
    #[error("agent provenance not found")]
    ProvenanceNotFound,
    /// The in-memory store lock was poisoned.
    #[error("agent service state unavailable")]
    StateUnavailable,
}

/// A capability token stored on the server with revocation and use accounting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAgentCapability {
    /// The verified issuer-signed token.
    pub token: SignedAgentCapability,
    /// Server receive timestamp in milliseconds.
    pub registered_at_ms: i64,
    /// Revocation timestamp in milliseconds, if revoked.
    pub revoked_at_ms: Option<i64>,
    /// Number of authorized uses recorded by the server.
    pub uses: u32,
}

/// Outcome of a successful capability authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityAuthorization {
    /// Capability token identifier.
    pub token_id: String,
    /// Uses recorded after this authorization.
    pub uses: u32,
    /// Configured maximum uses, if any.
    pub max_uses: Option<u32>,
    /// Remaining uses after this authorization, if limited.
    pub remaining_uses: Option<u32>,
}

struct CapabilityRecord {
    stored: StoredAgentCapability,
    issuer_key: VerifyingKey,
}

#[derive(Default)]
struct AgentState {
    capabilities: HashMap<String, CapabilityRecord>,
    provenance: HashMap<String, SignedProvenance>,
}

/// Shared in-memory agent capability and provenance store attached to
/// `E2eeServices`.
#[derive(Default)]
pub struct AgentService {
    state: Mutex<AgentState>,
}

impl std::fmt::Debug for AgentService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentService").finish_non_exhaustive()
    }
}

impl AgentService {
    /// Create an empty agent capability/provenance store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<MutexGuard<'_, AgentState>, AgentServiceError> {
        self.state.lock().map_err(|_| AgentServiceError::StateUnavailable)
    }

    /// Verify and register an issuer-signed capability token.
    ///
    /// `issuer_verifying_key` is the issuer device's already-uploaded Matrix
    /// Ed25519 identity key; the caller must be the issuer user. Expired tokens
    /// are rejected at registration so no dead grant is persisted.
    pub fn register_capability(
        &self,
        caller_user_id: &str,
        token: SignedAgentCapability,
        issuer_verifying_key: &VerifyingKey,
        now_ms: i64,
    ) -> Result<StoredAgentCapability, AgentServiceError> {
        if caller_user_id.is_empty() {
            return Err(AgentServiceError::EmptyField("caller_user_id"));
        }
        if token.claims.token_id.is_empty() {
            return Err(AgentServiceError::EmptyField("token_id"));
        }
        if caller_user_id != token.claims.issuer_user_id {
            return Err(AgentServiceError::NotIssuer);
        }
        verify_capability(&token, issuer_verifying_key).map_err(AgentServiceError::InvalidCapability)?;
        if now_ms >= token.claims.expires_at_ms {
            return Err(AgentServiceError::InvalidCapability(AgentError::Expired));
        }
        let token_id = token.claims.token_id.clone();
        let stored = StoredAgentCapability { token, registered_at_ms: now_ms, revoked_at_ms: None, uses: 0 };
        let mut state = self.lock()?;
        if state.capabilities.contains_key(&token_id) {
            return Err(AgentServiceError::DuplicateCapability(token_id));
        }
        state
            .capabilities
            .insert(token_id, CapabilityRecord { stored: stored.clone(), issuer_key: *issuer_verifying_key });
        Ok(stored)
    }

    /// Fetch a stored capability token. Only the issuer or the agent identity
    /// may read it.
    pub fn get_capability(
        &self,
        caller_user_id: &str,
        token_id: &str,
    ) -> Result<StoredAgentCapability, AgentServiceError> {
        if token_id.is_empty() {
            return Err(AgentServiceError::EmptyField("token_id"));
        }
        let state = self.lock()?;
        let record = state.capabilities.get(token_id).ok_or(AgentServiceError::CapabilityNotFound)?;
        let claims = &record.stored.token.claims;
        if caller_user_id != claims.issuer_user_id && caller_user_id != claims.agent_user_id {
            return Err(AgentServiceError::NotAuthorizedReader);
        }
        Ok(record.stored.clone())
    }

    /// Revoke a capability token. Only the issuer may revoke; repeated
    /// revocation is idempotent and keeps the original timestamp.
    pub fn revoke_capability(
        &self,
        caller_user_id: &str,
        token_id: &str,
        now_ms: i64,
    ) -> Result<StoredAgentCapability, AgentServiceError> {
        if token_id.is_empty() {
            return Err(AgentServiceError::EmptyField("token_id"));
        }
        let mut state = self.lock()?;
        let record = state.capabilities.get_mut(token_id).ok_or(AgentServiceError::CapabilityNotFound)?;
        if caller_user_id != record.stored.token.claims.issuer_user_id {
            return Err(AgentServiceError::NotIssuer);
        }
        if record.stored.revoked_at_ms.is_none() {
            record.stored.revoked_at_ms = Some(now_ms);
        }
        Ok(record.stored.clone())
    }

    /// Authorize one use of a stored capability for the bound agent device.
    ///
    /// Re-verifies the signature, scope, time window, revocation and
    /// `max_uses`, incrementing the server-side use counter on success.
    pub fn authorize_capability_use(
        &self,
        caller_user_id: &str,
        caller_device_id: Option<&str>,
        token_id: &str,
        room_id: Option<&str>,
        action: AgentAction,
        now_ms: i64,
    ) -> Result<CapabilityAuthorization, AgentServiceError> {
        if token_id.is_empty() {
            return Err(AgentServiceError::EmptyField("token_id"));
        }
        let mut state = self.lock()?;
        let record = state.capabilities.get_mut(token_id).ok_or(AgentServiceError::CapabilityNotFound)?;
        let claims = &record.stored.token.claims;
        if caller_user_id != claims.agent_user_id {
            return Err(AgentServiceError::NotAgent);
        }
        if caller_device_id != Some(claims.agent_device_id.as_str()) {
            return Err(AgentServiceError::AgentIdentityMismatch);
        }
        if record.stored.revoked_at_ms.is_some() {
            return Err(AgentServiceError::CapabilityRevoked);
        }
        authorize_capability(&record.stored.token, &record.issuer_key, room_id, action, now_ms)
            .map_err(AgentServiceError::InvalidCapability)?;
        let max_uses = claims.max_uses;
        if max_uses.is_some_and(|max| record.stored.uses >= max) {
            return Err(AgentServiceError::InvalidCapability(AgentError::UseLimitExceeded));
        }
        record.stored.uses = record.stored.uses.saturating_add(1);
        Ok(CapabilityAuthorization {
            token_id: token_id.to_string(),
            uses: record.stored.uses,
            max_uses,
            remaining_uses: max_uses.map(|max| max.saturating_sub(record.stored.uses)),
        })
    }

    /// Verify and store a digest-only provenance statement signed by the agent
    /// device key. Re-submitting the identical statement is idempotent; a
    /// conflicting statement for the same output digest is rejected.
    pub fn store_provenance(
        &self,
        caller_user_id: &str,
        caller_device_id: Option<&str>,
        provenance: SignedProvenance,
        agent_verifying_key: &VerifyingKey,
    ) -> Result<SignedProvenance, AgentServiceError> {
        let claims = &provenance.claims;
        if caller_user_id != claims.agent_user_id {
            return Err(AgentServiceError::NotAgent);
        }
        if caller_device_id != Some(claims.agent_device_id.as_str()) {
            return Err(AgentServiceError::AgentIdentityMismatch);
        }
        verify_provenance(&provenance, agent_verifying_key).map_err(AgentServiceError::InvalidProvenance)?;
        let output_digest = claims.output_digest.clone();
        let mut state = self.lock()?;
        if let Some(existing) = state.provenance.get(&output_digest) {
            if existing == &provenance {
                return Ok(existing.clone());
            }
            return Err(AgentServiceError::DuplicateProvenance);
        }
        state.provenance.insert(output_digest, provenance.clone());
        Ok(provenance)
    }

    /// Look up a stored provenance statement by its output digest.
    pub fn get_provenance(&self, output_digest: &str) -> Result<SignedProvenance, AgentServiceError> {
        if output_digest.is_empty() {
            return Err(AgentServiceError::EmptyField("output_digest"));
        }
        let state = self.lock()?;
        state.provenance.get(output_digest).cloned().ok_or(AgentServiceError::ProvenanceNotFound)
    }
}

#[cfg(test)]
#[path = "agent_service/tests.rs"]
mod tests;
