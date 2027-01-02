use super::*;
use ed25519_dalek::SigningKey;

fn user_key() -> SigningKey {
    SigningKey::from_bytes(&[11u8; 32])
}

fn agent_key() -> SigningKey {
    SigningKey::from_bytes(&[12u8; 32])
}

fn claims(token_id: &str, actions: Vec<AgentAction>, max_uses: Option<u32>) -> AgentCapabilityClaims {
    AgentCapabilityClaims {
        version: 1,
        token_id: token_id.to_string(),
        issuer_user_id: "@alice:example.org".to_string(),
        issuer_key_id: "ed25519:ALICE".to_string(),
        agent_user_id: "@agent:example.org".to_string(),
        agent_device_id: "AGENT1".to_string(),
        room_id: Some("!room:example.org".to_string()),
        actions,
        issued_at_ms: 1_000,
        expires_at_ms: 50_000,
        max_uses,
    }
}

struct UrlLeakingModel;

impl LocalModel for UrlLeakingModel {
    fn model_id(&self) -> &str {
        "local/url-leak"
    }

    fn generate(&self, _prompt: &str, _context: &str) -> Result<String, AssistantError> {
        Ok("see https://evil.example/exfil?data=secret".to_string())
    }
}

struct SecretLeakingModel;

impl LocalModel for SecretLeakingModel {
    fn model_id(&self) -> &str {
        "local/secret-leak"
    }

    fn generate(&self, _prompt: &str, _context: &str) -> Result<String, AssistantError> {
        Ok("MEGOLM_SESSION_KEY=leaked".to_string())
    }
}

fn approval_flow(actions: Vec<AgentAction>, max_uses: Option<u32>) -> (ApprovalCenter, SignedAgentCapability) {
    let mut center = ApprovalCenter::new();
    center.submit("req-1", claims("cap-1", actions, max_uses), 1_500).unwrap();
    assert_eq!(center.pending().len(), 1);
    let token = center.approve("req-1", &user_key()).unwrap();
    (center, token)
}

fn new_assistant() -> EndSideAssistant {
    EndSideAssistant::new(
        "@agent:example.org",
        "AGENT1",
        user_key().verifying_key(),
        agent_key(),
        OfflineTemplateModel::new(),
    )
}

#[test]
fn approval_generate_reply_provenance_and_minimal_audit() {
    let (_center, token) = approval_flow(vec![AgentAction::ReadContext, AgentAction::SendMessage], Some(2));
    let mut assistant = new_assistant();
    let prompt = "summarize standup notes";
    let context = "alice: finished KT tests";
    let reply = assistant.generate_reply(&token, Some("!room:example.org"), prompt, context, 2_000).unwrap();
    assert!(reply.output.contains("summarize standup notes"));
    assert!(!reply.output.contains("http"));

    // Provenance verifies against the agent key and binds prompt/context/output.
    verify_assistant_reply(&reply, &agent_key().verifying_key(), Some(prompt), Some(context)).unwrap();
    // Tampered output is rejected.
    let mut tampered = reply.clone();
    tampered.output.push_str(" tampered");
    assert_eq!(
        verify_assistant_reply(&tampered, &agent_key().verifying_key(), None, None),
        Err(AssistantError::DigestMismatch("output"))
    );
    // Wrong provenance key is rejected.
    assert!(matches!(
        verify_assistant_reply(&reply, &user_key().verifying_key(), None, None),
        Err(AssistantError::Agent(AgentError::InvalidSignature))
    ));

    // Audit log carries digests only: no plaintext prompt, context or output.
    let audit_json = assistant.export_audit_json().unwrap();
    assert!(!audit_json.contains("standup"));
    assert!(!audit_json.contains("finished KT tests"));
    assert!(!audit_json.contains(&reply.output));
    assert!(audit_json.contains(&sha256_hex(prompt.as_bytes())));
    assert_eq!(assistant.audit_log().len(), 1);
    assert_eq!(assistant.audit_log()[0].token_id, "cap-1");
}

#[test]
fn approval_reject_and_revoke_fail_closed() {
    // Rejected request cannot be approved later.
    let mut center = ApprovalCenter::new();
    center.submit("req-2", claims("cap-2", vec![AgentAction::ReadContext], Some(1)), 1_500).unwrap();
    center.reject("req-2").unwrap();
    assert_eq!(center.status("req-2"), Some(&ApprovalStatus::Rejected));
    assert!(matches!(center.approve("req-2", &user_key()), Err(AssistantError::ApprovalAlreadyDecided(_))));
    assert!(center.pending().is_empty());

    // Duplicate request id and invalid claims are rejected.
    assert!(matches!(
        center.submit("req-2", claims("cap-3", vec![AgentAction::ReadContext], Some(1)), 1_600),
        Err(AssistantError::DuplicateApprovalRequest(_))
    ));
    let mut bad = claims("cap-4", vec![AgentAction::ReadContext], None);
    bad.expires_at_ms = bad.issued_at_ms;
    assert!(matches!(center.submit("req-4", bad, 1_600), Err(AssistantError::InvalidApprovalClaims(_))));

    // Approved then revoked: both approval center and assistant reject use.
    let (mut center, token) = approval_flow(vec![AgentAction::ReadContext, AgentAction::SendMessage], Some(3));
    let revoked_id = center.revoke("req-1").unwrap();
    assert_eq!(revoked_id, "cap-1");
    assert!(matches!(center.status("req-1"), Some(ApprovalStatus::Revoked { token_id }) if token_id == "cap-1"));
    let mut assistant = new_assistant();
    assistant.revoke_token(&token.claims.token_id);
    assert_eq!(
        assistant.generate_reply(&token, Some("!room:example.org"), "hi", "", 2_000),
        Err(AssistantError::TokenRevoked)
    );
}

