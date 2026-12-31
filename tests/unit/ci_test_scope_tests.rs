//! Guard: CI must not silently scope test runs to the root package.
//!
//! ## Why this file exists
//!
//! Every `cargo nextest run` step in `.github/workflows/` was written without
//! `-p <crate>` or `--workspace`. Cargo defaults such a command to the **current
//! package** — the root crate `synapse-rust`. The six workspace members
//! (`synapse-common`, `synapse-cache`, `synapse-storage`, `synapse-e2ee`,
//! `synapse-federation`, `synapse-services`) were therefore never tested by CI.
//!
//! Measured with `--lib --all-features`:
//!
//! | scope | tests |
//! |---|---|
//! | root package only (what CI ran) | **687** |
//! | `--workspace` | **6118** |
//!
//! `synapse-common` alone holds 862 lib tests. The blind spot covered precisely
//! the layers this audit changed most (config / error / rate-limit leaf types in
//! `synapse-common`, persistence in `synapse-storage`, business logic in
//! `synapse-services`) — and it meant several guards added during the audit lived
//! in crates CI never compiled tests for.
//!
//! This is the same shape as the other gate defects found in this audit: the
//! command *looks* like it runs the suite, and its scope silently excludes most
//! of it.
//!
//! ## Activation status (read this before changing)
//!
//! Both scope-asserting tests are **active** as of 2026-09-12: the CI lib step
//! is now `--workspace` (with the known-flaky `media::tests` suite excluded to a
//! separate non-blocking step). `synapse-storage` was migrated to schema-per-test
//! isolation, so the 5464-statement replay cost that previously blocked this is
//! gone.
//!
//! ~~When the `--isolated` migration lands, remove the `#[ignore]` attributes~~
//! and add `--workspace` to the `--lib` step in `.github/workflows/ci.yml`.**
//! See `docs/archive/audit/P5_workspace_test_isolation_2026-09-11.md`.
//!
//! ## What this test enforces
//!
//! Any workflow step invoking `cargo nextest run` **without** `--test <target>`
//! must state its scope explicitly (`--workspace` or `-p`). Steps targeting an
//! explicit `--test <name>` are exempt: those targets are root-package test
//! binaries (`tests/unit`, `tests/integration`, `tests/e2e`) by construction, and
//! naming them is already an explicit scope.

use crate::common::repo_root;
use std::fs;
use std::path::PathBuf;

fn workflows_dir() -> PathBuf {
    repo_root().join(".github/workflows")
}

/// Every `cargo nextest run ...` line across all workflows.
fn nextest_invocations() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(workflows_dir()).expect("workflows dir must be readable").flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if !(name.ends_with(".yml") || name.ends_with(".yaml")) {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else { continue };
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') {
                continue;
            }
            if let Some(pos) = trimmed.find("cargo nextest run") {
                out.push((format!("{name}:{}", idx + 1), trimmed[pos..].to_string()));
            }
        }
    }
    out
}

/// A lib/test-run step must declare its scope; a `--test <target>` step is
/// already explicit.
///
/// `#[ignore]`d on purpose (user-approved trade-off): this assertion currently
/// fails because the CI scope gap is **real but not yet fixable** — widening to
/// `--workspace` pulls in `synapse-storage`'s per-test baseline replay
/// (~40–134 s/test), which needs the test-isolation consolidation first.
/// Leaving it failing would break the unit target for everyone.
///
/// **Remove the `#[ignore]` in the same commit that adds `--workspace` to the
/// `--lib` step in `ci.yml`.** See
/// `docs/archive/audit/P5_workspace_test_isolation_2026-09-11.md`.
#[test]
fn nextest_invocations_declare_their_scope() {
    let invocations = nextest_invocations();
    assert!(!invocations.is_empty(), "未在 workflows 中找到任何 `cargo nextest run` —— 若测试入口已迁移，请更新本守卫");

    let mut offenders = Vec::new();
    for (loc, cmd) in &invocations {
        let targets_test_binary = cmd.contains("--test ");
        let declares_scope =
            cmd.contains("--workspace") || cmd.contains(" -p ") || cmd.starts_with("cargo nextest run -p");
        if !targets_test_binary && !declares_scope {
            offenders.push(format!("{loc}: {cmd}"));
        }
    }

    assert!(
        offenders.is_empty(),
        "以下 nextest 调用既未指定 `--test <target>` 也未声明作用域（--workspace / -p），\
         因此只会测试**根包**，workspace crate 的测试被静默跳过。\
         实测：根包 lib 687 个 vs --workspace 6118 个。\n请补 `--workspace`（或显式 `-p`）：\n{}",
        offenders.join("\n")
    );
}

/// The lib step specifically must be workspace-wide, otherwise the
/// ~5400 workspace-crate lib tests stay unenforced.
#[test]
fn lib_test_step_covers_the_workspace() {
    let invocations = nextest_invocations();
    let lib_steps: Vec<&(String, String)> =
        invocations.iter().filter(|(_, cmd)| cmd.contains("--lib") && !cmd.contains("--test ")).collect();

    assert!(!lib_steps.is_empty(), "应存在一个 `--lib` 测试步骤；若已改名/迁移，请更新本守卫");
    for (loc, cmd) in lib_steps {
        // `--workspace` is the general fix. `-p <crate>` also declares an explicit
        // scope and is correct for a step that deliberately targets one crate
        // (e.g. the known-flaky media suite kept out of the main gate) — requiring
        // `--workspace` there would be wrong, not safer.
        let declares_scope = cmd.contains("--workspace") || cmd.contains(" -p ");
        assert!(
            declares_scope,
            "{loc} 的 `--lib` 步骤既无 `--workspace` 也无 `-p <crate>`：{cmd}\n\
             缺省时只测试根包 lib（687 个），workspace crate 的 lib 测试（合计约 5400 个）全部不执行。"
        );
    }
}

/// Sanity: the workflows directory is the one we expect.
#[test]
fn workflow_files_are_present() {
    let count = fs::read_dir(workflows_dir())
        .expect("workflows dir")
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "yml" || x == "yaml"))
        .count();
    assert!(count >= 5, "workflows 目录应包含多个 workflow，实际 {count}；路径是否变了？");
}

// ── the media exemption must not silently come back ─────────────────────────
//
// The main lib gate used to exclude `synapse-services::media::tests` (13 tests)
// because that suite had in-process cross-talk (measured: 0/1/3/3 failures across
// four runs of the same command, with the failing set drifting). §4 fixed the root
// cause (partial-schema fixture + public fallback) by switching the media pool to
// the shared isolated pool. The exclusion and its self-cleaning guard script
// `scripts/ci/check_media_exemption_still_needed.sh` were then removed.
//
// The tests below lock that removal: if anyone reintroduces the exemption (the
// `-E 'not test(/^media::tests::/)'` filter, the guard step, or the guard script),
// CI must fail loudly instead of silently shrinking coverage again. This replaces
// the old guard-contract tests, which are now moot because the script is gone.

#[test]
fn media_exemption_is_fully_removed_from_ci() {
    let root = repo_root();
    let src = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("ci.yml readable");

    // Only inspect non-comment lines (the file's comments legitimately retell
    // the history of the removal; the exemption must not exist as *configuration*).
    let code_lines: Vec<&str> = src.lines().map(str::trim).filter(|l| !l.starts_with('#')).collect();
    let code = code_lines.join("\n");

    // The main lib gate must NOT exclude media::tests any more.
    assert!(
        !code.contains("not test(/^media::tests::/)"),
        "media::tests 已修复并回归主门禁，ci.yml 不得再出现排除式 `not test(/^media::tests::/)`。\
         若串扰复发，请先修根因再考虑豁免，而不是直接加回排除式。"
    );
    // The self-cleaning guard step must be gone (its only purpose was to force
    // removal of the exemption, which is now done).
    assert!(
        !code.contains("Check media exemption is still necessary"),
        "media 豁免守卫步骤已随 §4 修复删除，ci.yml 不得再出现该步骤。"
    );
    // The guard script must be gone too.
    assert!(
        !root.join("scripts/ci/check_media_exemption_still_needed.sh").exists(),
        "media 豁免守卫脚本 scripts/ci/check_media_exemption_still_needed.sh 已随 §4 修复删除。"
    );
}

/// A7 ruling (2026-09-19, maintainer decision): `integration-test`, `build` and
/// `coverage` are deliberately **push/schedule-only**.
///
/// They need a Postgres/Redis service and minutes of runtime, so running them on
/// every PR was traded away; PR protection relies on `Repo Sanity`,
/// `Test & Lint`, `Security Audit` and `PR Benchmark Gate` instead
/// (`TESTING.md` §2.4, `docs/archive/GATE_INTEGRITY_FOLLOWUP_2026-09-19_LOG.md` §6.6).
///
/// This pins the *decision*, not just the YAML: enabling any of these on
/// `pull_request` (or dropping the push/schedule trigger that is the only place
/// they actually run) must be a conscious edit of this test plus the docs,
/// never a silent drift. Red proof: swap `schedule` for `pull_request` in any
/// job's `if:` and this test fails.
#[test]
fn push_only_ci_jobs_keep_their_deliberate_trigger_scope() {
    let root = crate::common::repo_root();
    let ci = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    let mut checked = 0;
    for job in ["integration-test", "build", "coverage"] {
        let header = format!("\n  {job}:\n");
        let start = ci.find(&header).unwrap_or_else(|| panic!("the `{job}` job must exist in ci.yml"));
        let rest = &ci[start..];
        let end = rest[1..].find("\n  [a-z]").map_or(rest.len(), |offset| offset + 1);
        let block = &rest[..end];
        let job_if = &block[..block.find("steps:").unwrap_or(block.len())];
        assert!(
            job_if.contains("github.event_name == 'push'") && job_if.contains("github.event_name == 'schedule'"),
            "the `{job}` job must stay push/schedule-only (TESTING.md §2.4): it is the only place this gate runs"
        );
        assert!(
            !job_if.contains("pull_request"),
            "the `{job}` job must not gain a pull_request trigger without a deliberate ruling (update this test and TESTING.md §2.4)"
        );
        checked += 1;
    }
    assert_eq!(checked, 3, "the push-only job list shrank; the ruling covers exactly these three jobs");
}

/// 收回 `NEXTEST_RETRIES`（2026-09-20）：重试把偶发失败重跑成"绿"。
///
/// main 上那 11 个 `out of shared memory` 克隆失败，就是靠 `NEXTEST_RETRIES: 2`
/// 在两轮里被重跑成 flaky 而不是红的（§14.13）；而根因（锁表）当时**根本没被修**。
/// flake 的正确处理是修根因或给它专用 `--test-threads 1` 车道，不是重试。
///
/// **红证明**：把 `NEXTEST_RETRIES: 2` 加回任一 nextest 步骤 → 本测试 FAILED。
#[test]
fn ci_nextest_steps_do_not_retry_flaky_tests() {
    let ci = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).expect("read ci.yml");
    assert!(
        !ci.contains("NEXTEST_RETRIES:"),
        "ci.yml 不得再给 nextest 步骤设 NEXTEST_RETRIES：它把偶发失败重跑成绿，\
         掩盖过 main 上 11 个 `out of shared memory`（§14.13）。要处理 flake 请修根因，\
         或给它专用 `--test-threads 1` 车道。"
    );
}

/// 绝对延迟断言的用例必须**既**被并行步骤排除、**又**在单线程车道里真跑。
///
/// 只排除 = 永久不跑；只加车道 = 并行与串行各跑一遍（并发时仍会红）。
/// `#[serial]`（serial_test，未开 file_locks）在 nextest 下**不生效**：每个测试一个
/// 进程，进程内互斥形同虚设 —— 真正串行的只有 `--test-threads 1`。
///
/// **红证明**：删掉并行步骤里的 `-E 'not test(/…/)'`（或车道里的 `--test-threads 1`、
/// `require_tests_ran.sh`）→ 本测试 FAILED。
#[test]
fn latency_tests_are_excluded_from_parallel_and_run_in_a_serial_lane() {
    let ci = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).expect("read ci.yml");
    let pattern = "friend_room_service::tests::bench_friend_list_";
    assert!(
        ci.contains(&format!("-E 'not test(/{pattern}/)'")),
        "并行 lib 步骤必须用 `-E 'not test(/{pattern}/)'` 排除绝对延迟断言的用例"
    );
    let lane = ci.find("Run latency benchmarks serially").expect("必须存在单线程延迟车道步骤");
    let lane_block = &ci[lane..];
    let end = lane_block[1..].find("\n      - name:").map_or(lane_block.len(), |offset| offset + 1);
    let lane_block = &lane_block[..end];
    assert!(
        lane_block.contains("--test-threads 1"),
        "延迟车道必须以 --test-threads 1 运行（nextest 每测试一进程，`#[serial]` 不生效）"
    );
    assert!(
        lane_block.contains(&format!("test(/{pattern}/)")),
        "延迟车道必须用同一个模式选中这批用例，否则它们既不在并行步骤、也不在车道里（永久不跑）"
    );
    assert!(
        lane_block.contains("require_tests_ran.sh"),
        "延迟车道必须用 require_tests_ran.sh 包裹：过滤器不再匹配时这步必须失败，而不是空转报绿"
    );
}

