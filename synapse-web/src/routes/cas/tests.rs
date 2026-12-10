use super::*;

/// Test that `ServiceResponse::from` correctly converts CasRegisteredService.
#[test]
fn test_service_response_from_cas_registered_service() {
    let service = CasRegisteredService {
        id: 1,
        service_id: "test-service".to_string(),
        name: "Test Service".to_string(),
        description: Some("A test service".to_string()),
        service_url_pattern: "https://example.com/*".to_string(),
        allowed_attributes: serde_json::json!({}),
        allowed_proxy_callbacks: serde_json::json!({}),
        is_enabled: true,
        is_require_secure: false,
        is_single_logout: false,
        created_ts: 0,
        updated_ts: 0,
    };
    let response = ServiceResponse::from(service);
    assert_eq!(response.service_id, "test-service");
    assert_eq!(response.name, "Test Service");
    assert!(response.is_enabled);
}

/// 列表响应必须是 `{services: [...], total: n}`，而不是裸数组（附录 B M-02）。
#[test]
fn test_service_list_response_wraps_array() {
    let value =
        serde_json::to_value(ServiceListResponse { services: vec![], total: 0 }).expect("serialize list response");
    assert_eq!(value, serde_json::json!({ "services": [], "total": 0 }));
}

/// Test that `ServiceTicketQuery` deserialization works.
#[test]
fn test_service_ticket_query_deserialization() {
    let json = serde_json::json!({
        "service": "https://example.com",
        "renew": true
    });
    let query: ServiceTicketQuery = serde_json::from_value(json).unwrap();
    assert_eq!(query.service, "https://example.com");
    assert_eq!(query._renew, Some(true));
}

/// Test that `LogoutQuery` deserialization works.
#[test]
fn test_logout_query_deserialization() {
    let json = serde_json::json!({
        "service": "https://example.com/logout"
    });
    let query: LogoutQuery = serde_json::from_value(json).unwrap();
    assert_eq!(query.service, Some("https://example.com/logout".to_string()));
}

/// Test that `ValidateQuery` deserialization works.
#[test]
fn test_validate_query_deserialization() {
    let json = serde_json::json!({
        "service": "https://example.com",
        "ticket": "ST-12345"
    });
    let query: ValidateQuery = serde_json::from_value(json).unwrap();
    assert_eq!(query.service, "https://example.com");
    assert_eq!(query.ticket, "ST-12345");
}

/// Test that `RegisterServiceBody` deserialization works.
#[test]
fn test_register_service_body_deserialization() {
    let json = serde_json::json!({
        "service_id": "svc-1",
        "name": "My Service",
        "description": "A service",
        "service_url_pattern": "https://*.example.com/*",
        "require_secure": true,
        "single_logout": false
    });
    let body: RegisterServiceBody = serde_json::from_value(json).unwrap();
    assert_eq!(body.service_id, "svc-1");
    assert_eq!(body.name, "My Service");
    assert_eq!(body.require_secure, Some(true));
}

/// Test that `SetAttributeBody` deserialization works.
#[test]
fn test_set_attribute_body_deserialization() {
    let json = serde_json::json!({
        "attribute_name": "email",
        "attribute_value": "user@example.com"
    });
    let body: SetAttributeBody = serde_json::from_value(json).unwrap();
    assert_eq!(body.attribute_name, "email");
    assert_eq!(body.attribute_value, "user@example.com");
}

/// SEC-09: only same-origin paths may flow into `/login?service=…`.
#[test]
fn test_redirect_after_accepts_only_same_origin_paths() {
    // Local paths are the supported form.
    assert!(is_same_origin_path("/"));
    assert!(is_same_origin_path("/rooms/!abc:example.org?via=example.org"));
    assert!(is_same_origin_path("/home#/room/!abc:example.org"));

    // Absolute URLs, protocol-relative URLs and the `/\host` variant that
    // browsers normalise to `//host` are all open redirects.
    assert!(!is_same_origin_path("https://evil.example/steal"));
    assert!(!is_same_origin_path("http://evil.example"));
    assert!(!is_same_origin_path("//evil.example/steal"));
    assert!(!is_same_origin_path("/\\evil.example"));
    assert!(!is_same_origin_path("javascript:alert(1)"));

    // A bare host or an empty string is not a path either.
    assert!(!is_same_origin_path("evil.example"));
    assert!(!is_same_origin_path(""));

    // Control characters would let the value escape its query slot.
    assert!(!is_same_origin_path("/ok\r\nLocation: https://evil.example"));
    assert!(!is_same_origin_path("/ok\u{7f}"));
}

#[cfg(test)]
mod cas_login_tests {
    use super::*;

    #[test]
    fn matrix_cas_service_round_trips_redirect_after() {
        let service = matrix_cas_service("/");
        assert_eq!(service, "/_matrix/client/v3/login/sso/redirect/cas/callback?redirect_after=%2F");
        assert!(is_matrix_cas_service(&service));
    }

    #[test]
    fn rejects_foreign_service_urls() {
        assert!(!is_matrix_cas_service("https://evil.example/callback"));
        assert!(!is_matrix_cas_service("/other/path?redirect_after=%2F"));
        assert!(!is_matrix_cas_service("/_matrix/client/v3/login/sso/redirect/cas/callback?redirect_after=%2F%0D"));
    }

    #[test]
    fn append_ticket_respects_existing_query() {
        assert_eq!(append_ticket("/callback?redirect_after=%2F", "ST-1"), "/callback?redirect_after=%2F&ticket=ST-1");
        assert_eq!(append_ticket("/callback", "ST-1"), "/callback?ticket=ST-1");
    }

    #[test]
    fn build_client_redirect_appends_login_token() {
        assert_eq!(build_client_redirect("/", "tok"), "/?loginToken=tok");
        assert_eq!(build_client_redirect("/home?tab=a", "tok"), "/home?tab=a&loginToken=tok");
    }

    /// Task 4 regression: the login token must survive the redirect as a
    /// percent-encoded query value, never as raw text.
    #[test]
    fn build_client_redirect_encodes_token() {
        assert_eq!(build_client_redirect("/", "a b"), "/?loginToken=a%20b");
    }

    #[test]
    fn escape_html_escapes_dangerous_characters() {
        assert_eq!(escape_html(r#"<a href="x">&'"#), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;");
    }

    #[test]
    fn render_login_page_escapes_service_and_error() {
        let html = render_login_page(r#"/callback?redirect_after=%2F" onfocus="alert(1)"#, Some("<script>"));
        assert!(html.contains("name=\"service\""));
        assert!(!html.contains(r#"onfocus="alert(1)""#));
        assert!(!html.contains("<script>"));
        assert!(html.contains("/callback?redirect_after=%2F"));
    }

    #[test]
    fn render_login_page_has_no_inline_script() {
        let html = render_login_page("/callback?redirect_after=%2F", None);
        assert!(!html.contains("<script"));
        assert!(html.contains("method=\"post\""));
        assert!(html.contains("action=\"/_synapse/cas/login\""));
    }
}
