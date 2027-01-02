//! End-side AI assistant runtime, approval flow and egress guards (Top 10 #10).
//!
//! All model inference and plaintext processing happen on the client device.
//! This module defines:
//! - a [`LocalModel`] abstraction with an offline deterministic implementation
//!   so the assistant works with no network access;
//! - a user-side [`ApprovalCenter`] that approves/rejects/revokes signed
//!   capability requests before the agent runs;
//! - an [`EndSideAssistant`] enforcing capability scope, use limits,
//!   revocation, tool allowlists, prompt-injection/egress guards (no secret
//!   material or URLs may leave the model), provenance signatures and
//!   minimal, plaintext-free audit records.

use crate::agent_capability::{
    authorize_capability, sign_capability, sign_provenance, verify_provenance, AgentAction, AgentCapabilityClaims,
    AgentError, CapabilityUseTracker, ProvenanceClaims, SignedAgentCapability, SignedProvenance,
};
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, HashSet};
use thiserror::Error;

/// Maximum prompt/context/output length accepted by the PoC (bytes).
pub const ASSISTANT_MAX_TEXT_LEN: usize = 16 * 1024;
/// Default local model identifier for the offline deterministic model.
pub const OFFLINE_MODEL_ID: &str = "local/offline-template-v1";

/// Errors produced by the end-side assistant and approval flow.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AssistantError {
    /// Underlying capability/provenance error.
    #[error(transparent)]
    Agent(#[from] AgentError),
    /// The capability token was revoked by the user.
    #[error("capability token has been revoked")]
    TokenRevoked,
    /// The token was issued to a different agent identity.
    #[error("capability token agent identity does not match this assistant")]
    AgentIdentityMismatch,
    /// Secret material was detected and blocked before leaving the device.
    #[error("blocked secret material egress: {0}")]
    SecretEgressBlocked(&'static str),
    /// Model output attempted to exfiltrate via URL or forbidden markup.
    #[error("blocked assistant output egress: {0}")]
    OutputEgressBlocked(&'static str),
    /// The requested local tool is not allowlisted or is network-capable.
    #[error("tool is not allowed: {0}")]
    ToolNotAllowed(String),
    /// The local model failed.
    #[error("local model failed: {0}")]
    ModelFailed(String),
    /// A required input was empty or too large.
    #[error("invalid assistant input: {0}")]
    InvalidInput(&'static str),
    /// A provenance digest did not match the reply content.
    #[error("assistant provenance digest mismatch: {0}")]
    DigestMismatch(&'static str),
    /// The approval request is unknown.
    #[error("unknown approval request: {0}")]
    UnknownApprovalRequest(String),
    /// The approval request was already approved, rejected or revoked.
    #[error("approval request already decided: {0}")]
    ApprovalAlreadyDecided(String),
    /// The approval request id was already submitted.
    #[error("duplicate approval request: {0}")]
    DuplicateApprovalRequest(String),
    /// Approval request claims failed structural validation.
    #[error("invalid approval request claims: {0}")]
    InvalidApprovalClaims(&'static str),
    /// Audit records could not be serialized.
    #[error("failed to serialize audit log: {0}")]
    AuditSerialize(String),
}

/// A local model that never performs network I/O. Implementations must be
/// fully on-device and deterministic where possible.
pub trait LocalModel: Send + Sync {
    /// Model identifier recorded in provenance and audit logs.
    fn model_id(&self) -> &str;

    /// Produce a reply from already-decrypted prompt and context.
    fn generate(&self, prompt: &str, context: &str) -> Result<String, AssistantError>;
}

/// Deterministic offline template model used when no on-device LLM is present.
#[derive(Debug, Clone)]
pub struct OfflineTemplateModel {
    model_id: String,
}

impl Default for OfflineTemplateModel {
    fn default() -> Self {
        Self { model_id: OFFLINE_MODEL_ID.to_string() }
    }
}

impl OfflineTemplateModel {
    /// Create the default offline model.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an offline model with a custom identifier.
    pub fn with_id(model_id: impl Into<String>) -> Self {
        Self { model_id: model_id.into() }
    }
}

impl LocalModel for OfflineTemplateModel {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn generate(&self, prompt: &str, context: &str) -> Result<String, AssistantError> {
        let summary: String = prompt.chars().take(160).collect();
        let context_note = if context.is_empty() {
            "no context".to_string()
        } else {
            format!("{} chars of context", context.chars().count())
        };
        Ok(format!("[{}] {summary} ({context_note})", self.model_id))
    }
}

/// Minimal audit record: digests only, never plaintext prompt, context or output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinimalAuditRecord {
    /// Capability token identifier authorizing this operation.
    pub token_id: String,
    /// Room scope in which the operation ran.
    pub room_id: Option<String>,
    /// Operation name (`generate_reply` / `invoke_tool`).
    pub action: String,
    /// Local model identifier.
    pub model_id: String,
    /// SHA-256 digest of the prompt (hex).
    pub prompt_digest: String,
    /// SHA-256 digest of the context (hex).
    pub context_digest: String,
    /// SHA-256 digest of the output or tool call (hex).
    pub output_digest: String,
    /// Unix timestamp in milliseconds.
    pub created_at_ms: i64,
}

/// Result of a successful local generation including signed provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantReply {
    /// Model output text.
    pub output: String,
    /// Agent-signed provenance statement.
    pub provenance: SignedProvenance,
}

/// Record of a local tool invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallRecord {
    /// Tool name.
    pub tool_name: String,
    /// Digest of the invocation inputs.
    pub digest: String,
}

/// SHA-256 hex digest helper shared by provenance and audit code.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Detect obvious secret material that must never be sent to a model or leave
/// the device. This is a defense-in-depth check, not a substitute for keeping
/// keys out of the prompt in the first place.
pub fn contains_secret_material(text: &str) -> Option<&'static str> {
    const PATTERNS: &[(&str, &str)] = &[
        ("-----BEGIN ", "pem private key"),
        ("PRIVATE KEY-----", "pem private key"),
        ("MEGOLM_SESSION_KEY", "megolm session key"),
        ("SECRET_STORAGE_KEY", "secret storage key"),
        ("m.secret_storage.key", "secret storage key"),
        ("access_token", "access token"),
        ("recovery_key", "recovery key"),
        ("refresh_token", "refresh token"),
    ];
    PATTERNS.iter().find_map(|(pattern, label)| text.contains(pattern).then_some(*label))
}

fn contains_egress_url(text: &str) -> Option<&'static str> {
    const PATTERNS: &[(&str, &str)] =
        &[("http://", "url"), ("https://", "url"), ("data:", "data uri"), ("![", "markdown image")];
    PATTERNS.iter().find_map(|(pattern, label)| text.contains(pattern).then_some(*label))
}