/// 慢速车道"必须真的跑过"的哨兵（§14.14）。
///
/// 最近 30 个 CI run 里 `Integration Tests` / `Code Coverage` / `Build Check`
/// **全部 skipped**（`needs: test` 长期红），而唯一兜底 weekly schedule 的最近 5 次
/// run 每个 job 都在 2–11s 内失败、一个 step 都没执行 ⇒ 这三条门禁从未真正执行过。
/// 哨兵把"要求的车道必须真的跑了"变成退出码；这条测试钉住哨兵本身不会被删/被架空。
///
/// **红证明**：从 `ci-summary.needs` 删掉 `coverage` → 本测试 FAILED；把任一慢速 job 的
/// `if` 里的 `run_slow_tier` 分支删掉 → FAILED。
#[test]
fn ci_summary_sentinel_requires_the_slow_tier_to_have_run() {
    let ci = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).expect("read ci.yml");
    let sentinel = ci.find("Sentinel — required lanes actually ran").expect("ci-summary 必须有慢速车道哨兵步骤");
    let block = &ci[sentinel..];
    for needle in ["TEST_RESULT", "INTEGRATION_RESULT", "COVERAGE_RESULT", "BUILD_RESULT", "did not run"] {
        assert!(block.contains(needle), "哨兵必须检查 {needle}（否则它无法证明被要求的车道真的跑过）");
    }
    // Anchor on the `ci-summary` job itself: `coverage`'s own
    // `needs: [integration-test, changes]` line would otherwise match first.
    let summary_start = ci.find("\n  ci-summary:\n").expect("ci-summary job must exist");
    let needs_line = ci[summary_start..]
        .lines()
        .find(|line| line.trim_start().starts_with("needs:"))
        .expect("ci-summary must have a needs line");
    assert!(
        needs_line.contains("coverage"),
        "ci-summary 的 needs 必须含 coverage，否则摘要可能早于覆盖率先结束：{needs_line}"
    );
    assert!(ci.contains("run_slow_tier"), "workflow_dispatch 必须提供 run_slow_tier 输入（慢速车道的按需触发路径）");
    let mut checked = 0;
    for job in ["integration-test", "build", "coverage"] {
        let header = format!("\n  {job}:\n");
        let start = ci.find(&header).unwrap_or_else(|| panic!("the `{job}` job must exist in ci.yml"));
        let rest = &ci[start..];
        let end = rest[1..].find("\n  [a-z]").map_or(rest.len(), |offset| offset + 1);
        assert!(
            rest[..end].contains("run_slow_tier"),
            "`{job}` 的 if 必须认 run_slow_tier 输入，否则 dispatch 无法强制慢速车道"
        );
        checked += 1;
    }
    assert_eq!(checked, 3, "按需慢速车道覆盖的 job 数变了；请同步 §14.14 的说明");
}

