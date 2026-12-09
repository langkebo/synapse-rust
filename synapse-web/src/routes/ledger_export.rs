//! Stable JSON artefact representation of
//! `route_ledger::RouteLedger` for offline consumers
//! (the `synapse_ledger_export` binary, the SDK contract-sync pipeline).
//!
//! This module owns the types and render function; the binary is a thin
//! CLI around the build_artifact and render functions. Keeping the
//! data layer in the library means integration tests can round-trip artefacts
//! without spawning a subprocess.
//!
//! Schema is documented in `docs/synapse-rust/LEDGER_EXPORT_SCHEMA.md`.
//! The `SCHEMA_VERSION` constant below is the authoritative value and the
//! doc must match it, enforced by the `schema_doc_version_matches_code`
//! test in `tests/unit/ledger_export_tests.rs`. Do not restate the version
//! here — this comment previously claimed `"1"` while the constant was
//! already `"2"`.
//! See `matrix-js-sdk/docs/api-contract/LEDGER_DRIVEN_SDK_PLAN_2026-05-02.md`
//! for the downstream consumer.

use serde::{Deserialize, Serialize};

use super::{declared_ledger_for_profile, ProfileFlags};

/// Frozen JSON schema version.
///
/// - Breaking an existing key (removing it, or changing its type/meaning) bumps
///   the integer.
/// - Adding an optional field also bumps it, so consumers can pin a single
///   value instead of reasoning about "which optional keys may appear".
///
/// Version history (keep `docs/synapse-rust/LEDGER_EXPORT_SCHEMA.md` in step —
/// the `schema_doc_version_matches_code` test enforces it):
///   1 → 2  additive: `entries[].query_params`; `module` / `status` became
///          optional per-entry fields.
///   2 → 3  removed `entries[].module`. It defaulted to `registered_by`, was
///          populated for only 3 of 1320 routes, and had no consumer: the SDK
///          groups modules by `registered_by` (`moduleKeyFor` in
///          matrix-js-sdk/scripts/contract-sync.mjs). A field that carries no
///          information is worse than no field — see B-7 in
///          docs/audit/LEDGER_CONTRACT_ISSUES_2026-09-13.md.
///   3 → 4  removed `entries[].status`. After the only `with_status` call site
///          was removed (push_notification), `status` had zero consumers too
///          (the SDK never reads it) — same rationale as `module`: a field
///          with no consumer is worse than no field. Also dropped
///          `RouteStatus`/`with_status`/`LedgerEntryStatusJson`.
pub const SCHEMA_VERSION: &str = "4";

/// Top-level artefact shape. Serialised key order matches declaration
/// order here; `serde_json`'s `PrettyFormatter` respects that.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LedgerArtifact {
    /// The `schema_version` field.
    pub schema_version: String,
    /// The `generated_at` field.
    pub generated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `synapse_rust_commit` field.
    pub synapse_rust_commit: Option<String>,
    /// The `state_profile` field.
    pub state_profile: String,
    /// The `profile_flags` field.
    pub profile_flags: ProfileFlagsJson,
    /// The `entry_count` field.
    pub entry_count: usize,
    /// The `entries` field.
    pub entries: Vec<LedgerEntryJson>,
}

/// The `ProfileFlagsJson` struct.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileFlagsJson {
    /// The `oidc_enabled` field.
    pub oidc_enabled: bool,
    /// The `worker_enabled` field.
    pub worker_enabled: bool,
    /// The `saml_enabled` field.
    pub saml_enabled: bool,
}

impl From<&ProfileFlags> for ProfileFlagsJson {
    fn from(f: &ProfileFlags) -> Self {
        Self { oidc_enabled: f.oidc_enabled, worker_enabled: f.worker_enabled, saml_enabled: f.saml_enabled }
    }
}

/// The `LedgerEntryJson` struct (schema v4).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LedgerEntryJson {
    /// HTTP method (e.g. "GET", "POST").
    pub method: String,
    /// Absolute HTTP path (e.g. "/_matrix/client/v3/rooms/{room_id}/keys").
    pub path: String,
    /// Name of the router module that registers this route.
    pub registered_by: String,
    /// Extracted `{name}` captures from the path, in declaration order.
    pub path_params: Vec<String>,
    /// Optional query parameters recognized by this endpoint.
    #[serde(default)]
    pub query_params: Vec<String>,
    /// Optional auth requirement: "user", "admin", "optional", "federation", or "none".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
}