/// End-side assistant executing local inference with capability enforcement.
pub struct EndSideAssistant {
    agent_user_id: String,
    agent_device_id: String,
    issuer_verifying_key: VerifyingKey,
    signing_key: SigningKey,
    model: Box<dyn LocalModel>,
    use_tracker: CapabilityUseTracker,
    revoked_tokens: HashSet<String>,
    allowed_tools: HashSet<String>,
    audit_log: Vec<MinimalAuditRecord>,
}

impl std::fmt::Debug for EndSideAssistant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndSideAssistant")
            .field("agent_user_id", &self.agent_user_id)
            .field("agent_device_id", &self.agent_device_id)
            .field("model_id", &self.model.model_id())
            .field("revoked_tokens", &self.revoked_tokens.len())
            .field("allowed_tools", &self.allowed_tools)
            .finish_non_exhaustive()
    }
}

impl EndSideAssistant {
    /// Create an assistant bound to the agent identity, issuer key and local model.
    pub fn new(
        agent_user_id: impl Into<String>,
        agent_device_id: impl Into<String>,
        issuer_verifying_key: VerifyingKey,
        signing_key: SigningKey,
        model: impl LocalModel + 'static,
    ) -> Self {
        Self {
            agent_user_id: agent_user_id.into(),
            agent_device_id: agent_device_id.into(),
            issuer_verifying_key,
            signing_key,
            model: Box::new(model),
            use_tracker: CapabilityUseTracker::new(),
            revoked_tokens: HashSet::new(),
            allowed_tools: HashSet::new(),
            audit_log: Vec::new(),
        }
    }