/// `require_tests_ran.sh` 必须能看穿 ANSI 颜色。
///
/// workflow 级 `CARGO_TERM_COLOR: always` 让 nextest 即使在管道里也带颜色，
/// 日志里是 `\x1b[32;1m    Starting\x1b[0m \x1b[1m3\x1b[0m tests`；裸
/// `grep 'Starting [0-9]* tests'` 因此匹配不到，脚本会对一个**真跑了 3 个测试**的
/// 步骤报 `ran ZERO tests` 并 exit 1（CI 实测 2026-09-20：新增的
/// "Run latency benchmarks serially" 车道 3/3 passed 却被判空转）。本地没复现是因为
/// 本地没有 `CARGO_TERM_COLOR=always`。
///
/// 三种输入都要对：带颜色的非零 ⇒ 绿；带颜色的 `0 passed` ⇒ 红（颜色不能把真空转
/// 一起放过）；无颜色的 libtest ⇒ 行为不变。
///
/// **红证明**：把脚本里的 `strip_ansi` 去掉（回到裸 `grep "$log"`）→ 本测试 FAILED。
#[test]
fn require_tests_ran_sees_through_ansi_color() {
    let script = repo_root().join("scripts/ci/require_tests_ran.sh");
    let run = |body: &str| {
        std::process::Command::new("bash")
            .arg(&script)
            .arg("bash")
            .arg("-c")
            .arg(body)
            .output()
            .expect("require_tests_ran.sh must be runnable")
    };
    let combined = |out: &std::process::Output| {
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    };

    let colored_ok =
        run(r#"printf '\033[32;1m    Starting\033[0m \033[1m3\033[0m tests across \033[1m9\033[0m binaries\n'"#);
    assert!(
        colored_ok.status.success(),
        "带 ANSI 颜色的 `Starting 3 tests` 必须被判为「真的跑了」：\n{}",
        combined(&colored_ok)
    );

    let colored_zero = run(r#"printf '\033[32;1mtest result\033[0m: ok. 0 passed; 0 failed\n'"#);
    assert!(!colored_zero.status.success(), "带 ANSI 颜色的 `0 passed` 必须仍然判红：\n{}", combined(&colored_zero));

    let plain_ok = run(r#"printf 'test result: ok. 12 passed; 0 failed; 0 ignored\n'"#);
    assert!(plain_ok.status.success(), "无颜色的 `12 passed` 必须仍然绿：\n{}", combined(&plain_ok));

    // ⚠️ 大数据量 + 命中出现在最前面。
    //
    // 旧实现是 `strip_ansi <"$log" | grep -qE …`：`grep -q` 命中即退出，上游 `sed` 收到
    // SIGPIPE，而 `set -o pipefail` 会把整条管道的状态变成 141 ⇒ `! pipeline` 为真 ⇒
    // **明明命中却被判 "ran ZERO tests"**。触发条件是"日志大于一个管道缓冲（~64 KB）且命中
    // 靠前"——2026-09-30 CI 实测：`Gated modules actually run tests (D-25)` 的 **friend_room**
    // 行（113 个用例、`CARGO_TERM_COLOR=always` 的彩色输出）在两条 all-features 车道上都
    // 这样红，而同一份日志里就有 `Starting 113 tests`。本用例把那个形状钉住：4000 行输出、
    // 命中在第 1 行，必须判绿。
    let big_ok = run(
        r#"printf '\033[32;1m    Starting\033[0m \033[1m113\033[0m tests across \033[1m9\033[0m binaries\n'; for i in $(seq 1 4000); do echo "        PASS [   0.010s] ( $i/113) synapse-storage friend_room::db_tests::case_$i"; done"#,
    );
    assert!(
        big_ok.status.success(),
        "大日志（超过一个管道缓冲）且命中在最前面时必须判绿（否则 sed 的 SIGPIPE 会被 pipefail 当成\"没跑测试\"）：\n{}",
        combined(&big_ok)
    );

    // ⚠️ 单数形态。nextest 只选中 1 条用例时打印的是
    // `Starting 1 test across 1 binary (22 tests skipped)`，不是 `tests`。
    // CI 实测 2026-10-27（run 40513351117）：两条 isolation 车道的
    // `Appservice statistics cost gate`（`-E 'test(statistics_per_service_cost)'`）
    // 日志里明明是 `PASS [3.331s] (1/1) …` + `Summary 1 test run: 1 passed`，
    // 却都红在 `this step ran ZERO tests` —— 该步骤自 `ea8276d8e` 引入起从未绿过。
    let single_ok = run(
        r#"printf '    Starting 1 test across 1 binary (22 tests skipped)\n        PASS [   3.331s] (1/1) synapse-rust::performance_manual appservice_scheduler_perf_tests::tests::statistics_per_service_cost_does_not_grow_with_service_count\n────────────\n     Summary [   3.331s] 1 test run: 1 passed, 22 skipped\n'"#,
    );
    assert!(
        single_ok.status.success(),
        "nextest 只跑 1 条时的单数形态 `Starting 1 test` 必须判绿（复数正则会把\"真跑了 1 条\"误判成空转）：\n{}",
        combined(&single_ok)
    );

    // 反控：单数正则不能把**真的 0 条**也放过（`started 0 tests` 不该匹配）。
    let single_zero = run(r#"printf '    Starting 0 tests across 1 binary\n'"#);
    assert!(!single_zero.status.success(), "放宽到单数后，`Starting 0 tests` 仍必须判红：\n{}", combined(&single_zero));
}

/// Build Check 的 matrix 里有一个 **feature 列表为空**的车道（`core-matrix-min`，
/// 证明不打开任何可选 feature 也能编译）。把 matrix 值直接插进命令行会变成
/// `--features  --locked`，cargo 直接报
/// `error: a value is required for '--features <FEATURES>' but none was supplied`
/// —— 本 job 第一次真正执行时（run 35517095792）就是这样红的（§14.14）。
///
/// 判据：ci.yml 不得出现裸插值 `--features ${{ matrix`；Build 步骤必须先把
/// matrix 值放进 shell 变量并判空。
///
/// **红证明**：把 Build 步骤改回
/// `run: cargo build --release --no-default-features --features ${{ matrix.profile.features }} --locked`
/// → 本测试 FAILED。
#[test]
fn build_matrix_features_are_not_interpolated_raw() {
    let ci = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).expect("read ci.yml");
    assert!(
        ci.contains("features: \"\""),
        "Build Check 的 matrix 必须仍有一个空 feature 列表的车道（core-matrix-min），否则本守卫的前提消失"
    );
    assert!(
        !ci.contains("--features ${{ matrix"),
        "不得把 matrix 的 features 直接插进命令行：空值会让 cargo 报 \
         `a value is required for '--features <FEATURES>' but none was supplied`"
    );
    assert!(
        ci.contains("PROFILE_FEATURES: ${{ matrix.profile.features }}")
            && ci.contains("if [ -n \"${PROFILE_FEATURES}\" ]"),
        "Build 步骤必须把 matrix features 放进 shell 变量并判空后再决定是否传 --features"
    );
}

/// 供应链门禁必须先清掉 runner 镜像里那份**半成品** RustSec DB。
///
/// `cargo audit` 把 DB clone 到 `${CARGO_HOME}/advisory-db`，并**拒绝**把它初始化进一个
/// 非空目录。GitHub runner 镜像自带一个残留的 `~/.cargo/advisory-db`，于是本 job
/// 第一次真正执行时（run 35517095792）报
/// `error: couldn't fetch advisory database: git operation failed: failed to prepare clone
///  -> Refusing to initialize the non-empty directory as '/home/runner/.cargo/advisory-db'`，
/// 后面的 `jq` 再对空 JSON 报 parse error（§14.14）。
///
/// **红证明**：删掉脚本里 `cargo audit` 之前那行 `rm -rf … advisory-db` → 本测试 FAILED。
#[test]
fn supply_chain_gate_resets_the_cached_advisory_db() {
    let gate =
        fs::read_to_string(repo_root().join("scripts/ci/supply_chain_gate.sh")).expect("read supply_chain_gate.sh");
    let audit = gate.find("cargo audit \\").or_else(|| gate.find("cargo audit")).expect("脚本必须调用 cargo audit");
    let before = &gate[..audit];
    let cleanup = before
        .rfind("advisory-db")
        .expect("cargo audit 之前必须先重置缓存的 advisory-db（否则非空目录会让 fetch 失败）");
    assert!(
        before[..cleanup].contains("rm -rf"),
        "重置 advisory-db 必须用 `rm -rf`（runner 镜像里那份可能是半成品 git 目录）"
    );
}

/// `rand::rng()` 的 CI 步骤必须是**棘轮**，而且 baseline 必须等于实测值。
///
/// `.cargo/audit.toml` 对 RUSTSEC-2026-0097 的裁定是"禁止**新增** `rand::rng()`
/// 用法"（本项目不在暴露面内：用 tracing_subscriber 而非自定义 logger）。旧步骤写成
/// 绝对禁令 `if git grep -n "rand::rng()" -- '*.rs'; then exit 1; fi`，而树上有
/// **47 处**存量 ⇒ 永远不可能绿；又因为该 job 长期死在更早的 advisory-db 步骤，
/// 它从未被执行过（§14.14.1）。
///
/// 本测试钉住三件事：① ci.yml 调棘轮脚本而不是绝对禁令；② baseline 文件存在且是整数；
/// ③ baseline == 实测计数（松了会放过新增，紧了会假红）。
///
/// **扫描面排除本文件**：本守卫必须写出被禁模式（文档注释、断言消息、它自己那条 `git grep`
/// 命令），否则无法自证能变红；不排除的话这 8 处自指命中会把实测值从 33 抬到 41。这里的
/// 排除路径与 `scripts/ci/check_rand_rng_ratchet.sh` 的 `EXCLUDE_GUARD` **必须一致**，
/// 否则两者算出的实测值不同 —— 本测试当场变红。
///
/// **红证明**：往任意 `.rs` 加一处 `rand::rng()` → 本测试 FAILED（且棘轮脚本同时 FAILED）；
/// 把 ci.yml 改回绝对禁令 → FAILED。
#[test]
fn rand_rng_step_is_a_ratchet_with_an_honest_baseline() {
    let root = repo_root();
    let ci = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    assert!(
        ci.contains("scripts/ci/check_rand_rng_ratchet.sh"),
        "Security Audit 必须调用 `scripts/ci/check_rand_rng_ratchet.sh`"
    );
    assert!(
        !ci.contains("Assert rand::rng() is unused"),
        "不得回到绝对禁令步骤 `Assert rand::rng() is unused`：树上有 33 处存量，政策是禁止新增"
    );

    let measured = std::process::Command::new("bash")
        .arg("-c")
        .arg("git grep -n 'rand::rng()' -- '*.rs' ':(exclude)tests/unit/ci_test_scope_tests.rs' | wc -l")
        .current_dir(&root)
        .output()
        .expect("git grep must be runnable");
    let measured: usize =
        String::from_utf8_lossy(&measured.stdout).trim().parse().expect("git grep count must be an integer");
    let baseline_raw =
        fs::read_to_string(root.join("scripts/ci/rand_rng_baseline")).expect("rand_rng_baseline must exist");
    let baseline: usize = baseline_raw.trim().parse().expect("rand_rng_baseline must be a single integer");
    assert_eq!(
        measured, baseline,
        "rand::rng() 的 baseline 必须等于实测计数（实测 {measured} / baseline {baseline}）：\
         偏松会放过新增用法，偏紧会假红。收紧/放宽都要走 \
         `bash scripts/ci/check_rand_rng_ratchet.sh --update` 并说明理由。"
    );
}

/// `room_aliases` 的主键列是 `room_alias`，不是 `alias`。
///
/// 写 `DELETE FROM room_aliases WHERE alias = $1` 会 `42703 column "alias" does not
/// exist`。这个错列名存在于 `tests/integration/api_federation_tests.rs` 的清理代码里，
/// 而 integration 目标在 CI 里从未真正跑过（§14.14.1），所以直到慢速车道第一次执行
/// 才暴露。本守卫扫全部 `.rs`，防止同一列名漂移再犯。
///
/// **扫描面排除本文件**：理由同 `rand_rng_step_is_a_ratchet_with_an_honest_baseline` ——
/// 本守卫的文档注释与扫描命令里各有一份被禁模式，不排除就会自己告自己。
///
/// **红证明**：把任一处改回 `room_aliases WHERE alias` → 本测试 FAILED。
#[test]
fn no_source_queries_a_non_existent_room_aliases_column() {
    let root = repo_root();
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg("git grep -n 'room_aliases WHERE alias' -- '*.rs' ':(exclude)tests/unit/ci_test_scope_tests.rs' || true")
        .current_dir(&root)
        .output()
        .expect("git grep must be runnable");
    let hits = String::from_utf8_lossy(&out.stdout);
    assert!(
        hits.trim().is_empty(),
        "`room_aliases` 的列名是 `room_alias`：以下位置仍在用不存在的 `alias` 列（SQLSTATE 42703）:\n{hits}"
    );
}

/// 慢速车道的 integration 步骤必须**报出全部失败**，而不是只报第一个；并且并发度不得
/// 超过 CI 锁预算能承受的上限。
///
/// nextest 默认 `fail-fast = true`（`.config/nextest.toml` 只定义了 `ci`/`tdd`/`test`
/// 三个 profile，该步骤用的是**默认** profile）。run 35542783982 因此中止在
/// `tests/integration/api_federation_tests.rs` 的清理语句（错列名，SQLSTATE 42703）上：
/// 1424 个测试只跑了 139 个，后面还有多少失败**无从得知** —— 而这条车道一轮 15–40 分钟，
/// N 个缺陷要摊成 N 轮。`--no-fail-fast` 只是不再**隐藏**失败，不改变计数与退出码，
/// 也不是 retry（retry 会掩盖 flake，见 `ci_nextest_steps_do_not_retry_flaky_tests`）。
///
/// `--test-threads` ≤ 4：run 35553786373 全量跑完 1424 条后只剩 3 条红，且 3 条全是
/// `53200 out of shared memory`（PostgreSQL 锁表被"并发克隆 227 表模板 schema"挤爆，
/// hint 是 `increase max_locks_per_transaction`）—— 基础设施故障。CI 的 postgres
/// service container **无法**传 `-c max_locks_per_transaction`（runner 把 `-c` 当
/// `--cpu-shares`，见 §14.13 ③），所以唯一的结构性杠杆是降并发。
///
/// **红证明**：把该步骤 `run:` 末尾的 `--no-fail-fast` 删掉 → 本测试 FAILED；
/// 把 `--test-threads` 改回 6 → 本测试 FAILED。
#[test]
fn integration_step_reports_every_failure() {
    let ci = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).expect("read ci.yml");
    let step = ci
        .split("- name: ")
        .find(|s| s.starts_with("Run integration tests (--test integration)"))
        .expect("ci.yml 必须有 `Run integration tests (--test integration)` 步骤");
    let run = step
        .lines()
        .find(|l| l.trim_start().starts_with("run: cargo nextest run"))
        .expect("该步骤必须有 cargo nextest run 命令");
    assert!(
        run.contains("--test integration") && run.contains("--all-features"),
        "integration 步骤必须仍然跑全量 integration 目标：{run}"
    );
    assert!(
        run.contains("--no-fail-fast"),
        "integration 步骤必须带 `--no-fail-fast`：nextest 默认 fail-fast，会让一轮慢速车道只报\
         第一个失败（run 35542783982：1424 个测试只跑了 139 个）。实际命令：{run}"
    );
    assert!(
        run.contains("--test-threads 4") || run.contains("--test-threads 3") || run.contains("--test-threads 2"),
        "integration 步骤的并发必须 <= 4：CI 的 postgres 无法加大 max_locks_per_transaction\
         （runner 把 service container 的 `-c` 当 `--cpu-shares`，§14.13 ③），而 6 并发克隆\
         227 表模板 schema 会挤爆锁表，run 35553786373 因此有 3/1424 条 `53200 out of shared\
         memory`。实际命令：{run}"
    );
}
///
/// 背景（§14.14.6）：解析器修好 cargo-geiger 0.13 的 schema 之后，这道门禁第一次给出真判定
/// —— 当时是 production unsafe = 2 / test-only = 8 —— 于是"production 硬零、无白名单"的政策被违反。
/// 裁定：改成"极紧的逐条棘轮"——只许减少，减少时**必须**同步收紧基线，每一处都要在基线里
/// 写明理由与 `review_by`，并且**逐条清单之和必须等于总数**（否则基线写的和门禁管的是两回事）。
///
/// 2026-09-22 收紧：B'（`298f74b8`）把那 2 处 production unsafe 搬进了测试目标，基线却一直
/// 停在 2/8 ⇒ 门禁此后每次都报"production unsafe decreased (2 -> 0)"。实测（10/10 workspace 包
/// prod 全 0、`packages_without_metrics` 为空）后基线改为 **prod=0 / test=9**；
/// 2026-12-31 重新实测（同口径）后 test-only 由 9 收紧到 **8**（prod 仍为 0）。
///
/// 本测试用**合成报告**离线驱动脚本（不需要 cargo-geiger），钉住 5 件事：
/// ① 与仓库基线一致的 prod=0 / test=8 ⇒ exit 0；② prod=1 ⇒ exit 1（有人新增）：
/// ③ prod=0 对**合成基线 prod=1** ⇒ exit 1（好事，但必须收紧基线；仓库基线已是 0，无法表达下降，
/// 故用合成基线保住这条分支的红证明）；④ test=9 ⇒ exit 1；⑤ 逐条清单之和与总数
/// 不一致的基线 ⇒ exit 2。
///
/// **红证明**：把 Gate 1 改回硬零（`prod_total > 0 ⇒ FAIL`）→ ① 变成 exit 1，本测试 FAILED；
/// 把 `validate_baseline_keys` 的求和校验删掉 → ⑤ 变成 exit 0，本测试 FAILED。
#[test]
fn cargo_geiger_gate_is_a_one_way_ratchet() {
    let root = repo_root();
    let tmp = std::env::temp_dir().join(format!("dsh-geiger-guard-{}", std::process::id()));
    fs::create_dir_all(&tmp).expect("create temp dir for synthetic reports");

    // 合成报告的形状与 cargo-geiger 0.13 一致：`packages` 是 list，计数器嵌套在
    // `unsafety.used.exprs.unsafe_`，workspace 成员用 `id.source = {"Path": …}` 标记。
    // 用 `str::replace` 而不是 `format!`，省掉 JSON 花括号的转义噪音。
    let write_pair = |prod: i64, test: i64, tag: &str| -> (std::path::PathBuf, std::path::PathBuf) {
        const TEMPLATE: &str = r#"{"packages":[{"package":{"id":{"name":"synapse-rust","version":"0.1.0","source":{"Path":"file:///w/root"}}},"unsafety":{"used":{"exprs":{"safe":1,"unsafe_":USED}}}}],"packages_without_metrics":[],"used_but_not_scanned_files":[]}"#;
        let report = |used: i64| TEMPLATE.replace("USED", &used.to_string());
        let prod_path = tmp.join(format!("prod-{tag}.json"));
        let all_path = tmp.join(format!("all-{tag}.json"));
        fs::write(&prod_path, report(prod)).expect("write synthetic prod report");
        fs::write(&all_path, report(prod + test)).expect("write synthetic all report");
        (prod_path, all_path)
    };

    let script = root.join("scripts/ci/run_cargo_geiger.py");
    let repo_baseline = root.join("scripts/ci/geiger_baseline.json");
    let run = |prod: i64, test: i64, tag: &str, baseline: &std::path::Path| -> i32 {
        let (p, a) = write_pair(prod, test, tag);
        let out = std::process::Command::new("python3")
            .arg(&script)
            .arg("--prod-report")
            .arg(&p)
            .arg("--all-report")
            .arg(&a)
            .arg("--baseline")
            .arg(baseline)
            .output()
            .expect("run_cargo_geiger.py must be runnable with python3");
        let code = out.status.code().unwrap_or(-1);
        if std::env::var_os("GEIGER_GUARD_VERBOSE").is_some() {
            eprintln!(
                "--- prod={prod} test={test} baseline={} -> {code}\n{}{}",
                baseline.display(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        code
    };

    assert_eq!(run(0, 8, "ok", &repo_baseline), 0, "基线内的 prod=0/test=8 必须 PASS");
    assert_eq!(run(1, 8, "prod-increase", &repo_baseline), 1, "prod 从 0 增加到 1 必须 FAIL（单向棘轮）");
    assert_eq!(run(0, 9, "test-increase", &repo_baseline), 1, "test-only 超过基线必须 FAIL");

    // ③ 仓库基线已经是 prod=0，"下降"无法用它表达 ⇒ 用合成基线 prod=1 保住这条分支的红证明。
    let prod_one_baseline = tmp.join("prod-one-baseline.json");
    fs::write(
        &prod_one_baseline,
        r#"{"prod_unsafe_total":1,"test_unsafe_total":9,
            "prod_unsafe_sites":[{"package":"x","count":1,"why":"synthetic","review_by":"2099-01-01"}],
            "test_unsafe_sites":[{"package":"y","count":9,"why":"synthetic","review_by":"2099-01-01"}]}"#,
    )
    .expect("write synthetic prod=1 baseline");
    assert_eq!(run(0, 9, "decrease", &prod_one_baseline), 1, "prod 降到 0 必须 FAIL 并要求收紧基线");

    // ⑤ 逐条清单之和 != 总数：基线在骗人，必须 exit 2 而不是照常判定。
    let bad_baseline = tmp.join("bad-baseline.json");
    fs::write(
        &bad_baseline,
        r#"{"prod_unsafe_total":1,"test_unsafe_total":9,
            "prod_unsafe_sites":[{"package":"x","count":1,"why":"synthetic","review_by":"2099-01-01"}],
            "test_unsafe_sites":[{"package":"y","count":8,"why":"synthetic","review_by":"2099-01-01"}]}"#,
    )
    .expect("write synthetic baseline");
    assert_eq!(run(1, 9, "sum-mismatch", &bad_baseline), 2, "逐条清单之和与总数不一致必须 exit 2");

    let _ = fs::remove_dir_all(&tmp);
}

/// Snapshot gate 必须是 **insta assert-only**，并且不依赖 cargo-insta。
///
/// 这条门禁在真 CI 里两次执行、两次因 cargo-insta 的 CLI 语义变动而红：
///   ① run `35563084512`：`--no-review` 在 cargo-insta 1.48 已被删除
///      （`error: unexpected argument '--no-review' found`）；
///   ② run `35571855133`：改用 `--check --test-runner nextest -- --all-features … --test unit`
///      后，`--` 之后的 **cargo/nextest 旗标被当成测试二进制参数**传下去，
///      nextest 报 `failed to parse test binary arguments … arguments are unsupported`。
/// 结论：工具链语义反复变动，而"快照漂移必须红"**不需要它** —— insta 在 `INSTA_UPDATE=no`
/// 下就会让漂移的测试失败。因此本步骤改为直接用 nextest 跑 unit 目标 + 显式 assert-only 模式
/// + `.snap.new` 兜底检查，并删除 cargo-insta 的安装步骤。
///
/// 判定：① ci.yml 里**没有** `cargo insta` / `cargo-insta`（工具已移除）；
/// ② 该步骤跑 `cargo nextest run --test unit --all-features`（20 个 unit 快照的覆盖来源）；
/// ③ 显式 `INSTA_UPDATE: "no"`（只断言、不写 `.snap.new`，不依赖环境里的 CI 变量）；
/// ④ 有 `.snap.new` 兜底检查（已提交 + 未跟踪两种）；⑤ 并发 ≤ 4（锁预算，同 integration）。
///
/// **红证明**：删掉 `INSTA_UPDATE` → FAILED；把 `cargo insta test` 加回来 → FAILED；
/// 删掉 `.snap.new` 兜底检查 → FAILED。
#[test]
fn snapshot_gate_is_insta_assert_only() {
    let ci = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).expect("read ci.yml");
    // 只看**非注释行**：本步骤的注释里必须能解释"为什么不再用 cargo-insta"，
    // 否则守卫会把自己的说明文字当成违规（扫描型守卫的老坑）。
    let insta_tool_lines: Vec<&str> = ci
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !t.starts_with('#')
                && (t.contains("cargo insta test") || t.contains("cargo-insta") || t.contains("tool: cargo-insta"))
        })
        .collect();
    assert!(
        insta_tool_lines.is_empty(),
        "Snapshot gate 不得再依赖 cargo-insta（它的 CLI 语义两次把这条门禁弄红：`--no-review` 被删、\
         `--` 之后的 cargo 旗标被当成测试二进制参数），而 insta 自身的 `INSTA_UPDATE=no` 已足够。\
         违规行：{insta_tool_lines:?}"
    );
    let step =
        ci.split("- name: ").find(|s| s.starts_with("Snapshot gate")).expect("ci.yml 必须有 `Snapshot gate` 步骤");
    let run = step
        .lines()
        .find(|l| l.trim_start().starts_with("cargo nextest run --test unit"))
        .unwrap_or_else(|| panic!("Snapshot gate 必须用 `cargo nextest run --test unit` 跑 unit 快照：\n{step}"));
    assert!(
        run.contains("--all-features") && run.contains("--test unit"),
        "Snapshot gate 必须在 `--all-features` 下跑 unit 目标（fast tier 的 unit 车道是 \
         `--features test-utils` 或带 `-E` 的子集，覆盖不到这 20 个快照）：{run}"
    );
    assert!(
        !run.contains("--test-threads 8")
            && (run.contains("--test-threads 4")
                || run.contains("--test-threads 3")
                || run.contains("--test-threads 2")
                || run.contains("--test-threads 1")),
        "Snapshot gate 的并发必须 <= 4（CI 锁预算，同 integration 车道）：{run}"
    );
    assert!(
        step.contains("INSTA_UPDATE: \"no\"") || step.contains("INSTA_UPDATE: no"),
        "Snapshot gate 必须显式设 `INSTA_UPDATE=no`（只断言、绝不写 `.snap.new`），\
         否则漂移会被写成待接受文件而门禁可能放行"
    );
    assert!(
        step.contains("git ls-files --error-unmatch '*.snap.new'")
            && step.contains("git ls-files --others --exclude-standard '*.snap.new'"),
        "Snapshot gate 必须有 `.snap.new` 兜底检查（已提交与未跟踪两种）"
    );
}

