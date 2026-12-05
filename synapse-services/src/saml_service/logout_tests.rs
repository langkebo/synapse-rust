//! WEB-08：SLO 回包的验签、一次性消费与配置开关用例（设计 §3.7）。
//!
//! 加密层由 `saml_signature_tests` 覆盖；这里用可注入的 verifier 桩 + 真库
//! 验证业务流程：签名失败时会话不动、`InResponseTo` 只能消费一次、过期/越权
//! 请求被拒、非成功状态不注销、Redirect 先验签后解压。

use std::io::Write as _;
use std::sync::Arc;

use base64::engine::general_purpose;
use base64::Engine as _;
use flate2::write::DeflateEncoder;

use synapse_storage::saml::{CreateSamlLogoutRequestRequest, CreateSamlSessionRequest, SamlStorage};

use super::*;

const IDP: &str = "https://idp.example.com";
const CERT_B64: &str = "ZHVtbXk=";

struct AllowAll;

impl SamlSignatureVerifier for AllowAll {
    fn verify(&self, _xml: &str, _cert: &[u8], _policy: SamlSignaturePolicy) -> Result<(), ServiceError> {
        Ok(())
    }

    fn verify_element(&self, _xml: &str, _id: &str, _level: &str, _cert: &[u8]) -> Result<(), ServiceError> {
        Ok(())
    }

    fn verify_redirect(&self, _q: &str, _alg: &str, _sig: &[u8], _cert: &[u8]) -> Result<(), ServiceError> {
        Ok(())
    }
}

struct RejectElements;

impl SamlSignatureVerifier for RejectElements {
    fn verify(&self, _xml: &str, _cert: &[u8], _policy: SamlSignaturePolicy) -> Result<(), ServiceError> {
        Ok(())
    }

    fn verify_element(&self, _xml: &str, _id: &str, _level: &str, _cert: &[u8]) -> Result<(), ServiceError> {
        Err(ServiceError::SamlError { message: "signature rejected by test stub".to_string() })
    }

    fn verify_redirect(&self, _q: &str, _alg: &str, _sig: &[u8], _cert: &[u8]) -> Result<(), ServiceError> {
        Ok(())
    }
}

struct RejectRedirects;

impl SamlSignatureVerifier for RejectRedirects {
    fn verify(&self, _xml: &str, _cert: &[u8], _policy: SamlSignaturePolicy) -> Result<(), ServiceError> {
        Ok(())
    }

    fn verify_element(&self, _xml: &str, _id: &str, _level: &str, _cert: &[u8]) -> Result<(), ServiceError> {
        Ok(())
    }

    fn verify_redirect(&self, _q: &str, _alg: &str, _sig: &[u8], _cert: &[u8]) -> Result<(), ServiceError> {
        Err(ServiceError::SamlError { message: "redirect signature rejected by test stub".to_string() })
    }
}

/// 把 IdP 证书换掉：桩只在证书与期望值一致时放行，模拟“签名对但证书不对”。
struct ExpectCertificate(Vec<u8>);

impl SamlSignatureVerifier for ExpectCertificate {
    fn verify(&self, _xml: &str, _cert: &[u8], _policy: SamlSignaturePolicy) -> Result<(), ServiceError> {
        Ok(())
    }

    fn verify_element(&self, _xml: &str, _id: &str, _level: &str, cert: &[u8]) -> Result<(), ServiceError> {
        if cert == self.0.as_slice() {
            Ok(())
        } else {
            Err(ServiceError::SamlError { message: "certificate mismatch".to_string() })
        }
    }

    fn verify_redirect(&self, _q: &str, _alg: &str, _sig: &[u8], cert: &[u8]) -> Result<(), ServiceError> {
        if cert == self.0.as_slice() {
            Ok(())
        } else {
            Err(ServiceError::SamlError { message: "certificate mismatch".to_string() })
        }
    }
}

