//! SAML XML metadata/response parser (security-wire format).

use quick_xml::events::Event;
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::reader::NsReader;
use quick_xml::Reader;
use std::collections::HashMap;
use thiserror::Error;

/// SAML 2.0 protocol namespace (`samlp`).
pub const SAML_PROTOCOL_NAMESPACE: &[u8] = b"urn:oasis:names:tc:SAML:2.0:protocol";
/// SAML 2.0 assertion namespace (`saml`).
pub const SAML_ASSERTION_NAMESPACE: &[u8] = b"urn:oasis:names:tc:SAML:2.0:assertion";

#[derive(Debug, Error)]
/// Represents XmlParseError; see per-variant docs.
pub enum XmlParseError {
    #[error("XML parse error: {0}")]
    /// `Parse` variant.
    Parse(String),
    #[error("Missing required element: {0}")]
    /// `MissingElement` variant.
    MissingElement(String),
    #[error("Invalid XML structure: {0}")]
    /// `InvalidStructure` variant.
    InvalidStructure(String),
}

/// IDs of the two nodes a SAML `<Response>` can sign.
///
/// Required by the XML-DSig layer to pin verification to a specific element
/// (response-level signature) and to the assertion subtree that carries the
/// business attributes. Both are read with a namespace-aware parser, so a
/// foreign-namespace `<Assertion>`/`<Response>` is never selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamlResponseIds {
    /// `ID` attribute of the top-level `<Response>`.
    pub response_id: Option<String>,
    /// `ID` attribute of the single `<Assertion>` child.
    pub assertion_id: Option<String>,
}

/// Parses the assertion carried by a SAML `<Response>`.
///
/// The parser is namespace-aware and only descends into the single direct
/// `<Assertion>` child of the protocol `<Response>` root. Elements outside that
/// subtree (including a forged `<Assertion>` in a foreign namespace) are
/// ignored, which removes the structural part of XML Signature Wrapping.
pub fn parse_saml_response(xml: &str) -> Result<SamlAssertionData, XmlParseError> {
    Ok(scan_saml_response(xml)?.assertion)
}

/// Returns the `ID`s used to anchor XML-DSig verification of a SAML response.
pub fn parse_saml_response_ids(xml: &str) -> Result<SamlResponseIds, XmlParseError> {
    let scanned = scan_saml_response(xml)?;
    Ok(SamlResponseIds { response_id: scanned.response_id, assertion_id: scanned.assertion_id })
}

struct ScannedSamlResponse {
    response_id: Option<String>,
    assertion_id: Option<String>,
    assertion: SamlAssertionData,
}

fn resolved_namespace<'ns>(resolved: &ResolveResult<'ns>) -> Option<&'ns [u8]> {
    match resolved {
        ResolveResult::Bound(Namespace(ns)) => Some(ns),
        _ => None,
    }
}

