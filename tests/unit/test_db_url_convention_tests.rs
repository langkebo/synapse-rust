//! Guards the single test-database-port convention (H-12).
//!
//! The harness used to disagree with itself. Five separate fallback chains
//! existed, and two of them preferred `localhost:15432` — a port from an older
//! compose file that nothing has listened on since
//! `docker-compose.dev-host-access.yml` started publishing
//! `${DB_EXPOSE_PORT:-5432}:5432`. The cost was a failed connect probe in every
//! DB-backed test process before falling through, and the four chains that did
//! *not* know about 15432 silently drifted from the two that did.
//!
//! The old chains also offered the *application* database (`…:5432/synapse`) as
//! a fallback. A harness that silently falls back to the database it is
//! supposed to be isolating itself from turns a missing configuration into data
//! corruption — the same defect `P0-4` names for CI, in local form.
//!
//! These are all properties of the source text, so they are guarded statically
//! and need no database.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common::repo_root;
use std::fs;

/// Every URL a local fallback chain is allowed to contain, in order.
///
/// Both are `synapse_test` on `5432`; they differ only in the password used by
/// older local setups.
const CANONICAL_FALLBACKS: [&str; 2] = [
    "postgresql://synapse:synapse@localhost:5432/synapse_test",
    "postgresql://synapse:secret@localhost:5432/synapse_test",
];

/// Every Rust file that resolves a test-database target.
///
/// The pool lifecycle moved to `synapse-common/src/test_isolation/` (so every
/// crate's `#[cfg(test)]` fixtures can reach it); the resolver moved with it
/// into `test_isolation/test_db.rs`, and `synapse-test-utils`'s copy into
/// `src/db_url.rs` once that crate split into submodules.
/// `synapse-storage/src/test_isolation.rs` is now a thin adapter with no chain
/// of its own, so it is no longer listed.
const RUST_RESOLVERS: [&str; 5] = [
    "synapse-test-utils/src/db_url.rs",
    "synapse-services/src/test_utils.rs",
    "synapse-storage/src/test_utils.rs",
    "synapse-common/src/test_isolation/test_db.rs",
    "tests/common/mod.rs",
];

/// Shell entry points that resolve a test-database target, with the port
/// default each one must carry.
///
/// 两条形态都合法，取决于脚本是否**自己拼 URL**：
/// * `TEST_DB_PORT:-5432` / `PGPORT:-5432` —— 端口来自变量、默认为 5432（可覆盖）；
/// * `localhost:5432/synapse_test` —— 整条 URL 写死（仅当脚本没有覆盖需求时）。
///
/// ⚠️ 2026-10-29 修：`prepare_test_db.sh` 与 `converge_public_schema.sh` 原属后者，
/// 但它们是**本机也会跑**的路径，写死 5432 会在 deploy 栈运行时打到那台实例
/// （本机测试库是 127.0.0.1:55432）。两者已改为 `TEST_DB_PORT:-5432`：**默认值不变**
/// （CI 的 service container 就是 5432），只是让覆盖生效。断言仍是"必须带 5432 默认"，
/// 所以把默认值改掉照样会红。
const SCRIPT_PORT_DEFAULTS: [(&str, &str); 8] = [
    ("scripts/init_test_public_schema.sh", "TEST_DB_PORT:-5432"),
    ("scripts/cleanup_test_schemas.sh", "PGPORT:-5432"),
    ("scripts/tune_test_db.sh", "PGPORT:-5432"),
    ("scripts/seed_test_db.sh", "DB_PORT:-5432"),
    ("scripts/run_bench_server.sh", "BENCH_DB_PORT:-5432"),
    // 2026-09-22：覆盖率命令收敛为唯一实现 `scripts/ci/run_coverage.sh`
    // （本地那份 `run_local_coverage.sh` 已按裁定删除）。
    ("scripts/ci/run_coverage.sh", "localhost:5432/synapse_test"),
    // 2026-09-26：CI seed 入口与它调用的 D-57② 收敛脚本都解析测试库目标，
    // 因此一并纳入守卫 —— "每个副本都要被扫到"是这条约定自己的要求。
    // 2026-10-29：两者改为可覆盖端口（默认仍 5432），理由见本常量文档注释。
    // 期望串取**完整 URL 表达式**而不是裸的 `TEST_DB_PORT:-5432`：后者只要脚本里
    // 还留着一个同名变量就能通过，哪怕 URL 已经写死回 5432（实测过这种假绿）。
    ("scripts/ci/prepare_test_db.sh", "localhost:${TEST_DB_PORT:-5432}/synapse_test"),
    ("scripts/ci/converge_public_schema.sh", "localhost:${TEST_DB_PORT:-5432}/synapse_test"),
];