fn metadata_xml(cert: &str) -> String {
    format!(
        r#"<md:EntityDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata" entityID="{IDP}">
             <md:IDPSSODescriptor protocolSupportEnumeration="urn:oasis:names:tc:SAML:2.0:protocol">
               <md:KeyDescriptor use="signing">
                 <ds:KeyInfo xmlns:ds="http://www.w3.org/2000/09/xmldsig#">
                   <ds:X509Data><ds:X509Certificate>{cert}</ds:X509Certificate></ds:X509Data>
                 </ds:KeyInfo>
               </md:KeyDescriptor>
               <md:SingleSignOnService Location="{IDP}/sso"/>
               <md:SingleLogoutService Location="{IDP}/slo"/>
             </md:IDPSSODescriptor>
           </md:EntityDescriptor>"#
    )
}

fn config(cert: &str, want_signed: bool) -> SamlConfig {
    SamlConfig {
        enabled: true,
        metadata_url: None,
        metadata_xml: Some(metadata_xml(cert)),
        sp_entity_id: "https://matrix.example.com".to_string(),
        sp_acs_url: Some("https://matrix.example.com/_matrix/client/v3/login/saml2/acs".to_string()),
        sp_sls_url: Some("https://matrix.example.com/_matrix/client/v3/login/saml2/slo".to_string()),
        sp_private_key: None,
        sp_private_key_path: None,
        sp_certificate: None,
        sp_certificate_path: None,
        attribute_mapping: synapse_common::config::SamlAttributeMapping { uid: None, displayname: None, email: None },
        nameid_format: "urn:oasis:names:tc:SAML:2.0:nameid-format:persistent".to_string(),
        allow_existing_users: false,
        auto_create_users: true,
        require_explicit_binding: true,
        binding_token_ttl_secs: 300,
        binding_url: Some("https://matrix.example.com/saml/bind".to_string()),
        block_unknown_users: false,
        user_id_template: "{uid}".to_string(),
        use_name_id_for_user_id: false,
        sign_requests: false,
        want_response_signed: true,
        want_assertions_signed: true,
        want_assertions_encrypted: false,
        want_logout_response_signed: want_signed,
        allow_idp_initiated_logout: false,
        logout_request_ttl_secs: 600,
        clock_skew_secs: 0,
        authn_context_class_ref: None,
        session_lifetime: 28800,
        metadata_refresh_interval: 3600,
        allowed_idp_entity_ids: Vec::new(),
        timeout: 10,
    }
}

struct Harness {
    storage: Arc<SamlStorage>,
    service: SamlService,
    session_id: String,
    user_id: String,
}

async fn harness(verifier: Arc<dyn SamlSignatureVerifier>, want_signed: bool) -> Harness {
    let pool = crate::test_utils::prepare_isolated_test_pool().await.expect("isolated pool");
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@slo_{suffix}:localhost");

    sqlx::query("INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3)")
        .bind(&user_id)
        .bind(format!("slo_{suffix}"))
        .bind(synapse_common::current_timestamp_millis())
        .execute(&*pool)
        .await
        .expect("insert user");

    let storage = Arc::new(SamlStorage::new(&pool));
    let session_id = format!("slo-session-{suffix}");
    storage
        .create_session(CreateSamlSessionRequest {
            session_id: session_id.clone(),
            user_id: user_id.clone(),
            name_id: Some("alice@example.com".to_string()),
            issuer: Some(IDP.to_string()),
            session_index: None,
            attributes: std::collections::HashMap::new(),
            expires_in_seconds: 3600,
        })
        .await
        .expect("create session");

    let service =
        SamlService::new(Arc::new(config(CERT_B64, want_signed)), Arc::clone(&storage), "localhost".to_string())
            .with_signature_verifier(verifier);

    Harness { storage, service, session_id, user_id }
}

impl Harness {
    async fn session_is_active(&self) -> bool {
        self.storage.get_session(&self.session_id).await.expect("get session").is_some()
    }

    async fn create_pending_request(&self, request_id: &str, expires_at: Option<i64>) {
        self.storage
            .create_logout_request(CreateSamlLogoutRequestRequest {
                request_id: request_id.to_string(),
                session_id: Some(self.session_id.clone()),
                user_id: Some(self.user_id.clone()),
                name_id: Some("alice@example.com".to_string()),
                issuer: Some(IDP.to_string()),
                idp_entity_id: Some(IDP.to_string()),
                reason: None,
                expires_at,
            })
            .await
            .expect("create logout request");
    }
}