fn scan_saml_response(xml: &str) -> Result<ScannedSamlResponse, XmlParseError> {
    let mut reader = NsReader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut response_id: Option<String> = None;
    let mut assertion_id: Option<String> = None;
    let mut assertion_count = 0usize;
    let mut depth: usize = 0;
    let mut assertion_depth: Option<usize> = None;

    let mut name_id = String::new();
    let mut issuer = String::new();
    let mut attributes: HashMap<String, Vec<String>> = HashMap::new();
    let mut session_index = None;
    let mut current_attr_name = String::new();
    let mut in_name_id = false;
    let mut in_issuer = false;
    let mut in_attr_value = false;
    let mut buf = Vec::new();

    loop {
        let (resolved, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|e| XmlParseError::Parse(format!("Error parsing XML: {e:?}")))?;
        let namespace = resolved_namespace(&resolved);

        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_start = matches!(&event, Event::Start(_));
                let local = e.local_name();
                let local = local.as_ref();
                let in_assertion = assertion_depth.is_some();

                if depth == 0 {
                    if local != b"Response" || namespace != Some(SAML_PROTOCOL_NAMESPACE) {
                        return Err(XmlParseError::InvalidStructure(
                            "root element must be a SAML protocol Response".to_string(),
                        ));
                    }
                    response_id = attribute_value(e, b"ID");
                } else if depth == 1 && local == b"Assertion" && namespace == Some(SAML_ASSERTION_NAMESPACE) {
                    assertion_count += 1;
                    if assertion_count > 1 {
                        return Err(XmlParseError::InvalidStructure("expected exactly one SAML Assertion".to_string()));
                    }
                    assertion_id = attribute_value(e, b"ID");
                    if is_start {
                        assertion_depth = Some(depth);
                    }
                } else if in_assertion {
                    if local == b"Assertion" {
                        return Err(XmlParseError::InvalidStructure(
                            "nested SAML Assertion is not allowed".to_string(),
                        ));
                    }
                    if namespace == Some(SAML_ASSERTION_NAMESPACE) {
                        match local {
                            b"NameID" => in_name_id = true,
                            b"Issuer" => in_issuer = true,
                            b"Attribute" => {
                                if let Some(name) = attribute_value(e, b"Name") {
                                    current_attr_name = name;
                                }
                            }
                            b"AttributeValue" => in_attr_value = true,
                            b"AuthnStatement" => {
                                session_index = attribute_value(e, b"SessionIndex");
                            }
                            _ => {}
                        }
                    }
                }

                if is_start {
                    depth += 1;
                }
            }
            Event::Text(ref e) => {
                if assertion_depth.is_some() {
                    let text = e.xml10_content().unwrap_or_default().to_string();
                    if in_name_id {
                        name_id = text;
                        in_name_id = false;
                    } else if in_issuer {
                        if issuer.is_empty() {
                            issuer = text;
                        }
                        in_issuer = false;
                    } else if in_attr_value && !current_attr_name.is_empty() {
                        attributes.entry(current_attr_name.clone()).or_default().push(text);
                    }
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if assertion_depth == Some(depth) {
                    assertion_depth = None;
                }
                let local = e.local_name();
                match local.as_ref() {
                    b"NameID" => in_name_id = false,
                    b"Issuer" => in_issuer = false,
                    b"AttributeValue" => {
                        in_attr_value = false;
                        current_attr_name.clear();
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }

    if depth == 0 && response_id.is_none() && assertion_count == 0 {
        return Err(XmlParseError::MissingElement("Response".to_string()));
    }
    if assertion_count == 0 {
        return Err(XmlParseError::MissingElement("Assertion".to_string()));
    }
    if name_id.is_empty() {
        return Err(XmlParseError::MissingElement("NameID".to_string()));
    }

    Ok(ScannedSamlResponse {
        response_id,
        assertion_id,
        assertion: SamlAssertionData { name_id, issuer, attributes, session_index },
    })
}

/// Non-signature fields of a SAML `<LogoutResponse>`.
///
/// Parsed with a namespace-aware reader: the root must be a protocol
/// `LogoutResponse`, while `Issuer`/`NameID` are only accepted from the
/// assertion namespace and `Status`/`StatusCode` from the protocol namespace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SamlLogoutResponseData {
    /// `ID` attribute of the root element.
    pub id: Option<String>,
    /// Assertion-namespace `Issuer` text.
    pub issuer: Option<String>,
    /// `Value` of the protocol `StatusCode`.
    pub status_code: Option<String>,
    /// `InResponseTo` attribute of the root element.
    pub in_response_to: Option<String>,
    /// `Destination` attribute of the root element.
    pub destination: Option<String>,
    /// Assertion-namespace `NameID` (IdP-initiated logout).
    pub name_id: Option<String>,
}

/// Parses a SAML `<LogoutResponse>` using namespace-aware element matching.
pub fn parse_saml_logout_response(xml: &str) -> Result<SamlLogoutResponseData, XmlParseError> {
    let mut reader = NsReader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut out = SamlLogoutResponseData::default();
    let mut depth: usize = 0;
    let mut status_depth: Option<usize> = None;
    let mut in_issuer = false;
    let mut in_name_id = false;
    let mut seen_root = false;
    let mut buf = Vec::new();

    loop {
        let (resolved, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|e| XmlParseError::Parse(format!("Error parsing XML: {e:?}")))?;
        let namespace = resolved_namespace(&resolved);

        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_start = matches!(&event, Event::Start(_));
                let local = e.local_name();

                if depth == 0 {
                    if local.as_ref() != b"LogoutResponse" || namespace != Some(SAML_PROTOCOL_NAMESPACE) {
                        return Err(XmlParseError::InvalidStructure(
                            "root element must be a SAML protocol LogoutResponse".to_string(),
                        ));
                    }
                    seen_root = true;
                    out.id = attribute_value(e, b"ID");
                    out.in_response_to = attribute_value(e, b"InResponseTo");
                    out.destination = attribute_value(e, b"Destination");
                } else if depth == 1 {
                    if namespace == Some(SAML_ASSERTION_NAMESPACE) {
                        match local.as_ref() {
                            b"Issuer" => in_issuer = true,
                            b"NameID" => in_name_id = true,
                            _ => {}
                        }
                    } else if namespace == Some(SAML_PROTOCOL_NAMESPACE) && local.as_ref() == b"Status" && is_start {
                        status_depth = Some(depth);
                    }
                } else if status_depth.is_some()
                    && namespace == Some(SAML_PROTOCOL_NAMESPACE)
                    && local.as_ref() == b"StatusCode"
                    && out.status_code.is_none()
                {
                    out.status_code = attribute_value(e, b"Value");
                }

                if is_start {
                    depth += 1;
                }
            }
            Event::Text(ref e) => {
                let text = e.xml10_content().unwrap_or_default().to_string();
                if in_issuer {
                    if out.issuer.is_none() {
                        out.issuer = Some(text);
                    }
                    in_issuer = false;
                } else if in_name_id {
                    if out.name_id.is_none() {
                        out.name_id = Some(text);
                    }
                    in_name_id = false;
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if status_depth == Some(depth) {
                    status_depth = None;
                }
                match e.local_name().as_ref() {
                    b"Issuer" => in_issuer = false,
                    b"NameID" => in_name_id = false,
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }

    if !seen_root {
        return Err(XmlParseError::MissingElement("LogoutResponse".to_string()));
    }
    Ok(out)
}

/// Parses saml metadata.
pub fn parse_saml_metadata(xml: &str) -> Result<SamlMetadataParsed, XmlParseError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut entity_id = String::new();
    let mut sso_url = String::new();
    let mut slo_url = None;
    let mut certificate = String::new();

    let mut in_x509_cert = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e)) => {
                let name = e.name();
                let local_name = name.local_name();
                let name_str = String::from_utf8_lossy(local_name.as_ref());

                match name_str.as_ref() {
                    "EntityDescriptor" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"entityID" {
                                entity_id = String::from_utf8_lossy(&attr.value).to_string();
                            }
                        }
                    }
                    "SingleSignOnService" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"Location" {
                                sso_url = String::from_utf8_lossy(&attr.value).to_string();
                            }
                        }
                    }
                    "SingleLogoutService" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"Location" {
                                slo_url = Some(String::from_utf8_lossy(&attr.value).to_string());
                            }
                        }
                    }
                    "X509Certificate" => {
                        in_x509_cert = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) => {
                if in_x509_cert {
                    certificate = e.xml10_content().unwrap_or_default().to_string();
                    in_x509_cert = false;
                }
            }
            Ok(Event::End(ref e)) => {
                let name = e.name();
                let local_name = name.local_name();
                let name_str = String::from_utf8_lossy(local_name.as_ref());

                if name_str == "X509Certificate" {
                    in_x509_cert = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(XmlParseError::Parse(format!("Error parsing XML: {e:?}")));
            }
            _ => {}
        }
        buf.clear();
    }

    if entity_id.is_empty() || sso_url.is_empty() {
        return Err(XmlParseError::MissingElement("entityID or SSO URL".to_string()));
    }

    Ok(SamlMetadataParsed { entity_id, sso_url, slo_url, certificate })
}

