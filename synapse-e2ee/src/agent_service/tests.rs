use super::*;
use crate::agent_capability::{sign_capability, sign_provenance, AgentCapabilityClaims, ProvenanceClaims};
use ed25519_dalek::SigningKey;

const ISSUER: &str = "@alice:test";
const AGENT_USER: &str = "@agent:test";
const AGENT_DEVICE: &str = "AGENT1";
const ROOM: &str = "!room:test";

fn issuer_key() -> SigningKey {
    SigningKey::from_bytes(&[11u8; 32])
}

fn agent_key() -> SigningKey {
    SigningKey::from_bytes(&[12u8; 32])
}

fn capability_claims() -> AgentCapabilityClaims {
    AgentCapabilityClaims {
        version: 1,
        token_id: "cap-1".to_string(),
        issuer_user_id: ISSUER.to_string(),
        issuer_key_id: "ed25519:ALICE".to_string(),
        agent_user_id: AGENT_USER.to_string(),
        agent_device_id: AGENT_DEVICE.to_string(),
        room_id: Some(ROOM.to_string()),
        actions: vec![AgentAction::ReadContext, AgentAction::SendMessage],
        issued_at_ms: 1_000,
        expires_at_ms: 5_000,
        max_uses: Some(2),
    }
}

fn register(
    service: &AgentService,
    token: SignedAgentCapability,
    now_ms: i64,
) -> Result<StoredAgentCapability, AgentServiceError> {
    service.register_capability(ISSUER, token, &issuer_key().verifying_key(), now_ms)
}

fn provenance_claims(output_digest: &str) -> ProvenanceClaims {
    ProvenanceClaims {
        version: 1,
        agent_user_id: AGENT_USER.to_string(),
        agent_device_id: AGENT_DEVICE.to_string(),
        model_id: "local/offline-template-v1".to_string(),
        prompt_digest: "prompt-hash".to_string(),
        context_digest: "context-hash".to_string(),
        tool_call_digests: vec!["tool-hash".to_string()],
        output_digest: output_digest.to_string(),
        created_at_ms: 2_000,
    }
}

#[test]
fn register_get_and_revoke_round_trip() {
    let service = AgentService::new();
    let token = sign_capability(&capability_claims(), &issuer_key()).unwrap();
    let stored = register(&service, token.clone(), 2_000).unwrap();
    assert_eq!(stored.token, token);
    assert_eq!(stored.registered_at_ms, 2_000);
    assert_eq!(stored.revoked_at_ms, None);
    assert_eq!(stored.uses, 0);

    assert_eq!(service.get_capability(ISSUER, "cap-1").unwrap(), stored);
    assert_eq!(service.get_capability(AGENT_USER, "cap-1").unwrap(), stored);
    assert_eq!(service.get_capability("@carol:test", "cap-1"), Err(AgentServiceError::NotAuthorizedReader));

    let revoked = service.revoke_capability(ISSUER, "cap-1", 3_000).unwrap();
    assert_eq!(revoked.revoked_at_ms, Some(3_000));
    let again = service.revoke_capability(ISSUER, "cap-1", 4_000).unwrap();
    assert_eq!(again.revoked_at_ms, Some(3_000), "revocation must be idempotent");

    assert_eq!(service.revoke_capability(AGENT_USER, "cap-1", 4_000), Err(AgentServiceError::NotIssuer));
    assert_eq!(service.get_capability(ISSUER, "missing"), Err(AgentServiceError::CapabilityNotFound));
}

#[test]
fn register_rejects_tamper_duplicate_expired_and_non_issuer() {
    let service = AgentService::new();
    let token = sign_capability(&capability_claims(), &issuer_key()).unwrap();

    assert_eq!(
        service.register_capability(AGENT_USER, token.clone(), &issuer_key().verifying_key(), 2_000),
        Err(AgentServiceError::NotIssuer)
    );
    assert_eq!(
        register(&service, token.clone(), 5_000),
        Err(AgentServiceError::InvalidCapability(AgentError::Expired))
    );

    let mut tampered = token.clone();
    tampered.claims.room_id = None;
    assert_eq!(
        register(&service, tampered, 2_000),
        Err(AgentServiceError::InvalidCapability(AgentError::InvalidSignature))
    );
    assert_eq!(
        service.register_capability(ISSUER, token.clone(), &agent_key().verifying_key(), 2_000),
        Err(AgentServiceError::InvalidCapability(AgentError::InvalidSignature))
    );
    assert_eq!(service.get_capability(ISSUER, "cap-1"), Err(AgentServiceError::CapabilityNotFound));

    assert!(register(&service, token.clone(), 2_000).is_ok());
    assert_eq!(register(&service, token, 2_000), Err(AgentServiceError::DuplicateCapability("cap-1".to_string())));
}

