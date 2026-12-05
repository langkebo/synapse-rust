//! Shared test doubles for the SAML service test modules.
//!
//! Only compiled under `#[cfg(test)]`; production always uses the real
//! [`XmlSecSamlSignatureVerifier`](crate::saml_signature::XmlSecSamlSignatureVerifier).

use crate::error::ServiceError;

use super::{SamlSignaturePolicy, SamlSignatureVerifier};

/// Accepts every signature level. Used by tests that cover post-signature
/// business logic (field validation, identity resolution).
pub(super) struct AcceptingSignatureVerifier;

impl SamlSignatureVerifier for AcceptingSignatureVerifier {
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

/// Configurable stub for the SLO tests: each case only flips one rejection
/// reason, so a single struct replaces four near-identical implementations.
#[derive(Default)]
pub(super) struct StubVerifier {
    reject_element: bool,
    reject_redirect: bool,
    expect_certificate: Option<Vec<u8>>,
}

impl StubVerifier {
    pub(super) fn allow_all() -> Self {
        Self::default()
    }

    pub(super) fn reject_elements() -> Self {
        Self { reject_element: true, ..Self::default() }
    }

    pub(super) fn reject_redirects() -> Self {
        Self { reject_redirect: true, ..Self::default() }
    }

    pub(super) fn expecting_certificate(certificate: impl Into<Vec<u8>>) -> Self {
        Self { expect_certificate: Some(certificate.into()), ..Self::default() }
    }

    fn certificate_matches(&self, certificate: &[u8]) -> bool {
        self.expect_certificate.as_deref().is_none_or(|expected| expected == certificate)
    }
}

impl SamlSignatureVerifier for StubVerifier {
    fn verify(&self, _xml: &str, _idp_certificate: &[u8], _policy: SamlSignaturePolicy) -> Result<(), ServiceError> {
        Ok(())
    }

    fn verify_element(
        &self,
        _xml: &str,
        _element_id: &str,
        _level: &str,
        idp_certificate: &[u8],
    ) -> Result<(), ServiceError> {
        if self.reject_element {
            return Err(ServiceError::SamlError { message: "signature rejected by test stub".to_string() });
        }
        if self.certificate_matches(idp_certificate) {
            Ok(())
        } else {
            Err(ServiceError::SamlError { message: "certificate mismatch".to_string() })
        }
    }

    fn verify_redirect(
        &self,
        _signed_query: &str,
        _sig_alg: &str,
        _signature: &[u8],
        idp_certificate: &[u8],
    ) -> Result<(), ServiceError> {
        if self.reject_redirect {
            return Err(ServiceError::SamlError { message: "redirect signature rejected by test stub".to_string() });
        }
        if self.certificate_matches(idp_certificate) {
            Ok(())
        } else {
            Err(ServiceError::SamlError { message: "certificate mismatch".to_string() })
        }
    }
}