/// Reads a (namespace-agnostic) attribute value from a start/empty element.
fn attribute_value(element: &quick_xml::events::BytesStart<'_>, name: &[u8]) -> Option<String> {
    element
        .attributes()
        .flatten()
        .find(|attr| attr.key.local_name().as_ref() == name)
        .map(|attr| String::from_utf8_lossy(&attr.value).to_string())
}

/// Parses the non-signature envelope fields of a SAML `<Response>` /
/// `<LogoutResponse>`.
///
/// This replaces ad-hoc string/regex scanning with a real XML reader, so
/// attribute lookup is name-based (order/whitespace independent), element
/// nesting is respected, and XML entity references are handled by the parser
/// rather than matched as raw text.
pub fn parse_saml_response_envelope(xml: &str) -> Result<SamlResponseEnvelope, XmlParseError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut envelope = SamlResponseEnvelope::default();
    let mut response_seen = false;
    let mut in_audience = false;
    let mut in_issuer = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let name = e.name();
                let local_name = name.local_name();
                let name_str = String::from_utf8_lossy(local_name.as_ref()).to_string();
                collect_element_attributes(e, &name_str, &mut envelope, &mut response_seen);
                match name_str.as_str() {
                    "Audience" => in_audience = true,
                    // Only the first issuer that follows the top-level <Response>
                    // start tag is the response issuer (matches SAML shape).
                    "Issuer" if response_seen && envelope.response_issuer.is_none() => in_issuer = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                // Self-closing elements carry attributes but no text content.
                let name = e.name();
                let local_name = name.local_name();
                let name_str = String::from_utf8_lossy(local_name.as_ref()).to_string();
                collect_element_attributes(e, &name_str, &mut envelope, &mut response_seen);
            }
            Ok(Event::Text(ref e)) => {
                let text = e.xml10_content().unwrap_or_default().to_string();
                if in_audience {
                    envelope.audiences.push(text);
                } else if in_issuer && envelope.response_issuer.is_none() {
                    envelope.response_issuer = Some(text);
                }
            }
            Ok(Event::End(ref e)) => {
                let name = e.name();
                let local_name = name.local_name();
                match String::from_utf8_lossy(local_name.as_ref()).as_ref() {
                    "Audience" => in_audience = false,
                    "Issuer" => in_issuer = false,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(XmlParseError::Parse(format!("Error parsing XML: {e:?}")));
            }
            _ => {}
        }
        buf.clear();
    }

    Ok(envelope)
}

