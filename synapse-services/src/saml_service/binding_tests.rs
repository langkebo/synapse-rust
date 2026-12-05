//! WEB-07 account-binding flow tests.
//!
//! These tests exercise the collision path end to end against an isolated
//! PostgreSQL schema: an asserted identity whose localpart matches an existing
//! account must never be adopted implicitly, and the explicit binding token
//! must be single-use, bound to one local account, and TTL-limited.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::{engine::general_purpose, Engine as _};
use chrono::{Duration, Utc};
use synapse_common::config::{SamlAttributeMapping, SamlConfig};
use synapse_common::error::ApiError;
use synapse_storage::saml::{CreateSamlUserMappingRequest, SamlStorage};

use super::*;
use crate::error::ServiceError;

const SERVER: &str = "matrix.example.com";
const ISSUER: &str = "https://idp.example.com";
const NAME_ID: &str = "persistent-alice";
const CANDIDATE: &str = "@alice:matrix.example.com";
const BINDING_URL: &str = "https://matrix.example.com/#/saml/bind";

const METADATA_XML: &str = r#"<EntityDescriptor xmlns="urn:oasis:names:tc:SAML:2.0:metadata" entityID="https://idp.example.com">
  <IDPSSODescriptor protocolSupportEnumeration="urn:oasis:names:tc:SAML:2.0:protocol">
    <SingleSignOnService Binding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect" Location="https://idp.example.com/sso"/>
    <KeyDescriptor use="signing">
      <KeyInfo xmlns="http://www.w3.org/2000/09/xmldsig#">
        <X509Data><X509Certificate>ZHVtbXk=</X509Certificate></X509Data>
      </KeyInfo>
    </KeyDescriptor>
  </IDPSSODescriptor>
</EntityDescriptor>"#;

/// Verifier stub: these tests are about identity resolution, not XML-DSig.
struct AcceptingVerifier;

impl SamlSignatureVerifier for AcceptingVerifier {
    fn verify(&self, _xml: &str, _idp_certificate: &[u8], _policy: SamlSignaturePolicy) -> Result<(), ServiceError> {
        Ok(())
    }

    fn verify_element(
        &self,
        _xml: &str,
        _element_id: &str,
        _level: &str,
        _idp_certificate: &[u8],
    ) -> Result<(), ServiceError> {
        Ok(())
    }

    fn verify_redirect(
        &self,
        _signed_query: &str,
        _sig_alg: &str,
        _signature: &[u8],
        _idp_certificate: &[u8],
    ) -> Result<(), ServiceError> {
        Ok(())
    }
}

struct StubProvisioner {
    existing: Vec<String>,
    created: Mutex<Vec<String>>,
}

#[async_trait]
impl SamlUserProvisioner for StubProvisioner {
    async fn user_exists(&self, user_id: &str) -> Result<bool, ApiError> {
        Ok(self.existing.iter().any(|existing| existing == user_id))
    }

    async fn create_sso_user(&self, localpart: &str, _displayname: Option<&str>) -> Result<String, ApiError> {
        self.created.lock().unwrap().push(localpart.to_string());
        Ok(format!("@{localpart}:{SERVER}"))
    }
}

fn test_config() -> SamlConfig {
    SamlConfig {
        enabled: true,
        metadata_url: None,
        metadata_xml: Some(METADATA_XML.to_string()),
        sp_entity_id: format!("https://{SERVER}"),
        sp_acs_url: None,
        sp_sls_url: None,
        sp_private_key: None,
        sp_private_key_path: None,
        sp_certificate: None,
        sp_certificate_path: None,
        attribute_mapping: SamlAttributeMapping {
            uid: Some("uid".to_string()),
            displayname: Some("displayName".to_string()),
            email: None,
        },
        nameid_format: "urn:oasis:names:tc:SAML:2.0:nameid-format:persistent".to_string(),
        allow_existing_users: true,
        auto_create_users: true,
        require_explicit_binding: true,
        binding_token_ttl_secs: 600,
        binding_url: Some(BINDING_URL.to_string()),
        block_unknown_users: false,
        user_id_template: "{uid}".to_string(),
        use_name_id_for_user_id: false,
        sign_requests: false,
        want_response_signed: true,
        want_logout_response_signed: true,
        allow_idp_initiated_logout: false,
        logout_request_ttl_secs: 600,
        clock_skew_secs: 120,
        want_assertions_signed: true,
        want_assertions_encrypted: false,
        authn_context_class_ref: None,
        session_lifetime: 3600,
        metadata_refresh_interval: 3600,
        allowed_idp_entity_ids: vec![],
        timeout: 30,
    }
}