/// Resolvers that must **delegate** to the single implementation instead of
/// carrying a chain of their own.
///
/// `synapse-services/src/test_config.rs` used to hard-code
/// `postgres://synapse:synapse@localhost:5432/synapse_test` inside its own
/// `unwrap_or_else`: a second implementation of a job that already has one
/// (AGENTS.md 铁律 2) which also bypassed the CI gate this file enforces for the
/// five canonical copies. Measured 2026-09-22; the file now delegates.
const DELEGATING_RESOLVERS: [&str; 1] = ["synapse-services/src/test_config.rs"];

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

/// True for lines that carry executable text (i.e. not a whole-line comment).
///
/// Comments are allowed to narrate the dead port; code is not allowed to use
/// it. This is what keeps the guard from being satisfied by deleting the
/// explanation instead of fixing the chain.
fn is_code_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    !(trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with('#')
        || trimmed.starts_with('*')
        || trimmed.starts_with("/*"))
}

/// The ordered fallback chain of a Rust resolver: the URL literals inside its
/// `for fallback in [ … ]` / `for candidate in [ … ]` array.
fn fallback_chain(source: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut inside = false;
    for line in source.lines() {
        if !inside {
            if line.contains("for fallback in [") || line.contains("for candidate in [") {
                inside = true;
            }
            continue;
        }
        if line.contains("] {") {
            break;
        }
        if let Some(start) = line.find("\"postgresql://") {
            if let Some(end) = line[start + 1..].find('"') {
                chain.push(line[start + 1..start + 1 + end].to_string());
            }
        }
    }
    chain
}

/// The convention violations in `source`.
///
/// Deliberately pure and total so `the_checker_rejects_the_old_chain` can feed
/// it the pre-fix text and prove the predicate actually bites — otherwise every
/// assertion in this file could pass by returning nothing.
fn violations(label: &str, source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (index, line) in source.lines().enumerate() {
        if !is_code_line(line) {
            continue;
        }
        let position = format!("{label}:{}", index + 1);
        if line.contains(":15432") {
            found.push(format!("{position}: targets the dead port 15432: {}", line.trim()));
        }
        for application_database in [":5432/synapse\"", ":5432/synapse'"] {
            if line.contains(application_database) {
                found.push(format!("{position}: falls back to the application database: {}", line.trim()));
            }
        }
    }
    found
}

/// True when `source` resolves the test DB through the shared implementation and
/// carries **no** hard-coded `…:5432/synapse_test` of its own.
///
/// Deliberately pure and total so `the_delegation_checker_rejects_a_second_chain`
/// can feed it a reintroduced chain and prove the predicate actually bites.
fn delegates_to_the_shared_resolver(source: &str) -> bool {
    source.contains("synapse_common::test_isolation::test_database_url()")
        && !source.lines().any(|line| is_code_line(line) && line.contains(":5432/synapse_test"))
}

/// The first **call** to the CI fallback gate (`if !…test_db_fallback_allowed()`),
/// with its zero-based line index.
///
/// Deliberately matches the call rather than the name: `test_db.rs` also *defines*
/// the gate, so a bare `contains("test_db_fallback_allowed")` was satisfied by the
/// definition alone — measured 2026-12-13, that copy never consulted the gate in
/// `test_database_url()` and this guard was green anyway.
fn gate_call(source: &str) -> Option<(usize, &str)> {
    source
        .lines()
        .enumerate()
        .find(|(_, line)| is_code_line(line) && line.contains('!') && line.contains("test_db_fallback_allowed()"))
}

/// Zero-based line index where the resolver's hard-coded fallback block starts.
fn fallback_block_start(source: &str) -> Option<usize> {
    source.lines().position(|line| line.contains("for fallback in [") || line.contains("for candidate in ["))
}

#[test]
fn rust_resolvers_share_one_fallback_chain() {
    for file in RUST_RESOLVERS {
        let chain = fallback_chain(&read(file));
        assert_eq!(
            chain,
            CANONICAL_FALLBACKS.to_vec(),
            "{file} does not carry the shared test-DB fallback chain. If the chain really has to \
             change, change every copy in RUST_RESOLVERS together — the point of this test is that \
             the harness cannot disagree with itself again"
        );
    }
}