/// Named profile presets recognised by the exporter. Centralised here
/// so both the binary CLI and consumer tests agree on the set.
pub fn profile_for_name(name: &str) -> Option<ProfileFlags> {
    let saml_enabled = cfg!(feature = "saml-sso");

    match name {
        "default" => Some(ProfileFlags::DEFAULT),
        "oidc" => Some(ProfileFlags { oidc_enabled: true, ..ProfileFlags::DEFAULT }),
        "worker" => Some(ProfileFlags { worker_enabled: true, ..ProfileFlags::DEFAULT }),
        "saml" => Some(ProfileFlags { saml_enabled, oidc_enabled: true, ..ProfileFlags::DEFAULT }),
        "all" => Some(ProfileFlags { oidc_enabled: true, worker_enabled: true, saml_enabled }),
        _ => None,
    }
}

/// Extract `{name}` captures from an Axum path, in declaration order.
/// Defensive against unbalanced braces (never panics).
pub fn extract_path_params(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(end) = path[i + 1..].find('}') {
                let name = &path[i + 1..i + 1 + end];
                out.push(name.to_string());
                i = i + 1 + end + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Build a deterministic artefact from a profile-driven manifest.
/// Entries sorted by `(path, method, registered_by)` so byte-diffs
/// track semantic changes.
pub fn build_artifact(
    profile_name: &str,
    flags: &ProfileFlags,
    synapse_rust_commit: Option<String>,
    generated_at: String,
) -> LedgerArtifact {
    let ledger = declared_ledger_for_profile(flags);
    let mut entries: Vec<LedgerEntryJson> = ledger
        .iter()
        .map(|e| LedgerEntryJson {
            method: e.method.as_str().to_string(),
            path: e.path.to_string(),
            registered_by: e.registered_by.to_string(),
            path_params: extract_path_params(e.path),
            query_params: e.query_params.iter().map(|s| s.to_string()).collect(),
            auth: e.auth.map(|s| s.to_string()),
        })
        .collect();
    entries.sort_by(|a, b| {
        a.path.cmp(&b.path).then_with(|| a.method.cmp(&b.method)).then_with(|| a.registered_by.cmp(&b.registered_by))
    });
    LedgerArtifact {
        schema_version: SCHEMA_VERSION.to_string(),
        generated_at,
        synapse_rust_commit,
        state_profile: profile_name.to_string(),
        profile_flags: ProfileFlagsJson::from(flags),
        entry_count: entries.len(),
        entries,
    }
}

/// Pretty-print with two-space indent and a trailing newline. Output is
/// byte-stable across runs given identical input.
pub fn render(artifact: &LedgerArtifact) -> String {
    let buf = Vec::with_capacity(4096);
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"  ");
    let mut ser = serde_json::Serializer::with_formatter(buf, formatter);
    match artifact.serialize(&mut ser) {
        Ok(()) => {
            let mut s = String::from_utf8(ser.into_inner()).unwrap_or_else(|e| {
                tracing::error!("LedgerArtifact produced non-UTF-8 JSON: {}", e);
                String::from("{}\n")
            });
            s.push('\n');
            s
        }
        Err(e) => {
            tracing::error!("Failed to serialize LedgerArtifact: {}", e);
            "{}\n".to_string()
        }
    }
}

/// Canonical one-line projection of a single entry, consumed by
/// [`route_surface_sha256`].
///
/// **The exact byte layout is a cross-language contract** — `matrix-js-sdk`
/// re-derives the same fingerprint in JS (`scripts/contract-sync.mjs`), so any
/// change here is a breaking change to the fingerprint and must be mirrored
/// there in the same batch.
fn entry_fingerprint_line(e: &LedgerEntryJson) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\n",
        e.method,
        e.path,
        e.registered_by,
        e.path_params.join(","),
        e.query_params.join(","),
        e.auth.as_deref().unwrap_or(""),
    )
}

