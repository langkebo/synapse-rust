use super::*;

#[test]
fn test_parse_saml_response() {
    let xml = r#"
    <samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol">
        <saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">
            <saml:Issuer>https://idp.example.com</saml:Issuer>
            <saml:Subject>
                <saml:NameID>user@example.com</saml:NameID>
            </saml:Subject>
            <saml:AttributeStatement>
                <saml:Attribute Name="email">
                    <saml:AttributeValue>user@example.com</saml:AttributeValue>
                </saml:Attribute>
            </saml:AttributeStatement>
            <saml:AuthnStatement SessionIndex="session123"/>
        </saml:Assertion>
    </samlp:Response>
    "#;

    let result = parse_saml_response(xml).unwrap();
    assert_eq!(result.name_id, "user@example.com");
    assert_eq!(result.issuer, "https://idp.example.com");
    assert_eq!(result.session_index, Some("session123".to_string()));
}

#[test]
fn test_parse_saml_metadata() {
    let xml = r#"
    <md:EntityDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata" entityID="https://idp.example.com">
        <md:IDPSSODescriptor>
            <md:SingleSignOnService Location="https://idp.example.com/sso"/>
            <md:SingleLogoutService Location="https://idp.example.com/slo"/>
            <md:KeyDescriptor>
                <ds:X509Certificate>MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA</ds:X509Certificate>
            </md:KeyDescriptor>
        </md:IDPSSODescriptor>
    </md:EntityDescriptor>
    "#;

    let result = parse_saml_metadata(xml).unwrap();
    assert_eq!(result.entity_id, "https://idp.example.com");
    assert_eq!(result.sso_url, "https://idp.example.com/sso");
    assert_eq!(result.slo_url, Some("https://idp.example.com/slo".to_string()));
}

#[test]
fn test_parse_saml_response_missing_name_id() {
    let xml = r#"
    <samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol">
        <saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">
            <saml:Issuer>https://idp.example.com</saml:Issuer>
        </saml:Assertion>
    </samlp:Response>
    "#;

    let result = parse_saml_response(xml);
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), XmlParseError::MissingElement(_)));
}

#[test]
fn test_parse_saml_response_multiple_attributes() {
    let xml = r#"
    <samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol">
        <saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">
            <saml:Issuer>https://idp.example.com</saml:Issuer>
            <saml:Subject>
                <saml:NameID>user@example.com</saml:NameID>
            </saml:Subject>
            <saml:AttributeStatement>
                <saml:Attribute Name="email">
                    <saml:AttributeValue>user@example.com</saml:AttributeValue>
                </saml:Attribute>
                <saml:Attribute Name="groups">
                    <saml:AttributeValue>admin</saml:AttributeValue>
                </saml:Attribute>
            </saml:AttributeStatement>
        </saml:Assertion>
    </samlp:Response>
    "#;

    let result = parse_saml_response(xml).unwrap();
    assert_eq!(result.name_id, "user@example.com");
    assert_eq!(result.issuer, "https://idp.example.com");
    assert_eq!(result.attributes.get("email").unwrap(), &vec!["user@example.com".to_string()]);
    assert_eq!(result.attributes.get("groups").unwrap(), &vec!["admin".to_string()]);
}

#[test]
fn test_parse_saml_response_no_session_index() {
    let xml = r#"
    <samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol">
        <saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">
            <saml:Issuer>https://idp.example.com</saml:Issuer>
            <saml:Subject>
                <saml:NameID>user@example.com</saml:NameID>
            </saml:Subject>
            <saml:AuthnStatement/>
        </saml:Assertion>
    </samlp:Response>
    "#;

    let result = parse_saml_response(xml).unwrap();
    assert_eq!(result.name_id, "user@example.com");
    assert_eq!(result.session_index, None);
}

#[test]
fn test_parse_saml_response_no_issuer() {
    let xml = r#"
    <samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol">
        <saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">
            <saml:Subject>
                <saml:NameID>user@example.com</saml:NameID>
            </saml:Subject>
        </saml:Assertion>
    </samlp:Response>
    "#;

    let result = parse_saml_response(xml).unwrap();
    assert_eq!(result.name_id, "user@example.com");
    assert_eq!(result.issuer, "");
}

#[test]
fn test_parse_saml_metadata_missing_entity_id() {
    let xml = r#"
    <md:EntityDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata">
        <md:IDPSSODescriptor>
            <md:SingleSignOnService Location="https://idp.example.com/sso"/>
        </md:IDPSSODescriptor>
    </md:EntityDescriptor>
    "#;

    let result = parse_saml_metadata(xml);
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), XmlParseError::MissingElement(_)));
}

#[test]
fn test_parse_saml_metadata_missing_sso_url() {
    let xml = r#"
    <md:EntityDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata" entityID="https://idp.example.com">
        <md:IDPSSODescriptor>
        </md:IDPSSODescriptor>
    </md:EntityDescriptor>
    "#;

    let result = parse_saml_metadata(xml);
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), XmlParseError::MissingElement(_)));
}

