//! WEB-09：`xml-sec` 签名校验的攻击语料用例。
//!
//! 覆盖设计 §4.6 的语料表：合法 Response/Assertion 签名、XSW（签名与消费目标
//! 不一致）、重复 ID、Reference URI 指向未知 ID、注释/内容篡改、rsa-sha1、
//! 错误证书、DOCTYPE，以及 HTTP-Redirect 分离签名的正反例。
//!
//! 证书与私钥是 `testdata/saml/` 下的自签测试夹具，仅供本模块使用。
//!
//! 签名夹具在测试内手工装配：`xmldsig` 的**签名**构造器在 `xml-sec` 里由
//! `xmldsig-sign` feature 门控，而生产路径只做验签，故测试不引入该 feature
//! （它会拖入 `structured-cms`/`openssl` 一整棵依赖树）。这里用 `xml-sec` 公开的
//! C14N API + `ring` 直接产出签名，与验签侧使用的是同一套规范化实现。

use base64::engine::general_purpose;
use base64::Engine as _;
use sha2::{Digest as _, Sha256};
use xml_sec::c14n::{canonicalize_xml, C14nAlgorithm, C14nMode};

use crate::saml_signature::{
    verify_redirect_signature, SamlSignaturePolicy, SamlSignatureVerifier, XmlSecSamlSignatureVerifier,
};

const IDP_KEY: &str = include_str!("../testdata/saml/idp-test-key.pem");
const IDP_CERT: &str = include_str!("../testdata/saml/idp-test-cert.pem");
const OTHER_KEY: &str = include_str!("../testdata/saml/other-test-key.pem");
const OTHER_CERT: &str = include_str!("../testdata/saml/other-test-cert.pem");

const ASSERTION_NS: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
const PROTOCOL_NS: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const DS_NS: &str = "http://www.w3.org/2000/09/xmldsig#";
const RSA_SHA256: &str = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256";
const SHA256: &str = "http://www.w3.org/2001/04/xmlenc#sha256";

#[derive(Clone, Copy)]
enum SigPlacement {
    Response,
    Assertion,
}

#[derive(Clone, Copy)]
enum SigAlgorithm {
    RsaSha256,
    RsaSha1,
}