fn logout_xml(id: &str, in_response_to: Option<&str>, status: &str, name_id: Option<&str>) -> String {
    let in_response_to = in_response_to.map_or_else(String::new, |v| format!(r#" InResponseTo="{v}""#));
    let name_id = name_id.map_or_else(String::new, |v| format!("<saml:NameID>{v}</saml:NameID>"));
    format!(
        r#"<samlp:LogoutResponse xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="{id}" Version="2.0"{in_response_to}>
             <saml:Issuer>{IDP}</saml:Issuer>{name_id}
             <samlp:Status><samlp:StatusCode Value="{status}"/></samlp:Status>
           </samlp:LogoutResponse>"#
    )
}

fn post_message(xml: &str) -> (String, SamlBinding) {
    (general_purpose::STANDARD.encode(xml), SamlBinding::Post)
}

fn redirect_message(xml: &str, signature: &str) -> (String, String) {
    let mut encoder = DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(xml.as_bytes()).expect("deflate");
    let payload = general_purpose::STANDARD.encode(encoder.finish().expect("deflate finish"));
    let raw_query = format!(
        "SAMLResponse={payload}&SigAlg=http%3A%2F%2Fwww.w3.org%2F2001%2F04%2Fxmldsig-more%23rsa-sha256&Signature={signature}"
    );
    (payload, raw_query)
}

#[tokio::test]
async fn unsigned_or_invalid_signature_keeps_session() {
    let h = harness(Arc::new(RejectElements), true).await;
    let request_id = "req-unsigned";
    h.create_pending_request(request_id, None).await;

    let xml = logout_xml("resp-unsigned", Some(request_id), SAML_SUCCESS_STATUS, None);
    let (payload, binding) = post_message(&xml);
    let result = h
        .service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &payload,
            binding,
            sig_alg: None,
            signature: None,
            raw_query: None,
        })
        .await;

    assert!(result.is_err(), "an unverifiable logout response must be rejected");
    assert!(h.session_is_active().await, "a rejected logout response must not invalidate the session");
}

#[tokio::test]
async fn certificate_mismatch_keeps_session() {
    let h = harness(Arc::new(ExpectCertificate(b"expected-cert".to_vec())), true).await;
    let request_id = "req-cert";
    h.create_pending_request(request_id, None).await;

    let xml = logout_xml("resp-cert", Some(request_id), SAML_SUCCESS_STATUS, None);
    let (payload, binding) = post_message(&xml);
    let result = h
        .service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &payload,
            binding,
            sig_alg: None,
            signature: None,
            raw_query: None,
        })
        .await;

    assert!(result.is_err());
    assert!(h.session_is_active().await);
}

#[tokio::test]
async fn valid_signed_response_invalidates_target_session_once() {
    let h = harness(Arc::new(AllowAll), true).await;
    let request_id = "req-valid";
    h.create_pending_request(request_id, None).await;

    let xml = logout_xml("resp-valid", Some(request_id), SAML_SUCCESS_STATUS, None);
    let (payload, binding) = post_message(&xml);
    h.service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &payload,
            binding,
            sig_alg: None,
            signature: None,
            raw_query: None,
        })
        .await
        .expect("valid signed logout response");

    assert!(!h.session_is_active().await, "session must be invalidated");

    let replay = h
        .service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &payload,
            binding,
            sig_alg: None,
            signature: None,
            raw_query: None,
        })
        .await;
    assert!(replay.is_err(), "the same InResponseTo must not be consumable twice");
}

#[tokio::test]
async fn unknown_in_response_to_keeps_session() {
    let h = harness(Arc::new(AllowAll), true).await;
    h.create_pending_request("req-real", None).await;

    let xml = logout_xml("resp-unknown", Some("req-someone-else"), SAML_SUCCESS_STATUS, None);
    let (payload, binding) = post_message(&xml);
    let result = h
        .service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &payload,
            binding,
            sig_alg: None,
            signature: None,
            raw_query: None,
        })
        .await;

    assert!(result.is_err(), "a response naming another request must be rejected");
    assert!(h.session_is_active().await);
}