/// 供应链例外（advisory ignore）必须**三件事同时成立**，否则红：
///
/// ① `deny.toml` 的 `ignore` 是 `.cargo/audit.toml` 的**子集**（cargo-deny 不得忽略一条
///    在理由单一真相源里根本不存在的 advisory）；注意**不要求两边相等** —— 同一个编号在
///    两个工具里命中面可能不同（实测：`RUSTSEC-2024-0436`/paste 在 cargo-audit 侧命中，
///    在 cargo-deny 侧是 `warning[advisory-not-detected]`），强行让清单"看起来一致"只会
///    在某一侧留下死条目；
/// ② `.cargo/audit.toml` 里每个被 ignore 的编号都**有注释说明**（理由单一真相源就在那里）；
/// ③ 两份文件里的每个 `Review-by YYYY-MM-DD` 都**没有过期**。
///
/// 为什么需要 ③：2026-09-21 复核发现三条裁定日期早就过期（RUSTSEC-2023-0071 /
/// RUSTSEC-2024-0436 的 2026-06-30、RUSTSEC-2026-0097 的 2026-05-15），同时**三条
/// ignore 已经不再匹配任何依赖**（derivative / proc-macro-error2 已不在 Cargo.lock，
/// rand 0.8.7/0.9.5 落在 advisory 的 `patched` 区间内）。没有任何门禁检查这些日期，
/// 所以它们只会烂在那里：`cargo-audit` 不读 `review-by`，过期不会红。日期一烂，
/// 一条不再匹配的 ignore 就变成"依赖降级回受影响版本时继续静默放行"的通道 ——
/// 门禁看起来更严，实际更弱。
///
/// 这两件事在 `docs/archive/audit/PROJECT_ACTUAL_ISSUES_2026-09-14.md` M-6 里已被记录过
/// （cargo-deny 报了 3 条 `warning[advisory-not-detected]`），但当时建议"3 条全删"，
/// 没有核对 cargo-audit 侧，所以一直没修。
///
/// `docs/security/ci-security-grading.md` 里还曾有一份**第三份**例外清单表格（已删：
/// 它列了配置里根本没有的 RUSTSEC-2025-0123，又漏了配置里的 RUSTSEC-2024-0388），
/// 那正是"同一职责两份实现必然漂移"的例子。
///
/// **红证明**：把任一 `Review-by` 改成 `2020-01-01` → FAILED；往 `deny.toml` 的清单里
/// 加一个 `.cargo/audit.toml` 没有的编号 → FAILED。
#[test]
fn advisory_review_dates_are_not_overdue() {
    let root = repo_root();
    let today = std::process::Command::new("date")
        .arg("-u")
        .arg("+%F")
        .output()
        .expect("`date` must be runnable (guards run on macOS and ubuntu runners)");
    let today = String::from_utf8_lossy(&today.stdout).trim().to_string();
    assert!(
        today.len() == 10 && today.as_bytes()[4] == b'-',
        "`date -u +%F` 必须给出 ISO 日期（字符串比较按字典序 == 按时间序）：{today}"
    );

    let read =
        |relative: &str| fs::read_to_string(root.join(relative)).unwrap_or_else(|e| panic!("read {relative}: {e}"));
    let audit = read(".cargo/audit.toml");
    let deny = read("deny.toml");

    // 只取 `ignore = [ … ]` 块里的编号：注释里提到的编号（含"已删除"说明）不算清单成员。
    // 块尾必须用行首的 `\n]` 定位 —— 块内注释可能含方括号（如 `[patch.crates-io]`），
    // 用第一个 `]` 会提前截断，把后半段清单吞掉（实测会漏掉 paste 那条）。
    let ignore_ids = |text: &str, file: &str| -> Vec<String> {
        let start = text.find("ignore = [").unwrap_or_else(|| panic!("{file} 必须有 `ignore = [` 块"));
        let rest = &text[start..];
        let end = rest.find("\n]").unwrap_or_else(|| panic!("{file} 的 `ignore = [` 块必须闭合"));
        let block = &rest[..end];
        let mut ids = Vec::new();
        let mut cursor = 0usize;
        while let Some(offset) = block[cursor..].find("RUSTSEC-") {
            let at = cursor + offset;
            let id: String = block[at..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
            ids.push(id);
            cursor = at + 1;
        }
        ids.sort();
        ids.dedup();
        ids
    };

    let audit_ids = ignore_ids(&audit, ".cargo/audit.toml");
    let deny_ids = ignore_ids(&deny, "deny.toml");
    assert!(!audit_ids.is_empty(), ".cargo/audit.toml 的 ignore 清单不该是空的（守卫前提消失）");
    for id in &deny_ids {
        assert!(
            audit_ids.contains(id),
            "`deny.toml` 里的 {id} 不在 `.cargo/audit.toml` 的清单里：cargo-deny 的 ignore \
             必须是 cargo-audit 那份（理由与复核证据的单一真相源）的子集，否则就是一条没有\
             任何理由记录的白名单"
        );
    }
    for id in &audit_ids {
        assert!(
            audit.lines().any(|line| line.trim_start().starts_with('#') && line.contains(id.as_str())),
            "被 ignore 的 {id} 必须在 .cargo/audit.toml 里带注释说明理由与 `Review-by` 日期"
        );
    }

    for (file, text) in [(".cargo/audit.toml", &audit), ("deny.toml", &deny)] {
        let mut dates = Vec::new();
        let mut cursor = 0usize;
        while let Some(offset) = text[cursor..].find("Review-by ") {
            let at = cursor + offset + "Review-by ".len();
            dates.push(text[at..].chars().take(10).collect::<String>());
            cursor = at;
        }
        assert!(!dates.is_empty(), "{file} 必须带有 `Review-by YYYY-MM-DD`（没有日期的例外永不复核）");
        for date in dates {
            assert!(
                date.as_str() >= today.as_str(),
                "{file}: Review-by {date} 已过期（今天 {today}）。请重新做一次复核（把证据写进 \
                 .cargo/audit.toml）再续期；确认不再匹配任何依赖的条目应当**删除**而不是续期。"
            );
        }
    }
}

/// perf smoke 步骤必须列出 `performance_manual` 的**全部** `required-features`。
///
/// run 35580479156 第一次真正执行到 `Run performance smoke gate`（它排在 integration /
/// e2e / snapshot gate 之后，此前从未轮到）时立刻红：
///   `error: target \`performance_manual\` in package \`synapse-rust\` requires the`
///   `features: \`performance-tests\`, \`test-utils\``
/// —— `Cargo.toml` 的 `[[test]] performance_manual` 声明了**两个** required-features，而该步骤
/// 只传了 `performance-tests`。本守卫从清单（Cargo.toml）推导出要求，再断言 ci.yml 的
/// `--features` 里**逐项**列出，避免以后再加一个 required-feature 又漏传。
///
/// **红证明**：把步骤里的 `--features performance-tests,test-utils` 改回
/// `--features performance-tests` → FAILED。
#[test]
fn performance_smoke_step_declares_required_features() {
    let root = repo_root();
    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let block = manifest
        .split("[[test]]")
        .find(|b| b.contains("name = \"performance_manual\""))
        .expect("Cargo.toml 必须有 `[[test]] performance_manual`（守卫前提）");
    let required: Vec<String> = block
        .lines()
        .find(|l| l.trim_start().starts_with("required-features"))
        .and_then(|l| l.split('[').nth(1))
        .and_then(|l| l.split(']').next())
        .map(|list| {
            list.split(',')
                .map(|item| item.trim().trim_matches('"').to_string())
                .filter(|item| !item.is_empty())
                .collect()
        })
        .expect("`performance_manual` 必须声明 `required-features`");
    assert!(!required.is_empty(), "守卫前提：required-features 不应为空");

    let ci = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    let step = ci
        .split("- name: ")
        .find(|s| s.starts_with("Run performance smoke gate"))
        .expect("ci.yml 必须有 `Run performance smoke gate` 步骤");
    let run = step
        .lines()
        .find(|l| l.trim_start().starts_with("cargo test --test performance_manual"))
        .expect("该步骤必须跑 `cargo test --test performance_manual`");
    let features = run.split("--features").nth(1).and_then(|rest| rest.split_whitespace().next()).unwrap_or("");
    for feature in &required {
        assert!(
            features.split(',').any(|f| f.trim() == feature),
            "perf smoke 步骤的 `--features` 必须列出 `performance_manual` 的全部 required-features；\
             缺 `{feature}`（Cargo.toml 声明 {required:?}，ci.yml 传 {features:?}）"
        );
    }
}

/// 退出排空钩子只能有**一份实现**。
///
/// 判据是 `unsafe { libc::atexit(..) }` 的**调用点个数**，不是文件名也不是路径：
/// 把副本改名或换目录都不能绕过。注释行允许提到它（多处文档在解释这件事）。
///
/// 为什么这是个判据而不是洁癖：注册逻辑（`Once` + `atexit` + 排空时机）一旦要改，
/// 5 份拷贝就要同步 5 次，而漏掉一份**不会**让任何测试变红——它只会在那个测试
/// 二进制退出时留下一张 `test_*` schema。事故成本落在下一个跑全量套件的人身上。
/// 2026-10-23 实测：5 份里 4 份 md5 完全相同，`geiger_baseline.json` 只能 itemise
/// 其中一份，另外三份的 `unsafe` 在审计面上是隐形的。
///
/// **红证明**：把 `synapse-common/tests-support/exit_hook_impl.rs` 的内容复制回
/// 任一 crate 的 `src/` → FAILED（实测 2 份）。删掉共享文件 → FAILED（0 份）。
#[test]
fn exit_hook_has_a_single_implementation() {
    // 拆开写，避免这一行自己命中下面的 `contains`（门禁自匹配：SEC-02 踩过一次）。
    const NEEDLE: &str = concat!("libc", "::atexit(");
    const SHARED: &str = "synapse-common/tests-support/exit_hook_impl.rs";
    let root = repo_root();

    let mut sites: Vec<String> = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            if path.is_dir() {
                // `target` 是构建产物；`.worktrees`/`.claude` 是并发会话的私有树
                // （它们各自的副本不该让主树的守卫变红）。
                if matches!(file_name.as_ref(), "target" | ".git" | ".worktrees" | ".claude" | "node_modules") {
                    continue;
                }
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                let Ok(text) = fs::read_to_string(&path) else { continue };
                let calls = text
                    .lines()
                    .filter(|line| {
                        let trimmed = line.trim_start();
                        !trimmed.starts_with("//") && line.contains(NEEDLE)
                    })
                    .count();
                if calls > 0 {
                    sites.push(format!("{} ({calls} 处)", path.strip_prefix(&root).unwrap_or(&path).display()));
                }
            }
        }
    }

    assert_eq!(
        sites.len(),
        1,
        "退出排空钩子只能有一份实现（判据：`atexit` 调用点），实测 {} 份：{sites:?}\n\
         共用写法：`#[cfg(test)] #[path = \"…/tests-support/exit_hook_impl.rs\"] mod test_exit_hook;`",
        sites.len()
    );
    assert!(sites[0].contains(SHARED), "唯一实现必须在 {SHARED}，实测 {}", sites[0]);
}

