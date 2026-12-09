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

use crate::common::repo_root;
use std::path::PathBuf;

/// Collect `(file, line_number, statement)` for every statement that parses a
/// query `limit` into an integer.
///
/// 以**语句**而不是行为单位：`clamp_page_limit(` 与它的实参
/// `query.limit…parse::<i64>()` 常常分占两行，逐行判断会把已经钳制的调用
/// 误报成违规（2026-12-09：5 个 handler 因此全红，而它们本身是对的）。
fn limit_parsing_lines() -> Vec<(String, usize, String)> {
    let root = repo_root();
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
            let lines: Vec<&str> = text.lines().collect();
            for (idx, line) in lines.iter().enumerate() {
                // Only inspect code, not comments.
                let code = line.trim_start();
                if code.starts_with("//") {
                    continue;
                }
                if is_limit_site(line) {
                    let rel = path.strip_prefix(&root).unwrap_or(&path).display().to_string();
                    hits.push((rel, idx + 1, statement_starting_at(&lines, idx)));
                }
            }
        }
    }

    hits
}

/// 一行是否属于「读取 / 限制查询 `limit`」的待检点。
///
/// 两种形状：
/// * 读取 `limit` 并 `parse::<..>()` —— 原始 query map 的 `.get("limit")`，
///   或 `Query<Struct>` 的 `query.limit` / `params.limit`。只匹配第一种会让守卫
///   变成空转（2026-10-20 曾因此零命中）。
/// * 形状 C：不 `parse`，直接对已反序列化的 `i64` 做边界处理。只写 `.min(N)`
///   会漏掉下界（`?limit=-1` → `LIMIT -1` → PostgreSQL 报错 → 500）。
fn is_limit_site(line: &str) -> bool {
    let parses_limit = line.contains("parse::<")
        && (line.contains(r#".get("limit")"#) || line.contains("query.limit") || line.contains("params.limit"));
    let bounds_limit = (line.contains("query.limit") || line.contains("params.limit"))
        && (line.contains(".min(") || line.contains(".clamp(") || line.contains("clamp_page_limit("));
    parses_limit || bounds_limit
}

/// 语句是否已两端钳制（`.clamp(` 或共享 `clamp_page_limit(` helper）。
fn is_clamped(statement: &str) -> bool {
    statement.contains(".clamp(") || statement.contains("clamp_page_limit(")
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
        if !is_clamped(line) {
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

/// The statement containing `lines[hit]`.
///
/// 向前退到语句起点（上一行代码以 `;` / `{` / `}` 结尾处），向后拼到第一个
/// 以 `;` 结尾的行为止：`clamp_page_limit(` 可能写在实参行的前一行，也可能在
/// 同一行。两个方向都有上限，畸形文件不会让扫描读到文件末尾。
fn statement_starting_at(lines: &[&str], hit: usize) -> String {
    const MAX_STATEMENT_LINES: usize = 12;
    let code = |idx: usize| lines[idx].trim();
    let mut start = hit;
    while start > 0 && hit - start < MAX_STATEMENT_LINES {
        let previous = code(start - 1);
        // 注释行不属于任何语句：它上面的说明文字里常写着 "`.clamp(1, 100)`" 之类
        // 的示例，拼进来会让真正的违规被当成已钳制。
        let is_comment = previous.starts_with("//");
        if is_comment || previous.is_empty() || previous.ends_with([';', '{', '}']) {
            break;
        }
        start -= 1;
    }
    let mut statement = String::new();
    for line in lines.iter().skip(start).take(MAX_STATEMENT_LINES) {
        let code = line.trim();
        if code.starts_with("//") {
            continue;
        }
        statement.push_str(code);
        statement.push(' ');
        if code.ends_with(';') {
            break;
        }
    }
    statement.trim().to_string()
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

/// 负向元测试：守卫必须真的判出「只写 `.min(N)`」，且不能误报无关 `.min(`。
///
/// 此前只有正向非空性断言；把检测逻辑改坏（例如删掉 `.min(` 分支）仍会全绿。
#[test]
fn guard_flags_bare_min_and_ignores_unrelated_min() {
    let bad = "let limit = query.limit.unwrap_or(50).min(1000);";
    assert!(is_limit_site(bad), "`.min(` 必须被识别为 limit 待检点");
    assert!(!is_clamped(bad), "只写 `.min(` 必须被判为未钳制");

    let good = "let limit = query.limit.unwrap_or(50).clamp(1, 1000);";
    assert!(is_limit_site(good));
    assert!(is_clamped(good));

    let unrelated = "let timeout = config.timeout.min(30);";
    assert!(!is_limit_site(unrelated), "与 limit 无关的 `.min(` 不得误报");
}