async fn setup(
    config: SamlConfig,
    existing: Vec<String>,
) -> Option<(SamlService, Arc<SamlStorage>, Arc<StubProvisioner>)> {
    let pool = match crate::test_utils::prepare_isolated_test_pool().await {
        Ok(pool) => pool,
        Err(err) => {
            eprintln!("skipping SAML binding test, no isolated database: {err}");
            return None;
        }
    };
    // `saml_pending_bindings.user_id` is a real foreign key, so the colliding
    // local account must exist in `users` — the stub alone cannot satisfy it.
    for user_id in &existing {
        let localpart = user_id.trim_start_matches('@').split(':').next().unwrap_or("user");
        sqlx::query("INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3)")
            .bind(user_id)
            .bind(localpart)
            .bind(synapse_common::current_timestamp_millis())
            .execute(&*pool)
            .await
            .expect("seed colliding local user");
    }

    let storage = Arc::new(SamlStorage::new(&pool));
    let provisioner = Arc::new(StubProvisioner { existing, created: Mutex::new(Vec::new()) });
    let service = SamlService::new(Arc::new(config), storage.clone(), SERVER.to_string())
        .with_signature_verifier(Arc::new(AcceptingVerifier))
        .with_user_provisioner(provisioner.clone());
    Some((service, storage, provisioner))
}

fn acs_url() -> String {
    format!("https://{SERVER}/_matrix/client/v3/login/sso/redirect/saml")
}

fn build_response(request_id: &str, name_id: &str, uid: &str) -> String {
    let issued = Utc::now();
    let issue_instant = issued.to_rfc3339();
    let not_before = (issued - Duration::seconds(60)).to_rfc3339();
    let not_after = (issued + Duration::seconds(300)).to_rfc3339();
    let acs = acs_url();
    format!(
        r#"<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_response" InResponseTo="{request_id}" Destination="{acs}" Version="2.0" IssueInstant="{issue_instant}">
  <saml:Issuer>{ISSUER}</saml:Issuer>
  <samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status>
  <saml:Assertion ID="_assertion" IssueInstant="{issue_instant}">
    <saml:Issuer>{ISSUER}</saml:Issuer>
    <saml:Subject>
      <saml:NameID Format="urn:oasis:names:tc:SAML:2.0:nameid-format:persistent">{name_id}</saml:NameID>
      <saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer">
        <saml:SubjectConfirmationData Recipient="{acs}" NotOnOrAfter="{not_after}"/>
      </saml:SubjectConfirmation>
    </saml:Subject>
    <saml:Conditions NotBefore="{not_before}" NotOnOrAfter="{not_after}">
      <saml:AudienceRestriction><saml:Audience>https://{SERVER}</saml:Audience></saml:AudienceRestriction>
    </saml:Conditions>
    <saml:AuthnStatement SessionIndex="session-1"/>
    <saml:AttributeStatement>
      <saml:Attribute Name="uid"><saml:AttributeValue>{uid}</saml:AttributeValue></saml:Attribute>
      <saml:Attribute Name="displayName"><saml:AttributeValue>Alice</saml:AttributeValue></saml:Attribute>
    </saml:AttributeStatement>
  </saml:Assertion>
</samlp:Response>"#
    )
}

async fn sign_in(
    service: &SamlService,
    relay_state: &str,
    name_id: &str,
    uid: &str,
) -> Result<SamlAuthOutcome, ApiError> {
    let request = service.get_auth_redirect(Some(relay_state)).await.expect("auth redirect");
    let xml = build_response(&request.request_id, name_id, uid);
    let encoded = general_purpose::STANDARD.encode(xml.as_bytes());
    service.process_auth_response(&encoded, Some(relay_state), None, None).await
}