/// 每个"测试期会向 janitor 注册 schema"的 crate，都必须由**自己的测试构建**注册退出排空钩子。
///
/// 背景（B' 设计，见 `docs/archive/GATE_INTEGRITY_FOLLOWUP_2026-09-19_LOG.md` §14.14.8.1）：
/// `libc::atexit(drain_schemas_at_exit)` 是 `unsafe`，把它留在
/// `synapse_common::test_schema_guard` 里会让 cargo-geiger 的**生产**扫描把它算成
/// production unsafe。它被移到各个测试构建：生产库零 `unsafe`，而 `--include-tests`
/// 扫描照样看得见（落到 test-only 差值里），**运行时行为完全不变**。
///
/// 这条守卫把"哪些 crate 需要注册"钉成静态不变量：
/// ① 任何 `src/` 里调用 `register_schema_cleanup` 的 workspace crate，其 `Cargo.toml`
///    的 `[dev-dependencies]` 必须有 `libc`（否则注册代码编不过）；
/// ② 该 crate 的源码里必须出现 `drain_schemas_at_exit`（注册点或其模块）；
/// ③ 根 crate 的两个测试二进制（`tests/unit`、`tests/integration`）共用
///    `tests/common/mod.rs`，其中必须有 `ensure_schema_exit_hook` 且真正被调用；
/// ④ `synapse-common/src` 的**非注释**代码里不得出现 `unsafe`（这正是 B' 的目的）。
///
/// **红证明**：删掉任一 crate 的 `libc` dev-dependency → FAILED；删掉任一 crate 的注册
/// （模块/调用）→ FAILED；往 `synapse-common/src` 的生产代码插一个 `unsafe {}` → FAILED。
/// `Cargo.toml` 的 `[dev-dependencies]` 段原文。
fn dev_dependencies_section(manifest: &str) -> Option<&str> {
    let header = "\n[dev-dependencies]";
    let rest = &manifest[manifest.find(header)? + header.len()..];
    let end = rest.find("\n[").unwrap_or(rest.len());
    Some(&rest[..end])
}

#[test]
fn every_db_test_binary_registers_the_exit_drain() {
    let root = repo_root();

    // ① 找出所有会在测试期注册 schema 的 workspace crate（以调用 register_schema_cleanup 为准）。
    // 用普通 `grep -rl` 而不是 `git grep`：注册点/钩子模块里有**新增文件**，而
    // `git grep` 默认只看已跟踪文件 —— 守卫不能因为文件还没 `git add` 就假红。
    let grep = std::process::Command::new("bash")
        .arg("-c")
        .arg("grep -rl register_schema_cleanup src synapse-common/src synapse-cache/src synapse-e2ee/src synapse-federation/src synapse-services/src synapse-storage/src synapse-test-utils/src synapse-web/src 2>/dev/null || true")
        .current_dir(&root)
        .output()
        .expect("git grep must be runnable");
    let hits = String::from_utf8_lossy(&grep.stdout);
    let mut crates: Vec<String> = hits
        .lines()
        .filter_map(|l| l.split('/').next())
        .map(|c| if c == "src" { "synapse-rust".to_string() } else { c.to_string() })
        .collect();
    crates.sort();
    crates.dedup();
    assert!(!crates.is_empty(), "守卫前提：必须至少有一个 crate 注册 schema 清理");

    for krate in &crates {
        let manifest =
            if krate == "synapse-rust" { root.join("Cargo.toml") } else { root.join(krate).join("Cargo.toml") };
        let toml = fs::read_to_string(&manifest).unwrap_or_else(|e| panic!("read {}: {e}", manifest.display()));
        // workspace 统一钉版本后写法是 `libc = { workspace = true }`，按 key 判定。
        let has_libc_dev_dependency = dev_dependencies_section(&toml)
            .is_some_and(|section| section.lines().any(|line| line.trim_start().starts_with("libc = ")));
        assert!(
            has_libc_dev_dependency,
            "{krate} 在测试期注册 schema 清理，因此它的 [dev-dependencies] 必须有 libc（atexit 钩子是 unsafe）"
        );
        // ② 该 crate 源码里必须能**到达**注册点：要么自己写着 `drain_schemas_at_exit`，
        // 要么 `#[path]` include 了共享实现 `exit_hook_impl.rs`（后者是 2026-10-23 起的
        // 单源写法；判据仍是"它自己的测试构建里编得到注册点"，没有放宽）。
        // 用 `grep -E`：本仓 CLI 的 grep 可能是 toybox shim，BRE 的 `\|` 会**静默返回空**
        // 而让这条守卫以"找不到"的名义假红。
        let grep_reg = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                "grep -rlE 'drain_schemas_at_exit|exit_hook_impl\\.rs' {krate}/src {krate}/tests-support 2>/dev/null || true"
            ))
            .current_dir(&root)
            .output()
            .expect("git grep must be runnable");
        let reg = String::from_utf8_lossy(&grep_reg.stdout);
        assert!(
            !reg.trim().is_empty(),
            "{krate} 必须在自己可编译进测试构建的代码里到达注册点（`drain_schemas_at_exit`，\
             或 `#[path]` include 的 `synapse-common/tests-support/exit_hook_impl.rs`）——\
             依赖里的 #[cfg(test)] 对它的测试构建不可见"
        );
        // 只"存在钩子模块"不算注册：必须真的在某个共享夹具里调用 `test_exit_hook::ensure()`。
        let grep_call = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!("grep -rl 'test_exit_hook::ensure()' {krate}/src 2>/dev/null || true"))
            .current_dir(&root)
            .output()
            .expect("grep must be runnable");
        let call = String::from_utf8_lossy(&grep_call.stdout);
        assert!(
            !call.trim().is_empty(),
            "{krate} 的钩子模块必须被**调用**（`test_exit_hook::ensure()`）——只有模块没有调用等于没注册"
        );
    }

    // ③ 根 crate 的测试目标（tests/unit、tests/integration）共用 tests/common/mod.rs。
    let common = fs::read_to_string(root.join("tests/common/mod.rs")).expect("read tests/common/mod.rs");
    assert!(
        common.contains("pub fn ensure_schema_exit_hook()"),
        "tests/common/mod.rs 必须定义 ensure_schema_exit_hook（被 tests/unit 与 tests/integration 两个测试二进制共用）"
    );
    let integration = fs::read_to_string(root.join("tests/integration/mod.rs")).expect("read tests/integration/mod.rs");
    let integration_calls = integration.matches("ensure_schema_exit_hook();").count();
    // Three entry points in the integration binary, and the count is a ratchet:
    // `require_test_pool`, `TestContext::new` and `setup_fresh_test_app_with_config`
    // each build a per-test schema, and the last one bypasses the first two —
    // dropping its call leaked one schema per test for a whole suite (measured
    // 2026-10-20: 13 tests -> 13 residual, 0 after the fix). A new pooling entry
    // point must add its own call.
    //
    // `tests/common/mod.rs` has no schema-creating entry point any more (its only
    // one, `get_test_pool_async`, was unreferenced and removed), so there is no
    // call to require from it.
    assert!(
        integration_calls >= 3,
        "注册必须被真正调用：tests/integration/mod.rs 的 `require_test_pool`、`TestContext::new`、\
         `setup_fresh_test_app_with_config` **各**一次（三个入口都会建 per-test schema，\
         最后一个绕开前两个 —— 少一处就每条测试漏一个 schema）\
         （integration_calls={integration_calls}）"
    );

    // ④ B' 的两条硬不变量：`synapse-common/src` 不得再引用 `libc`（依赖已移到 dev），
    //    且 `test_schema_guard.rs` 里不得再有非注释的 `unsafe`；同时把整个 crate 里**其余**
    //    非注释 unsafe 行钉成"仅限已知的两处测试块"，这样新出现的 unsafe 一定被看见。
    let grep_libc = std::process::Command::new("bash")
        .arg("-c")
        .arg("grep -rn 'libc' synapse-common/src 2>/dev/null | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(//|///|//!)' || true")
        .current_dir(&root)
        .output()
        .expect("grep must be runnable");
    let libc_hits = String::from_utf8_lossy(&grep_libc.stdout);
    assert!(
        libc_hits.trim().is_empty(),
        "`synapse-common/src` 的**非注释**代码不得再引用 libc（atexit 钩子已移到测试目标，libc 是 dev-dependency）：\n{libc_hits}"
    );

    let non_comment_unsafe = |pathspec: &str| -> String {
        // grep -rn omits the filename prefix when searching a single file,
        // which breaks the `^[^:]+:[0-9]+:` filter below. Normalize to a
        // directory search so every output line carries `file:line:`.
        //
        // `-E` with an explicit keyword *shape*, not `-w`: word-boundary matching
        // already dropped the lint *names* (`unsafe_code`,
        // `unsafe_op_in_unsafe_fn`), but it still counted the bare word "unsafe"
        // inside a **string literal** — `config/validation.rs` has an error
        // message reading "This combination is unsafe and rejected by browsers",
        // which `-w` matched as if it were the keyword. A real `unsafe` keyword is
        // always followed by the construct it guards (`unsafe {` / `unsafe fn` /
        // `unsafe impl` / `unsafe trait` / `unsafe extern`), so match that shape
        // and only that. This still catches every genuine occurrence — including
        // the two `#[cfg(test)]` `set_var`/`remove_var` blocks this guard pins.
        //
        // ⚠️ 边界用 `(^|[^[:alnum:]_])` / `([^[:alnum:]_]|$)` 而**不是** `\b`：`\b` 是
        // GNU/BSD grep 的**扩展**，而本机 CLI 会把 `grep` 换成 toybox 0.8.13，它对 `\b`
        // **静默返回空**（实测：`printf 'unsafe {\n' | toybox-grep -nE '\bunsafe'` 得到 0 行，
        // 去掉 `\b` 得到 1 行）⇒ 这条守卫在那种环境下**假红**，还会把整轮单测带停。
        // 语义等价：`fn\b` ⇔ `fn([^[:alnum:]_]|$)`；`\bunsafe` ⇔ `(^|[^[:alnum:]_])unsafe`。
        // 别"顺手改回 `\b`"——它只在本机工具链下坏，CI（GNU grep）看不出来。
        let dir = if std::path::Path::new(pathspec).is_file() {
            std::path::Path::new(pathspec).parent().map_or(pathspec, |p| p.to_str().unwrap())
        } else {
            pathspec
        };
        let file_re = if std::path::Path::new(pathspec).is_file() {
            Some(format!("^{}:", pathspec.replace('\\', "/")))
        } else {
            None
        };
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                "grep -rnE '(^|[^[:alnum:]_])unsafe[[:space:]]*(\\{{|fn|impl|trait|extern)([^[:alnum:]_]|$)' {dir} 2>/dev/null | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(//|///|//!)' || true"
            ))
            .current_dir(&root)
            .output()
            .expect("grep must be runnable");
        let raw = String::from_utf8_lossy(&out.stdout).to_string();
        raw.lines().filter(|l| file_re.as_ref().is_none_or(|re| l.starts_with(re))).collect::<Vec<_>>().join("\n")
    };

    let janitor_unsafe = non_comment_unsafe("synapse-common/src/test_schema_guard.rs");
    assert!(
        janitor_unsafe.trim().is_empty(),
        "B' 后 `test_schema_guard.rs`（生产模块）不得再有任何 unsafe：\n{janitor_unsafe}"
    );

    let all_unsafe = non_comment_unsafe("synapse-common/src");
    let unexpected: Vec<&str> =
        all_unsafe.lines().filter(|l| !l.starts_with("synapse-common/src/config/mod.rs:")).collect();
    assert!(
        unexpected.is_empty(),
        "`synapse-common/src` 里除 `config/mod.rs` 的两处已知 `#[cfg(test)]` set_var 块外，\
         不得有非注释 unsafe（新增的必须显式审阅后再加入本守卫的允许集合）：\n{unexpected:?}"
    );
    assert_eq!(
        all_unsafe.lines().count(),
        2,
        "已知集合是 config/mod.rs 的两处 `#[cfg(test)]` set_var 块；数量变了说明有新增/删除，\
         请复核后更新本断言：\n{all_unsafe}"
    );
}