/// `<saml:Assertion>` 片段。`declare_ns` 用于独立规范化（摘要目标）时补上
/// `xmlns:saml`；嵌进 `<samlp:Response>` 时由父元素继承，无需重复声明。
fn assertion_fragment(signature: Option<&str>, declare_ns: bool) -> String {
    let xmlns = if declare_ns { format!(r#" xmlns:saml="{ASSERTION_NS}""#) } else { String::new() };
    let signature = signature.unwrap_or_default();
    format!(
        r#"<saml:Assertion{xmlns} ID="assert-1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z">\
<saml:Issuer>https://idp.example.com</saml:Issuer>{signature}<saml:Subject><saml:NameID>alice@example.com</saml:NameID></saml:Subject>\
<saml:AttributeStatement><saml:Attribute Name="role"><saml:AttributeValue>admin</saml:AttributeValue></saml:Attribute></saml:AttributeStatement></saml:Assertion>"#
    )
}

fn response_with(assertion: &str, signature: Option<&str>) -> String {
    format!(
        r#"<samlp:Response xmlns:samlp="{PROTOCOL_NS}" xmlns:saml="{ASSERTION_NS}" ID="resp-1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z">{}{assertion}</samlp:Response>"#,
        signature.unwrap_or_default()
    )
}

fn unsigned_response() -> String {
    response_with(&assertion_fragment(None, false), None)
}

fn c14n(xml: &str) -> Vec<u8> {
    canonicalize_xml(xml.as_bytes(), &C14nAlgorithm::new(C14nMode::Exclusive1_0, false))
        .expect("exclusive c14n of test fixture")
}

/// 按 SAML 的 enveloped 规则装配一个可验签的 `<ds:Signature>`。
///
/// - 摘要目标是「去掉 Signature 子树后的文档/断言」的 exclusive C14N；
/// - 签名值是 `<ds:SignedInfo>` 的 exclusive C14N 的 RSA-PKCS#1 签名。
fn signature_for(placement: SigPlacement, key_pem: &str, cert_pem: &str, algorithm: SigAlgorithm) -> String {
    let (uri, digest_target) = match placement {
        SigPlacement::Response => ("#resp-1", unsigned_response()),
        SigPlacement::Assertion => ("#assert-1", assertion_fragment(None, true)),
    };
    assemble_signature(uri, &digest_target, key_pem, cert_pem, algorithm)
}

fn assemble_signature(
    uri: &str,
    digest_target: &str,
    key_pem: &str,
    cert_pem: &str,
    algorithm: SigAlgorithm,
) -> String {
    let digest = general_purpose::STANDARD.encode(Sha256::digest(c14n(digest_target)));

    let (sig_method, digest_method) = match algorithm {
        SigAlgorithm::RsaSha256 => (RSA_SHA256, SHA256),
        SigAlgorithm::RsaSha1 => {
            ("http://www.w3.org/2000/09/xmldsig#rsa-sha1", "http://www.w3.org/2000/09/xmldsig#sha1")
        }
    };

    let signed_info = format!(
        r#"<ds:SignedInfo xmlns:ds="{DS_NS}"><ds:CanonicalizationMethod Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/><ds:SignatureMethod Algorithm="{sig_method}"/><ds:Reference URI="{uri}"><ds:Transforms><ds:Transform Algorithm="http://www.w3.org/2000/09/xmldsig#enveloped-signature"/><ds:Transform Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/></ds:Transforms><ds:DigestMethod Algorithm="{digest_method}"/><ds:DigestValue>{digest}</ds:DigestValue></ds:Reference></ds:SignedInfo>"#
    );

    let signature_value = match algorithm {
        SigAlgorithm::RsaSha256 => general_purpose::STANDARD.encode(rsa_sha256_sign(&c14n(&signed_info), key_pem)),
        // ring 不支持 SHA-1 签名；SecureSaml 必须在跑签名数学之前就按算法拒绝，
        // 因此这里给一个长度合法但无意义的签名值即可。
        SigAlgorithm::RsaSha1 => general_purpose::STANDARD.encode([0u8; 256]),
    };
    let certificate = general_purpose::STANDARD.encode(pem_body(cert_pem));

    format!(
        r#"<ds:Signature xmlns:ds="{DS_NS}">{signed_info}<ds:SignatureValue>{signature_value}</ds:SignatureValue><ds:KeyInfo><ds:X509Data><ds:X509Certificate>{certificate}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></ds:Signature>"#
    )
}

fn signed_response(placement: SigPlacement, key_pem: &str, cert_pem: &str) -> String {
    let signature = signature_for(placement, key_pem, cert_pem, SigAlgorithm::RsaSha256);
    match placement {
        SigPlacement::Response => response_with(&assertion_fragment(None, false), Some(&signature)),
        SigPlacement::Assertion => response_with(&assertion_fragment(Some(&signature), false), None),
    }
}

fn policy(response: bool, assertions: bool) -> SamlSignaturePolicy {
    SamlSignaturePolicy { want_response_signed: response, want_assertions_signed: assertions }
}

#[test]
fn accepts_valid_response_signature() {
    let xml = signed_response(SigPlacement::Response, IDP_KEY, IDP_CERT);
    XmlSecSamlSignatureVerifier
        .verify(&xml, IDP_CERT.as_bytes(), policy(true, false))
        .expect("a signature covering the Response must verify");
}

#[test]
fn accepts_valid_assertion_signature() {
    let xml = signed_response(SigPlacement::Assertion, IDP_KEY, IDP_CERT);
    XmlSecSamlSignatureVerifier
        .verify(&xml, IDP_CERT.as_bytes(), policy(false, true))
        .expect("a signature covering the Assertion must verify");
}

#[test]
fn rejects_assertion_signature_when_response_must_be_signed() {
    // XSW 的核心：签名有效，但覆盖的不是调用方将要消费的节点。
    let xml = signed_response(SigPlacement::Assertion, IDP_KEY, IDP_CERT);
    let err = XmlSecSamlSignatureVerifier
        .verify(&xml, IDP_CERT.as_bytes(), policy(true, false))
        .expect_err("an Assertion-only signature must not satisfy want_response_signed");
    assert!(format!("{err}").contains("Response"), "unexpected error: {err}");
}

#[test]
fn rejects_signature_anchored_to_unknown_id() {
    let signature =
        assemble_signature("#not-in-document", &unsigned_response(), IDP_KEY, IDP_CERT, SigAlgorithm::RsaSha256);
    let xml = response_with(&assertion_fragment(None, false), Some(&signature));

    XmlSecSamlSignatureVerifier
        .verify(&xml, IDP_CERT.as_bytes(), policy(true, false))
        .expect_err("a Reference URI that resolves to no element must be rejected");
}

#[test]
fn rejects_content_tampered_after_signing() {
    let xml = signed_response(SigPlacement::Response, IDP_KEY, IDP_CERT);
    let tampered = xml.replace("alice@example.com", "mallory@example.com");
    assert_ne!(tampered, xml, "fixture must contain the NameID being tampered");
    XmlSecSamlSignatureVerifier
        .verify(&tampered, IDP_CERT.as_bytes(), policy(true, false))
        .expect_err("tampering with signed content must invalidate the signature");
}

#[test]
fn rejects_duplicate_ids() {
    let duplicated = r#"<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="resp-1" Version="2.0">
      <saml:Assertion ID="assert-1"><saml:Issuer>https://idp.example.com</saml:Issuer><saml:Subject><saml:NameID>a@example.com</saml:NameID></saml:Subject></saml:Assertion>
      <saml:EncryptedAssertion ID="assert-1"></saml:EncryptedAssertion>
    </samlp:Response>"#;
    XmlSecSamlSignatureVerifier
        .verify(duplicated, IDP_CERT.as_bytes(), policy(true, false))
        .expect_err("duplicate ID attributes must not resolve to a unique target");
}

#[test]
fn rejects_wrong_certificate() {
    let xml = signed_response(SigPlacement::Response, OTHER_KEY, OTHER_CERT);
    XmlSecSamlSignatureVerifier
        .verify(&xml, IDP_CERT.as_bytes(), policy(true, false))
        .expect_err("a signature from a different key must not verify against the configured IdP certificate");
}

#[test]
fn rejects_rsa_sha1_signature() {
    let signature = signature_for(SigPlacement::Response, IDP_KEY, IDP_CERT, SigAlgorithm::RsaSha1);
    let xml = response_with(&assertion_fragment(None, false), Some(&signature));
    XmlSecSamlSignatureVerifier
        .verify(&xml, IDP_CERT.as_bytes(), policy(true, false))
        .expect_err("rsa-sha1 must be rejected under the SecureSaml policy");
}

#[test]
fn rejects_doctype_in_document() {
    let doctype = format!(
        r#"<!DOCTYPE samlp:Response [ <!ENTITY xxe "leak"> ]>{}"#,
        signed_response(SigPlacement::Response, IDP_KEY, IDP_CERT)
    );
    XmlSecSamlSignatureVerifier
        .verify(&doctype, IDP_CERT.as_bytes(), policy(true, false))
        .expect_err("documents carrying a DOCTYPE must be rejected");
}

#[test]
fn rejects_document_without_signature() {
    let xml = unsigned_response();
    XmlSecSamlSignatureVerifier
        .verify(&xml, IDP_CERT.as_bytes(), policy(true, false))
        .expect_err("an unsigned response must be rejected");
}

#[test]
fn redirect_signature_round_trips_and_rejects_tampering() {
    let query =
        "SAMLResponse=PHNhbWxwOlJlc3BvbnNlLz4&SigAlg=http%3A%2F%2Fwww.w3.org%2F2001%2F04%2Fxmldsig-more%23rsa-sha256";
    let signature = rsa_sha256_sign(query.as_bytes(), IDP_KEY);
    verify_redirect_signature(
        query,
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256",
        &signature,
        IDP_CERT.as_bytes(),
    )
    .expect("a correctly signed redirect query must verify");

    verify_redirect_signature(
        &format!("{query}&InResponseTo=tampered"),
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256",
        &signature,
        IDP_CERT.as_bytes(),
    )
    .expect_err("changing signed query octets must invalidate the redirect signature");
}

#[test]
fn redirect_rejects_sha1_algorithm() {
    let query = "SAMLResponse=PHNhbWxwOlJlc3BvbnNlLz4";
    let signature = rsa_sha256_sign(query.as_bytes(), IDP_KEY);
    verify_redirect_signature(query, "http://www.w3.org/2000/09/xmldsig#rsa-sha1", &signature, IDP_CERT.as_bytes())
        .expect_err("rsa-sha1 must not be accepted for the redirect binding");
}

fn rsa_sha256_sign(message: &[u8], key_pem: &str) -> Vec<u8> {
    let key_der = pem_body(key_pem);
    let key_pair = ring::signature::RsaKeyPair::from_pkcs8(&key_der).expect("ring rsa key");
    let mut signature = vec![0u8; key_pair.public().modulus_len()];
    key_pair
        .sign(&ring::signature::RSA_PKCS1_SHA256, &ring::rand::SystemRandom::new(), message, &mut signature)
        .expect("ring rsa sign");
    signature
}

fn pem_body(pem: &str) -> Vec<u8> {
    let body: String = pem.lines().filter(|line| !line.trim_start().starts_with("-----")).collect();
    general_purpose::STANDARD.decode(body).expect("decode pem body")
}