async fn issue_token(service: &SamlService, relay_state: &str) -> String {
    match sign_in(service, relay_state, NAME_ID, "alice").await.expect("binding challenge") {
        SamlAuthOutcome::BindingRequired { token, binding_url } => {
            assert_eq!(binding_url, BINDING_URL);
            token
        }
        other => panic!("expected BindingRequired, got {other:?}"),
    }
}

#[tokio::test]
async fn existing_account_without_mapping_requires_binding() {
    let Some((service, storage, _provisioner)) = setup(test_config(), vec![CANDIDATE.to_string()]).await else {
        return;
    };

    let token = issue_token(&service, "relay-1").await;
    assert!(!token.is_empty());

    let active = storage
        .get_active_pending_binding(&SamlService::hash_binding_token(&token))
        .await
        .expect("query pending binding")
        .expect("binding must be active");
    assert_eq!(active.user_id, CANDIDATE);
    assert_eq!(active.name_id, NAME_ID);

    assert!(storage.get_user_mapping_by_name_id(NAME_ID, ISSUER).await.expect("query mapping").is_none());
    assert!(storage.get_session_by_user(CANDIDATE).await.expect("query session").is_none());
}

#[tokio::test]
async fn existing_account_without_binding_url_fails_closed() {
    let mut config = test_config();
    config.binding_url = None;
    let Some((service, storage, _provisioner)) = setup(config, vec![CANDIDATE.to_string()]).await else {
        return;
    };

    let err = sign_in(&service, "relay-1", NAME_ID, "alice").await.expect_err("must fail closed");
    assert!(err.code_str().contains("SAML"), "unexpected error: {err}");
    assert!(storage.get_user_mapping_by_name_id(NAME_ID, ISSUER).await.expect("query mapping").is_none());
}

#[tokio::test]
async fn existing_mapping_allows_login_when_configured() {
    let Some((service, storage, _provisioner)) = setup(test_config(), vec![CANDIDATE.to_string()]).await else {
        return;
    };
    storage
        .create_user_mapping(CreateSamlUserMappingRequest {
            name_id: NAME_ID.to_string(),
            user_id: CANDIDATE.to_string(),
            issuer: ISSUER.to_string(),
            attributes: HashMap::new(),
        })
        .await
        .expect("seed mapping");

    let outcome = sign_in(&service, "relay-1", NAME_ID, "alice").await.expect("login with mapping");
    match outcome {
        SamlAuthOutcome::Authenticated(response) => assert_eq!(response.user_id, CANDIDATE),
        other => panic!("expected Authenticated, got {other:?}"),
    }

    let mapping = storage.get_user_mapping_by_name_id(NAME_ID, ISSUER).await.expect("query mapping").expect("mapping");
    assert_eq!(mapping.authentication_count, 2);
}

#[tokio::test]
async fn existing_mapping_rejected_when_allow_existing_users_disabled() {
    let mut config = test_config();
    config.allow_existing_users = false;
    let Some((service, storage, _provisioner)) = setup(config, vec![CANDIDATE.to_string()]).await else {
        return;
    };
    storage
        .create_user_mapping(CreateSamlUserMappingRequest {
            name_id: NAME_ID.to_string(),
            user_id: CANDIDATE.to_string(),
            issuer: ISSUER.to_string(),
            attributes: HashMap::new(),
        })
        .await
        .expect("seed mapping");

    let err = sign_in(&service, "relay-1", NAME_ID, "alice").await.expect_err("must be rejected");
    assert!(err.is_forbidden(), "unexpected error: {err}");
    assert!(storage.get_session_by_user(CANDIDATE).await.expect("query session").is_none());
}