/// perf smoke 步骤**不得**带 `--ignored`：该目标里被 ignore 的 4 条全是**手工负载冒烟**，
/// 它们自己的 ignore 文案就写着"结果依赖机器负载，在 CI 上会假失败"。
///
/// run `35599998883`（`b4774dd5`）在补上 required-features 之后第一次真跑：`--ignored` 把 4 条
/// 手工冒烟全选中 ⇒ `2 passed; 2 failed`（172s），失败是
/// `manual_smoke_tests::{sliding_sync_poc_load_smoke, beacon_hot_room_backpressure_load_smoke}`
/// 的 `unexpected non-429 failures`（200 / 40 个非 429 响应）—— 与它们的 ignore 说明完全一致：
/// 按墙钟/机器负载断言，在 CI 上必然假失败。因此改为只跑该目标里**未被 ignore 的 16 条确定性
/// 性能测试**（本地实测 `16 passed; 0 failed; 4 ignored; finished in 5.09s`）。
///
/// 本守卫同时校验**前提仍然成立**：那 4 条手工冒烟仍然是 `#[ignore]` 且 ignore 文案仍写明
/// "在 CI 上会假失败"。若有人把它们改成非 ignore（前提变了），这条守卫会提醒重新审视。
///
/// **红证明**：把 `--ignored` 加回该步骤 → FAILED；把 `manual_smoke_tests` 里某条的
/// `#[ignore]` 去掉 → FAILED（前提不再成立）。
#[test]
fn performance_smoke_step_excludes_manual_load_tests() {
    let root = repo_root();
    let ci = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    let step = ci
        .split("- name: ")
        .find(|s| s.starts_with("Run performance smoke gate"))
        .expect("ci.yml 必须有 `Run performance smoke gate` 步骤");
    // 只看命令行本身：步骤注释里会提到 `--ignored`（解释为什么不用它），不能把注释当违规。
    let run = step
        .lines()
        .find(|l| l.trim_start().starts_with("cargo test --test performance_manual"))
        .expect("该步骤必须跑 `cargo test --test performance_manual`");
    assert!(
        !run.contains("--ignored"),
        "perf smoke 步骤不得带 `--ignored`：那会选中 4 条按设计在 CI 上假失败的手工负载冒烟\
         （run 35599998883 实测 2 passed / 2 failed）。实际命令：{run}"
    );
    assert!(
        run.contains("--test performance_manual") && run.contains("--features"),
        "perf smoke 步骤必须仍然跑 performance_manual 目标并传 features：{run}"
    );

    // 前提校验：手工冒烟仍然是 `#[ignore]` 且说明"在 CI 上会假失败"。
    let manual = fs::read_to_string(root.join("tests/performance/manual_smoke_tests.rs"))
        .expect("read tests/performance/manual_smoke_tests.rs");
    for name in ["sliding_sync_poc_load_smoke", "beacon_hot_room_backpressure_load_smoke"] {
        let idx = manual
            .find(&format!("async fn {name}"))
            .unwrap_or_else(|| panic!("`{name}` 必须仍然存在（本守卫的前提：它是被 ignore 的手工冒烟）"));
        let before = &manual[..idx];
        let attr_at = before
            .rfind("#[ignore")
            .unwrap_or_else(|| panic!("`{name}` 必须仍然是 `#[ignore]`（否则 `--ignored` 的排除理由不再成立）"));
        assert!(
            before[attr_at..].contains("CI 上会假失败"),
            "`{name}` 的 ignore 文案应继续写明「在 CI 上会假失败」——本守卫靠它判断该测试属于手工冒烟"
        );
    }
}

/// 本地 `cargo nextest run --profile ci` 的口径必须与 `ci.yml` 一致（sweep A13 的第 ② 项）。
///
/// `ci.yml` 的每个 nextest 步骤都在**默认** profile 上用命令行旗标表达口径
/// （`--test-threads 4`、`--no-fail-fast`），而 AGENTS.md / TESTING.md 推荐本地用
/// `cargo nextest run --profile ci …` 复刻 CI —— 同一口径两处各写一份就必然漂移，事实上已经漂了：
/// `.config/nextest.toml` 曾写 `test-threads = 12` / `retries = 2`，于是本地复刻会
/// 重现 CI 已修掉的 `53200 out of shared memory`（§14.13：共享锁表在 6 线程即爆，集成车道因此定 4），
/// 并用 CI 明确收回的重试掩盖 flake。
///
/// 本守卫把 `[profile.ci]` 钉在 `ci.yml` 集成车道实际使用的值上：线程数必须相同、
/// `retries` 必须为 0、`fail-fast` 必须为 false（= CI 的 `--no-fail-fast`），
/// 且 `ci.yml` 里不得再出现生效的重试配置（注释里提到 `NEXTEST_RETRIES` 不算）。
///
/// **红证明**：把 `[profile.ci]` 的 `test-threads` 改回 12 → FAILED；把 `retries` 改回 2 → FAILED。
#[test]
fn local_ci_nextest_profile_matches_the_ci_command_line() {
    let root = repo_root();
    let profile = fs::read_to_string(root.join(".config/nextest.toml")).expect("read .config/nextest.toml");
    let ci = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");

    // `[profile.ci]` 段：从段头到下一个 `[` 段头之前。只认非注释行的 `key = value`，
    // 否则段头注释里的说明会被当成配置值。
    let block = profile
        .split("[profile.ci]")
        .nth(1)
        .expect("`.config/nextest.toml` 必须有 `[profile.ci]`（本地 CI 口径的唯一来源）");
    let block = block.split("\n[").next().unwrap_or(block);
    let value = |key: &str| -> Option<String> {
        block
            .lines()
            .map(str::trim)
            .find(|l| !l.starts_with('#') && l.starts_with(&format!("{key} ")))
            .and_then(|l| l.split('=').nth(1))
            .map(|v| v.trim().trim_matches('"').to_string())
    };

    // ci.yml 的集成车道：带 `--no-fail-fast` 的那条 `--test integration` 全量步骤。
    // （同 job 里还有一条只跑单个用例的 `--test-threads 1` 步骤，那是刻意的串行复现，
    //   不是"车道口径"，所以用 `--no-fail-fast` 而不是"第一条"来定位。）
    // 复用 `nextest_invocations`：它按行剥掉 `run: ` 前缀，并且跳过 YAML 注释。
    let invocations = nextest_invocations();
    let integration = invocations
        .iter()
        .map(|(_, cmd)| cmd.as_str())
        .find(|cmd| {
            cmd.contains("--test integration") && cmd.contains("--test-threads") && cmd.contains("--no-fail-fast")
        })
        .expect(
            "ci.yml 必须有一条带 `--test-threads` 与 `--no-fail-fast` 的 `--test integration` 全量步骤\
             （守卫前提；同 job 里那条只跑单个用例的 `--test-threads 1` 步骤是刻意的串行复现，不是车道口径）",
        );
    let ci_threads = integration
        .split("--test-threads")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .expect("集成车道的 `--test-threads` 必须有值")
        .to_string();

    assert_eq!(
        value("test-threads").as_deref(),
        Some(ci_threads.as_str()),
        "`[profile.ci] test-threads` 必须等于 ci.yml 集成车道的 `--test-threads {ci_threads}`：\
         本地 `--profile ci` 复刻的就是 CI，线程数不同会重现 CI 已经修掉的锁表耗尽（§14.13）"
    );
    assert_eq!(
        value("retries").as_deref(),
        Some("0"),
        "`[profile.ci] retries` 必须为 0：CI 已明确收回重试（它曾把 main 上 11 个真实克隆失败重跑成绿），\
         本地复刻不得把重试加回来"
    );
    assert_eq!(
        value("fail-fast").as_deref(),
        Some("false"),
        "`[profile.ci]` 必须 `fail-fast = false`（= CI 集成车道的 `--no-fail-fast`，否则只报第一个失败）"
    );

    // 生效的重试配置只可能以 YAML 键的形式出现；`# ⚠️ … 不设 NEXTEST_RETRIES` 这类注释不算。
    let active_retries: Vec<&str> = ci
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && (l.contains("NEXTEST_RETRIES") || l.starts_with("retries:")))
        .collect();
    assert!(
        active_retries.is_empty(),
        "ci.yml 不得再引入 nextest 重试（口径已收回到「flake 显形后修根因或给它专用车道」）：{active_retries:?}"
    );
}

/// `scripts/ci_backend_validation.sh` 里的 nextest 批次必须与 `ci.yml` **逐字一致**。
///
/// 这个本地入口的前身是 `scripts/run_ci_tests.sh`（283 行的第二份实现），它就是因为没人
/// 盯着才漂移出真实危害（仍用 `--ignored` 跑 4 条 CI 上会假失败的手工冒烟、带 CI 已收回的
/// 重试、线程数也不同，见 sweep A13）。删除重复实现后，本地入口只保留三条命令，本守卫
/// 负责让它们**不能**再悄悄偏离 CI：把脚本里的 `cargo nextest run …` 逻辑行（含 `\` 续行）
/// 归一化空白后，必须逐条出现在 `ci.yml` 里。
///
/// **红证明**：把脚本里的 `--test-threads 4` 改成 `8` → FAILED。
#[test]
fn ci_backend_validation_runs_the_ci_batches_verbatim() {
    let root = repo_root();
    let script = fs::read_to_string(root.join("scripts/ci_backend_validation.sh"))
        .expect("read scripts/ci_backend_validation.sh");
    let ci = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");

    // 先合并 `\` 续行，再取含 `cargo nextest run` 的逻辑行（否则跨行的
    // `-E 'not test(...)'` 会被截断，比较永远不相等）。
    let mut logical: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in script.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let continued = trimmed.ends_with('\\');
        current.push_str(trimmed.trim_end_matches('\\').trim_end());
        current.push(' ');
        if !continued {
            if current.contains("cargo nextest run") {
                logical.push(current.split_whitespace().collect::<Vec<_>>().join(" "));
            }
            current.clear();
        }
    }
    assert_eq!(
        logical.len(),
        5,
        "本地 CI 入口应当恰好执行 5 个 nextest 批次（lib / unit / integration / TEST-06 显式 feature 车道 / e2e）；\
         实际：{logical:?}"
    );

    // ci.yml 侧同样要先摊平：那条 `--workspace --lib` 步骤用的是 YAML 折叠标量
    // （`run: >-`），命令被折成两行；按行取会只拿到前半句，比较永远不相等。
    // 做法：两边都去掉注释行、合并 `\` 续行，再把所有空白折叠成单空格，
    // 于是"脚本里的命令"变成 ci.yml 文本的子串判定。
    let flatten = |text: &str| -> String {
        let mut out = String::new();
        for line in text.lines() {
            if line.trim_start().starts_with('#') {
                continue;
            }
            out.push_str(line.trim_end_matches('\\'));
            out.push(' ');
        }
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let ci_flat = flatten(&ci);
    let mut missing = Vec::new();
    for cmd in &logical {
        // e2e 车道需要真实实例地址（`E2E_BASE_URL`），CI 侧由独立步骤承担且环境变量
        // 与线程数不同构 ⇒ 它只参与上面的"批次数"计数，不参与逐字比对。
        if cmd.contains("E2E_RUN=1") {
            continue;
        }
        if !ci_flat.contains(cmd.as_str()) {
            missing.push(cmd.clone());
        }
    }
    assert!(
        missing.is_empty(),
        "`scripts/ci_backend_validation.sh` 的 nextest 批次必须与 `ci.yml` 逐字一致（改一处必须同步另一处，\
         否则本地复刻与 CI 结论不同 ⇒ 就是 sweep A13 的老问题）。以下命令在 ci.yml 里找不到（摊平空白后按子串比对）：\n{}",
        missing.join("\n")
    );
}