/// Content fingerprint of the route surface: sha256 (lowercase hex) over the
/// concatenated [`entry_fingerprint_line`]s, **in `entries` order**.
///
/// ## Why this exists
///
/// The SDK-lane fixtures (`tests/unit/fixtures/ledger_export_sdk/`) are
/// byte-stable goldens, so their `synapse_rust_commit` can only be a zero
/// placeholder and `generated_at` a fixed sentinel. That left the cross-repo
/// binding anchored to *"the sibling checkout's HEAD at the moment the mirror
/// was regenerated"* — a **working-tree position**, not the ledger's
/// **content** (2026-10-13 audit §2 B1 / §4 X2; `verify-sdk-pin.mjs` had to
/// patch around it by asking "did anything touch the route surface since?").
///
/// This fingerprint restores a content-level binding: any consumer re-derives
/// the same value from the fixture it ingested, with **no access to this
/// repository** and no dependence on commit history.
pub fn route_surface_sha256(entries: &[LedgerEntryJson]) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    for e in entries {
        hasher.update(entry_fingerprint_line(e).as_bytes());
    }
    hex_lower(&hasher.finalize())
}

/// 小写十六进制（无前缀、无分隔符）。
///
/// 这个格式是**持久化并对外**的：`route_surface_sha256` 的值写进
/// `docs/synapse-rust/route-table.json` 等指纹文件，跨版本必须逐字符一致。
/// `digest 0.11` 起 `finalize()` 返回 `hybrid_array::Array` 且不再实现 `LowerHex`，
/// 所以显式逐字节格式化，而不是靠某个容器类型的 `Debug`/`Display` 碰巧一致。
fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _unused = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_param_extraction_happy_path() {
        assert_eq!(extract_path_params("/"), Vec::<String>::new());
        assert_eq!(
            extract_path_params("/rooms/{room_id}/keys/{session_id}"),
            vec!["room_id".to_string(), "session_id".to_string()]
        );
    }

    #[test]
    fn path_param_extraction_handles_unbalanced_brace() {
        assert_eq!(extract_path_params("/foo/{unterminated"), Vec::<String>::new());
    }

    #[test]
    fn profile_default_builds_artefact() {
        let artifact =
            build_artifact("default", &ProfileFlags::DEFAULT, Some("deadbeef".into()), "2026-05-02T00:00:00Z".into());
        assert_eq!(artifact.schema_version, SCHEMA_VERSION);
        assert_eq!(artifact.state_profile, "default");
        assert_eq!(artifact.entry_count, artifact.entries.len());
        assert!(artifact.entry_count > 100, "expected substantial ledger; got {}", artifact.entry_count);
    }

    #[test]
    fn worker_profile_strictly_supersets_default() {
        let default = build_artifact("default", &ProfileFlags::DEFAULT, None, "2026-05-02T00:00:00Z".into());
        let worker = build_artifact(
            "worker",
            &ProfileFlags { worker_enabled: true, ..ProfileFlags::DEFAULT },
            None,
            "2026-05-02T00:00:00Z".into(),
        );
        assert!(worker.entry_count > default.entry_count);
        let heartbeat = "/_synapse/worker/v1/workers/{worker_id}/heartbeat";
        assert!(worker.entries.iter().any(|e| e.path == heartbeat));
        assert!(!default.entries.iter().any(|e| e.path == heartbeat));
    }

    #[test]
    fn render_roundtrips_byte_stable() {
        let artifact =
            build_artifact("default", &ProfileFlags::DEFAULT, Some("aaaaaaaa".into()), "2026-05-02T00:00:00Z".into());
        let once = render(&artifact);
        let reparsed: LedgerArtifact = serde_json::from_str(&once).unwrap();
        assert_eq!(reparsed, artifact);
        let twice = render(&reparsed);
        assert_eq!(once, twice);
    }

    #[test]
    fn entries_sorted_path_method_registered() {
        let artifact = build_artifact("all", &profile_for_name("all").unwrap(), None, "2026-05-02T00:00:00Z".into());
        let mut prev: Option<(&str, &str, &str)> = None;
        for e in &artifact.entries {
            let cur = (e.path.as_str(), e.method.as_str(), e.registered_by.as_str());
            if let Some(p) = prev {
                assert!(p <= cur, "sort violated: {p:?} before {cur:?}");
            }
            prev = Some(cur);
        }
    }

    #[test]
    fn unknown_profile_returns_none() {
        assert!(profile_for_name("this-does-not-exist").is_none());
    }

    #[test]
    fn profile_flags_respect_compiled_features() {
        let saml = profile_for_name("saml").expect("saml profile should exist");
        let all = profile_for_name("all").expect("all profile should exist");

        assert_eq!(saml.saml_enabled, cfg!(feature = "saml-sso"));
        assert_eq!(all.saml_enabled, cfg!(feature = "saml-sso"));
        assert!(all.oidc_enabled);
        assert!(all.worker_enabled);
    }
}
