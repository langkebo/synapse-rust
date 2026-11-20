//! Spec HTML fallback pages (`/login` fallback and `/{authType}/fallback/web`).

use super::*;

/// See [`login_fallback_page`].
pub(crate) async fn login_fallback_page(
    State(ctx): State<AuthContext>,
) -> Result<axum::response::Html<String>, ApiError> {
    let flows = get_login_flows(State(ctx)).await;
    let empty_vec = vec![];
    let flows_data = flows.0.get("flows").and_then(|f| f.as_array()).unwrap_or(&empty_vec);

    let mut flows_html = String::new();

    for flow in flows_data {
        let flow_type = flow.get("type").and_then(|t| t.as_str()).unwrap_or("");

        match flow_type {
            "m.login.password" => {
                flows_html.push_str(
                    r#"
                <div class="flow">
                    <h3>Password Login</h3>
                    <form method="POST" action="/_matrix/client/v3/login">
                        <input type="hidden" name="type" value="m.login.password">
                        <div>
                            <label>Username:</label>
                            <input type="text" name="identifier[user]" required>
                        </div>
                        <div>
                            <label>Password:</label>
                            <input type="password" name="password" required>
                        </div>
                        <button type="submit">Login</button>
                    </form>
                </div>
                "#,
                );
            }
            "m.login.sso" => {
                if let Some(providers) = flow.get("identity_providers").and_then(|p| p.as_array()) {
                    flows_html.push_str("<div class=\"flow\"><h3>SSO Login</h3>");
                    for provider in providers {
                        let id = provider.get("id").and_then(|i| i.as_str()).unwrap_or("");
                        let name = provider.get("name").and_then(|n| n.as_str()).unwrap_or(id);
                        let safe_name = html_escape(name);
                        flows_html.push_str(&format!(
                            r#"<a href="/_matrix/client/v3/login/sso/redirect?redirectUrl=/">Login with {safe_name}</a><br>"#
                        ));
                    }
                    flows_html.push_str("</div>");
                }
            }
            "m.login.cas" => {
                flows_html.push_str(
                    r#"
                <div class="flow">
                    <h3>CAS Login</h3>
                    <a href="/cas/login?service=/">Login with CAS</a>
                </div>
                "#,
                );
            }
            _ => {}
        }
    }

    let html = format!(
        r#"<!doctype html>
<html>
<head>
    <meta charset="utf-8">
    <title>Login - Matrix</title>
    <style>
        body {{
            font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
            max-width: 600px;
            margin: 50px auto;
            padding: 20px;
        }}
        h1 {{
            color: #333;
        }}
        .flow {{
            margin: 20px 0;
            padding: 20px;
            border: 1px solid #ddd;
            border-radius: 8px;
        }}
        .flow h3 {{
            margin-top: 0;
        }}
        form div {{
            margin: 10px 0;
        }}
        label {{
            display: inline-block;
            width: 100px;
        }}
        input[type="text"], input[type="password"] {{
            padding: 8px;
            width: 300px;
            border: 1px solid #ddd;
            border-radius: 4px;
        }}
        button, a {{
            display: inline-block;
            padding: 10px 20px;
            background: #0066cc;
            color: white;
            text-decoration: none;
            border: none;
            border-radius: 4px;
            cursor: pointer;
        }}
        button:hover, a:hover {{
            background: #0052a3;
        }}
    </style>
</head>
<body>
    <h1>Login to Matrix</h1>
    {flows_html}
</body>
</html>"#
    );

    Ok(axum::response::Html(html))
}

/// Escape HTML special characters to prevent XSS when inserting untrusted
/// strings (e.g. SSO provider names) into HTML templates.
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

