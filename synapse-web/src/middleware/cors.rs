use super::{
    cors_origins_regex, get_allowed_origins, is_dev_mode, is_local_bind_address, is_localhost_bind, is_origin_allowed,
    same_origin, set_config_allowed_origins_once,
};
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode};
use axum::response::Response;
use tracing::info;

/// The `CorsSecurityReport` struct.
#[derive(Debug, Clone)]
pub struct CorsSecurityReport {
    /// The `is_development_mode` field.
    pub is_development_mode: bool,
    /// The `is_localhost_bind` field.
    pub is_localhost_bind: bool,
    /// The `allows_any_origin` field.
    pub allows_any_origin: bool,
    /// The `allowed_origins` field.
    pub allowed_origins: Vec<String>,
    /// The `has_pattern` field.
    pub has_pattern: bool,
    /// The `warnings` field.
    pub warnings: Vec<String>,
    /// The `errors` field.
    pub errors: Vec<String>,
}

impl CorsSecurityReport {
    /// Returns `true` if this report contains errors or warnings.
    pub fn has_issues(&self) -> bool {
        !self.errors.is_empty() || !self.warnings.is_empty()
    }
}

/// See [`set_config_allowed_origins`].
pub fn set_config_allowed_origins(origins: Vec<String>) {
    set_config_allowed_origins_once(origins);
}

/// See [`check_cors_security`].
pub fn check_cors_security() -> CorsSecurityReport {
    let is_dev = is_dev_mode();
    let allowed_origins = get_allowed_origins();
    let allows_any_origin = allowed_origins.iter().any(|o| o == "*");
    let has_pattern = cors_origins_regex().is_some();

    let mut warnings = Vec::new();
    let mut errors = Vec::new();

    if is_dev {
        if is_localhost_bind() {
            warnings
                .push("⚠️  DEVELOPMENT MODE ENABLED - CORS allows all origins. DO NOT use in production!".to_string());
        } else {
            warnings.push(
                "⚠️  DEVELOPMENT MODE on non-localhost address - permissive CORS is DISABLED. \
                 Only same-origin requests will be allowed. \
                 Bind to 127.0.0.1/localhost to enable permissive CORS in development."
                    .to_string(),
            );
        }
    }

    if !is_dev && allows_any_origin {
        errors.push(
            "🚨 SECURITY ERROR: Production environment cannot use '*' as CORS origin. \
             Please configure ALLOWED_ORIGINS environment variable with specific domains."
                .to_string(),
        );
    }

    if !is_dev && allowed_origins.is_empty() && !has_pattern {
        errors.push(
            "🚨 SECURITY ERROR: No CORS origins configured in production. \
             Configure `cors.allowed_origins` in homeserver.yaml, \
             or set the ALLOWED_ORIGINS / CORS_ORIGIN_PATTERN environment variable."
                .to_string(),
        );
    }

    if !is_dev && allows_any_origin {
        warnings.push(
            "⚠️  CORS wildcard origin detected in production configuration. \
             This is a security risk and may expose your server to CSRF attacks."
                .to_string(),
        );
    }

    CorsSecurityReport {
        is_development_mode: is_dev,
        is_localhost_bind: is_localhost_bind(),
        allows_any_origin,
        allowed_origins,
        has_pattern,
        warnings,
        errors,
    }
}

/// See [`log_cors_security_report`].
pub fn log_cors_security_report(report: &CorsSecurityReport) {
    let mode = if report.is_development_mode { "DEVELOPMENT" } else { "PRODUCTION" };
    info!("CORS Security Configuration Check: mode={}", mode);

    if report.is_development_mode {
        if report.is_localhost_bind {
            info!("Development mode is ACTIVE — all CORS origins are permitted (NOT SAFE FOR PRODUCTION)");
        } else {
            info!("Non-localhost bind address detected — permissive CORS is DISABLED for non-localhost");
        }
    }

    if report.allows_any_origin {
        info!("CORS Origin: * (ANY ORIGIN)");
    } else if report.has_pattern {
        info!("CORS Origin: Pattern-based matching");
    } else if report.allowed_origins.is_empty() {
        info!("CORS Origin: NOT CONFIGURED");
    } else {
        info!("CORS Origins: {:?}", report.allowed_origins);
    }

    for error in &report.errors {
        tracing::error!("{}", error);
    }
    for warning in &report.warnings {
        tracing::warn!("{}", warning);
    }

    if !report.has_issues() {
        info!("CORS configuration looks secure");
    }
}

/// See [`validate_cors_config_for_production`].
pub fn validate_cors_config_for_production() -> Result<(), String> {
    let report = check_cors_security();

    if !report.errors.is_empty() {
        return Err(report.errors.join("; "));
    }

    Ok(())
}