#[test]
fn every_resolver_is_scanned_by_the_guard() {
    // A file that silently drops its `for … in [ … ]` block would make
    // `rust_resolvers_share_one_fallback_chain` pass with an empty chain, so
    // assert the extraction actually found something in each file.
    for file in RUST_RESOLVERS {
        assert!(!fallback_chain(&read(file)).is_empty(), "{file} produced no fallback chain to check");
    }
}

#[test]
fn no_target_uses_the_dead_port_or_the_application_database() {
    let mut found = Vec::new();
    for file in RUST_RESOLVERS {
        found.extend(violations(file, &read(file)));
    }
    for (file, _) in SCRIPT_PORT_DEFAULTS {
        found.extend(violations(file, &read(file)));
    }
    assert!(found.is_empty(), "test-database targets violate the convention:\n{}", found.join("\n"));
}

#[test]
fn every_script_carries_the_5432_default() {
    for (file, expected) in SCRIPT_PORT_DEFAULTS {
        let source = read(file);
        assert!(
            source.contains(expected),
            "{file} must default to port 5432 (`{expected}`) — 5432 is what CI exports, what the dev \
             compose override publishes (`${{DB_EXPOSE_PORT:-5432}}:5432`) and what the local \
             Homebrew PostgreSQL listens on"
        );
    }
}

#[test]
fn environment_variables_are_consulted_before_any_fallback() {
    for file in RUST_RESOLVERS {
        let source = read(file);
        let test_database_url = source.find("TEST_DATABASE_URL").unwrap_or_else(|| {
            panic!("{file} must consult TEST_DATABASE_URL first — the env var is the only way CI can pin the target")
        });
        let first_fallback = source
            .find("postgresql://synapse:synapse@localhost:5432/synapse_test")
            .unwrap_or_else(|| panic!("{file} no longer contains the canonical fallback"));
        assert!(
            test_database_url < first_fallback,
            "{file} probes a fallback before consulting TEST_DATABASE_URL; an explicitly configured \
             target must always win over a guess"
        );
    }
}

#[test]
fn the_checker_rejects_the_old_chain() {
    // The exact shape that was in the tree before H-12: the dead port first,
    // then the application database.
    let old = concat!(
        "fn candidate_database_urls() -> Vec<String> {\n",
        "    for fallback in [\n",
        "        \"postgresql://synapse:synapse@localhost:15432/synapse_test\",\n",
        "        \"postgresql://synapse:synapse@localhost:5432/synapse\",\n",
        "    ] {\n",
    );
    assert_ne!(
        fallback_chain(old),
        CANONICAL_FALLBACKS.to_vec(),
        "the predicate must not accept the first array entry alone"
    );
    let found = violations("old", old);
    assert_eq!(found.len(), 2, "both the dead port and the application database must be flagged, got {found:?}");
    assert!(found[0].contains("15432"), "the dead port must be reported: {found:?}");
    assert!(found[1].contains("application database"), "the app database must be reported: {found:?}");
}

/// The localhost fallback must be **disabled under CI** in every resolver copy.
///
/// Measured 2026-09-19: with `CI=1 TEST_DATABASE_URL=…/does_not_exist` the
/// integration fixture resolved to the hard-coded `localhost:5432/synapse_test`
/// fallback and the test **passed** against a database other than the one the
/// environment named. The gate below is what turns that misconfiguration into a
/// failure, and it lives in every copy of the resolver (they are kept in sync by
/// this file's convention checks). Removing a gate must therefore fail here.
///
/// 2026-12-13：判据从 `contains("test_db_fallback_allowed")` 收紧到「**调用**且
/// 在兜底块之前」—— `synapse-common/src/test_isolation/test_db.rs` 既是唯一实现、
/// 又恰好是一份 resolver 副本，于是它仅凭"定义"就让旧判据空过：那份副本从未在
/// `test_database_url()` 里调用门禁，配错目标照样静默回退。
#[test]
fn every_resolver_copy_disables_the_fallback_under_ci() {
    let resolvers = [
        "synapse-common/src/test_isolation/test_db.rs",
        "synapse-test-utils/src/db_url.rs",
        "synapse-services/src/test_utils.rs",
        "synapse-storage/src/test_utils.rs",
        "tests/common/mod.rs",
    ];
    assert!(resolvers.len() >= 5, "the resolver list shrank; the convention must cover every copy");
    let mut gated = 0;
    for path in resolvers {
        let source = read(path);
        let (gate_line, gate_text) = gate_call(&source).unwrap_or_else(|| {
            panic!(
                "{path} must **call** synapse_common::test_isolation::test_db_fallback_allowed \
                 before using the hard-coded localhost fallback (otherwise a wrong \
                 TEST_DATABASE_URL is silently masked under CI); defining the gate in the same \
                 file does not count"
            )
        });
        let fallback_line = fallback_block_start(&source)
            .unwrap_or_else(|| panic!("{path} carries no `for … in [` fallback block to check"));
        assert!(
            gate_line < fallback_line,
            "{path} appends the hard-coded localhost fallback (line {}) before consulting the \
             gate (line {}): `{}`",
            fallback_line + 1,
            gate_line + 1,
            gate_text.trim()
        );
        gated += 1;
    }
    assert_eq!(gated, resolvers.len(), "every resolver copy must gate the fallback");
}