#[tokio::test]
async fn binding_completion_confirms_mapping_for_owner() {
    let Some((service, storage, _provisioner)) = setup(test_config(), vec![CANDIDATE.to_string()]).await else {
        return;
    };
    let token = issue_token(&service, "relay-1").await;

    let response = service.complete_account_binding(&token, CANDIDATE, None, None).await.expect("binding");
    assert_eq!(response.user_id, CANDIDATE);

    let mapping = storage.get_user_mapping_by_name_id(NAME_ID, ISSUER).await.expect("query mapping").expect("mapping");
    assert_eq!(mapping.user_id, CANDIDATE);
    assert_eq!(mapping.bound_via.as_deref(), Some("user_confirm"));
    assert!(mapping.bound_ts.is_some());

    assert!(storage
        .get_active_pending_binding(&SamlService::hash_binding_token(&token))
        .await
        .expect("query pending binding")
        .is_none());
}

#[tokio::test]
async fn binding_completion_rejects_other_account() {
    let Some((service, storage, _provisioner)) = setup(test_config(), vec![CANDIDATE.to_string()]).await else {
        return;
    };
    let token = issue_token(&service, "relay-1").await;

    let err = service
        .complete_account_binding(&token, "@mallory:matrix.example.com", None, None)
        .await
        .expect_err("binding must be scoped to the challenged account");
    assert!(err.is_forbidden(), "unexpected error: {err}");

    assert!(storage
        .get_active_pending_binding(&SamlService::hash_binding_token(&token))
        .await
        .expect("query pending binding")
        .is_some());
}

#[tokio::test]
async fn binding_completion_rejects_replayed_token() {
    let Some((service, _storage, _provisioner)) = setup(test_config(), vec![CANDIDATE.to_string()]).await else {
        return;
    };
    let token = issue_token(&service, "relay-1").await;

    service.complete_account_binding(&token, CANDIDATE, None, None).await.expect("first binding");
    let err = service
        .complete_account_binding(&token, CANDIDATE, None, None)
        .await
        .expect_err("replayed token must be rejected");
    assert!(err.is_forbidden(), "unexpected error: {err}");
}

#[tokio::test]
async fn binding_token_expiry_is_enforced() {
    let Some((service, storage, _provisioner)) = setup(test_config(), vec![CANDIDATE.to_string()]).await else {
        return;
    };
    let token = "expired-binding-token";
    storage
        .upsert_pending_binding(
            &SamlService::hash_binding_token(token),
            CANDIDATE,
            NAME_ID,
            ISSUER,
            None,
            Utc::now().timestamp_millis() - 1_000,
        )
        .await
        .expect("insert expired binding");

    let err = service
        .complete_account_binding(token, CANDIDATE, None, None)
        .await
        .expect_err("expired token must be rejected");
    assert!(err.is_forbidden(), "unexpected error: {err}");
}

#[tokio::test]
async fn reissuing_binding_token_invalidates_previous() {
    let Some((service, storage, _provisioner)) = setup(test_config(), vec![CANDIDATE.to_string()]).await else {
        return;
    };
    let first = issue_token(&service, "relay-1").await;
    let second = issue_token(&service, "relay-2").await;
    assert_ne!(first, second);

    assert!(storage
        .get_active_pending_binding(&SamlService::hash_binding_token(&first))
        .await
        .expect("query first")
        .is_none());
    assert!(storage
        .get_active_pending_binding(&SamlService::hash_binding_token(&second))
        .await
        .expect("query second")
        .is_some());
}

#[tokio::test]
async fn unknown_name_id_auto_creates_account() {
    let Some((service, storage, provisioner)) = setup(test_config(), Vec::new()).await else {
        return;
    };

    let outcome = sign_in(&service, "relay-1", NAME_ID, "alice").await.expect("auto provisioning");
    match outcome {
        SamlAuthOutcome::Authenticated(response) => assert_eq!(response.user_id, CANDIDATE),
        other => panic!("expected Authenticated, got {other:?}"),
    }
    assert_eq!(provisioner.created.lock().unwrap().as_slice(), ["alice".to_string()]);

    let mapping = storage.get_user_mapping_by_name_id(NAME_ID, ISSUER).await.expect("query mapping").expect("mapping");
    assert_eq!(mapping.user_id, CANDIDATE);
    assert!(mapping.bound_via.is_none());
}