/// 双跑矩阵守卫（P3）：`integration-test` 必须同时跑 schema 与 database 两种隔离。
///
/// 为什么值得钉：`TEST_DB_ISOLATION=database` 是 opt-in 的，一旦矩阵腿被删掉或
/// 环境变量没传下去，CI 会**照样全绿**——只是悄悄只剩一种隔离方式，"两边都绿"
/// 这条结论就失效了。和本文件其它用例同一个套路：读 workflow 文本，锚定必需片段。
#[test]
fn integration_matrix_runs_both_isolation_modes() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let workflow = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    // 只取该 job 的正文：按行切，遇到下一个"恰好两个空格缩进的 job 名"就停。
    let mut job = String::new();
    let mut inside = false;
    for line in workflow.lines() {
        if line == "  integration-test:" {
            inside = true;
            continue;
        }
        if inside && line.starts_with("  ") && !line.starts_with("   ") && line.ends_with(':') {
            break;
        }
        if inside {
            job.push_str(line);
            job.push('\n');
        }
    }
    let job = job.as_str();

    for required in
        ["- isolation: schema", "- isolation: database", "timeout-minutes: ${{ matrix.timeout }}", "fail-fast: false"]
    {
        assert!(job.contains(required), "integration-test 缺少 `{required}`（双跑矩阵被削掉了？）");
    }
    // 四条 nextest 步骤都必须把矩阵值传进环境，否则 database 腿其实还在跑 schema。
    // 第三条是 W8 / TEST-06 的整文件 feature 门控车道（`require_tests_ran.sh` 包着的
    // 显式 feature 列表），它同样必须双跑：否则 3 个门控文件只在 schema 腿被验证过。
    // 第四条是 2026-10-25 新增的 appservice 统计成本门禁（§3.2.1），同样跑 DB，双跑。
    let isolation_env = job.matches("TEST_DB_ISOLATION: ${{ matrix.isolation }}").count();
    assert_eq!(
        isolation_env, 4,
        "`TEST_DB_ISOLATION: ${{{{ matrix.isolation }}}}` 必须出现在四条 nextest 步骤里（实际 {isolation_env} 处）"
    );
    // 与隔离方式无关的车道只在 schema 腿跑，避免把 CI 时间翻倍。
    let schema_only = job.matches("if: matrix.isolation == 'schema'").count();
    assert!(
        schema_only >= 3,
        "e2e/snapshot/perf 应各有一条 `if: matrix.isolation == 'schema'`（实际 {schema_only} 处）"
    );
    // 整库隔离的残留必须显式断言，否则"漏库"只会在下一次运行里体现。
    assert!(job.contains("Assert no leftover test databases"), "database 腿必须断言残留测试库为 0");
}

/// `benchmark.yml` 的 `performance-manual` job 必须是那 4 条手工冒烟的**可执行入口**。
///
/// ## 为什么需要这条守卫
///
/// 全量门禁报 `10729 passed / 16 skipped`，其中 4 条是"手工负载冒烟"（按墙钟时间断言，
/// 在 CI 上会假失败，故 `#[ignore]`）。它们的 ignore 文案都写了"显式运行：
/// `cargo nextest run --all-features --test performance_manual --run-ignored ignored`"，
/// 而**唯一声称跑它们的 workflow job** 实测同时错两处：
///
/// 1. `--features performance-tests` 少一个 —— `Cargo.toml` 的 `[[test]] performance_manual`
///    声明了**两个** required-features（`performance-tests` + `test-utils`）。实测报错：
///    `error: target 'performance_manual' in package 'synapse-rust' requires the features:
///    'performance-tests', 'test-utils'`，一行都没跑；
/// 2. 没有 `--ignored` —— libtest 默认跳过 `#[ignore]`。即便修好 ①，该 job 跑的是
///    16 条确定性用例，"Run manual performance tests" 这个名字仍然是假的。
///
/// 与 `ci.yml` 的 perf smoke 步骤**方向相反**且并不矛盾：那条步骤**必须**排除手工冒烟
/// （`performance_smoke_step_excludes_manual_load_tests`），因为它在每个 PR 上跑；
/// 这条 job 只在 `workflow_dispatch` + `run_performance_manual=true` 时跑，正是它们的入口。
///
/// **红证明**：把 `--ignored` 从 job 命令里删掉 → FAILED（"没有 --ignored"）；
/// 把 features 改回只传 `performance-tests` → FAILED（"缺 test-utils"）。
#[test]
fn benchmark_manual_performance_job_runs_the_ignored_suite() {
    let root = repo_root();
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let block = manifest
        .split("[[test]]")
        .find(|b| b.contains("name = \"performance_manual\""))
        .expect("Cargo.toml 必须有 `[[test]] performance_manual`（守卫前提）");
    let required: Vec<String> = block
        .lines()
        .find(|l| l.trim_start().starts_with("required-features"))
        .and_then(|l| l.split('[').nth(1))
        .and_then(|l| l.split(']').next())
        .map(|list| {
            list.split(',')
                .map(|item| item.trim().trim_matches('"').to_string())
                .filter(|item| !item.is_empty())
                .collect()
        })
        .expect("`performance_manual` 必须声明 `required-features`");

    let workflow = std::fs::read_to_string(root.join(".github/workflows/benchmark.yml")).expect("read benchmark.yml");
    let job = workflow
        .split("\n  performance-manual:")
        .nth(1)
        .expect("benchmark.yml 必须有 `performance-manual` job —— 那 4 条手工冒烟否则没有入口");
    // 只看命令行，不看注释：本 job 的注释里就写着 `--ignored` 的历史，不能把注释当违规。
    let run = job
        .lines()
        .find(|l| l.trim_start().starts_with("run: cargo test"))
        .expect("该 job 必须有 `run: cargo test …` 步骤");

    assert!(
        run.contains("--ignored"),
        "手工冒烟的入口必须带 `--ignored`：libtest 默认跳过 `#[ignore]`，\
         否则这个 job 跑的是 16 条确定性用例，4 条手工冒烟一条都不跑\n命令：{run}"
    );

    let features = run.split("--features").nth(1).and_then(|rest| rest.split("--").next()).unwrap_or("");
    for feature in &required {
        assert!(
            features.split_whitespace().any(|f| f.trim_matches('"') == feature)
                || features.split(',').any(|f| f.trim_matches('"').trim() == feature),
            "`performance-manual` job 的 `--features` 必须列出 `performance_manual` 的全部 \
             required-features；缺 `{feature}`（Cargo.toml 声明 {required:?}，job 传 {features:?}）\n\
             实测缺 feature 时 cargo 直接报 `target … requires the features: …`，一行都没跑"
        );
    }
}

/// `scripts/ci_backend_validation.sh` 生成的 `docker/.env` 必须覆盖**每一条**必填变量。
///
/// ## 为什么需要这条守卫
///
/// 那个脚本在 `docker/.env` **不存在**时自己写一份（CI runner 的全新 checkout 永远是
/// 这种情况），然后 `docker compose up`。而变量有两个独立的必填来源：
///
/// 1. `docker/docker-compose.yml` 的 `${VAR:?…}` —— 由 compose 在**插值阶段**强制，
///    缺一条就是 `error while interpolating … required variable VAR is missing a value`，
///    一个容器都起不来；
/// 2. `docker/config/homeserver.yaml` 的 `${VAR:?…}` —— 由
///    `synapse_common::config::loader::resolve_env_in_string_with` 在**配置加载阶段**强制，
///    缺一条容器直接退出。
///
/// 实测（2026-10-24）该脚本同时漏了三条：`TOKEN_HASH_SECRET`（compose 里）、
/// `TURN_SHARED_SECRET` 与 `WORKER_REPLICATION_SECRET`（homeserver.yaml 里）。本机看不出来
/// —— `docker/.env` 被 gitignore、每人一份且历史上手写过，脚本的"已存在就跳过"分支把缺口
/// 全遮住了；在 CI 上是必然失败。而 `backend-validation.yml` 只是**每周**跑一次，
/// 这种"只在干净环境里坏"的缺陷可以红很久而没人归因。
///
/// **判据**：把两处 `${VAR:?…}` 的变量名全抽出来，逐个在 heredoc 块里找 `VAR=`。
#[test]
fn ci_env_seeds_every_required_variable() {
    const SCRIPT: &str = "scripts/ci_backend_validation.sh";
    let script = fs::read_to_string(repo_root().join(SCRIPT)).expect("read ci_backend_validation.sh");

    // 只认 `ensure_docker_env` 里那段 heredoc，别把脚本里别处的 `VAR=` 当成"已播种"。
    let block = script
        .split("cat >\"$DOCKER_DIR/.env\" <<'EOF'")
        .nth(1)
        .expect("ensure_docker_env 必须用 heredoc 写 docker/.env（本守卫靠它定位块）")
        .split("\nEOF")
        .next()
        .expect("heredoc 必须有 EOF 终止行");
    assert!(
        block.contains("DB_PASSWORD="),
        "定位到的 heredoc 块里连 DB_PASSWORD 都没有，说明分块方式失效了，先修守卫再谈绿"
    );
    let seeded: Vec<&str> = block
        .lines()
        .filter_map(|l| l.trim().split('=').next().filter(|k| !k.is_empty() && !k.starts_with('#')))
        .collect();

    let mut required: Vec<(String, String)> = Vec::new();
    for rel in ["docker/docker-compose.yml", "docker/config/homeserver.yaml"] {
        let text = fs::read_to_string(repo_root().join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        // 注释掉的行（例如停用的 `sms:` 配置段）不参与 compose 插值，其中的
        // `${VAR:?…}` 不是必填；不跳过它们会逼着脚本给未启用的功能伪造密钥。
        for line in text.lines().filter(|line| !line.trim_start().starts_with('#')) {
            let mut rest = line;
            while let Some(open) = rest.find("${") {
                let after = &rest[open + 2..];
                let Some(close) = after.find('}') else { break };
                let inner = &after[..close];
                rest = &after[close..];
                // 只要 `${VAR:?msg}` 这一种形态；`${VAR:-default}` 不是必填。
                let Some((name, _)) = inner.split_once(":?") else { continue };
                let is_identifier =
                    !name.is_empty() && name.chars().all(|c| c == '_' || c.is_ascii_uppercase() || c.is_ascii_digit());
                if is_identifier {
                    required.push((name.to_string(), rel.to_string()));
                }
            }
        }
    }
    required.sort();
    required.dedup();
    assert!(
        required.len() >= 5,
        "只从 compose/config 里抽出 {} 条必填变量，明显解析失败（期望 ≥5）：{required:?}",
        required.len()
    );

    let missing: Vec<String> = required
        .iter()
        .filter(|(name, _)| !seeded.contains(&name.as_str()))
        .map(|(name, rel)| format!("{name}（{rel}）"))
        .collect();

    assert!(
        missing.is_empty(),
        "`{SCRIPT}` 生成的 `docker/.env` 缺少必填变量：{}\n\
         这些变量在 CI runner 上**一定**取不到（`docker/.env` 被 gitignore，脚本只在它不存在时才写），\
         结果是 compose 插值报错或容器在配置加载阶段退出。请把缺的行补进 `ensure_docker_env` 的 heredoc：\n  {}",
        missing.join("、"),
        missing
            .iter()
            .map(|m| format!("{}={}", m.split('（').next().unwrap_or("VAR"), "<非空值>"))
            .collect::<Vec<_>>()
            .join("\n  ")
    );
}

/// 生产代码禁 `unreachable!()`（CODE-01）的门禁：命令只有一个真相源
/// `scripts/ci/check_clippy.sh`，三条车道（CI / pre-push / preflight）必须都调用它。
///
/// ## 为什么需要这条守卫
///
/// 这些命令原先在 ci.yml、pre-push、preflight.sh 三处各抄一份、靠注释"逐字同步"——
/// 任何一处被删，另两处照样绿，"本地过 = CI 过"的承诺就断了。RD-8 把定义收进脚本后，
/// 剩下的两个风险都要钉住：① 脚本里的门禁被删或作用域被改宽；② 某条车道悄悄不再
/// 调用脚本（少一条车道 = 少一道门）。
///
/// 第二条断言更关键：**作用域必须是 `--lib --bins`**。如果哪天有人图省事把它并进
/// `all` 档的 `--all-targets`，测试代码里 5 处正当用法
/// （`synapse-storage/src/worker/tests.rs` 的 4 处 + `derived_routes.rs` 测试宏 1 处）
/// 会一起变红，接下来的"修法"必然是往测试文件里堆 `#[expect]` —— 门禁从此变成噪声。
///
/// 唯一被登记的生产例外是 `synapse-common/src/crypto.rs::hash_token`
/// （`#[expect(clippy::unreachable, reason = …)]`，fail-closed；签名改 `Result` 记在 CODE-01b）。
#[test]
fn production_code_denies_unreachable_macro() {
    const MARKER: &str = "-D clippy::unreachable";
    const SCRIPT: &str = "scripts/ci/check_clippy.sh";

    let text = fs::read_to_string(repo_root().join(SCRIPT)).unwrap_or_else(|e| panic!("read {SCRIPT}: {e}"));
    // 拼接续行（`\` + 换行），否则跨行的命令会被按行拆开、看不到整条作用域。
    let joined = text.replace("\\\n", " ");
    let mut found = 0;
    for chunk in joined.split("cargo clippy").skip(1) {
        let cmd: String = chunk.chars().take(240).collect();
        if !cmd.contains(MARKER) {
            continue;
        }
        found += 1;
        assert!(
            cmd.contains("--lib") && cmd.contains("--bins"),
            "{SCRIPT} 的 `{MARKER}` 必须作用在 `--lib --bins` 上（会进产物的代码），\
             而不是 `--all-targets`（测试代码里的 `unreachable!()` 是正当写法，\
             收进来只会逼人往测试文件堆 `#[expect]`）。实际命令片段：\n{cmd}"
        );
    }
    assert_eq!(
        found, 1,
        "{SCRIPT} 里必须有且只有一条 `cargo clippy … {MARKER}`（production 档），实际命中 {found} 条\
         —— 删掉它，生产代码的 panic 宏就全线没有门禁了（CODE-01）"
    );

    for site in [".github/workflows/ci.yml", ".githooks/pre-push", "scripts/quality/preflight.sh"] {
        let lane = fs::read_to_string(repo_root().join(site)).unwrap_or_else(|e| panic!("read {site}: {e}"));
        assert!(
            lane.contains("check_clippy.sh production"),
            "{site} 必须调用 `{SCRIPT} production`，否则生产代码的 panic 宏在该车道没有门禁\
             （CODE-01 / RD-8：门禁存在 ≠ 门禁在跑）"
        );
    }
}

/// 设备删除不许再退回"删了设备、清理失败只 warn"的形态（CODE-03）。
///
/// ## 判据为什么是这两条字符串
///
/// 缺陷的指纹就是那两句日志：`"… lazy-loaded member rows were not cleaned up"` /
/// `"… device-list changes were not recorded"`。它们只在**非事务**的删除路径里说得通
/// —— 那时设备行已经 autocommit 删掉，重试也补不回来，于是只能 warn 了事。四个删除函数
/// （`delete_device` / `delete_user_devices` / `delete_devices_batch` /
/// `delete_user_devices_batch`）曾一共有 **8 处**这样的分支。
///
/// 现在删设备、清 `lazy_loaded_members`、记 `device_lists_changes` 在**同一笔事务**里，
/// 失败即回滚并向上传播，于是这两句话不该再出现。行为层面的证据在
/// `synapse-storage/src/device/mod.rs::test_delete_device_rolls_back_when_lazy_member_cleanup_fails`
/// （用触发器让清理必然失败，断言设备行仍在）；这条守的是"别把 warn 写法拷回来"。
#[test]
fn device_deletion_never_reintroduces_partial_state_warns() {
    // 2026-11-20：`device/mod.rs` 拆成 `mod.rs` + `delete.rs` + `crud.rs` + `queries.rs` …
    // 四个删除入口现在都在 `delete.rs`。守卫按**整个模块树**断言：只读 `mod.rs` 会把
    // "入口被挪进子模块"误判成"入口消失"，而放宽成"随便哪个文件出现字样"会退回
    // CODE-03 之前的失效形态（字样在断言文案里就满足）。所以拼全文、按函数体精确判。
    let device_dir = repo_root().join("synapse-storage/src/device");
    let mut children: Vec<_> = fs::read_dir(&device_dir)
        .expect("read device storage dir")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    children.sort();
    let mut src = String::new();
    for path in children {
        src.push_str(&fs::read_to_string(&path).expect("read device storage submodule"));
        src.push('\n');
    }
    const SRC: &str = "synapse-storage/src/device/";

    let fingerprints = ["lazy-loaded member rows were not cleaned up", "device-list changes were not recorded"];
    let found: Vec<&str> = fingerprints.iter().copied().filter(|needle| src.contains(needle)).collect();
    assert!(
        found.is_empty(),
        "{SRC} 里又出现了「删了设备但只 warn」的日志 {found:?}：\n\
         设备删除、懒加载成员清理、device_lists 变更必须在**同一笔事务**里\
         （失败即回滚，让调用方重试），否则会留下 stale `lazy_loaded_members`，\
         而 `/sync` 会把这些成员当作「客户端已知」抑制状态事件。\n\
         判据与改法见 docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md 的 CODE-03。"
    );

    // 反向：四个删除入口都必须自己开事务（防止有人把 `begin()` 删掉却保留调用）。
    for entry in ["delete_device", "delete_user_devices", "delete_devices_batch", "delete_user_devices_batch"] {
        let needle = format!("pub async fn {entry}(");
        let start = src.find(&needle).unwrap_or_else(|| panic!("找不到 `{entry}`，守卫前提失效"));
        let body: String = src[start..].chars().take(1200).collect();
        assert!(
            body.contains("self.pool.begin()"),
            "`{entry}` 必须自己开事务（CODE-03：设备删除 + 懒加载清理 + device_lists 记变更 三者同生共死）"
        );
    }
}

/// E2E / 浏览器 / 真后端脚本的 JWT secret 必须满足 `validate_jwt_secret` 的下限。
///
/// 背景：homeserver 加载配置时 `synapse_common::security::validate_jwt_secret`
/// 要求密钥至少 32 字符。脚本里的 `SECRET_KEY` 一旦短于该值，homeserver 会在启动
/// 阶段直接退出（`Configuration validation failed: JWT secret must be at least 32
/// characters`），整条 E2E 车道 7 个用例全部 skipped，看起来像"功能没实现"。
/// 2026-12-09 三处都还是 14 字符的 `ci-secret-key`，故补这条静态守卫。
///
/// **红证明**：把任一脚本的 `SECRET_KEY=` 改回短值 → FAILED。
#[test]
fn e2e_scripts_use_a_jwt_secret_of_at_least_32_chars() {
    const MIN_LEN: usize = 32;
    let root = repo_root();
    for rel in [
        "scripts/ci_backend_validation.sh",
        "scripts/test/run_element_web_browser_harness.sh",
        "scripts/test/run_sdk_verification_real_backend.sh",
    ] {
        let text = fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("{rel} 读取失败: {e}"));
        let mut seen = 0;
        for line in text.lines() {
            for token in line.split_whitespace() {
                let Some(raw) = token.strip_prefix("SECRET_KEY=") else { continue };
                let value = raw.trim_matches(|c| c == '"' || c == '\'');
                assert!(
                    value.chars().count() >= MIN_LEN,
                    "{rel}: SECRET_KEY 只有 {n} 个字符，< {MIN_LEN}（validate_jwt_secret 下限）；\
                     homeserver 会在启动阶段退出，E2E 车道整批 skipped",
                    n = value.chars().count()
                );
                seen += 1;
            }
        }
        assert!(seen > 0, "{rel}: 未找到 `SECRET_KEY=` 赋值，守卫前提失效");
    }
}