fn collect_element_attributes(
    element: &quick_xml::events::BytesStart<'_>,
    local_name: &str,
    envelope: &mut SamlResponseEnvelope,
    response_seen: &mut bool,
) {
    // `InResponseTo` is carried by both <Response> and <LogoutResponse>.
    if local_name == "Response" || local_name == "LogoutResponse" {
        if local_name == "Response" {
            *response_seen = true;
        }
        if envelope.in_response_to.is_none() {
            envelope.in_response_to = attribute_value(element, b"InResponseTo");
        }
        if local_name == "Response" && envelope.destination.is_none() {
            envelope.destination = attribute_value(element, b"Destination");
        }
    }

    if local_name == "StatusCode" {
        if let Some(value) = attribute_value(element, b"Value") {
            envelope.status_codes.push(value);
        }
    }

    if local_name == "SubjectConfirmationData" {
        if let Some(recipient) = attribute_value(element, b"Recipient") {
            envelope.subject_confirmation_recipients.push(recipient);
        }
    }

    if let Some(not_before) = attribute_value(element, b"NotBefore") {
        envelope.not_before.push(not_before);
    }
    if let Some(not_on_or_after) = attribute_value(element, b"NotOnOrAfter") {
        envelope.not_on_or_after.push(not_on_or_after);
    }
}

#[derive(Debug, Clone)]
/// Represents SamlAssertionData.
pub struct SamlAssertionData {
    /// `name_id` field.
    pub name_id: String,
    /// `issuer` field.
    pub issuer: String,
    /// `attributes` field.
    pub attributes: HashMap<String, Vec<String>>,
    /// `session_index` field.
    pub session_index: Option<String>,
}

#[derive(Debug, Clone)]
/// Represents SamlMetadataParsed.
pub struct SamlMetadataParsed {
    /// `entity_id` field.
    pub entity_id: String,
    /// `sso_url` field.
    pub sso_url: String,
    /// `slo_url` field.
    pub slo_url: Option<String>,
    /// `certificate` field.
    pub certificate: String,
}

/// Non-signature fields of a SAML `<Response>` / `<LogoutResponse>` envelope.
///
/// Produced by [`parse_saml_response_envelope`]. The XMLDSig signature block is
/// intentionally out of scope here; it is validated separately by the
/// signature layer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SamlResponseEnvelope {
    /// `InResponseTo` of `<Response>` or `<LogoutResponse>`.
    pub in_response_to: Option<String>,
    /// `Destination` of `<Response>`.
    pub destination: Option<String>,
    /// All `NotBefore` attribute values (e.g. `<Conditions>` / `<SubjectConfirmationData>`).
    pub not_before: Vec<String>,
    /// All `NotOnOrAfter` attribute values.
    pub not_on_or_after: Vec<String>,
    /// All `StatusCode` `Value` attribute values.
    pub status_codes: Vec<String>,
    /// All `<Audience>` text contents.
    pub audiences: Vec<String>,
    /// All `<SubjectConfirmationData>` `Recipient` attribute values.
    pub subject_confirmation_recipients: Vec<String>,
    /// The first `<Issuer>` following the top-level `<Response>` start tag.
    pub response_issuer: Option<String>,
}

#[cfg(test)]
mod tests;
