//! XML-DSig verification for SAML 2.0 protocol messages.
//!
//! Verification is delegated to the pure-Rust `xml-sec` implementation under
//! the `SecureSaml` policy profile. The layer deliberately refuses to extract
//! business data: callers must verify first, then parse the assertion subtree
//! (see [`synapse_common::xml_parser::parse_saml_response`]).
//!
//! Expected-target pinning is the core XSW defence: the caller supplies the
//! exact `<Response>` / `<Assertion>` node that must be covered by a signature,
//! so a signature on a wrapped or sibling element can never authenticate the
//! data the server is about to consume.

use base64::engine::general_purpose;
use base64::Engine as _;
use synapse_common::xml_parser::parse_saml_response_ids;
use x509_cert::der::{Decode, Encode};
use xml_sec::api::Operation;
use xml_sec::policy::{PolicyCompileContext, PolicyCompiler, PolicyProfile};
use xml_sec::provider::RustCryptoProvider;
use xml_sec::xmldsig::{SignatureAlgorithm, VerificationKey, VerificationRequest};
use xml_sec::{XmlDocument, XmlSecurity};

use crate::error::ServiceError;

/// Which levels of a SAML `<Response>` must carry a valid signature.
#[derive(Debug, Clone, Copy)]
pub struct SamlSignaturePolicy {
    /// Require a signature over the complete `<Response>` element.
    pub want_response_signed: bool,
    /// Require a signature over the complete `<Assertion>` element.
    pub want_assertions_signed: bool,
}

/// Abstraction over the XML-DSig implementation so the SAML service can be
/// unit-tested with a stub and the crypto backend can be replaced without
/// touching protocol logic.
pub trait SamlSignatureVerifier: Send + Sync {
    /// Verifies `xml` with the IdP certificate (`DER` or `PEM`).
    ///
    /// At least one signature level is always required; when both policy
    /// flags are false, either level satisfies the requirement.
    fn verify(&self, xml: &str, idp_certificate: &[u8], policy: SamlSignaturePolicy) -> Result<(), ServiceError>;

    /// Verifies the enveloped signature covering one named element (a
    /// `<LogoutResponse>` node anchored by its `ID`).
    fn verify_element(
        &self,
        xml: &str,
        element_id: &str,
        level: &str,
        idp_certificate: &[u8],
    ) -> Result<(), ServiceError>;

    /// Verifies the detached signature of the SAML HTTP-Redirect binding.
    ///
    /// `signed_query` is the raw query octets with the `Signature` parameter
    /// removed; `signature` is the already-decoded signature value.
    fn verify_redirect(
        &self,
        signed_query: &str,
        sig_alg: &str,
        signature: &[u8],
        idp_certificate: &[u8],
    ) -> Result<(), ServiceError>;
}

/// [`SamlSignatureVerifier`] backed by `xml-sec` and its `RustCryptoProvider`.
pub struct XmlSecSamlSignatureVerifier;

impl SamlSignatureVerifier for XmlSecSamlSignatureVerifier {
    fn verify(&self, xml: &str, idp_certificate: &[u8], policy: SamlSignaturePolicy) -> Result<(), ServiceError> {
        let ids = parse_saml_response_ids(xml)
            .map_err(|e| ServiceError::SamlError { message: format!("Invalid SAML response structure: {e}") })?;

        let mut required: Vec<(&str, Option<&str>)> = Vec::new();
        if policy.want_response_signed {
            required.push(("Response", ids.response_id.as_deref()));
        }
        if policy.want_assertions_signed {
            required.push(("Assertion", ids.assertion_id.as_deref()));
        }

        if required.is_empty() {
            // Callers that disable both flags still require at least one
            // verifiable level. Accept whichever level validates.
            let mut last_error = None;
            for (level, id) in [("Response", ids.response_id.as_deref()), ("Assertion", ids.assertion_id.as_deref())] {
                let Some(id) = id else {
                    last_error = Some(ServiceError::SamlError {
                        message: format!("SAML {level} has no ID attribute to anchor signature verification"),
                    });
                    continue;
                };
                match verify_document_targets(xml, idp_certificate, &[(level, id)]) {
                    Ok(()) => return Ok(()),
                    Err(e) => last_error = Some(e),
                }
            }
            return Err(last_error.unwrap_or_else(|| ServiceError::SamlError {
                message: "SAML response carries no signature to verify".into(),
            }));
        }

        let targets: Vec<(&str, &str)> = required
            .into_iter()
            .map(|(level, id)| {
                id.map(|id| (level, id)).ok_or_else(|| ServiceError::SamlError {
                    message: format!("SAML {level} has no ID attribute to anchor signature verification"),
                })
            })
            .collect::<Result<_, _>>()?;

        verify_document_targets(xml, idp_certificate, &targets)
    }

