//! AI Agent E2EE capability tokens and provenance signatures (Top 10 #10).
//!
//! This prototype models the cryptographic artifacts around an end-side AI
//! agent without introducing server-side plaintext access:
//! - a user-signed capability token scoping room, actions, expiry and uses;
//! - an agent-signed provenance statement covering model, prompt/context
//!   digests, tool-call digests and output digest;
//! - a local use tracker enforcing `max_uses` for single-use/multi-use grants.
//!
//! Transport, storage and UI approval flows are intentionally outside this file.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use synapse_common::canonical_json_bytes;
use thiserror::Error;

/// Current capability/provenance wire version.
const AGENT_TOKEN_VERSION: u8 = 1;

/// Errors produced by capability signing, verification and authorization.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AgentError {
    /// The signed payload could not be serialised to canonical JSON.
    #[error("failed to serialise agent payload: {0}")]
    Serialize(String),
    /// The Ed25519 signature did not verify.
    #[error("agent signature verification failed")]
    InvalidSignature,
    /// The token/provenance version is not supported.
    #[error("unsupported agent token version: {0}")]
    UnsupportedVersion(u8),
    /// A claim field is empty or internally inconsistent.
    #[error("invalid agent claims: {0}")]
    InvalidClaims(&'static str),
    /// The capability token is not valid yet.
    #[error("capability token not valid yet")]
    NotYetValid,
    /// The capability token has expired.
    #[error("capability token expired")]
    Expired,
    /// The requested room is outside the token scope.
    #[error("capability token does not allow this room")]
    RoomNotAllowed,
    /// The requested action is outside the token scope.
    #[error("capability token does not allow this action")]
    ActionNotAllowed,
    /// The token reached its configured use limit.
    #[error("capability token use limit exceeded")]
    UseLimitExceeded,
}

/// Actions an AI agent may be authorized to perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentAction {
    /// Read the E2EE context visible to the granting user in scope.
    ReadContext,
    /// Send an agent-authored message to the scoped room.
    SendMessage,
    /// Invoke a whitelisted local tool.
    InvokeTool,
}

/// Claims signed by the granting user's device key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilityClaims {
    /// Wire version, currently `1`.
    pub version: u8,
    /// Unique token identifier for revocation and use accounting.
    pub token_id: String,
    /// Matrix user ID granting the capability.
    pub issuer_user_id: String,
    /// Key ID of the issuer device key used for the signature.
    pub issuer_key_id: String,
    /// Matrix user ID of the agent.
    pub agent_user_id: String,
    /// Matrix device ID of the agent.
    pub agent_device_id: String,
    /// Room scope; `None` means any room the agent can access.
    pub room_id: Option<String>,
    /// Allowed actions; must not be empty.
    pub actions: Vec<AgentAction>,
    /// Unix timestamp in milliseconds when the grant becomes valid.
    pub issued_at_ms: i64,
    /// Unix timestamp in milliseconds when the grant expires.
    pub expires_at_ms: i64,
    /// Optional maximum number of authorized uses.
    pub max_uses: Option<u32>,
}

/// A capability token with its detached Ed25519 signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedAgentCapability {
    /// Signed claims.
    pub claims: AgentCapabilityClaims,
    /// Base64-encoded Ed25519 signature over canonical claims JSON.
    pub signature: String,
}

/// Claims describing how an AI output was produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceClaims {
    /// Wire version, currently `1`.
    pub version: u8,
    /// Matrix user ID of the agent producing the output.
    pub agent_user_id: String,
    /// Matrix device ID of the agent producing the output.
    pub agent_device_id: String,
    /// Model identifier, for example `local/qwen-4b`.
    pub model_id: String,
    /// Digest of the prompt (caller-defined encoding).
    pub prompt_digest: String,
    /// Digest of the E2EE context supplied to the model.
    pub context_digest: String,
    /// Digests of tool calls executed while producing the output.
    pub tool_call_digests: Vec<String>,
    /// Digest of the produced output.
    pub output_digest: String,
    /// Unix timestamp in milliseconds when the provenance was created.
    pub created_at_ms: i64,
}

/// A provenance statement with its detached Ed25519 signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedProvenance {
    /// Signed claims.
    pub claims: ProvenanceClaims,
    /// Base64-encoded Ed25519 signature over canonical claims JSON.
    pub signature: String,
}

/// Local tracker enforcing `max_uses` per capability token.
#[derive(Debug, Default)]
pub struct CapabilityUseTracker {
    uses: HashMap<String, u32>,
}

impl CapabilityUseTracker {
    /// Create an empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of authorized uses recorded for `token_id`.
    pub fn uses(&self, token_id: &str) -> u32 {
        self.uses.get(token_id).copied().unwrap_or(0)
    }

    /// Authorize one use of `token`, incrementing its counter on success.
    pub fn authorize(
        &mut self,
        token: &SignedAgentCapability,
        issuer_key: &VerifyingKey,
        room_id: Option<&str>,
        action: AgentAction,
        now_ms: i64,
    ) -> Result<(), AgentError> {
        authorize_capability(token, issuer_key, room_id, action, now_ms)?;
        let count = self.uses(&token.claims.token_id);
        if token.claims.max_uses.is_some_and(|max| count >= max) {
            return Err(AgentError::UseLimitExceeded);
        }
        self.uses.insert(token.claims.token_id.clone(), count.saturating_add(1));
        Ok(())
    }
}