#[test]
fn authorize_enforces_binding_scope_and_use_limit() {
    let service = AgentService::new();
    let token = sign_capability(&capability_claims(), &issuer_key()).unwrap();
    register(&service, token, 2_000).unwrap();

    let wrong_user = service.authorize_capability_use(
        "@bob:test",
        Some(AGENT_DEVICE),
        "cap-1",
        Some(ROOM),
        AgentAction::ReadContext,
        2_000,
    );
    assert_eq!(wrong_user, Err(AgentServiceError::NotAgent));
    let wrong_device = service.authorize_capability_use(
        AGENT_USER,
        Some("OTHER"),
        "cap-1",
        Some(ROOM),
        AgentAction::ReadContext,
        2_000,
    );
    assert_eq!(wrong_device, Err(AgentServiceError::AgentIdentityMismatch));
    assert_eq!(
        service.authorize_capability_use(
            AGENT_USER,
            Some(AGENT_DEVICE),
            "cap-1",
            Some("!other:test"),
            AgentAction::ReadContext,
            2_000,
        ),
        Err(AgentServiceError::InvalidCapability(AgentError::RoomNotAllowed))
    );
    assert_eq!(
        service.authorize_capability_use(
            AGENT_USER,
            Some(AGENT_DEVICE),
            "cap-1",
            Some(ROOM),
            AgentAction::InvokeTool,
            2_000,
        ),
        Err(AgentServiceError::InvalidCapability(AgentError::ActionNotAllowed))
    );
    assert_eq!(
        service.authorize_capability_use(
            AGENT_USER,
            Some(AGENT_DEVICE),
            "cap-1",
            Some(ROOM),
            AgentAction::ReadContext,
            1,
        ),
        Err(AgentServiceError::InvalidCapability(AgentError::NotYetValid))
    );

    let first = service
        .authorize_capability_use(AGENT_USER, Some(AGENT_DEVICE), "cap-1", Some(ROOM), AgentAction::ReadContext, 2_000)
        .unwrap();
    assert_eq!(first.uses, 1);
    assert_eq!(first.remaining_uses, Some(1));
    let second = service
        .authorize_capability_use(AGENT_USER, Some(AGENT_DEVICE), "cap-1", Some(ROOM), AgentAction::SendMessage, 2_000)
        .unwrap();
    assert_eq!(second.uses, 2);
    assert_eq!(second.remaining_uses, Some(0));
    assert_eq!(
        service.authorize_capability_use(
            AGENT_USER,
            Some(AGENT_DEVICE),
            "cap-1",
            Some(ROOM),
            AgentAction::SendMessage,
            2_000,
        ),
        Err(AgentServiceError::InvalidCapability(AgentError::UseLimitExceeded))
    );

    service.revoke_capability(ISSUER, "cap-1", 2_500).unwrap();
    assert_eq!(
        service.authorize_capability_use(
            AGENT_USER,
            Some(AGENT_DEVICE),
            "cap-1",
            Some(ROOM),
            AgentAction::SendMessage,
            2_500,
        ),
        Err(AgentServiceError::CapabilityRevoked)
    );
    assert_eq!(
        service.authorize_capability_use(
            AGENT_USER,
            Some(AGENT_DEVICE),
            "missing",
            Some(ROOM),
            AgentAction::SendMessage,
            2_500,
        ),
        Err(AgentServiceError::CapabilityNotFound)
    );
}

#[test]
fn authorize_rejects_expired_token_after_registration() {
    let service = AgentService::new();
    let token = sign_capability(&capability_claims(), &issuer_key()).unwrap();
    register(&service, token, 2_000).unwrap();
    assert_eq!(
        service.authorize_capability_use(
            AGENT_USER,
            Some(AGENT_DEVICE),
            "cap-1",
            Some(ROOM),
            AgentAction::ReadContext,
            5_000,
        ),
        Err(AgentServiceError::InvalidCapability(AgentError::Expired))
    );
}

#[test]
fn provenance_store_get_and_conflict() {
    let service = AgentService::new();
    let signed = sign_provenance(&provenance_claims("output-hash"), &agent_key()).unwrap();
    let verifying = agent_key().verifying_key();

    let stored = service.store_provenance(AGENT_USER, Some(AGENT_DEVICE), signed.clone(), &verifying).unwrap();
    assert_eq!(stored, signed);
    assert_eq!(service.get_provenance("output-hash").unwrap(), signed);
    assert_eq!(
        service.store_provenance(AGENT_USER, Some(AGENT_DEVICE), signed.clone(), &verifying).unwrap(),
        signed,
        "identical retry must be idempotent"
    );

    let mut conflicting_claims = provenance_claims("output-hash");
    conflicting_claims.model_id = "local/other-model".to_string();
    let conflicting = sign_provenance(&conflicting_claims, &agent_key()).unwrap();
    assert_eq!(
        service.store_provenance(AGENT_USER, Some(AGENT_DEVICE), conflicting, &verifying),
        Err(AgentServiceError::DuplicateProvenance)
    );

    assert_eq!(service.get_provenance("missing"), Err(AgentServiceError::ProvenanceNotFound));
    assert_eq!(service.get_provenance(""), Err(AgentServiceError::EmptyField("output_digest")));
}

#[test]
fn provenance_rejects_wrong_identity_tamper_and_wrong_key() {
    let service = AgentService::new();
    let signed = sign_provenance(&provenance_claims("output-hash"), &agent_key()).unwrap();
    let verifying = agent_key().verifying_key();

    assert_eq!(
        service.store_provenance("@bob:test", Some(AGENT_DEVICE), signed.clone(), &verifying),
        Err(AgentServiceError::NotAgent)
    );
    assert_eq!(
        service.store_provenance(AGENT_USER, Some("OTHER"), signed.clone(), &verifying),
        Err(AgentServiceError::AgentIdentityMismatch)
    );
    assert_eq!(
        service.store_provenance(AGENT_USER, Some(AGENT_DEVICE), signed.clone(), &issuer_key().verifying_key()),
        Err(AgentServiceError::InvalidProvenance(AgentError::InvalidSignature))
    );

    let mut tampered = signed;
    tampered.claims.output_digest = "other-output".to_string();
    assert_eq!(
        service.store_provenance(AGENT_USER, Some(AGENT_DEVICE), tampered, &verifying),
        Err(AgentServiceError::InvalidProvenance(AgentError::InvalidSignature))
    );
    assert_eq!(service.get_provenance("output-hash"), Err(AgentServiceError::ProvenanceNotFound));
}