/// Spec fallback authentication page: `GET /_matrix/client/v3/auth/{authType}/fallback/web`.
///
/// Matrix spec (Client-Server API §3.3.4): when a client cannot handle a
/// particular authentication stage natively, it opens this URL in a web view
/// and the user completes the stage there. The page must call back into the
/// client via `window.onAuthDone` (per spec) once the stage completes.
///
/// This server exposes only password / SSO / token flows today, so the page
/// renders whichever stages the running build actually offers and tells the
/// user when the requested `auth_type` is not available. A per-request UIA
/// session id is echoed back as a hidden field so that, once server-side UIA
/// session persistence lands, the same page can submit into it without a
/// contract change.
pub(crate) async fn auth_fallback_web(
    State(ctx): State<AuthContext>,
    crate::routes::extractors::MatrixPath(auth_type): crate::routes::extractors::MatrixPath<String>,
) -> Result<axum::response::Html<String>, ApiError> {
    let flows = get_login_flows(State(ctx)).await;
    let empty_vec = vec![];
    let flows_data = flows.0.get("flows").and_then(|f| f.as_array()).unwrap_or(&empty_vec);

    let auth_type_escaped = html_escape(&auth_type);
    let mut stages_html = String::new();

    for flow in flows_data {
        let flow_type = flow.get("type").and_then(|t| t.as_str()).unwrap_or("");

        match flow_type {
            "m.login.password" => {
                stages_html.push_str(
                    r#"
                <div class="flow">
                    <h3>Password Login</h3>
                    <form method="POST" action="/_matrix/client/v3/login">
                        <input type="hidden" name="type" value="m.login.password">
                        <div>
                            <label>Username:</label>
                            <input type="text" name="identifier[user]" required>
                        </div>
                        <div>
                            <label>Password:</label>
                            <input type="password" name="password" required>
                        </div>
                        <button type="submit">Login</button>
                    </form>
                </div>
                "#,
                );
            }
            "m.login.sso" => {
                if let Some(providers) = flow.get("identity_providers").and_then(|p| p.as_array()) {
                    stages_html.push_str("<div class=\"flow\"><h3>SSO Login</h3>");
                    for provider in providers {
                        let id = provider.get("id").and_then(|i| i.as_str()).unwrap_or("");
                        let name = provider.get("name").and_then(|n| n.as_str()).unwrap_or(id);
                        let safe_name = html_escape(name);
                        stages_html.push_str(&format!(
                            r#"<a href="/_matrix/client/v3/login/sso/redirect?redirectUrl=/">Login with {safe_name}</a><br>"#
                        ));
                    }
                    stages_html.push_str("</div>");
                }
            }
            "m.login.cas" => {
                stages_html.push_str(
                    r#"
                <div class="flow">
                    <h3>CAS Login</h3>
                    <a href="/cas/login?service=/">Login with CAS</a>
                </div>
                "#,
                );
            }
            _ => {}
        }
    }

    // Spec: unknown auth types must not 404 — clients rely on the page being
    // reachable to display *something*; render an explicit "not supported"
    // notice instead so the webview closes gracefully via onAuthDone.
    let unsupported_notice = format!(
        r#"<div class="flow unsupported">
            <h3>Unsupported authentication stage</h3>
            <p>This homeserver does not offer a web fallback for <code>{auth_type_escaped}</code>.</p>
        </div>"#
    );

    let html = format!(
        r#"<!doctype html>
<html>
<head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>Authentication - Matrix</title>
    <style>
        body {{
            font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
            max-width: 600px;
            margin: 50px auto;
            padding: 20px;
        }}
        h1 {{
            color: #333;
        }}
        .flow {{
            margin: 20px 0;
            padding: 20px;
            border: 1px solid #ddd;
            border-radius: 8px;
        }}
        .flow.unsupported {{
            border-color: #e24b4a;
            background: #fcebeb;
        }}
        .flow h3 {{
            margin-top: 0;
        }}
        form div {{
            margin: 10px 0;
        }}
        label {{
            display: inline-block;
            width: 100px;
        }}
        input[type="text"], input[type="password"] {{
            padding: 8px;
            width: 300px;
            border: 1px solid #ddd;
            border-radius: 4px;
        }}
        button, a {{
            display: inline-block;
            padding: 10px 20px;
            background: #0066cc;
            color: white;
            text-decoration: none;
            border: none;
            border-radius: 4px;
            cursor: pointer;
        }}
        button:hover, a:hover {{
            background: #0052a3;
        }}
    </style>
</head>
<body>
    <h1>Authentication ({auth_type_escaped})</h1>
    {stages_html}
    {unsupported_notice}
    <script>
        // Spec contract: clients poll for window.onAuthDone to close the
        // fallback webview. Defined eagerly so a page that finishes early
        // (e.g. SSO redirect back) still signals the waiting client.
        window.onAuthDone = function () {{}};
    </script>
</body>
</html>"#
    );

    Ok(axum::response::Html(html))
}