/// See [`validate_bind_address_for_dev_mode`].
pub fn validate_bind_address_for_dev_mode(host: &str) -> Result<(), String> {
    // WEB-03: 通配地址（0.0.0.0 / ::）不是本机地址，统一走 is_local_bind_address
    if !is_dev_mode() || is_local_bind_address(host) {
        return Ok(());
    }

    // SEC-07：开发模式会放宽 CORS（同源放行）与 cookie/Origin 判定，绑到非回环地址
    // 等于把这些放宽暴露给整个局域网。容器里确实需要端口映射，因此留一个**显式**
    // 开关；默认阻断，绕过必须写进部署清单，而不是靠一条容易被日志淹没的 warn。
    if std::env::var("ALLOW_INSECURE_DEV_BIND").as_deref() == Ok("1") {
        return Ok(());
    }

    Err(format!(
        "FATAL (SEC-07): development mode must not bind to non-local address '{host}'. \
         Use '127.0.0.1'/'localhost', or set ALLOW_INSECURE_DEV_BIND=1 to expose development \
         mode outside this host on purpose."
    ))
}

/// See [`cors_middleware`].
pub async fn cors_middleware(request: Request<Body>, next: axum::middleware::Next) -> Response {
    let origin = request.headers().get("origin").and_then(|v| v.to_str().ok()).map(|s| s.to_string());

    let is_options = request.method() == "OPTIONS";

    let allow_origin = if is_dev_mode() && is_localhost_bind() {
        origin.as_deref().or(Some("*"))
    } else if is_dev_mode() && !is_localhost_bind() {
        if let Some(ref req_origin) = origin {
            if same_origin(req_origin, request.headers()) {
                Some(req_origin.as_str())
            } else {
                tracing::warn!("CORS origin rejected in dev mode (non-localhost bind): {}", req_origin);
                None
            }
        } else {
            None
        }
    } else if let Some(ref req_origin) = origin {
        if is_origin_allowed(req_origin) || same_origin(req_origin, request.headers()) {
            Some(req_origin.as_str())
        } else {
            tracing::debug!("CORS origin rejected: {}", req_origin);
            None
        }
    } else {
        None
    };

    let allow_credentials = allow_origin.is_some() && allow_origin != Some("*");

    if is_options {
        let mut response = Response::new(Body::empty());
        if let Some(allowed) = allow_origin {
            if let Ok(value) = HeaderValue::from_str(allowed) {
                response.headers_mut().insert("Access-Control-Allow-Origin", value);
            }
        }
        response
            .headers_mut()
            .insert("Access-Control-Allow-Methods", HeaderValue::from_static("GET, POST, PUT, DELETE, OPTIONS, PATCH"));

        let request_headers = request
            .headers()
            .get("Access-Control-Request-Headers")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        let allowed_header_set = [
            "content-type",
            "authorization",
            "x-requested-with",
            "x-request-id",
            "idempotency-key",
            "x-csrf-token",
            "x-matrix-auth",
            "accept",
            "origin",
            "x-matrix",
            "unstable-prefix",
            "accept-language",
        ];

        let allow_headers_value = if let Some(ref req_headers) = request_headers {
            let filtered: Vec<&str> = req_headers
                .split(',')
                .map(str::trim)
                .filter(|h| allowed_header_set.contains(&h.to_lowercase().as_str()))
                .collect();
            if filtered.is_empty() {
                "Content-Type, Authorization, X-Requested-With, X-Request-ID, Idempotency-Key, X-CSRF-Token, X-Matrix-Auth, Accept, Origin".to_string()
            } else {
                filtered.join(", ")
            }
        } else {
            "Content-Type, Authorization, X-Requested-With, X-Request-ID, Idempotency-Key, X-CSRF-Token, X-Matrix-Auth, Accept, Origin"
                .to_string()
        };
        if let Ok(value) = HeaderValue::from_str(&allow_headers_value) {
            response.headers_mut().insert("Access-Control-Allow-Headers", value);
        }

        // 暴露头清单与错误响应实际写头共用同一常量（联调报告 L-4）。
        response.headers_mut().insert(
            "Access-Control-Expose-Headers",
            HeaderValue::from_static(synapse_common::error::ERROR_EXPOSED_HEADERS),
        );
        if allow_credentials {
            response.headers_mut().insert("Access-Control-Allow-Credentials", HeaderValue::from_static("true"));
        }
        response.headers_mut().insert("Vary", HeaderValue::from_static("Origin"));
        let max_age = std::env::var("CORS_MAX_AGE").ok().and_then(|s| s.parse().ok()).unwrap_or(86400);
        response.headers_mut().insert("Access-Control-Max-Age", HeaderValue::from(max_age));
        *response.status_mut() = StatusCode::NO_CONTENT;
        return response;
    }

    let mut response = next.run(request).await;
    if let Some(allowed) = allow_origin {
        if let Ok(value) = HeaderValue::from_str(allowed) {
            response.headers_mut().insert("Access-Control-Allow-Origin", value);
        }
    }

    response
        .headers_mut()
        .insert("Access-Control-Allow-Methods", HeaderValue::from_static("GET, POST, PUT, DELETE, OPTIONS, PATCH"));

    response.headers_mut().insert(
        "Access-Control-Allow-Headers",
        HeaderValue::from_static(
            "Content-Type, Authorization, X-Requested-With, X-Request-ID, Idempotency-Key, X-CSRF-Token, X-Matrix-Auth, Accept, Origin",
        ),
    );

    // 与预检分支共用同一常量：预检说"允许读哪些头"、实际响应说"暴露哪些头"，
    // 两处若各写一份字符串就会漂移（联调报告 L-4 / BE-8）。
    response.headers_mut().insert(
        "Access-Control-Expose-Headers",
        HeaderValue::from_static(synapse_common::error::ERROR_EXPOSED_HEADERS),
    );

    if allow_credentials {
        response.headers_mut().insert("Access-Control-Allow-Credentials", HeaderValue::from_static("true"));
    }

    response.headers_mut().insert("Vary", HeaderValue::from_static("Origin"));

    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use synapse_test_utils::{env_lock, EnvGuard};

    #[test]
    fn test_cors_security_report_development_mode() {
        let _env_lock = env_lock();
        let mut env_guard = EnvGuard::new();
        env_guard.set("RUST_ENV", "development");
        env_guard.remove("ALLOWED_ORIGINS");

        let report = check_cors_security();

        assert!(report.is_development_mode);
        assert!(report.has_issues());
        assert!(!report.warnings.is_empty());
    }

    #[test]
    fn test_cors_security_report_production_with_wildcard() {
        std::thread::spawn(|| {
            let _env_lock = env_lock();
            let mut env_guard = EnvGuard::new();
            env_guard.set("RUST_ENV", "production");
            env_guard.set("ALLOWED_ORIGINS", "*");

            let report = check_cors_security();

            assert!(!report.is_development_mode, "Should not be in dev mode");
            assert!(report.allows_any_origin, "Should allow any origin with wildcard");
            assert!(!report.errors.is_empty(), "Should have errors with wildcard in production");

            let validation = validate_cors_config_for_production();
            assert!(validation.is_err(), "Validation should fail with wildcard origin in production: {validation:?}");
        })
        .join()
        .expect("Thread panicked");
    }

    #[test]
    fn test_cors_security_report_production_no_origins() {
        let _env_lock = env_lock();
        let mut env_guard = EnvGuard::new();
        env_guard.set("RUST_ENV", "production");
        env_guard.remove("ALLOWED_ORIGINS");
        env_guard.remove("CORS_ORIGIN_PATTERN");

        let report = check_cors_security();

        assert!(!report.is_development_mode);
        assert!(report.allowed_origins.is_empty());
        assert!(!report.has_pattern);
        assert!(!report.errors.is_empty());
    }

    #[test]
    fn test_cors_security_report_production_with_specific_origins() {
        let _env_lock = env_lock();
        let mut env_guard = EnvGuard::new();
        env_guard.set("RUST_ENV", "production");
        env_guard.set("ALLOWED_ORIGINS", "https://example.com,https://app.example.com");

        let report = check_cors_security();

        assert!(!report.is_development_mode);
        assert!(!report.allows_any_origin);
        assert_eq!(report.allowed_origins.len(), 2);
        assert!(report.allowed_origins.contains(&"https://example.com".to_string()));
        assert!(report.allowed_origins.contains(&"https://app.example.com".to_string()));

        let validation = validate_cors_config_for_production();
        assert!(validation.is_ok());
    }

    #[test]
    fn test_validate_bind_address_for_dev_mode_local() {
        let _env_lock = env_lock();
        let mut env_guard = EnvGuard::new();
        env_guard.set("RUST_ENV", "development");

        assert!(validate_bind_address_for_dev_mode("127.0.0.1").is_ok());
        assert!(validate_bind_address_for_dev_mode("localhost").is_ok());
        assert!(validate_bind_address_for_dev_mode("::1").is_ok());
        assert!(validate_bind_address_for_dev_mode("127.0.0.5").is_ok());
    }

    // WEB-03: 0.0.0.0 / :: / [::] 是通配地址而非 localhost，
    // dev 模式绑定通配地址必须被拒绝（否则 CORS 全开放暴露到整个网络）
    #[test]
    fn web03_wildcard_bind_rejected_in_dev_mode() {
        let _env_lock = env_lock();
        let mut env_guard = EnvGuard::new();
        env_guard.set("RUST_ENV", "development");

        for addr in ["0.0.0.0", "::", "[::]"] {
            let result = validate_bind_address_for_dev_mode(addr);
            assert!(result.is_err(), "wildcard bind address {addr} must be rejected in dev mode");
        }
    }

    #[test]
    fn test_validate_bind_address_for_dev_mode_non_local() {
        let _env_lock = env_lock();
        let mut env_guard = EnvGuard::new();
        env_guard.set("RUST_ENV", "development");
        env_guard.remove("ALLOW_INSECURE_DEV_BIND");

        let result = validate_bind_address_for_dev_mode("192.168.1.1");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("SEC-07"));

        let result = validate_bind_address_for_dev_mode("example.com");
        assert!(result.is_err());
    }

    /// SEC-07：默认 fatal，只有显式 `ALLOW_INSECURE_DEV_BIND=1` 才放行非回环绑定。
    #[test]
    fn sec07_non_local_bind_requires_explicit_override() {
        let _env_lock = env_lock();
        let mut env_guard = EnvGuard::new();
        env_guard.set("RUST_ENV", "development");

        env_guard.set("ALLOW_INSECURE_DEV_BIND", "1");
        assert!(
            validate_bind_address_for_dev_mode("0.0.0.0").is_ok(),
            "explicit override must allow the docker port-mapping case"
        );

        for value in ["0", "true", ""] {
            env_guard.set("ALLOW_INSECURE_DEV_BIND", value);
            assert!(
                validate_bind_address_for_dev_mode("0.0.0.0").is_err(),
                "only the literal '1' may bypass the dev-mode bind guard, got {value:?}"
            );
        }
    }

    #[test]
    fn test_validate_bind_address_for_production_mode() {
        let _env_lock = env_lock();
        let mut env_guard = EnvGuard::new();
        env_guard.set("RUST_ENV", "production");

        assert!(validate_bind_address_for_dev_mode("0.0.0.0").is_ok());
        assert!(validate_bind_address_for_dev_mode("192.168.1.1").is_ok());
        assert!(validate_bind_address_for_dev_mode("example.com").is_ok());
    }

    #[test]
    fn test_cors_security_report_has_issues() {
        let report_with_errors = CorsSecurityReport {
            is_development_mode: false,
            is_localhost_bind: true,
            allows_any_origin: true,
            allowed_origins: vec!["*".to_string()],
            has_pattern: false,
            warnings: vec![],
            errors: vec!["Test error".to_string()],
        };
        assert!(report_with_errors.has_issues());

        let report_with_warnings = CorsSecurityReport {
            is_development_mode: true,
            is_localhost_bind: true,
            allows_any_origin: true,
            allowed_origins: vec![],
            has_pattern: false,
            warnings: vec!["Test warning".to_string()],
            errors: vec![],
        };
        assert!(report_with_warnings.has_issues());

        let report_clean = CorsSecurityReport {
            is_development_mode: false,
            is_localhost_bind: true,
            allows_any_origin: false,
            allowed_origins: vec!["https://example.com".to_string()],
            has_pattern: false,
            warnings: vec![],
            errors: vec![],
        };
        assert!(!report_clean.has_issues());
    }

    /// BE-8：`Access-Control-Expose-Headers` 若漏掉服务端真实写的头名，
    /// 浏览器客户端就永远读不到（`Retry-After`、限流窗口信息都白写）。
    /// 这里把「谁在写」的清单固定在测试里，常量一旦漂移立刻失败。
    ///
    /// 写头位置：`middleware/request_id.rs`（x-request-id）、
    /// `middleware/rate_limit.rs`（x-ratelimit-{limit,remaining,retry-after-ms}）、
    /// `synapse_common::error::ApiError::into_response`（retry-after / x-ratelimit-*）。
    #[test]
    fn exposed_headers_cover_every_header_the_server_writes() {
        let exposed: Vec<&str> = synapse_common::error::ERROR_EXPOSED_HEADERS.split(',').map(|h| h.trim()).collect();
        let exposed_lower: Vec<String> = exposed.iter().map(|h| h.to_ascii_lowercase()).collect();

        for written in
            ["x-request-id", "retry-after", "x-ratelimit-limit", "x-ratelimit-remaining", "x-ratelimit-retry-after-ms"]
        {
            assert!(
                exposed_lower.iter().any(|h| h == written),
                "{written} is written by the server but missing from ERROR_EXPOSED_HEADERS ({exposed:?})"
            );
        }
    }
}