fn canonical_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, AgentError> {
    let json = serde_json::to_value(value).map_err(|err| AgentError::Serialize(err.to_string()))?;
    canonical_json_bytes(&json).map_err(|err| AgentError::Serialize(err.to_string()))
}

fn validate_capability_claims(claims: &AgentCapabilityClaims) -> Result<(), AgentError> {
    if claims.version != AGENT_TOKEN_VERSION {
        return Err(AgentError::UnsupportedVersion(claims.version));
    }
    if claims.token_id.is_empty() {
        return Err(AgentError::InvalidClaims("token_id must not be empty"));
    }
    if claims.issuer_user_id.is_empty() || claims.issuer_key_id.is_empty() {
        return Err(AgentError::InvalidClaims("issuer identity must not be empty"));
    }
    if claims.agent_user_id.is_empty() || claims.agent_device_id.is_empty() {
        return Err(AgentError::InvalidClaims("agent identity must not be empty"));
    }
    if claims.actions.is_empty() {
        return Err(AgentError::InvalidClaims("actions must not be empty"));
    }
    if claims.expires_at_ms <= claims.issued_at_ms {
        return Err(AgentError::InvalidClaims("expires_at_ms must be after issued_at_ms"));
    }
    if matches!(claims.max_uses, Some(0)) {
        return Err(AgentError::InvalidClaims("max_uses must be positive"));
    }
    Ok(())
}

/// Sign capability claims with the granting user's device key.
pub fn sign_capability(
    claims: &AgentCapabilityClaims,
    signing_key: &SigningKey,
) -> Result<SignedAgentCapability, AgentError> {
    validate_capability_claims(claims)?;
    let payload = canonical_bytes(claims)?;
    let signature = signing_key.sign(&payload);
    Ok(SignedAgentCapability { claims: claims.clone(), signature: STANDARD.encode(signature.to_bytes()) })
}

/// Verify the capability signature and structural claim invariants.
pub fn verify_capability(token: &SignedAgentCapability, issuer_key: &VerifyingKey) -> Result<(), AgentError> {
    if token.claims.version != AGENT_TOKEN_VERSION {
        return Err(AgentError::UnsupportedVersion(token.claims.version));
    }
    let payload = canonical_bytes(&token.claims)?;
    let signature_bytes = STANDARD.decode(&token.signature).map_err(|_| AgentError::InvalidSignature)?;
    let signature = Signature::from_slice(&signature_bytes).map_err(|_| AgentError::InvalidSignature)?;
    issuer_key.verify(&payload, &signature).map_err(|_| AgentError::InvalidSignature)?;
    validate_capability_claims(&token.claims)
}

/// Verify a capability and check room, action and time constraints.
pub fn authorize_capability(
    token: &SignedAgentCapability,
    issuer_key: &VerifyingKey,
    room_id: Option<&str>,
    action: AgentAction,
    now_ms: i64,
) -> Result<(), AgentError> {
    verify_capability(token, issuer_key)?;
    if now_ms < token.claims.issued_at_ms {
        return Err(AgentError::NotYetValid);
    }
    if now_ms >= token.claims.expires_at_ms {
        return Err(AgentError::Expired);
    }
    if let Some(scoped_room) = &token.claims.room_id {
        if room_id != Some(scoped_room.as_str()) {
            return Err(AgentError::RoomNotAllowed);
        }
    }
    if !token.claims.actions.contains(&action) {
        return Err(AgentError::ActionNotAllowed);
    }
    Ok(())
}

fn validate_provenance_claims(claims: &ProvenanceClaims) -> Result<(), AgentError> {
    if claims.version != AGENT_TOKEN_VERSION {
        return Err(AgentError::UnsupportedVersion(claims.version));
    }
    if claims.agent_user_id.is_empty() || claims.agent_device_id.is_empty() {
        return Err(AgentError::InvalidClaims("agent identity must not be empty"));
    }
    if claims.model_id.is_empty() || claims.output_digest.is_empty() {
        return Err(AgentError::InvalidClaims("model_id and output_digest must not be empty"));
    }
    Ok(())
}

/// Sign provenance claims with the agent's device key.
pub fn sign_provenance(claims: &ProvenanceClaims, signing_key: &SigningKey) -> Result<SignedProvenance, AgentError> {
    validate_provenance_claims(claims)?;
    let payload = canonical_bytes(claims)?;
    let signature = signing_key.sign(&payload);
    Ok(SignedProvenance { claims: claims.clone(), signature: STANDARD.encode(signature.to_bytes()) })
}