#[tokio::test]
async fn expired_logout_request_is_rejected() {
    let h = harness(Arc::new(AllowAll), true).await;
    let request_id = "req-expired";
    h.create_pending_request(request_id, Some(synapse_common::current_timestamp_millis() - 60_000)).await;

    let xml = logout_xml("resp-expired", Some(request_id), SAML_SUCCESS_STATUS, None);
    let (payload, binding) = post_message(&xml);
    let result = h
        .service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &payload,
            binding,
            sig_alg: None,
            signature: None,
            raw_query: None,
        })
        .await;

    assert!(result.is_err(), "an expired pending request must not be consumed");
    assert!(h.session_is_active().await);
}

#[tokio::test]
async fn non_success_status_does_not_logout() {
    let h = harness(Arc::new(AllowAll), true).await;
    let request_id = "req-requester";
    h.create_pending_request(request_id, None).await;

    let xml = logout_xml("resp-requester", Some(request_id), "urn:oasis:names:tc:SAML:2.0:status:Requester", None);
    let (payload, binding) = post_message(&xml);
    h.service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &payload,
            binding,
            sig_alg: None,
            signature: None,
            raw_query: None,
        })
        .await
        .expect("non-success logout response is accepted but is a no-op");

    assert!(h.session_is_active().await, "a Requester status must not invalidate the session");
}

#[tokio::test]
async fn redirect_signature_is_checked_before_inflation() {
    let h = harness(Arc::new(RejectRedirects), true).await;
    let request_id = "req-redirect";
    h.create_pending_request(request_id, None).await;

    // 压缩载荷本身是垃圾：如果实现先解压后验签，错误会是“非法压缩”；正确实现
    // 必须先因签名失败而拒绝。
    let raw_query = "SAMLResponse=not-a-valid-deflate-payload&\
                     SigAlg=http%3A%2F%2Fwww.w3.org%2F2001%2F04%2Fxmldsig-more%23rsa-sha256&Signature=AAAA";
    let result = h
        .service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: "not-a-valid-deflate-payload",
            binding: SamlBinding::Redirect,
            sig_alg: Some("http://www.w3.org/2001/04/xmldsig-more#rsa-sha256"),
            signature: Some("AAAA"),
            raw_query: Some(raw_query),
        })
        .await;

    let err = result.expect_err("tampered redirect signature must be rejected");
    let message = format!("{err}");
    assert!(
        message.to_lowercase().contains("signature"),
        "signature must be checked before the payload is inflated, got: {message}"
    );
    assert!(h.session_is_active().await);
}

#[tokio::test]
async fn redirect_with_valid_signature_logs_out() {
    let h = harness(Arc::new(AllowAll), true).await;
    let request_id = "req-redirect-ok";
    h.create_pending_request(request_id, None).await;

    let xml = logout_xml("resp-redirect-ok", Some(request_id), SAML_SUCCESS_STATUS, None);
    let (payload, raw_query) = redirect_message(&xml, "AAAA");
    h.service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &payload,
            binding: SamlBinding::Redirect,
            sig_alg: Some("http://www.w3.org/2001/04/xmldsig-more#rsa-sha256"),
            signature: Some("AAAA"),
            raw_query: Some(&raw_query),
        })
        .await
        .expect("valid redirect logout response");

    assert!(!h.session_is_active().await);
}

#[tokio::test]
async fn unsolicited_logout_respects_config_switch() {
    let h = harness(Arc::new(AllowAll), true).await;
    let xml = logout_xml("resp-unsolicited", None, SAML_SUCCESS_STATUS, Some("alice@example.com"));
    let (payload, binding) = post_message(&xml);

    let result = h
        .service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &payload,
            binding,
            sig_alg: None,
            signature: None,
            raw_query: None,
        })
        .await;
    assert!(result.is_err(), "IdP-initiated logout is disabled by default");
    assert!(h.session_is_active().await);
}