/// The gate predicate must bite on the exact shape that was in the tree: a copy
/// that *defines* `test_db_fallback_allowed` (or only mentions it in a comment)
/// but never calls it in `test_database_url()`.
#[test]
fn the_gate_checker_rejects_a_resolver_that_only_defines_the_gate() {
    let definition_only = concat!(
        "pub fn test_db_fallback_allowed() -> bool {\n",
        "    std::env::var_os(\"CI\").is_none()\n",
        "}\n",
        "pub fn test_database_url() -> String {\n",
        "    // See synapse_common::test_isolation::test_db_fallback_allowed.\n",
        "    for candidate in [\n",
        "        \"postgresql://synapse:synapse@localhost:5432/synapse_test\",\n",
        "    ] {\n",
        "}\n",
    );
    assert!(
        gate_call(definition_only).is_none(),
        "a copy that merely defines/mentions the gate must not satisfy the guard"
    );
    let gated = concat!(
        "pub fn test_database_url() -> String {\n",
        "    if !test_db_fallback_allowed() {\n",
        "        return String::new();\n",
        "    }\n",
        "    for candidate in [\n",
        "        \"postgresql://synapse:synapse@localhost:5432/synapse_test\",\n",
        "    ] {\n",
        "}\n",
    );
    let (gate_line, _) = gate_call(gated).expect("the gated form must be accepted");
    let fallback_line = fallback_block_start(gated).expect("fallback block");
    assert!(gate_line < fallback_line, "the gate must precede the fallback block");
    // Ordering must bite too: the same call appended *after* the block is useless.
    let gated_too_late = concat!(
        "pub fn test_database_url() -> String {\n",
        "    for candidate in [\n",
        "        \"postgresql://synapse:synapse@localhost:5432/synapse_test\",\n",
        "    ] {\n",
        "    if !test_db_fallback_allowed() {\n",
        "        return String::new();\n",
        "    }\n",
        "}\n",
    );
    let (late_gate, _) = gate_call(gated_too_late).expect("the call is still found");
    let late_block = fallback_block_start(gated_too_late).expect("fallback block");
    assert!(late_gate > late_block, "a gate placed after the fallback block must not be accepted");
}

#[test]
fn delegating_resolvers_have_no_chain_of_their_own() {
    for file in DELEGATING_RESOLVERS {
        assert!(
            delegates_to_the_shared_resolver(&read(file)),
            "{file} must resolve the test DB through \
             synapse_common::test_isolation::test_database_url() and must not carry a hard-coded \
             fallback of its own — a second chain is exactly how the CI gate got bypassed"
        );
    }
}

#[test]
fn the_delegation_checker_rejects_a_second_chain() {
    // The shape `synapse-services/src/test_config.rs` had before the fix.
    let second_chain = concat!(
        "pub fn test_database_url() -> String {\n",
        "    std::env::var(\"TEST_DATABASE_URL\")\n",
        "        .unwrap_or_else(|_| \"postgres://synapse:synapse@localhost:5432/synapse_test\".to_string())\n",
        "}\n",
    );
    assert!(!delegates_to_the_shared_resolver(second_chain), "a reintroduced second chain must be flagged");
    let delegating = "pub fn test_database_url() -> String { synapse_common::test_isolation::test_database_url() }";
    assert!(delegates_to_the_shared_resolver(delegating), "the delegating form must be accepted");
}