#[test]
fn test_parse_saml_metadata_no_slo_url() {
    let xml = r#"
    <md:EntityDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata" entityID="https://idp.example.com">
        <md:IDPSSODescriptor>
            <md:SingleSignOnService Location="https://idp.example.com/sso"/>
        </md:IDPSSODescriptor>
    </md:EntityDescriptor>
    "#;

    let result = parse_saml_metadata(xml).unwrap();
    assert_eq!(result.entity_id, "https://idp.example.com");
    assert_eq!(result.sso_url, "https://idp.example.com/sso");
    assert_eq!(result.slo_url, None);
}

#[test]
fn test_parse_saml_metadata_no_certificate() {
    let xml = r#"
    <md:EntityDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata" entityID="https://idp.example.com">
        <md:IDPSSODescriptor>
            <md:SingleSignOnService Location="https://idp.example.com/sso"/>
        </md:IDPSSODescriptor>
    </md:EntityDescriptor>
    "#;

    let result = parse_saml_metadata(xml).unwrap();
    assert_eq!(result.certificate, "");
}

#[test]
fn test_parse_saml_response_empty_input() {
    let result = parse_saml_response("");
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), XmlParseError::MissingElement(_)));
}

#[test]
fn test_parse_saml_metadata_empty_input() {
    let result = parse_saml_metadata("");
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), XmlParseError::MissingElement(_)));
}

#[test]
fn test_parse_saml_response_envelope_full() {
    let xml = r#"
    <samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol"
                    InResponseTo="id_123" Destination="https://sp.example.com/acs">
        <saml:Issuer xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">https://idp.example.com</saml:Issuer>
        <samlp:Status>
            <samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/>
        </samlp:Status>
        <saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">
            <saml:Issuer>https://idp.example.com</saml:Issuer>
            <saml:Conditions NotBefore="2026-01-01T00:00:00Z" NotOnOrAfter="2026-01-01T00:05:00Z">
                <saml:AudienceRestriction>
                    <saml:Audience>https://sp.example.com</saml:Audience>
                </saml:AudienceRestriction>
            </saml:Conditions>
            <saml:Subject>
                <saml:SubjectConfirmation>
                    <saml:SubjectConfirmationData Recipient="https://sp.example.com/acs"
                                                  NotOnOrAfter="2026-01-01T00:05:00Z"/>
                </saml:SubjectConfirmation>
            </saml:Subject>
        </saml:Assertion>
    </samlp:Response>
    "#;

    let env = parse_saml_response_envelope(xml).unwrap();
    assert_eq!(env.in_response_to, Some("id_123".to_string()));
    assert_eq!(env.destination, Some("https://sp.example.com/acs".to_string()));
    assert_eq!(env.status_codes, vec!["urn:oasis:names:tc:SAML:2.0:status:Success".to_string()]);
    assert_eq!(env.audiences, vec!["https://sp.example.com".to_string()]);
    assert_eq!(env.subject_confirmation_recipients, vec!["https://sp.example.com/acs".to_string()]);
    // First issuer after <Response> is the response issuer, not the assertion issuer.
    assert_eq!(env.response_issuer, Some("https://idp.example.com".to_string()));
    assert!(env.not_before.contains(&"2026-01-01T00:00:00Z".to_string()));
    assert!(env.not_on_or_after.contains(&"2026-01-01T00:05:00Z".to_string()));
}

#[test]
fn test_parse_saml_response_envelope_logout_response() {
    let xml = r#"
    <samlp:LogoutResponse xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" InResponseTo="id_logout">
        <samlp:Status>
            <samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/>
        </samlp:Status>
    </samlp:LogoutResponse>
    "#;

    let env = parse_saml_response_envelope(xml).unwrap();
    assert_eq!(env.in_response_to, Some("id_logout".to_string()));
    assert_eq!(env.destination, None);
    assert_eq!(env.status_codes, vec!["urn:oasis:names:tc:SAML:2.0:status:Success".to_string()]);
}

#[test]
fn test_parse_saml_response_envelope_attribute_order_independent() {
    // Attributes in a different order / with different whitespace must parse identically.
    let xml = r#"<samlp:Response
         Destination="https://sp.example.com/acs"
         InResponseTo="id_456"></samlp:Response>"#;

    let env = parse_saml_response_envelope(xml).unwrap();
    assert_eq!(env.in_response_to, Some("id_456".to_string()));
    assert_eq!(env.destination, Some("https://sp.example.com/acs".to_string()));
}

#[test]
fn test_parse_saml_response_envelope_empty_input() {
    let env = parse_saml_response_envelope("").unwrap();
    assert_eq!(env, SamlResponseEnvelope::default());
}