// ── P5：lib 全量车道必须分片，且分片必须覆盖全集 ─────────────────────────────
//
// `--workspace --lib` 单步骤在带缓存的 runner 上仍要约 48 分钟（6118+ 个 lib
// 用例；`--test-threads 2` 是 PG 锁表容量上限，不是可调旋钮），是整条流水线的
// 墙钟瓶颈。P5 把它从 `Test & Lint` 摘成 `test-lib` 矩阵作业，用 nextest 分区并行。
//
// nextest 分区自身**只保证** `count:1/N .. count:N/N` 合起来覆盖全集，它不保证
// 矩阵真的把 1..N 每一片都跑了一遍：矩阵写成 `shard: [1, 2, 3]` 而命令仍写
// `count:<shard>/4` 时，第 4 片的用例**没有人执行**，8 个作业却全绿。这条守卫把
// "分片矩阵 / 作业名 / `NEXTEST_PARTITION` 总数 / `ci-summary` 的结论读取" 四者
// 锁在一起，并禁止把未分片的 `--workspace --lib` 全量车道加回来。
//
// **红证明**：把 `shard: [1, 2, 3, 4]` 改成 3 项 → FAILED；删掉命令里的
// `--partition "count:..."` → FAILED。
#[test]
fn lib_shards_cover_the_suite_exactly_once() {
    let ci = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).expect("read ci.yml");
    let block = job_block(&ci, "test-lib");

    // ① 分片矩阵必须恰为 1..=N：缺一片 ⇒ 那片用例无人执行，其余作业全绿。
    let shard_line = block
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("shard: ["))
        .unwrap_or_else(|| panic!("`test-lib` 必须有内联 `shard: [..]` 矩阵；实际块：\n{block}"));
    let shards = parse_yaml_int_list(shard_line);
    let total = shards.len();
    let expected: Vec<i64> = (1..=total as i64).collect();
    assert_eq!(
        shards, expected,
        "`test-lib` 的 shard 矩阵必须恰为 1..={total}（实际 {shards:?}）：\
         `--partition` 只保证 1..total 覆盖全集，矩阵少一片就等于那片用例从不执行，\
         而其余作业仍然全绿。"
    );
    assert!(total >= 2, "lib 分片的意义是并行；只有 {total} 片时请退回单步骤，而不是保留一个 1/1 的矩阵");

    // ② 作业名与 partition 总数必须与矩阵长度一致（否则日志会把"第 4 片"标成 3/4）。
    let total_suffix = format!("/{total}");
    let job_name = block
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("name: Lib Tests"))
        .unwrap_or_else(|| panic!("`test-lib` 的作业名应为 `name: Lib Tests (...)`；实际块：\n{block}"));
    assert!(
        job_name.contains(&format!("shard ${{{{ matrix.shard }}}}{total_suffix}")),
        "`test-lib` 的作业名必须含 `shard ${{{{ matrix.shard }}}}{total_suffix}`，实际：{job_name}"
    );
    assert!(
        block.contains(&format!("NEXTEST_PARTITION: ${{{{ matrix.shard }}}}{total_suffix}")),
        "`test-lib` 必须把 `NEXTEST_PARTITION: ${{{{ matrix.shard }}}}{total_suffix}` 传进测试步骤"
    );

    // ③ 命令必须真的消费该变量，且被 `require_tests_ran.sh` 包裹（空分片判红）。
    assert!(
        block.contains("--partition \"count:${NEXTEST_PARTITION:"),
        "`test-lib` 的 nextest 命令必须带 `--partition \"count:${{NEXTEST_PARTITION:?...}}\"`；\
         没有它，8 个作业各自跑一遍全集 —— 慢 4 倍且不是分片"
    );
    assert!(
        block.contains("require_tests_ran.sh cargo nextest run"),
        "`test-lib` 必须用 `require_tests_ran.sh` 包裹（注入 `--no-tests=fail`）：\
         某片因过滤/分区漂移拿到 0 个用例时必须判红"
    );
    assert!(
        block.contains("--workspace") && block.contains("--lib"),
        "`test-lib` 命令必须同时带 `--workspace --lib`（裸 `--lib` 只测根包）"
    );

    // ④ `ci-summary` 必须把分片作业的结论当成"必须真的跑过"的门禁。
    let summary = job_block(&ci, "ci-summary");
    let needs = summary
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("needs: ["))
        .unwrap_or_else(|| panic!("`ci-summary` 必须有内联 `needs: [..]`"));
    assert!(
        needs.contains("test-lib"),
        "`ci-summary.needs` 必须包含 `test-lib`，否则 8 个分片作业红了/被 skip 也不会出现在结论表里：{needs}"
    );
    assert!(
        summary.contains("LIB_TEST_RESULT: ${{ needs.test-lib.result }}"),
        "`ci-summary` 的哨兵必须读取 `needs.test-lib.result`"
    );
    assert!(
        summary.contains("if [ \"$LIB_TEST_RESULT\" != \"success\" ] && [ \"$LIB_TEST_RESULT\" != \"failure\" ]; then"),
        "`ci-summary` 哨兵必须按\"success/failure 之外一律判红\"检查 `LIB_TEST_RESULT`\
         （skipped/cancelled/空都不算验证）"
    );

    // ⑤ 旧的未分片全量 lib 车道必须已从 `Test & Lint` 移除：该 job 里唯一允许的
    //    workspace 级 `--lib` 调用是串行延迟车道（`--test-threads 1`，独占机器跑
    //    绝对延迟断言，本身就不该分片）。重加一条全量车道 = 慢 4 倍。
    //    单 crate 的 `-p <crate> --lib` 步骤（如 synapse-web）不是全量车道，不受此限。
    let test_job = job_block(&ci, "test");
    let stray: Vec<&str> = test_job
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter(|line| line.contains("cargo nextest run") && line.contains("--workspace") && line.contains("--lib"))
        .filter(|line| !line.contains("--test-threads 1"))
        .collect();
    assert!(
        stray.is_empty(),
        "`Test & Lint` 里仍有未分片的 lib 全量车道：\n{}\n\
         全量 lib 车道必须只存在于 `test-lib`（`--partition`，P5）。",
        stray.join("\n")
    );
}

/// 取 ci.yml 中某个 job 的原文块（从 `  <job>:` 到下一个 job 头之前）。
///
/// 不用 `rest[1..].find("\n  [a-z]")` 那种写法 —— 那是 `&str` 字面量匹配，
/// 永远不会命中（本文件里既有守卫正好踩过这个坑）。
fn job_block<'a>(ci: &'a str, job: &str) -> &'a str {
    let header = format!("\n  {job}:\n");
    let start = ci.find(&header).unwrap_or_else(|| panic!("ci.yml 中找不到 job `{job}`")) + 1;
    let rest = &ci[start..];
    let mut end = rest.len();
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if offset > 0 && is_job_header_line(line) {
            end = offset;
            break;
        }
        offset += line.len();
    }
    &rest[..end]
}

/// YAML 顶层 job 头：两空格缩进 + 小写字母开头的标识符 + 冒号结尾。
fn is_job_header_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("  ") else { return false };
    if rest.starts_with(' ') || rest.starts_with('#') || rest.starts_with('\n') {
        return false;
    }
    let Some(name) = rest.trim_end().strip_suffix(':') else { return false };
    !name.is_empty()
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// 解析 `key: [1, 2, 3]` 形态的内联整数列表。
fn parse_yaml_int_list(line: &str) -> Vec<i64> {
    let inner = line
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'))
        .map_or_else(|| panic!("不是 YAML 内联列表：{line}"), |(items, _)| items);
    inner
        .split(',')
        .map(|item| item.trim().parse::<i64>().unwrap_or_else(|_| panic!("列表元素不是整数：{item:?}（{line}）")))
        .collect()
}