    /// Allowlist a local-only tool (names starting with `network.` are always rejected).
    pub fn allow_tool(&mut self, tool_name: impl Into<String>) {
        self.allowed_tools.insert(tool_name.into());
    }

    /// Revoke a token by ID; subsequent use fails closed.
    pub fn revoke_token(&mut self, token_id: &str) {
        self.revoked_tokens.insert(token_id.to_string());
    }

    /// Minimal audit records (digests only).
    pub fn audit_log(&self) -> &[MinimalAuditRecord] {
        &self.audit_log
    }

    /// Export the minimal audit log as JSON.
    pub fn export_audit_json(&self) -> Result<String, AssistantError> {
        serde_json::to_string(&self.audit_log).map_err(|err| AssistantError::AuditSerialize(err.to_string()))
    }

    fn check_identity_and_revocation(&self, token: &SignedAgentCapability) -> Result<(), AssistantError> {
        if self.revoked_tokens.contains(&token.claims.token_id) {
            return Err(AssistantError::TokenRevoked);
        }
        if token.claims.agent_user_id != self.agent_user_id || token.claims.agent_device_id != self.agent_device_id {
            return Err(AssistantError::AgentIdentityMismatch);
        }
        Ok(())
    }

    /// Generate a reply locally under a signed capability token.
    ///
    /// Requires `ReadContext` (consumes one use) and `SendMessage` scope.
    /// Prompt and context are checked for secret material before reaching the
    /// model; output is checked for secrets and URLs before being returned.
    pub fn generate_reply(
        &mut self,
        token: &SignedAgentCapability,
        room_id: Option<&str>,
        prompt: &str,
        context: &str,
        now_ms: i64,
    ) -> Result<AssistantReply, AssistantError> {
        if prompt.trim().is_empty() {
            return Err(AssistantError::InvalidInput("prompt is empty"));
        }
        if prompt.len() > ASSISTANT_MAX_TEXT_LEN || context.len() > ASSISTANT_MAX_TEXT_LEN {
            return Err(AssistantError::InvalidInput("prompt or context too large"));
        }
        if let Some(label) = contains_secret_material(prompt).or_else(|| contains_secret_material(context)) {
            return Err(AssistantError::SecretEgressBlocked(label));
        }
        self.check_identity_and_revocation(token)?;
        self.use_tracker.authorize(token, &self.issuer_verifying_key, room_id, AgentAction::ReadContext, now_ms)?;
        authorize_capability(token, &self.issuer_verifying_key, room_id, AgentAction::SendMessage, now_ms)?;

        let output = self.model.generate(prompt, context)?;
        if output.len() > ASSISTANT_MAX_TEXT_LEN {
            return Err(AssistantError::OutputEgressBlocked("output too large"));
        }
        if let Some(label) = contains_secret_material(&output) {
            return Err(AssistantError::SecretEgressBlocked(label));
        }
        if let Some(label) = contains_egress_url(&output) {
            return Err(AssistantError::OutputEgressBlocked(label));
        }

        let prompt_digest = sha256_hex(prompt.as_bytes());
        let context_digest = sha256_hex(context.as_bytes());
        let output_digest = sha256_hex(output.as_bytes());
        let model_id = self.model.model_id().to_string();
        let claims = ProvenanceClaims {
            version: 1,
            agent_user_id: self.agent_user_id.clone(),
            agent_device_id: self.agent_device_id.clone(),
            model_id: model_id.clone(),
            prompt_digest: prompt_digest.clone(),
            context_digest: context_digest.clone(),
            tool_call_digests: Vec::new(),
            output_digest: output_digest.clone(),
            created_at_ms: now_ms,
        };
        let provenance = sign_provenance(&claims, &self.signing_key)?;
        self.audit_log.push(MinimalAuditRecord {
            token_id: token.claims.token_id.clone(),
            room_id: room_id.map(str::to_string),
            action: "generate_reply".to_string(),
            model_id,
            prompt_digest,
            context_digest,
            output_digest,
            created_at_ms: now_ms,
        });
        Ok(AssistantReply { output, provenance })
    }

