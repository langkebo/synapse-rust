use super::*;

// ============================================================================
// Per-test isolated pool
// ============================================================================
//
// The template machinery above is deliberately primitive-only: it takes a
// database URL and a baseline string. This section is the convenience wrapper
// every DB test actually wants, and it lives here (not in a consumer crate)
// because `synapse-common` is compiled unconditionally — sibling crates'
// `#[cfg(test)]` fixtures cannot see a `#[cfg(test)]` module of a dependency
// (Rust does not propagate `cfg(test)` across crates), so a wrapper parked in
// `synapse-storage` is unreachable from `synapse-e2ee`, `synapse-federation`,
// etc. Those crates then hand-rolled pools pointed at the shared `public`
// schema and raced the unit target that wipes it.
//
// The baseline SQL stays a *parameter*: `synapse-common` must not embed the
// workspace migrations (see the module docs), so each caller supplies the bytes
// and the fingerprint-named template is shared across callers that pass the
// same bytes.

/// Resolve the test database URL.
///
/// Precedence: `TEST_DATABASE_URL`, then `DATABASE_URL`, then the documented
/// local convention — the last step only when [`test_db_fallback_allowed`]
/// (i.e. not under `CI`). The env-var path is deliberately zero-probe so the hot
/// path never pays connection-probe latency. When the fallback is not allowed and
/// neither variable is set, this returns an empty string so the caller's next
/// `connect(...)` fails loudly rather than silently using a different database.
pub fn test_database_url() -> String {
    if let Ok(url) = std::env::var("TEST_DATABASE_URL") {
        return url;
    }
    if let Ok(url) = std::env::var("DATABASE_URL") {
        return url;
    }
    // Fail closed under CI: a missing `TEST_DATABASE_URL`/`DATABASE_URL` must not be
    // papered over by the hard-coded localhost fallback (measured 2026-09-19 before
    // this gate existed here: `CI=1 TEST_DATABASE_URL=…/does_not_exist` resolved to
    // `localhost:5432/synapse_test` and passed against the wrong database).
    // Returning an empty string keeps the signature total while making the very next
    // `connect(&db_url)` fail with a configuration/protocol error — the same
    // fail-closed outcome as the sibling resolvers' empty candidate list, and no
    // `panic!` (clippy::panic is denied in production code, and this module compiles
    // into the library).
    // `tests/unit/test_db_url_convention_tests.rs` pins the **call** and its ordering.
    if !test_db_fallback_allowed() {
        return String::new();
    }
    // Test-DB fallback convention — asserted by
    // `tests/unit/test_db_url_convention_tests.rs`, so keep every copy in sync:
    //   * port `5432`: what CI exports, what the dev compose override publishes
    //     (`${DB_EXPOSE_PORT:-5432}:5432`) and what `init_test_public_schema.sh`
    //     defaults to;
    //   * `synapse_test` only, never the application database — a harness that
    //     silently falls back to the database under test turns a configuration
    //     mistake into data loss;
    //   * no `15432`: a dead host-forward from an older compose file. Nothing
    //     listens there, so probing it first cost a connect timeout in every
    //     DB-backed test process before falling through (H-12).
    for candidate in [
        "postgresql://synapse:synapse@localhost:5432/synapse_test",
        "postgresql://synapse:secret@localhost:5432/synapse_test",
    ] {
        if tcp_reachable(candidate) {
            return candidate.to_string();
        }
    }
    "postgresql://synapse:synapse@localhost:5432/synapse_test".to_string()
}

/// True when a test harness may fall back to a hard-coded local test database.
///
/// CI always exports `DATABASE_URL`/`TEST_DATABASE_URL`, so a fallback there can
/// only paper over a misconfiguration: measured 2026-09-19 with
/// `CI=1 TEST_DATABASE_URL=…/does_not_exist`, the integration fixture still
/// resolved to `localhost:5432/synapse_test` and **passed** against a database
/// other than the one it was told to use. When this returns false a resolver
/// must probe only the URLs the environment actually provided.
pub fn test_db_fallback_allowed() -> bool {
    std::env::var_os("CI").is_none()
}

/// True when a missing test database must fail the test instead of skipping it.
///
/// A CI job that skips every DB-backed test still reports success with zero
/// coverage, so "skip on no database" is only acceptable on a developer machine.
/// Semantics: the first of `INTEGRATION_TESTS_REQUIRED` / `DB_TESTS_REQUIRED`
/// that is set decides (`1`/`true`/`yes`/`required` ⇒ required; anything else ⇒
/// explicitly not required, even under `CI`). When neither is set, a present
/// `CI` means required.
pub fn tests_required() -> bool {
    for key in ["INTEGRATION_TESTS_REQUIRED", "DB_TESTS_REQUIRED"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim().to_ascii_lowercase();
            return value == "1" || value == "true" || value == "yes" || value == "required";
        }
    }
    std::env::var("CI").is_ok()
}

/// Cheap synchronous reachability probe for a Postgres URL's host:port.
pub(crate) fn tcp_reachable(url: &str) -> bool {
    let Some(authority) = url.split("://").nth(1).and_then(|rest| rest.split('/').next()) else {
        return false;
    };
    let Some(host_port) = authority.rsplit('@').next() else {
        return false;
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((host, port)) => (host, port.parse::<u16>().unwrap_or(5432)),
        None => (host_port, 5432),
    };
    let Ok(addrs) = std::net::ToSocketAddrs::to_socket_addrs(&(host, port)) else {
        return false;
    };
    addrs.into_iter().any(|addr| std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok())
}