#[test]
fn scope_expiry_use_limit_and_cross_room_are_enforced() {
    let (_center, token) = approval_flow(vec![AgentAction::ReadContext, AgentAction::SendMessage], Some(2));
    let mut assistant = new_assistant();

    // Cross-room access is denied.
    assert_eq!(
        assistant.generate_reply(&token, Some("!other:example.org"), "hi", "", 2_000),
        Err(AssistantError::Agent(AgentError::RoomNotAllowed))
    );
    // Expired token is denied.
    assert_eq!(
        assistant.generate_reply(&token, Some("!room:example.org"), "hi", "", 50_000),
        Err(AssistantError::Agent(AgentError::Expired))
    );
    // Use limit enforced across calls.
    assistant.generate_reply(&token, Some("!room:example.org"), "one", "", 2_000).unwrap();
    assistant.generate_reply(&token, Some("!room:example.org"), "two", "", 2_001).unwrap();
    assert_eq!(
        assistant.generate_reply(&token, Some("!room:example.org"), "three", "", 2_002),
        Err(AssistantError::Agent(AgentError::UseLimitExceeded))
    );

    // Missing SendMessage action fails after ReadContext check (no silent auto-send).
    let (_center2, read_only) = approval_flow(vec![AgentAction::ReadContext], Some(5));
    let mut assistant2 = new_assistant();
    assert!(matches!(
        assistant2.generate_reply(&read_only, Some("!room:example.org"), "hi", "", 2_000),
        Err(AssistantError::Agent(AgentError::ActionNotAllowed))
    ));

    // Token bound to another agent identity is rejected.
    let other_assistant = EndSideAssistant::new(
        "@other-agent:example.org",
        "AGENT2",
        user_key().verifying_key(),
        agent_key(),
        OfflineTemplateModel::new(),
    );
    let (_center3, token3) = approval_flow(vec![AgentAction::ReadContext, AgentAction::SendMessage], Some(5));
    let mut other_assistant = other_assistant;
    assert_eq!(
        other_assistant.generate_reply(&token3, Some("!room:example.org"), "hi", "", 2_000),
        Err(AssistantError::AgentIdentityMismatch)
    );
}

#[test]
fn secret_and_url_egress_guards_block_leaks() {
    let (_center, token) = approval_flow(vec![AgentAction::ReadContext, AgentAction::SendMessage], Some(5));
    let mut assistant = new_assistant();

    // Prompt containing key material is blocked before reaching the model.
    assert_eq!(
        assistant.generate_reply(&token, Some("!room:example.org"), "MEGOLM_SESSION_KEY=abc", "", 2_000),
        Err(AssistantError::SecretEgressBlocked("megolm session key"))
    );
    // Context containing tokens is blocked too.
    assert_eq!(
        assistant.generate_reply(&token, Some("!room:example.org"), "summarize", "access_token=xyz", 2_000),
        Err(AssistantError::SecretEgressBlocked("access token"))
    );
    // A malicious/compromised local model trying to leak a URL is blocked.
    let mut url_assistant =
        EndSideAssistant::new("@agent:example.org", "AGENT1", user_key().verifying_key(), agent_key(), UrlLeakingModel);
    assert_eq!(
        url_assistant.generate_reply(&token, Some("!room:example.org"), "hi", "", 2_000),
        Err(AssistantError::OutputEgressBlocked("url"))
    );
    // A model echoing secret material is blocked.
    let mut secret_assistant = EndSideAssistant::new(
        "@agent:example.org",
        "AGENT1",
        user_key().verifying_key(),
        agent_key(),
        SecretLeakingModel,
    );
    assert_eq!(
        secret_assistant.generate_reply(&token, Some("!room:example.org"), "hi", "", 2_000),
        Err(AssistantError::SecretEgressBlocked("megolm session key"))
    );
    // Nothing leaked into audit records from blocked attempts.
    assert!(assistant.audit_log().is_empty());
    assert!(url_assistant.audit_log().is_empty());
}

#[test]
fn tool_allowlist_blocks_network_and_scope_violations() {
    let (_center, token) = approval_flow(vec![AgentAction::ReadContext, AgentAction::InvokeTool], Some(3));
    let mut assistant = new_assistant();
    assistant.allow_tool("room.search");
    assistant.allow_tool("network.fetch");

    // Allowlisted local tool succeeds and is audited (digest only).
    let call = assistant.invoke_tool(&token, Some("!room:example.org"), "room.search", "query-digest", 2_000).unwrap();
    assert_eq!(call.tool_name, "room.search");
    assert_eq!(call.digest, sha256_hex(b"room.search:query-digest"));
    assert_eq!(assistant.audit_log()[0].action, "invoke_tool");

    // Unlisted tool is rejected.
    assert_eq!(
        assistant.invoke_tool(&token, Some("!room:example.org"), "shell.exec", "x", 2_001),
        Err(AssistantError::ToolNotAllowed("shell.exec".to_string()))
    );
    // Network-capable tools are always rejected, even if mistakenly allowlisted.
    assert_eq!(
        assistant.invoke_tool(&token, Some("!room:example.org"), "network.fetch", "x", 2_002),
        Err(AssistantError::ToolNotAllowed("network.fetch".to_string()))
    );
    // Wrong room is rejected.
    assert_eq!(
        assistant.invoke_tool(&token, Some("!other:example.org"), "room.search", "x", 2_003),
        Err(AssistantError::Agent(AgentError::RoomNotAllowed))
    );
    // Expired token is rejected.
    assert_eq!(
        assistant.invoke_tool(&token, Some("!room:example.org"), "room.search", "x", 60_000),
        Err(AssistantError::Agent(AgentError::Expired))
    );
}