    /// Invoke an allowlisted local tool under a token with `InvokeTool` scope.
    pub fn invoke_tool(
        &mut self,
        token: &SignedAgentCapability,
        room_id: Option<&str>,
        tool_name: &str,
        input_digest: &str,
        now_ms: i64,
    ) -> Result<ToolCallRecord, AssistantError> {
        if tool_name.is_empty() {
            return Err(AssistantError::InvalidInput("tool_name is empty"));
        }
        if tool_name.starts_with("network.") || !self.allowed_tools.contains(tool_name) {
            return Err(AssistantError::ToolNotAllowed(tool_name.to_string()));
        }
        self.check_identity_and_revocation(token)?;
        self.use_tracker.authorize(token, &self.issuer_verifying_key, room_id, AgentAction::InvokeTool, now_ms)?;
        let digest = sha256_hex(format!("{tool_name}:{input_digest}").as_bytes());
        self.audit_log.push(MinimalAuditRecord {
            token_id: token.claims.token_id.clone(),
            room_id: room_id.map(str::to_string),
            action: "invoke_tool".to_string(),
            model_id: self.model.model_id().to_string(),
            prompt_digest: String::new(),
            context_digest: String::new(),
            output_digest: digest.clone(),
            created_at_ms: now_ms,
        });
        Ok(ToolCallRecord { tool_name: tool_name.to_string(), digest })
    }
}

/// Verify an assistant reply's provenance signature and content digests.
pub fn verify_assistant_reply(
    reply: &AssistantReply,
    agent_verifying_key: &VerifyingKey,
    expected_prompt: Option<&str>,
    expected_context: Option<&str>,
) -> Result<(), AssistantError> {
    verify_provenance(&reply.provenance, agent_verifying_key)?;
    if reply.provenance.claims.output_digest != sha256_hex(reply.output.as_bytes()) {
        return Err(AssistantError::DigestMismatch("output"));
    }
    if let Some(prompt) = expected_prompt {
        if reply.provenance.claims.prompt_digest != sha256_hex(prompt.as_bytes()) {
            return Err(AssistantError::DigestMismatch("prompt"));
        }
    }
    if let Some(context) = expected_context {
        if reply.provenance.claims.context_digest != sha256_hex(context.as_bytes()) {
            return Err(AssistantError::DigestMismatch("context"));
        }
    }
    Ok(())
}

/// Status of a user-side approval request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalStatus {
    /// Waiting for the user to approve or reject.
    Pending,
    /// Approved and signed; the token can be handed to the agent.
    Approved {
        /// Signed capability token ID.
        token_id: String,
    },
    /// Rejected by the user.
    Rejected,
    /// Revoked after approval or before use.
    Revoked {
        /// Revoked token ID.
        token_id: String,
    },
}

/// A capability request shown in the approval UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// Request identifier.
    pub request_id: String,
    /// When the request was submitted (ms).
    pub requested_at_ms: i64,
    /// Claims to be approved.
    pub claims: AgentCapabilityClaims,
}

/// User-side approval center: submit -> approve/reject -> revoke.
#[derive(Debug, Default)]
pub struct ApprovalCenter {
    requests: HashMap<String, (ApprovalRequest, ApprovalStatus)>,
    order: Vec<String>,
}

impl ApprovalCenter {
    /// Create an empty approval center.
    pub fn new() -> Self {
        Self::default()
    }