    fn verify_element(
        &self,
        xml: &str,
        element_id: &str,
        level: &str,
        idp_certificate: &[u8],
    ) -> Result<(), ServiceError> {
        verify_document_targets(xml, idp_certificate, &[(level, element_id)])
    }

    fn verify_redirect(
        &self,
        signed_query: &str,
        sig_alg: &str,
        signature: &[u8],
        idp_certificate: &[u8],
    ) -> Result<(), ServiceError> {
        verify_redirect_signature(signed_query, sig_alg, signature, idp_certificate)
    }
}

/// Verifies a SAML HTTP-Redirect detached signature over raw query octets.
///
/// The Redirect binding signs the URL-encoded parameters (not an XML document),
/// so this path cannot use `xml-sec`; it verifies the original octets directly
/// with `ring` against the IdP certificate's `SubjectPublicKeyInfo`.
pub fn verify_redirect_signature(
    signed_query: &str,
    sig_alg: &str,
    signature: &[u8],
    idp_certificate: &[u8],
) -> Result<(), ServiceError> {
    let algorithm: &'static dyn ring::signature::VerificationAlgorithm = match sig_alg {
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256" => &ring::signature::RSA_PKCS1_2048_8192_SHA256,
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha384" => &ring::signature::RSA_PKCS1_2048_8192_SHA384,
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512" => &ring::signature::RSA_PKCS1_2048_8192_SHA512,
        other => {
            return Err(ServiceError::SamlError {
                message: format!("Unsupported SAML redirect signature algorithm: {other}"),
            });
        }
    };
    let rsa_public_key_der = certificate_rsa_public_key_der(idp_certificate)?;
    ring::signature::UnparsedPublicKey::new(algorithm, rsa_public_key_der)
        .verify(signed_query.as_bytes(), signature)
        .map_err(|e| ServiceError::SamlError { message: format!("SAML redirect signature verification failed: {e}") })
}

/// Verifies that every `(level, id)` target is covered by a valid IdP signature.
fn verify_document_targets(xml: &str, idp_certificate: &[u8], targets: &[(&str, &str)]) -> Result<(), ServiceError> {
    let certificate_der = normalize_certificate(idp_certificate)?;
    let (spki_der, certificate_der) = split_certificate(&certificate_der)?;

    let provider = RustCryptoProvider;
    let policies = PolicyCompiler::new(PolicyProfile::SecureSaml, &provider, None)
        .and_then(|compiler| {
            compiler.compile(&PolicyCompileContext { external_resources: false, target_evidence: true })
        })
        .map_err(|e| ServiceError::SamlError { message: format!("SAML signature policy error: {e}") })?;
    let security = XmlSecurity::new(&policies, &provider)
        .map_err(|e| ServiceError::SamlError { message: format!("SAML signature engine init failed: {e}") })?;
    let document = security
        .parse_document(xml, Operation::Verify)
        .map_err(|e| ServiceError::SamlError { message: format!("SAML signature parsing failed: {e}") })?;

    let key = VerificationKey {
        algorithm: SignatureAlgorithm::RsaSha256,
        public_key_bytes: spki_der,
        certificate_der: Some(certificate_der),
        name: None,
    };

    for (level, id) in targets {
        verify_target(&security, &document, &key, id, level)?;
        tracing::info!(level, "SAML signature verified");
    }

    Ok(())
}

