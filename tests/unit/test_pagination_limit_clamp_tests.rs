//! Guard: user-supplied pagination `limit` parameters must be clamped on BOTH ends.
//!
//! Why this test exists
//! --------------------
//! Handlers parse `?limit=` into an `i64` and pass it straight to a storage
//! query. The dangerous shapes are:
//!
//! * `.min(1000)` only — no lower bound. A client-supplied `?limit=-1` then
//!   reaches PostgreSQL as a negative `LIMIT`, which errors with
//!   `LIMIT must not be negative` (verified against PostgreSQL 15). That error
//!   surfaces through `ApiError::database_with_context` as **HTTP 500** for what
//!   is ordinary malformed client input.
//! * `?limit=0` — the paginated queries fetch `limit + 1` rows to detect
//!   `has_more`, so 0 yields an empty page that still carries a
//!   `next_batch_token`, inviting an infinite client pagination loop.
//!
//! `.clamp(1, N)` avoids both. `room/management/metadata.rs` already did this;
//! `room/members.rs` and `room/management/query.rs` did not until this fix.
//!
//! The check is deliberately source-level: constructing an HTTP request for each
//! paginated handler requires a live DB and a full router, while the invariant
//! itself ("a parsed `limit` must be clamped") is visible in the AST-free text of
//! the handler.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Collect `(file, line_number, line)` for every line that parses a query
/// `limit` into an integer.
fn limit_parsing_lines() -> Vec<(String, usize, String)> {
    let root = project_root();
    let handler_roots = [root.join("synapse-web/src/routes/handlers"), root.join("synapse-web/src/routes")];

    let mut hits = Vec::new();
    let mut stack: Vec<PathBuf> = handler_roots.iter().filter(|p| p.exists()).cloned().collect();

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            for (idx, line) in text.lines().enumerate() {
                // Only inspect code, not comments.
                let code = line.trim_start();
                if code.starts_with("//") {
                    continue;
                }
                // The pattern we care about: reading the "limit" query param and
                // parsing it to an integer type. Two shapes exist:
                // * raw query maps — `.get("limit")` (pre-2026-10-20 handlers);
                // * typed `Query<Struct>` wrappers (`e287b8592` moved almost every
                //   handler to this) — `query.limit` / `params.limit` followed by
                //   `.parse::<..>()`. Only matching the first shape made this guard
                //   vacuous: it found zero sites and failed its own non-vacuity
                //   assertion on HEAD (2026-10-20).
                let parses_limit = line.contains("parse::<")
                    && (line.contains(r#".get("limit")"#)
                        || line.contains("query.limit")
                        || line.contains("params.limit"));
                // 形状 C：不经过 `parse::<..>()`，直接对已反序列化的 `i64` 做边界处理。
                // 这类行很容易只写 `.min(N)`（S5 里的 `/relations` 就是这样漏掉下界的：
                // `?limit=-1` 直接被下推成 `LIMIT -1` ⇒ PostgreSQL 报错 ⇒ 500）。
                // 只要这一行在给查询 `limit` 设上界，就必须用 `.clamp(` 同时设下界。
                let bounds_limit = (line.contains("query.limit") || line.contains("params.limit"))
                    && (line.contains(".min(") || line.contains(".clamp(") || line.contains("clamp_page_limit("));
                if parses_limit || bounds_limit {
                    let rel = path.strip_prefix(&root).unwrap_or(&path).display().to_string();
                    hits.push((rel, idx + 1, line.trim().to_string()));
                }
            }
        }
    }

    hits
}

#[test]
fn pagination_limit_is_clamped_on_both_ends() {
    let hits = limit_parsing_lines();
    assert!(
        !hits.is_empty(),
        "expected at least one handler parsing `limit`; the scan found none — \
         did the handler layout change? Update this guard rather than deleting it."
    );

    let mut offenders = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (file, line_no, line) in &hits {
        // The same line can be reached twice when a file lives under more than
        // one scanned root; report each site once.
        if !seen.insert((file.clone(), *line_no)) {
            continue;
        }
        // Either an explicit `.clamp(` or the shared
        // `synapse_common::pagination::clamp_page_limit(` helper counts: the
        // helper exists precisely so the two-sided bound lives in one place.
        let clamped = line.contains(".clamp(") || line.contains("clamp_page_limit(");
        if !clamped {
            offenders.push(format!("{file}:{line_no}: {line}"));
        }
    }

    assert!(
        offenders.is_empty(),
        "user-supplied `limit` must be clamped on BOTH ends, e.g. `.clamp(1, 1000)`. \
         A bare `.min(N)` lets `?limit=-1` reach PostgreSQL (negative LIMIT ⇒ error) \
         and lets `?limit=0` return an empty page with a next_batch_token. \
         Offending lines:\n  {}",
        offenders.join("\n  ")
    );
}

/// Sanity: the scan really does see the sites that were fixed, so a future
/// refactor that renames the query param cannot silently vacate this guard.
#[test]
fn guard_actually_sees_known_limit_sites() {
    let hits = limit_parsing_lines();
    let files: Vec<&str> = hits.iter().map(|(f, _, _)| f.as_str()).collect();
    let expected_any = [
        "synapse-web/src/routes/handlers/room/members.rs",
        "synapse-web/src/routes/handlers/room/management/query.rs",
        // 形状 C（不 parse、直接边界处理）的代表：S5 之前这里只有 `.min(100)`。
        "synapse-web/src/routes/relations.rs",
    ];
    let seen = expected_any.iter().any(|want| files.contains(want));
    assert!(
        seen,
        "guard did not see any of the known limit-parsing handlers {expected_any:?}; \
         scanned files were: {files:?}"
    );
}