/// Verify a provenance statement against the agent's device public key.
pub fn verify_provenance(provenance: &SignedProvenance, agent_key: &VerifyingKey) -> Result<(), AgentError> {
    if provenance.claims.version != AGENT_TOKEN_VERSION {
        return Err(AgentError::UnsupportedVersion(provenance.claims.version));
    }
    let payload = canonical_bytes(&provenance.claims)?;
    let signature_bytes = STANDARD.decode(&provenance.signature).map_err(|_| AgentError::InvalidSignature)?;
    let signature = Signature::from_slice(&signature_bytes).map_err(|_| AgentError::InvalidSignature)?;
    agent_key.verify(&payload, &signature).map_err(|_| AgentError::InvalidSignature)?;
    validate_provenance_claims(&provenance.claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_key() -> SigningKey {
        SigningKey::from_bytes(&[11u8; 32])
    }

    fn agent_key() -> SigningKey {
        SigningKey::from_bytes(&[12u8; 32])
    }

    fn claims() -> AgentCapabilityClaims {
        AgentCapabilityClaims {
            version: 1,
            token_id: "cap-1".to_string(),
            issuer_user_id: "@alice:example.org".to_string(),
            issuer_key_id: "ed25519:ALICE".to_string(),
            agent_user_id: "@agent:example.org".to_string(),
            agent_device_id: "AGENT1".to_string(),
            room_id: Some("!room:example.org".to_string()),
            actions: vec![AgentAction::ReadContext, AgentAction::SendMessage],
            issued_at_ms: 1_000,
            expires_at_ms: 5_000,
            max_uses: Some(2),
        }
    }

    #[test]
    fn capability_roundtrip_and_authorize() {
        let token = sign_capability(&claims(), &user_key()).unwrap();
        let verifying = user_key().verifying_key();
        assert!(verify_capability(&token, &verifying).is_ok());
        assert!(authorize_capability(&token, &verifying, Some("!room:example.org"), AgentAction::ReadContext, 2_000)
            .is_ok());
    }

    #[test]
    fn capability_rejects_expiry_not_before_room_and_action() {
        let token = sign_capability(&claims(), &user_key()).unwrap();
        let verifying = user_key().verifying_key();
        assert_eq!(
            authorize_capability(&token, &verifying, None, AgentAction::ReadContext, 999),
            Err(AgentError::NotYetValid)
        );
        assert_eq!(
            authorize_capability(&token, &verifying, Some("!other:example.org"), AgentAction::ReadContext, 2_000),
            Err(AgentError::RoomNotAllowed)
        );
        assert_eq!(
            authorize_capability(&token, &verifying, Some("!room:example.org"), AgentAction::InvokeTool, 2_000),
            Err(AgentError::ActionNotAllowed)
        );
        assert_eq!(
            authorize_capability(&token, &verifying, Some("!room:example.org"), AgentAction::ReadContext, 5_000),
            Err(AgentError::Expired)
        );
    }

    #[test]
    fn tampered_capability_is_rejected() {
        let token = sign_capability(&claims(), &user_key()).unwrap();
        let verifying = user_key().verifying_key();
        let mut tampered = token.clone();
        tampered.claims.room_id = None;
        assert_eq!(verify_capability(&tampered, &verifying), Err(AgentError::InvalidSignature));

        let mut bad_version = token.clone();
        bad_version.claims.version = 2;
        assert_eq!(verify_capability(&bad_version, &verifying), Err(AgentError::UnsupportedVersion(2)));
        assert!(verify_capability(&token, &agent_key().verifying_key()).is_err());
    }

    #[test]
    fn use_tracker_enforces_max_uses() {
        let token = sign_capability(&claims(), &user_key()).unwrap();
        let verifying = user_key().verifying_key();
        let mut tracker = CapabilityUseTracker::new();
        for _ in 0..2 {
            assert!(tracker
                .authorize(&token, &verifying, Some("!room:example.org"), AgentAction::ReadContext, 2_000)
                .is_ok());
        }
        assert_eq!(tracker.uses("cap-1"), 2);
        assert_eq!(
            tracker.authorize(&token, &verifying, Some("!room:example.org"), AgentAction::ReadContext, 2_000),
            Err(AgentError::UseLimitExceeded)
        );
        assert_eq!(tracker.uses("cap-1"), 2);
    }

    fn provenance_claims() -> ProvenanceClaims {
        ProvenanceClaims {
            version: 1,
            agent_user_id: "@agent:example.org".to_string(),
            agent_device_id: "AGENT1".to_string(),
            model_id: "local/qwen-4b".to_string(),
            prompt_digest: "prompt-hash".to_string(),
            context_digest: "context-hash".to_string(),
            tool_call_digests: vec!["tool-hash".to_string()],
            output_digest: "output-hash".to_string(),
            created_at_ms: 2_000,
        }
    }

    #[test]
    fn provenance_roundtrip_and_tamper_rejected() {
        let signed = sign_provenance(&provenance_claims(), &agent_key()).unwrap();
        let verifying = agent_key().verifying_key();
        assert!(verify_provenance(&signed, &verifying).is_ok());

        let mut tampered = signed;
        tampered.claims.output_digest = "other-output-hash".to_string();
        assert_eq!(verify_provenance(&tampered, &verifying), Err(AgentError::InvalidSignature));

        let mut invalid = provenance_claims();
        invalid.model_id.clear();
        assert!(sign_provenance(&invalid, &agent_key()).is_err());
    }
}