/// Returns the DER-encoded RSAPublicKey (`SEQUENCE { n, e }`) of a DER/PEM
/// X.509 certificate.
///
/// `ring`'s RSA verification parses the PKCS#1 `RSAPublicKey` structure
/// directly and does not unwrap a `SubjectPublicKeyInfo`, so the `BIT STRING`
/// payload inside the SPKI is extracted here. Used by the HTTP-Redirect
/// binding, whose detached signature covers the raw query octets rather than an
/// XML document.
fn certificate_rsa_public_key_der(certificate: &[u8]) -> Result<Vec<u8>, ServiceError> {
    let certificate_der = normalize_certificate(certificate)?;
    let certificate = x509_cert::Certificate::from_der(&certificate_der)
        .map_err(|e| ServiceError::SamlError { message: format!("Failed to parse IdP X.509 certificate: {e}") })?;
    let key_bits =
        certificate.tbs_certificate().subject_public_key_info().subject_public_key.as_bytes().ok_or_else(|| {
            ServiceError::SamlError { message: "IdP certificate public key is not a byte-aligned BIT STRING".into() }
        })?;
    Ok(key_bits.to_vec())
}

fn verify_target(
    security: &XmlSecurity<'_>,
    document: &XmlDocument,
    key: &VerificationKey,
    id: &str,
    level: &str,
) -> Result<(), ServiceError> {
    let target = document.with_view(|view| view.node_for_id(id, &[])).ok_or_else(|| ServiceError::SamlError {
        message: format!("SAML {level} ID '{id}' does not resolve to a unique element"),
    })?;

    let evidence = security
        .verifier()
        .and_then(|verifier| {
            verifier
                .key(key)
                .verify(document, &VerificationRequest { expected_targets: &[target], ..Default::default() })
        })
        .map_err(|e| ServiceError::SamlError { message: format!("SAML {level} signature verification failed: {e}") })?;

    let accepted = evidence
        .accepted(document)
        .map_err(|e| ServiceError::SamlError { message: format!("SAML {level} signature acceptance error: {e}") })?;
    if !accepted {
        return Err(ServiceError::SamlError {
            message: format!("SAML {level} is not covered by a valid IdP signature"),
        });
    }
    Ok(())
}

/// Accepts a DER certificate or a PEM-armoured certificate.
fn normalize_certificate(certificate: &[u8]) -> Result<Vec<u8>, ServiceError> {
    if !certificate.starts_with(b"-----BEGIN") {
        return Ok(certificate.to_vec());
    }
    let pem = std::str::from_utf8(certificate)
        .map_err(|e| ServiceError::SamlError { message: format!("Invalid UTF-8 in IdP certificate: {e}") })?;
    let base64_body: String =
        pem.lines().filter(|line| !line.trim_start().starts_with("-----")).collect::<Vec<_>>().join("");
    general_purpose::STANDARD
        .decode(base64_body)
        .map_err(|e| ServiceError::SamlError { message: format!("Invalid PEM certificate encoding: {e}") })
}

/// Returns `(SPKI DER, certificate DER)` from a DER certificate.
fn split_certificate(certificate_der: &[u8]) -> Result<(Vec<u8>, Vec<u8>), ServiceError> {
    let certificate = x509_cert::Certificate::from_der(certificate_der)
        .map_err(|e| ServiceError::SamlError { message: format!("Failed to parse IdP X.509 certificate: {e}") })?;
    let spki_der = certificate
        .tbs_certificate()
        .subject_public_key_info()
        .to_der()
        .map_err(|e| ServiceError::SamlError { message: format!("Failed to encode IdP certificate SPKI: {e}") })?;
    Ok((spki_der, certificate_der.to_vec()))
}