    /// Submit a capability request for user review.
    pub fn submit(
        &mut self,
        request_id: &str,
        claims: AgentCapabilityClaims,
        now_ms: i64,
    ) -> Result<ApprovalRequest, AssistantError> {
        if request_id.is_empty() {
            return Err(AssistantError::InvalidApprovalClaims("request_id is empty"));
        }
        if claims.token_id.is_empty()
            || claims.issuer_user_id.is_empty()
            || claims.agent_user_id.is_empty()
            || claims.agent_device_id.is_empty()
        {
            return Err(AssistantError::InvalidApprovalClaims("claims identity fields are empty"));
        }
        if claims.actions.is_empty() {
            return Err(AssistantError::InvalidApprovalClaims("actions must not be empty"));
        }
        if claims.expires_at_ms <= claims.issued_at_ms {
            return Err(AssistantError::InvalidApprovalClaims("expires_at_ms must be after issued_at_ms"));
        }
        if matches!(claims.max_uses, Some(0)) {
            return Err(AssistantError::InvalidApprovalClaims("max_uses must be positive"));
        }
        if self.requests.contains_key(request_id) {
            return Err(AssistantError::DuplicateApprovalRequest(request_id.to_string()));
        }
        let request = ApprovalRequest { request_id: request_id.to_string(), requested_at_ms: now_ms, claims };
        self.requests.insert(request_id.to_string(), (request.clone(), ApprovalStatus::Pending));
        self.order.push(request_id.to_string());
        Ok(request)
    }

    /// List pending requests in submission order.
    pub fn pending(&self) -> Vec<&ApprovalRequest> {
        self.order
            .iter()
            .filter_map(|id| self.requests.get(id))
            .filter(|(_, status)| matches!(status, ApprovalStatus::Pending))
            .map(|(request, _)| request)
            .collect()
    }

    /// Current status of a request.
    pub fn status(&self, request_id: &str) -> Option<&ApprovalStatus> {
        self.requests.get(request_id).map(|(_, status)| status)
    }

    /// Approve a pending request and sign the capability with the user's key.
    pub fn approve(
        &mut self,
        request_id: &str,
        user_signing_key: &SigningKey,
    ) -> Result<SignedAgentCapability, AssistantError> {
        let entry = self
            .requests
            .get_mut(request_id)
            .ok_or_else(|| AssistantError::UnknownApprovalRequest(request_id.to_string()))?;
        if !matches!(entry.1, ApprovalStatus::Pending) {
            return Err(AssistantError::ApprovalAlreadyDecided(request_id.to_string()));
        }
        let token = sign_capability(&entry.0.claims, user_signing_key)?;
        entry.1 = ApprovalStatus::Approved { token_id: token.claims.token_id.clone() };
        Ok(token)
    }

    /// Reject a pending request.
    pub fn reject(&mut self, request_id: &str) -> Result<(), AssistantError> {
        let entry = self
            .requests
            .get_mut(request_id)
            .ok_or_else(|| AssistantError::UnknownApprovalRequest(request_id.to_string()))?;
        if !matches!(entry.1, ApprovalStatus::Pending) {
            return Err(AssistantError::ApprovalAlreadyDecided(request_id.to_string()));
        }
        entry.1 = ApprovalStatus::Rejected;
        Ok(())
    }

    /// Revoke an approved request (or a pending one) so the token can no longer be used.
    pub fn revoke(&mut self, request_id: &str) -> Result<String, AssistantError> {
        let entry = self
            .requests
            .get_mut(request_id)
            .ok_or_else(|| AssistantError::UnknownApprovalRequest(request_id.to_string()))?;
        match &entry.1 {
            ApprovalStatus::Revoked { .. } => Err(AssistantError::ApprovalAlreadyDecided(request_id.to_string())),
            ApprovalStatus::Rejected => Err(AssistantError::ApprovalAlreadyDecided(request_id.to_string())),
            ApprovalStatus::Pending | ApprovalStatus::Approved { .. } => {
                let token_id = entry.0.claims.token_id.clone();
                entry.1 = ApprovalStatus::Revoked { token_id: token_id.clone() };
                Ok(token_id)
            }
        }
    }
}

#[cfg(test)]
#[path = "end_side_assistant_tests.rs"]
mod tests;
