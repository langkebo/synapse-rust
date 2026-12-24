# Synapse Rust 测试策略与质量保证

本文档描述 synapse-rust 项目的测试策略、质量标准和执行规范。当前正式能力口径请以 `docs/INDEX.md` 为准；测试与 CI 语义收口请同时参考 `docs/INDEX.md` 与 `docs/INDEX.md`。

## 〇、跑测试之前（必读，60 秒）

本仓有 **10723 个测试 / 23 个 test binary**。**全量跑不是本地用法**：2026-10-23 实测跑完
约需 **9 小时 CPU 时间**，而且是**在被中断前跑到 75%** 才估出来的。

按改动范围选命令：

| 你在改什么 | 命令 | 量级 |
|---|---|---|
| 一个模块的纯逻辑 | `cargo nextest run -p <crate> --lib` | 秒 |
| 一条路由 / 一个边界 | `cargo nextest run --test unit -E 'test(名字)'` | 秒 |
| `synapse-storage` 的 `*/db_tests/*` | `cargo nextest run -p synapse-storage --lib --features '<相关 features>' -E 'test(<模块>)'` | 十秒～分钟 |
| 要动数据库（集成测试） | 见下面「DB 测试的三条路」 | 十秒～分钟 |
| 提交前 | `./scripts/quality/preflight.sh` | ~5 分钟 |

> **`synapse-storage --lib` 不是"秒"**：`*/db_tests/*` 每条都由 `IsolatedTestPool`
> 克隆模板 schema（221 张 `CREATE TABLE LIKE`，单条 1.5–2.6s，4 线程抢 DDL 锁时更慢）。
> `TEST_DB_ISOLATION=database` 只作用于 `synapse-test-utils::prepare_shared_test_pool`
> （集成测试那条腿），**对这条腿无效**。实测 `--features burn-after-read`：1721 条 lib
> 用例中 183 条是 DB 用例，26 条 burn DB 用例 4 线程 46s；该 feature 集全量要 20 分钟
> 以上，all-features 更久。而 `cargo test` 不打印进度、没有单测超时，看起来就是
> "挂起"。本地一律按模块过滤；要跑全量用 `--profile ci`（60s 慢用例告警、120s 终止）
> 或 `.github/workflows/db-tests-manual.yml`，不要用裸 `cargo test`。

### 三个会让测试慢 10 倍或变假绿的口径错误

**1. `--workspace --all-features` 不是"更保险"，是"跑错东西"**

它会打开 `performance-tests` feature，把 `tests/performance/`（**手动套件**，本文 §8 明确
「不纳入常规门禁」）和 `e2e` 一起拉进来。实测占比：

| binary | 条数 | 中位 | 合计 |
|---|---|---|---|
| `synapse-rust::integration` | 1641 | 11.09s | **314 分钟（92%）** |
| `synapse-storage` | 170 | 12.58s | 33 分钟 |
| `synapse-services` | 2355 | 0.05s | 23 分钟 |
| `synapse-rust::unit` | 2000 | 0.06s | 11 分钟 |
| `synapse-rust::performance_manual` | 18 | 0.17s | **1.2 分钟** |
| `synapse-rust::e2e` | 20 | 0.03s | **0 分钟** |

**注意最后两行**：删掉 performance/e2e 省不了任何时间（1.2 分钟 / 0 分钟），
因为 `required-features` 让它们本来就轻。**时间是 `tests/integration/` 吃掉的**，
口径错了就会以为"测试太多"，然后去删覆盖率。

**2. 不指定 `--test-threads` 会用满 CPU，但数据库是共享瓶颈**

`.config/nextest.toml` 的注释记载：「共享锁表在 **6 线程即爆**
（`53200 out of shared memory`），集成车道因此定为 4」。CI 与 `[profile.ci]` 都是 4。

实测印证：同一批 74 个测试，`--test-threads 1` 每条 1.5–2.6s；
全量按默认线程数跑时每条涨到 **10–20s** —— 劣化 5–10 倍不是测试慢，是 clone 互相抢 DDL 锁。

**3. `TEST_DB_TEMPLATE_SCHEMA` 不要随手 `env -u`**

某些 shell 里有 `TEST_DB_TEMPLATE_SCHEMA=public` 的陷阱值（会把测试灌进 public schema 互相污染），
于是见过用 `env -u TEST_DB_TEMPLATE_SCHEMA` 躲它。但 unset 之后 schema clone 路线也失效了。
**正确做法是用 `TEST_DB_ISOLATION=database`** —— 它读 `TEST_DB_TEMPLATE_DATABASE`，
与 `TEST_DB_TEMPLATE_SCHEMA` 无关，可以放心 `env -u` 后者。

### DB 测试的三条路（差 30 倍）

| 路线 | 开关 | 单条实测 | 前置 |
|---|---|---|---|
| 重放全部迁移 | `TEST_ISOLATED_SCHEMAS=1` | **10–20 s** | 无 |
| schema clone（221 张 `CREATE TABLE LIKE`） | 默认 | 1.5–2.6 s | 模板 schema |
| **database clone（推荐）** | `TEST_DB_ISOLATION=database` | **0.19–0.21 s** | 模板库（一次性） |

一次性准备（幂等，实测 **6.3 秒**，建出 220 张表）：

```bash
bash scripts/test_db_template.sh ensure
```

之后照这个跑：

```bash
env -u TEST_DB_TEMPLATE_SCHEMA TEST_DB_ISOLATION=database \
  cargo nextest run --test integration --all-features --test-threads 4
```

对照实验（2026-10-23，同样 74 个 `token_storage_tests_migrated`，`--test-threads 1`）：

| 路线 | 74 条总耗时 | 单条 |
|---|---|---|
| schema clone | **150.8 s** | 1.5–2.6 s |
| database clone | **30.4 s** | 0.19–0.21 s |

**全量验证（`tests/integration` 全部 1641 条，`--test-threads 4 --no-fail-fast`）**：

```
Summary [ 417.432s] 1641 tests run: 1635 passed, 6 failed, 0 skipped
墙钟 6 分 58 秒
```

对比优化前：同样的 1641 条在其他 binary 混跑下，光 CPU 时间就要 314 分钟。
**失败集合与优化前完全一致**（那 6 条是既有的路由/契约/门禁失败，与数据库路线无关）。

### 什么时候才该跑全量

只有两种：① 发版前；② 大面积重构之后。**CI 会跑，本地不必复刻**。
真要本地全量，用 `--profile ci`（`[profile.ci]` 已固定 `test-threads = 4` / `fail-fast = false`），
不要用裸 `--workspace --all-features`。按上面的实测，`tests/integration` 车道约 **7 分钟**；
`--workspace --all-features` 是全仓 10723 条，量级完全不同。

---

## 一、测试分层架构

### 1.1 测试金字塔

```
                    ┌─────────────┐
                    │   端到端    │  ← 5% (用户流程验证)
                   ┌┴─────────────┴┐
                   │   集成测试    │  ← 25% (API完整流程)
                  ┌┴───────────────┴┐
                  │    单元测试    │  ← 70% (组件功能验证)
                 └────────────────┘
```

#### 当前规模（脚本生成，勿手改）

数字由 `scripts/ci/check_doc_metrics.py` 从真源（`git ls-files` / 基线 SQL / 路由清单）现算，
本块手改必红。新增测试文件后不要改数字，跑 `python3 scripts/ci/check_doc_metrics.py --print`
把新块整段粘回来，再跑一次不带参数的版本复验。

<!-- doc-metrics:start -->
<!-- 本块由 scripts/ci/check_doc_metrics.py --print 生成；手改必红。 -->

BASELINE_INDEXES=379
CONFIG_MOD_LINES=586
DERIVED_TABLE_ROWS=1007
INDEXES_DOC_ROWS=144
LIVE_ROUTES=1005
ROUTE_TABLE_GOLDEN=921
ROUTE_TABLE_SDK=991
RS_FILES=1787
RS_LINES=583006
TEST_FILES_E2E=3
TEST_FILES_INTEGRATION=186
TEST_FILES_PERFORMANCE=5
TEST_FILES_TESTS_DIR=424
TEST_FILES_TESTS_DIR_RS=336
TEST_FILES_UNIT=139

<!-- doc-metrics:end -->

> 其中 `TEST_FILES_UNIT/INTEGRATION/E2E/PERFORMANCE` 是**分层文件数**（`tests/<层>/*.rs`），
> `TEST_FILES_TESTS_DIR` 是 `git ls-files tests` 的全部受管文件（含 fixture、SQL、
> 快照等非 `.rs`）。两者不等，引用时别混用——审计 TEST-07 记录的三处不一致就是这个混淆。

### 1.2 测试类型说明

| 类型 | 位置 | 目的 | 覆盖率要求 |
|-----|------|------|-----------|
| 单元测试 | `tests/unit/*.rs` | 验证独立组件逻辑 | 目标 ≥80%；自动门槛是 **per-file 棘轮**（`scripts/ci/coverage_baseline.json` + `scripts/check_file_coverage.py`）：已登记文件不得回退（core 前缀另加 `[CORE-KNOWN]` 分档目标），新文件核心前缀 ≥70%、其余 ≥50% |
| 集成测试 | `tests/integration/*.rs` | 验证 API 完整流程与高风险契约 | 主链与高风险能力域必覆盖 |
| 端到端测试 | `tests/e2e/*.rs` | ⚠️ **默认不验证端到端行为**（见下方注） | 真实 E2E 需 `E2E_RUN=1` + 运行中的服务 |

> ✅ **CI 的 lib 步骤已覆盖 workspace（2026-09-12 修复）**
> （原缺口记录见 `docs/archive/audit/P5_ci_test_scope_gap_2026-09-11.md`）：
>
> | 范围 | 测试数 |
> |---|---|
> | 修复前（裸 `--lib`，只测根包） | **687** |
> | 现在（`--workspace --lib`） | **6133** |
>
> `.github/workflows/ci.yml` 的 lib 步骤现在是一条
> `cargo nextest run --workspace --lib --all-features --test-threads 4`，
> 实测 **6133 passed / 0 failed**。此前 `synapse-common`（862 个）、
> `synapse-storage`、`synapse-services`、`synapse-e2ee` 等 crate 的 lib 测试在 CI 中
> **从未编译、从未运行**——而这几个 crate 正是业务逻辑与持久化所在层。
>
> **media::tests 已回归主门禁**（2026-09-14 §4 修复）：该套件 13 个用例此前存在
> **进程内串扰**（`--test-threads 1` 下仍随机失败，实测同一命令连跑 4 次得到
> 0 / 1 / 3 / 3 个失败且失败集漂移），被移出 blocking 门禁并设自我收回守卫。
> 根因是 `prepare_media_test_pool` 自建**部分 schema**（9 张表）且
> `search_path = <schema>, public`，所需表缺失时静默回退 `public` 导致外键违约。
> 已改为复用共享隔离池 `prepare_isolated_test_pool`（从 v11 baseline 克隆完整
> schema，包含 users / upload_progress / quarantined_media_changes 等全部依赖表）。
> 修复后连跑 3 次（`--test-threads 4`）全部通过，排除式与豁免守卫
> `scripts/ci/check_media_exemption_still_needed.sh` 已一并删除。
>
> 守卫 `tests/unit/ci_test_scope_tests.rs` 的两条断言现已**激活**（不再 `#[ignore]`），
> 锁住"每个 nextest 调用都必须声明作用域"与"lib 步骤必须 `--workspace` 或显式 `-p`"。

> ⚠️ **关于 `tests/e2e/` 的真实内容**（2026-09-11 核查）：
>
> 该目录**默认不验证任何端到端行为**，如实说明如下 ——
>
> - `e2e_scenarios.rs`：**零 I/O**。不引入 HTTP 客户端、数据库或存储；
>   每个函数只对硬编码的局部字面量断言重言式，例如
>   `let join_success = true; assert!(join_success);`。
>   即使房间创建/加入/登录/媒体上传/E2EE **完全损坏**，这 20 个用例仍会通过
>   （整个目标耗时 48 ms）。函数已改名为 `simulated_*` 并就地说明，
>   `tests/unit/e2e_honesty_tests.rs` 会阻止它悄悄获得真实 I/O 而不更新文档。
> - `user_flow_tests.rs`：**真正的 HTTP**（`reqwest`，`E2E_BASE_URL`），
>   7 条用例全部 `#[ignore]` 且需 `E2E_RUN=1`。它们有**唯一的可执行入口**：
>   `bash scripts/ci_backend_validation.sh e2e`（起栈 + 只跑这 7 条），
>   CI 侧入口是 `.github/workflows/e2e-http.yml`（`workflow_dispatch` + 每日 03:30 UTC），
>   **刻意不进 PR 车道** —— 该车道要构建 release 镜像并起栈，挂在 PR 上只会变成所有人的 flake 源。
>   2026-10-24 之前它只有 `#[ignore]` 里的一句"手动怎么跑"，没有任何 workflow 设过 `E2E_RUN`，
>   即这 7 条从未被任何自动化执行过（`tests/unit/e2e_honesty_tests.rs` 现在守着整条链）。
>
> 因此 **`e2e` 目标被接入 CI 的目的仅是防止编译腐坏**，不是行为验证。
> 会被 CI 判红的真实端到端覆盖在 `tests/integration/`（约 115 个模块，
> 走真实路由 + PostgreSQL）。
| 性能测试 | `tests/performance/*.rs` | ⚠️ **多为模拟，非真实基线**（见下方注） | 见 `compute_perf_gate.sh` |

> ⚠️ **关于 `tests/performance/`**（2026-09-11 核查）：
>
> 这些文件**不是**可据以判断性能的门禁，如实说明如下 ——
>
> - `query_performance_tests.rs`：**完全模拟**，不连数据库。其唯一断言是
>   `duration.as_millis() < 100`，而 `duration` 测量的是一个
>   `tokio::task::yield_now()` —— 它断言不了任何查询性能。
> - `api_load_tests.rs` / `manual_smoke_tests.rs`：不连数据库；
>   `manual_smoke_tests.rs` 的关键用例标了 `#[ignore]`。
> - `appservice_scheduler_perf_tests.rs`：确实连库并打印 p50/p95/p99，
>   但**全部用例 `#[ignore]`**，只做**报告**、不做断言。
>
> 结论：真实、可执行、会变红的性能门禁目前只有
> `scripts/ci/compute_perf_gate.sh`（纯计算）与
> `scripts/ci/sliding_sync_perf_gate.sh`（需 Postgres）。其余仅作人工参考。

---

## 二、测试门禁分层

### 2.1 门禁分类总表

| 分类 | 入口 | 作用 | 是否阻断发布 | 备注 |
|-----|------|------|-------------|------|
| 主门禁 | `./scripts/check_fmt_ratchet.sh`（fmt 棘轮，baseline=0）/ `SQLX_OFFLINE=true cargo clippy --workspace --all-targets --features test-utils [--all-features] --locked -- -D warnings`（CI 两档）/ `cargo test --doc --workspace --locked` / `cargo test --test unit --features test-utils placeholder_scan_tests` / `bash scripts/contract/check_route_contract.sh` | 保障格式、静态检查、文档测试、默认回归与仓库治理检查 | 是 | 当前发布判断应以 `.github/workflows/ci.yml` 的 blocking 路径为准 |
| 扩展验证 | `cargo test --test e2e -- --ignored --nocapture`、覆盖率、专项能力验证、Criterion 基准 | 补充用户路径、覆盖率与专项能力证据 | 否（默认） | 仅补充证据，不自动升级为“已实现并验证” |
| 手动分析 | `cargo test --features performance-tests --test performance_manual -- --nocapture` | 手动性能分析与人工观察 | 否 | 不计入常规发布门禁 |

### 2.2 分类规则

- 主门禁用于判断“当前提交是否具备基本发布条件”。
- 扩展验证用于补齐联邦、E2EE、AppService、Worker 等能力域的专项证据。
- 手动分析用于性能、压测、人工排查，不得直接替代主门禁。
- 任何测试结果若要支撑“已实现并验证”，必须明确对应入口、产物与适用范围。

### 2.3 当前入口归类

| 测试入口 | 分类 | 说明 |
|---------|------|------|
| `bash scripts/ci_backend_validation.sh` | 本地便利封装 | **不在 CI 中调用**。它逐字执行 `ci.yml` 的三个 nextest 批次（lib/unit/integration，`--test-threads 4`）。权威入口是 `ci.yml`；旧的第二份实现 `scripts/run_ci_tests.sh` 已按 sweep A13 删除（铁律 2：同一职责只留一份实现） |
| `cargo test --test unit --features test-utils placeholder_scan_tests` | 主门禁 | 阻断新增 shell route / 空成功响应回归 |
| `bash scripts/contract/check_route_contract.sh` | 主门禁 | 阻断新增未接线的导出路由 handler / router factory |
| `cargo test --test e2e -- --ignored --nocapture` | 扩展验证 | 真实流程需显式启用，默认不纳入自动主门禁 |
| `cargo test --test unit --features test-utils e2ee_api_tests` | 扩展验证 | 串联 `/_matrix/client/*/keys/changes`、经典 `/sync` 与 `sliding-sync` 的 E2EE 观察面组合门 |
| `bash scripts/ci/run_coverage.sh`（`cargo llvm-cov` 两步 + 合并 lcov；CI 同款唯一实现） | 扩展验证 | 提供覆盖率证据；per-file 棘轮由 `scripts/check_file_coverage.py` 执行 |
| `cargo bench --bench performance_api_benchmarks --no-run` | 扩展验证 | 性能专项基准 |
| `cargo bench --bench performance_federation_benchmarks --no-run` | 扩展验证 | 联邦性能专项基准 |
| `bash scripts/ci_backend_validation.sh worker-smoke` | 扩展验证（周常车道） | 多进程拓扑冒烟，含两进程写转发（`SMOKE_WRITE_FORWARDING=1`）；定时入口 `.github/workflows/backend-validation.yml` 的 `worker-topology-smoke` job |
| `bash scripts/ci_backend_validation.sh load` | 扩展验证（周常车道） | 真实栈 + k6 负载（阈值不满足即失败）；定时入口 `.github/workflows/load-test.yml` |
| `bash scripts/ops/archive_*_selftest.sh` | 扩展验证（手动车道） | 归档容量/观测/回灌三条自测（隔离 schema）；入口 `.github/workflows/db-tests-manual.yml` |
| `bash scripts/federation-test/test_federation.sh` | 扩展验证（周常车道） | 双实例联邦互通；入口 `.github/workflows/federation-interop.yml` |
| `cargo test --features performance-tests --test performance_manual -- --nocapture` | 手动分析 | 手动性能套件 |

### 2.4 CI 中只在 push/schedule 运行的门禁（刻意取舍；需在分支保护侧确认）

`ci.yml` 里有三个 job 的 `if:` 明确要求 `github.event_name == 'push'`（分支 `main`/`develop`）或 `schedule`，
**PR 上会被跳过**（被跳过的 job 不阻断合并）：

| job 名（分支保护里的 check 名） | 承载的门禁 | 为什么不在 PR 跑 |
|---|---|---|
| `Integration Tests` | 真实 PostgreSQL/Redis 集成套件 | 需要 DB service + 分钟级运行时，逐 PR 跑的成本取舍 |
| `Code Coverage` | `cargo llvm-cov` + per-file 覆盖率棘轮（`scripts/ci/coverage_baseline.json`） | 同上（覆盖率腿约 30–40 分钟） |
| `Build Check (core-matrix-min / core-private-chat / all-extensions)` | 三档 feature 组合的真实构建 | 同上 |

**推论（必须知道，否则会把它误报成"门禁漏洞"）**：
- 合并前真正兜底的是常开 PR 门禁：`Repo Sanity`、`Test & Lint (stable/1.93.0 × default-features/all-features)`、
  `Security Audit`、`PR Benchmark Gate`；集成/覆盖率/构建证据只在 push 到 main/develop 或 nightly 产生。
- 因此**"PR 全绿"不等于"集成与覆盖率也验证过"**；发布判断要看 main 上 push 运行的结果。

**裁定（2026-09-19，维护者确认）：保持 push-only。** 这三个 job **不得**加入 `pull_request`；
PR 侧只要求常开门禁（`Repo Sanity`、`Test & Lint (...)`、`Security Audit`、`PR Benchmark Gate`）。
该决定由 `tests/unit/ci_test_scope_tests.rs::push_only_ci_jobs_keep_their_deliberate_trigger_scope`
钉住（红证明：把任一 job 的 `schedule` 换成 `pull_request` → 该测试 FAILED），改动它必须是有意识的决定。

**状态（2026-09-19，据维护者提供的 GitHub 设置页截图核对）**：

- `main` 规则：**required status checks 为空**（页面显示“无需检查 / 尚未添加任何检查”）⇒ 三个 push-only job
  确实**不在** required（符合本裁定）；但常开门禁（Repo Sanity / Test & Lint / Security Audit / PR Benchmark Gate）
  同样未被 required。
- `Require branches to be up to date`（strict）= 已勾选，但因 required 列表为空**当前不生效**
  （页面自述：只有在至少勾选一项状态检查后才会生效）。
- `Require a pull request before merging` = 未勾选；`Include administrators` / “请勿允许绕过以上设置” = 未勾选。
- `develop` 规则：**存在但“适用于 0 个分行”**（截图为证）；远端实测也**没有 `develop` 分支**
  （`git ls-remote --heads origin` 只有 `main` + 2 个 feature 分支）⇒ 该规则对任何分支都不生效，
  required 列表同样为空、strict 勾选但空转。
- ✅ **`develop` 死配置已清理**（铁律 1）：9 个 workflow（`ci` / `benchmark` / `db-migration-gate` /
  `docs-quality-gate` / `drift-detection` / `e2ee-interop` / `format-governance` / `ledger-export` /
  `schema-health-check`）的 push/PR `branches` 列表、三个 push-only job 的 `if:` 条件与相关注释
  都不再引用 `develop`；`grep -rn develop .github/workflows/` 为空，YAML 全部可解析，
  `push_only_ci_jobs_keep_their_deliberate_trigger_scope` 与 `check_workflow_steps.py` 仍绿。
  **若将来要重建 develop 流程**，必须有意把这些触发条件加回来（不要因为"以前有"而默认恢复）。

**裁定（2026-09-19，维护者）：维持现状 —— 不设 required 检查、不强制 PR、允许绕过。**
即：三个 push-only job 不在 required 是自洽的；PR 侧没有强制门禁属已知取舍，不再作为缺陷跟踪。
若将来要把常开门禁设为 required，务必**不要**把那三个 push-only job 加进去（PR 上它们永不上报）。

> 待确认（策略决定，不属本文件裁定）：是否要把常开门禁设为 required，让 PR 真正被拦；
> 以及是否给 `develop` 加同等规则。核对命令如下，读到的结果请回填本段。

**核对命令**：
1. 上述三个 job 是否被列为 required status checks；
2. 若被列为 required，PR 上"从未上报/被跳过"的 check GitHub 如何判定（会不会以 Expected 卡住合并）；
3. 确认 `Mutation Testing (nightly, REPORT ONLY — not a merge gate)`、`Secrets preflight`、
   `Logical Checksum Compare` **不在** required 列表里。

> 依据：`docs/archive/GATE_INTEGRITY_FOLLOWUP_2026-09-19_LOG.md` §6.5（A7/A8）与 §6.6（check 名清单）。

### 2.5 定期/手动 CI 车道（测试盲区补强，2026-12-15）

以下车道都不在 PR 上跑（成本/时长取舍），由周常 `schedule` 或 `workflow_dispatch` 触发：

| 车道 | workflow | 触发 | 本地入口 | 断言对象 |
|---|---|---|---|---|
| 多进程拓扑冒烟 | `.github/workflows/backend-validation.yml`（`worker-topology-smoke`） | 周常 + dispatch | `SKIP_IMAGE_BUILD=1 SKIP_BUILD=1 bash scripts/ci_backend_validation.sh worker-smoke` | 两进程拓扑对账 + 写转发落库（直查 `events`） |
| 联邦互通 | `.github/workflows/federation-interop.yml` | 周常（周日 04:00 UTC）+ dispatch | `SKIP_IMAGE_BUILD=1 bash scripts/federation-test/cleanup_and_deploy.sh --all` 后跑 `test_federation.sh` | 本仓 ↔ 上游 Synapse 经 TLS 边车的建房/加入/消息互发 |
| 真实负载 | `.github/workflows/load-test.yml` | 周常（周日 05:00 UTC）+ dispatch（`vus`/`duration` 可调） | `bash scripts/ci_backend_validation.sh load` | k6 阈值 `http_req_failed<5%`、p95<2000ms |
| 归档工具自测 | `.github/workflows/db-tests-manual.yml` | dispatch | `bash scripts/ops/archive_capacity_gate_selftest.sh`（另两条同名自测） | 容量门槛/观测/回灌脚本行为（隔离 schema） |

门禁侧守卫：`scripts/ci/check_gate_reachability.py` 除 `check_*` 外还把上述手工冒烟脚本列为
`HAND_SMOKE`——每条要么被某条车道调用，要么在 `scripts/ci/gate_reachability_optin.txt` 带理由登记，
脚本被改名/删除也会直接判红。`scripts/ci/check_script_refs.py` 在 `ci.yml` 的 `Repo Sanity` 里
阻断 workflow/preflight 引用的脚本路径不存在。

## 三、运行测试

### 3.1 所有测试

```bash
# CI 等价的本地入口（逐字执行 ci.yml 的 lib/unit/integration 三个批次）
bash scripts/ci_backend_validation.sh
bash scripts/contract/check_route_contract.sh

# 仅单元测试
cargo test --test unit

# 仅集成测试
cargo test --test integration

# 仅集成测试（单线程，避免连接池竞争）
cargo test --test integration -- --test-threads=1

# 仅端到端测试（显式执行 ignored 用例）
cargo test --test e2e -- --ignored --nocapture

# E2EE 三观察面组合门 + interop 用例
# （IDE 会注入 CI=true；缺少 E2EE_INTEROP=1 时 3 条 interop 用例会 fail-closed 而非静默跳过）
E2EE_INTEROP=1 cargo test --test unit --features test-utils e2ee_api_tests
```

补充说明：

- `tests/e2e/mod.rs` 已接入独立测试入口 `e2e`
- `tests/unit/` 与 `tests/integration/` 的实际执行范围仍受各自 `mod.rs` 接线控制
- **已知问题**：部分集成测试在高并发时会因数据库连接池耗尽而失败，使用 `--test-threads=1` 或 `--test-threads=2` 可避免此问题。详见 `docs/INDEX.md` 第 3.1 节。
- **不要用 `cargo nextest run` 跑本地全量集成**：nextest 一用例一进程，`synapse-test-utils` 进程内的 `SCHEMA_POOL` 无法跨用例复用，每个用例都要完整克隆 ~255 表模板（实测 40–88s/例，全量 ~5.9h）。`cargo test` 单进程跑同一二进制时池生效，实测 ~0.26s/例。详见 §9.1.1。
- `cargo test --test unit --features test-utils e2ee_api_tests` 会默认以 `TEST_ISOLATED_SCHEMAS=1` 顺序运行 3 条 `test_key_changes_*` 精确用例，以及 `test_sync_device_lists_`、`sliding_sync_extensions_e2ee_` 两组 composite regression，适合作为 nightly smoke 或本地回归入口
- `synapse-e2ee` 的 interop 用例由 `E2EE_INTEROP=1` 门控：未设置时本地默认跳过，但 `CI=true`（部分 IDE 会自动注入）下缺少该变量会**故意 fail-closed 并 panic**，而不是静默跳过。本地跑 E2EE 相关测试建议显式带上 `E2EE_INTEROP=1`
- `user_flow_tests.rs` 的真实 HTTP 流程（7 条 `#[ignore]`）只能对着运行中的 homeserver 跑：
  `bash scripts/ci_backend_validation.sh e2e`（本地，与 CI 同一份实现）或
  `.github/workflows/e2e-http.yml`（dispatch / 每晚 03:30 UTC）。该脚本会叠加
  `docker/docker-compose.e2e.yml` 打开注册、等 `/_matrix/client/versions` 就绪、
  再用注册探针确认覆盖层生效，最后 `nextest --run-ignored only --no-tests=fail` 只跑这 7 条
  （`--no-tests=fail` 保证"用例被删光"不会再呈现为绿）。
- 联邦互通、真实负载、多进程写转发冒烟与归档工具自测的周期/手动车道见 §2.5；
  不要只把它们当成本地脚本——脚本存在性由 `check_gate_reachability.py`（`HAND_SMOKE`）
  与 `check_script_refs.py` 钉住。
- `tests/performance/mod.rs` 已拆分为手动性能测试入口 `performance_manual`，仅在显式启用 `--features performance-tests` 时执行
- Criterion 基准入口已拆分为 `performance_api_benchmarks` 与 `performance_federation_benchmarks`，对应 `benches/` 目录下的独立基准文件
- `performance_manual` 属于手动验证套件，不计入常规发布门禁

### 3.2 本地集成测试数据库建议

**快速启动（一键）:**

```bash
bash scripts/dev-test-setup.sh up
export TEST_DB_TEMPLATE_SCHEMA=public
SQLX_OFFLINE=true cargo test --features test-utils --test integration -- --test-threads=2
# 完成后: bash scripts/dev-test-setup.sh down
```

对于本地回归，优先使用已经迁移完成的 `public` schema 作为测试模板，而不是让每次测试都重新执行 strict schema 初始化。

推荐步骤：

```bash
# 先确认本地数据库已经迁移到当前代码期望的版本
bash docker/db_migrate.sh migrate
bash docker/db_migrate.sh validate

# 然后再执行定向集成测试，直接从 public schema 克隆测试 schema
TEST_DB_TEMPLATE_SCHEMA=public cargo test --locked --features test-utils --test integration -- --nocapture
```

补充说明：

- `TEST_DB_TEMPLATE_SCHEMA=public` 适合本地开发机与回归排查，可显著减少测试卡在模板 schema 初始化阶段的概率（模板由 `synapse_common::test_isolation::ensure_template_schema` 回放统一基线构建）。
- 使用该变量前，必须先执行 `bash docker/db_migrate.sh migrate`，确保 `public` schema 已经与当前代码所依赖的列/索引契约一致。
- 若只跑单条高价值回归测试，建议保持定向执行，例如：

```bash
TEST_DB_TEMPLATE_SCHEMA=public cargo test --locked --features test-utils --test integration test_create_dm_is_idempotent_for_same_pair -- --nocapture
TEST_DB_TEMPLATE_SCHEMA=public cargo test --locked --features test-utils --test integration test_create_friend_dm_reuses_existing_room -- --nocapture
```

- 若模板 schema 不可用，测试框架仍会退回到 isolated schema 初始化路径，但本地运行时间会明显增加。

### 3.3 本地全量的前置检查与健康指标

本地集成测试库固定用 **`127.0.0.1:55432/synapse_test`**（容器 `synapse-test-db`，
`bash scripts/dev-test-setup.sh up` 起）。**不要**把 `TEST_DATABASE_URL` 指向
`:5432`：那是 dev/deploy 栈（应用与监控在跑），测试会与它抢内存/连接，迁移也有打到
应用库的风险。

每条测试都要 clone 一次 schema（约 1000 条 catalog 写）。残留 schema 一多，每条
DDL 都要从磁盘重读 `pg_attribute`：实测同一个测试在 10 GB / 765 个残留 schema 的库上
**95 s**，在重建后的 37 MB 库上 **11 s**。所以全量前后各跑一次健康检查：

```bash
bash scripts/test_db_health.sh            # 库体 / pg_attribute / 残留 schema / 单测 P95
bash scripts/cleanup_test_schemas.sh      # 预演，确认后加 --apply
cargo nextest run --profile ci --all-features --test integration
```

- 全量默认 `--profile ci`（4 线程）。`profile.test` 也已从 12 降到 4：clone 的吞吐
  不随线程数扩展，但 10 个进程各带一份 `AppState`/`CacheManager`/Argon2 初始化会把
  16 GB 机器的 swap 打满，进程被 SIGKILL 后又会制造更多 schema 泄漏。非 DB 的快速
  迭代可显式 `--test-threads 12` 覆盖。
- 并发默认值按内存状况降档：总内存 < 6 GB **或可用内存 < 4 GB**（macOS 取 `vm_stat`
  的 free+inactive+speculative）时，共享 clone 并发从 12 降到 6。只看物理内存总量的旧判据
  在 16 GB 机器上永远不触发，而正是这类机器在 swap 打满后被 SIGKILL。
- 测试进程启动时会自动回收「超过 10 分钟且无连接租约」的孤儿 schema（按 schema 名字
  里的纳秒时间戳判龄）。积压超过 200 个时默认**拒绝开跑**并打印清理命令；
  `TEST_SCHEMA_LEAK_GUARD=warn|off` 可放宽，`TEST_SCHEMA_LEAK_BACKLOG_LIMIT` 调阈值。
- 不要在跑测试的同时执行 `cargo build`/`cargo clean`：共享 `target/` 的构建锁会把
  测试卡在编译阶段，看起来像"数据库很慢"（实测一次误判就是这么来的）。

### 2.2 代码覆盖率

覆盖率用 **cargo llvm-cov**（tarpaulin 已弃用，见下方注）：

```bash
# 安装（llvm-tools 组件提供 llvm-profdata / llvm-cov）
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov

# 本地端到端（两步 + 合并 lcov，约 15 分钟；内部已处理 storage 直连 public 的冲突）
bash scripts/ci/run_coverage.sh

# 只跑棘轮（CI 口径：先产出 coverage/lcov.info）
python3 scripts/check_file_coverage.py \
  --report coverage/lcov.info \
  --baseline scripts/ci/coverage_baseline.json \
  --global-floor 40 --new-file-floor 50 \
  --core-files scripts/ci/core_file_coverage_prefixes.txt \
  --core-threshold 70 \
  --non-unit-coverable scripts/ci/non_unit_coverable_prefixes.txt
```

**覆盖率口径**：
- 团队质量目标：≥80%
- 自动门槛：**per-file 棘轮**（`scripts/ci/coverage_baseline.json`）；
  基线缺失/为空时 `check_file_coverage.py` **exit 2（fail-closed）**。
  三条规则按「文件是否已登记 × 是否 core 前缀」分工，**互不重叠**：

| 文件 | 判据 | 谁在读 |
|---|---|---|
| 已登记 + core 前缀 | `[CORE-KNOWN]`：`cur >= min(target, prev)` | 主车道棘轮 |
| 已登记 + 非 core | 仅 no-regression（`cur >= prev`） | 主车道棘轮 |
| **新**文件 + core 前缀 | `--core-threshold 70` | 主车道棘轮 |
| **新**文件 + 非 core | `--new-file-floor 50`（ramp-up） | 主车道棘轮 |
| core 前缀的**变更行** | `--core-min-percent 30` | PR 车道（§2.2.1） |

- ⚠️ **`--core-threshold 70` 只约束新文件**（2026-10-29 明确写死）。它**不**对已登记的
  core 老文件重放 70% 地板 —— 老 core 文件靠 `[CORE-KNOWN]`
  （`cur >= min(target, prev)`，`target` 分档播种、只升不降、持久化在基线 `target` 字段）
  加 no-regression 推进。看到 `--core-threshold 70` 就以为"所有 core 文件必须 ≥70%"是
  误读，语义以 `docs/coverage_policy.md` §1 为准。
- 基线里 core 前缀条目**缺 `target`** 时棘轮同样 **exit 2（fail-closed）**：没有 `target`
  就只能每轮从 `prev` 重推，`min(target, prev)` 退化成 `prev`，分档目标静默不生效。
  补种用离线模式（不读报告、不动 `line_pct`/`lines_found`，幂等）：
  ```bash
  python3 scripts/check_file_coverage.py \
    --baseline scripts/ci/coverage_baseline.json \
    --core-files scripts/ci/core_file_coverage_prefixes.txt \
    --seed-targets
  ```
- `--global-floor 40` 只用于 ramp-up 提示，**不**重放给已登记文件（重放会让首批基线里
  188 个未回退的文件集体变红，实测 2026-09-19）。

- 两类**结构性**豁免，都必须打印出来（`[EXEMPT]` / `[DECL-ONLY]`），不是静默跳过：
  - `--non-unit-coverable`（`src/bin/`、`src/main.rs`）：`cargo llvm-cov --lib` 永远不执行
    二进制入口；
  - `[DECL-ONLY]`：只有声明、没有函数体的文件（trait/struct 只有签名）在 llvm-cov 里
    只剩 1–3 行**不可达**的宏展开行（`#[async_trait]` 的默认体垫片），分母本身没有意义。
    判定条件写死为「新文件 + `LF ≤ 3` + `LH == 0`」，实测全仓只有 3 个文件命中。
- **基线同时记分母**（`lines_found`，2026-10-28 起）：只存 `line_pct` 时「分母变大」与
  「命中行变少」在棘轮眼里同形，于是 `classify_coverage_drift.py` 把「低于基线」分成
  `DENOM`（新代码没被覆盖，非退化）/ `LOST-HITS`（命中行绝对减少，真回归）/
  `DROP`（两侧分母有一侧未知 ⇒ 无法归因）。**`line_pct` 与 `lines_found` 必须来自同一次
  测量**：回归分支只保留旧分母，老条目保持缺失（输出里打 `?`，绝不填 0）。
  改基线格式的动机与代价见 `docs/audit/TEST_COMPROMISE_AUDIT_2026-10-25.md` §3.1.7。
- 最近一次完整报告：**674 个文件**（2026-10-28，run 40649970973，`bash scripts/ci/run_coverage.sh`
  的 CI 版）。本地跑之前先看 `docs/audit/TEST_COMPROMISE_AUDIT_2026-10-25.md` §3.1.6
  的路径归一化注意事项。

> **为什么不再是 tarpaulin**：tarpaulin 0.35.2 的 `--implicit-test-threads` 会把
> `--test-threads=<CPU>` 注入测试 argv（本地多核 ⇒ 8+ 并发 DB 集成测试抢共享
> `public` schema），且它的 LLVM 引擎在测试非零退出时**不返回任何覆盖数据**
> （一个 flaky 就让 lcov 全空）。`tarpaulin.toml` 因此已删除；细节见
> `scripts/ci/run_coverage.sh` 头部注释。

#### 2.2.1 PR 车道：只测受影响 crate（下界口径）

合并前的覆盖率由 `pr-coverage` job 提供（PR 专用；main push 仍走 §2.2 的全量口径）。
它只跑**改动落到的那几个 crate**，所以快，但读数是**下界**：

```bash
# 1) 改动 → crate（认不出的 .rs 会 exit 2，不会静默漏测）
python3 scripts/ci/affected_crates.py --base origin/main --format space

# 2) 只采集这些 crate 的 lib 腿
bash scripts/ci/run_pr_coverage.sh synapse-common synapse-web

# 3) 判据：变更行的命中比例（不是"和基线比"）
python3 scripts/ci/check_changed_line_coverage.py \
  --report coverage/lcov.info --base origin/main
```

⚠️ **不要拿这个 lcov 去跑 §2.2 的 per-file 棘轮**。单腿读数与合并基线不可比：
实测 `src/bin/healthcheck.rs` 合并基线 10.91%、单腿 **0.00%**（bin 目标不在 `--lib` 腿里），
`src/server/mod.rs` 32.30% vs **22.63%**。差值全部来自"这一步没跑那些测试"，
不是回归 —— 拿它比基线会让几乎每个被改到的文件都红。

| 有牙齿的判据 | 说明 |
|---|---|
| 未知 `.rs` 路径 | `affected_crates.py` exit 2（新开顶层目录放源码必须先归类） |
| 变更文件不在报告里 | `check_changed_line_coverage.py` exit 2（`NODATA`：该 crate 没测到/编译失败） |
| 任一腿失败 | `run_pr_coverage.sh` exit 1（数据仍写出，红由退出码保留） |

阈值默认 `--min-percent 0`（只报数不判红）是**显式决定**：改动只被集成测试覆盖的 PR
会常态假红。抬阈值需要先攒样本（`0 → 30 → 50`），口径见
`scripts/ci/check_changed_line_coverage.py` 的 docstring 与
`docs/audit/TEST_COMPROMISE_AUDIT_2026-10-25.md` §3.1.4。

### 2.3 性能基准测试

```bash
# 手动性能测试
cargo test --features performance-tests --test performance_manual -- --nocapture

# Criterion 基准
cargo bench --bench performance_api_benchmarks --no-run
cargo bench --bench performance_federation_benchmarks --no-run
```

发布门禁不应把 `performance_manual` 计入常规 `cargo test` 通过率；该入口属于手动性能套件。
GitHub Actions 中已将 Criterion 基准与 `performance_manual` 分离；后者通过 `Benchmark` 工作流的手动触发入口按需执行。

**性能质量门禁**（2026-09-11 重写 — 见下方说明）：

- **纯计算基准**：`bash scripts/ci/compute_perf_gate.sh`（CI 阻塞）
- **sliding sync 延迟**：`bash scripts/ci/sliding_sync_perf_gate.sh`（需 Postgres，CI 阻塞）
- 指标与阈值以这两个脚本内的实测基线为准，本文档不再单独声明数字。

> ⚠️ **为什么删掉了原来的 P95 数字**
>
> 本节此前声明三组目标（搜索 P95≤500ms、同步 P95≤1000ms、DB 查询 P95≤100ms）。
> 实测核查（`docs/archive/audit/P4_performance_baseline_2026-09-11.md` §5.1）发现：
>
> 1. **没有任何执行者** —— 没有测试断言它们，没有 CI 步骤读取它们；
> 2. 代码里唯一存在的阈值是 `sliding_sync_perf_gate.sh` 的 **5000ms**，
>    与这里的 500/1000ms **口径完全不同**，且该脚本当时**从未被接线**；
> 3. 实测值比这些数字**好 15–30 倍**（whoami 1.95ms vs 阈值 20ms；
>    room 状态查询 3.15ms vs 阈值 50ms）—— 即便运行也拦不住任何现实规模的退化。
>
> 一份无人执行、且宽松到失去判别力的阈值表比没有更糟：它让人以为有保护。
> 现已替换为**真实可执行**的门禁，阈值定义在脚本内并附实测基线。

---

## 三、测试用例清单

### 3.1 单元测试 (12个文件)

| 文件 | 覆盖模块 | 测试数量 |
|-----|---------|---------|
| `auth_service_tests.rs` | 认证服务 | 8+ |
| `friend_service_tests.rs` | 好友服务 | 6+ |
| `search_service_tests.rs` | 搜索服务 | 5+ |
| `room_service_tests.rs` | 房间服务 | 7+ |
| `storage_tests.rs` | 存储层 | 10+ |
| 其他 | 各种服务 | 15+ |

### 3.2 集成测试（按能力域接线）

| 测试套件 | 测试项 | 当前定位 |
|---------|-------|---------|
| `api_admin_tests.rs` | 管理功能 | 已接线，作为管理域回归的一部分 |
| `api_device_presence_tests.rs` | 设备与在线状态 | 已接线，受数据库与并发资源影响 |
| `api_e2ee_tests.rs` | 端到端加密 | 已接线，需结合专项证据判断验证强度 |
| `api_enhanced_features_tests.rs` | **增强功能** | 已接线，属于补充能力验证 |
| `api_federation_tests.rs` | 联邦功能 | 已接线，需结合互操作专项证据理解 |
| `api_room_tests.rs` | **房间功能** | 已接线，仍需持续补齐契约断言 |
| `cache_tests.rs` | 缓存功能 | 已接线 |
| `concurrency_tests.rs` | 并发控制 | 已接线 |
| `metrics_tests.rs` | 指标收集 | 已接线 |
| `regex_cache_tests.rs` | 正则缓存 | 已接线 |

**关键功能测试覆盖**：
- 用户目录搜索：已有测试入口
- 事件举报：已有测试入口
- 房间状态管理：已有测试入口
- 成员事件查询：已有测试入口
- 邮箱验证：已有测试入口
- 好友系统：已有测试入口
- 是否可表述为“已实现并验证”，仍应以 `docs/INDEX.md` 与对应专项证据为准

### 3.3 端到端测试

| 测试文件 | 覆盖场景 | 接线状态 |
|---------|---------|---------|
| `e2e_scenarios.rs` | 模拟端到端场景编排 | 已接线 |
| `user_flow_tests.rs` | 完整用户注册→登录→使用流程 | 已接线，真实 HTTP 流程默认受 `E2E_RUN=1` 控制 |

### 3.4 互通测试（Complement）

| 测试文件 | 覆盖场景 | 接线状态 |
|---------|---------|---------|
| `tests/complement/main_test.go` | Docker 黑盒互通：注册→登录→同步→建房间→发事件→联邦密钥→服务发现→媒体上传/下载 | 扩展验证（需 Docker + Go） |

**运行入口**：

```bash
# 构建并运行全部互通用例
bash scripts/ci/run_complement_tests.sh

# 运行单个用例
bash scripts/ci/run_complement_tests.sh TestRegisterLogin
```

**前置条件**：本机 Docker 守护进程运行中、Go ≥ 1.22、首次运行会自动克隆 `matrix-org/complement` 到 `target/complement-src`。

**镜像契约**：`docker/complement/Dockerfile` 产物遵循 [Complement base image contract](https://github.com/matrix-org/complement/blob/main/docs/homeserver-design-overview.md)，监听 8008（client）与 8448（federation），`/start.sh` 负责生成签名密钥、写入 `homeserver.yaml`、应用迁移并启动 `synapse-rust`。

---

## 四、性能测试规范

### 4.1 基准测试位置

当前性能资产分为手动性能测试与 Criterion 基准两类：

- `mod.rs`、`api_load_tests.rs`、`query_performance_tests.rs` 组成手动性能测试入口 `performance_manual`
- `benches/performance_api_benchmarks.rs` 对应 Criterion 基准 `performance_api_benchmarks`
- `benches/performance_federation_benchmarks.rs` 对应 Criterion 基准 `performance_federation_benchmarks`

### 4.2 性能指标定义

| 指标 | 定义 | 门禁 |
|-----|------|---------|
| 纯计算基准均值 | Criterion `mean`（state resolution / auth chain / membership 转移） | `scripts/ci/compute_perf_gate.sh`（上限写在脚本内，约 10× 基线） |
| sliding sync P95 | 长轮询热路径的 p95 延迟 | `scripts/ci/sliding_sync_perf_gate.sh`（需 Postgres） |
| P95/P99 延迟 | 95%/99% 请求的响应时间 | ⬜ **未设门禁**：仅在采集到的基线上人工比对，见 `docs/archive/audit/P4_performance_baseline_2026-09-11.md` §4 |
| 吞吐量 | 每秒处理的请求数 | ⬜ 未设门禁（同上） |
| 错误率 | 失败请求的比例 | ⬜ 未设门禁（同上） |

> 上表刻意区分"**有门禁**"与"**只有基线**"。只有基线的指标不会让 CI 变红 ——
> 不要把它们当成保护。给它们加门禁前，需要先有稳定的采集环境（见 §4.5 的
> 采样不确定性说明）。

### 4.3 性能测试场景

Criterion 基准清单及**可执行门禁**：

```text
benches/performance_federation_benchmarks.rs      ← compute_perf_gate.sh 覆盖
├── state_resolution_chain_10        (纯计算)
├── state_resolution_chain_100       (纯计算)
└── auth_chain_build_10              (纯计算)

benches/performance_membership_benchmarks.rs      ← compute_perf_gate.sh 覆盖
└── membership_transitions/*  (14 个状态机转移用例，纯计算)

benches/performance_api_benchmarks.rs             ← 需 homeserver + BENCH_ADMIN_TOKEN
├── server_versions / concurrent_load_versions/*
├── user_directory_search_* / room_* / sync_* / whoami
└── pagination_offset_deep_page, pagination_keyset_deep_page  (纯内存，CI 中真实运行)
    └── 由 .github/workflows/benchmark.yml 的 check_pagination_benchmark 步骤断言
        （keyset 相对 offset 收益 ≥30%）

benches/performance_sliding_sync_benchmarks.rs    ← sliding_sync_perf_gate.sh 覆盖（需 DB）
└── sliding_sync_p95_p99_latency
```

> 依赖 homeserver / `BENCH_ADMIN_TOKEN` 的基准在 CI 中会跳过；改用
> `BENCH_REQUIRE=<组名>` 可让"被请求的基准静默跳过"变成硬失败
> （详见 `benches/performance_api_benchmarks.rs` 头部注释）。

### 4.4 执行性能测试

```bash
# 安装依赖
cargo install cargo-criterion

# 运行完整性能测试
cargo criterion

# 生成性能报告
cargo criterion --output-file BENCHMARK RESULTS.md
```

---

## 五、持续集成测试

### 5.1 CI测试流程

当前以两个工作流为主：

- `.github/workflows/ci.yml`
  - `repo-sanity`：私钥/危险制品扫描 + schema 表覆盖、schema 契约覆盖、迁移一致性、
    route↔storage 边界、web 分层、SQLx 动态比、trait 计数、连接预算等棘轮
  - `test`：`cargo nextest run --workspace --lib --all-features`、`--test unit --features test-utils`、
    fmt 棘轮、`cargo clippy --workspace --all-targets`（两种 feature 档）、doc test
  - `security-audit`：执行 RustSec 审计（`scripts/ci/supply_chain_gate.sh`）
  - `build`：执行 release 构建
  - `coverage`：`cargo llvm-cov` 两腿合并（tarpaulin 已于 2026-08 被替换）+ per-file 棘轮
  - `quality-evidence`：收集测试与质量证据（non-blocking）
- `.github/workflows/benchmark.yml`
  - 运行 `performance_api_benchmarks` 与 `performance_federation_benchmarks`
  - 通过手动触发入口按需执行 `performance_manual`
- `.github/workflows/ci.yml`
  - `workflow_dispatch` 手动触发
  - 主要用于补充测试/覆盖率执行，不应视为默认主门禁

建议核验命令：

```bash
ruby -e 'require "yaml"; YAML.load_file(".github/workflows/ci.yml"); YAML.load_file(".github/workflows/benchmark.yml"); puts "workflow yaml: OK"'
cargo fmt --all -- --check
cargo clippy --all-features --locked -- -D warnings
cargo test --doc --locked
bash scripts/ci_backend_validation.sh
cargo test --test unit --features test-utils placeholder_scan_tests
```

### 5.2 测试执行时间

| 测试类型 | 预计时间 | 说明 |
|---------|---------|------|
| 单元测试 | 视机器与缓存而定 | 以本地环境与依赖状态为准 |
| 集成测试 | 视数据库初始化与并发配置而定 | 受连接池、迁移和线程数影响明显 |
| Clippy 检查 | 视增量编译缓存而定 | 首次运行通常显著慢于增量运行 |
| **总计** | **不再给出固定承诺值** | 推荐以当前 CI 实测为准 |

---

## 六、回归测试策略

### 6.1 自动回归

每次代码提交默认应触发：
1. 格式检查
2. Clippy 静态分析
3. doc test
4. workspace lib 测试（`--all-features`）与 root unit target（`--features test-utils`）
5. `cargo test --test unit --features test-utils placeholder_scan_tests` 的仓库治理检查

说明：
- “默认自动触发”应以 `.github/workflows/ci.yml` 为准；本地想一次跑完同一批测试可用
  `bash scripts/ci_backend_validation.sh`（逐字执行 CI 的 lib/unit/integration 批次，因此不会与 CI 漂移）。
- E2E、覆盖率、性能基准属于扩展验证或手动分析，不应在这里写成默认主门禁。

### 6.2 手动回归清单

| 功能模块 | 测试场景 | 预期结果 |
|---------|---------|---------|
| 用户认证 | 注册→登录→修改密码 | 全部成功 |
| 用户目录 | 搜索→列表→分页 | 功能性通过（延迟基线见 `docs/archive/audit/P4_performance_baseline_2026-09-11.md` §4，**无门禁**） |
| 房间功能 | 创建→加入→发送消息 | 状态正确 |
| 好友系统 | 发送请求→接受→删除 | 状态同步 |
| 事件举报 | 提交举报→更新分数 | 数据正确 |

### 6.2.1 改动面 → 必跑套件（`scripts/ci/test_impact_map`）

上表是"人工想一想"，漏得掉；`test_impact_map` 把**踩过坑的**几对关系写成可执行映射：

```bash
python3 scripts/ci/check_test_impact.py              # 对比 HEAD + 未跟踪文件
python3 scripts/ci/check_test_impact.py --files a.rs b.rs
```

输出是可直接粘贴的 `cargo nextest` / 契约链命令。已接 preflight 作**提示步骤**（`advise`，
恒 exit 0）—— 全量 integration 42 分钟，做成硬门禁只会把人逼向 `--no-verify`。

为什么需要它：2026-10-24 的 NEW-17 把滑动同步的 `rooms` 分桶成 `{join, invite, leave}`，
当次只跑 `api_sliding_sync_routes_tests` + service 单测；而 `sync_path_equivalence_tests` 的
三条跨路径等价用例按扁平 `rooms[room_id]` 读，**静默红了近两小时**。这类"改了 A 却该跑 B"的
关系不在任何单文件的视野里，只能靠表 + 提交前提示。

维护原则：每行必须能回答"不跑会漏什么"，优先写**真踩过坑**的；不要写"改了 A 就跑 A 的测试"
—— 那本来就没人会忘。新增行后跑一遍 `python3 scripts/ci/check_test_impact.py --files <该文件>` 确认命中。

### 6.3 回归测试周期

| 周期 | 触发条件 | 执行者 |
|-----|---------|-------|
| 提交时 | 代码提交 | CI自动 |
| 每日 | 每日构建 | CI自动 |
| 发布前 | 版本发布 | 人工+CI |

---

## 七、质量门禁标准

### 7.1 第一阶段（安全加固）

| 标准 | 要求 | 当前状态 |
|-----|------|---------|
| 安全测试 | 无高危/中危漏洞 | ✅ 通过 |
| 代码审查 | 100%通过 | ✅ 通过 |
| 密码验证 | 完整策略检查 | ✅ 通过 |

### 7.2 第二阶段（能力收敛）

| 标准 | 要求 | 当前状态 |
|-----|------|---------|
| 自动化测试 | 主门禁可重复执行，结果与 CI 语义一致 | 持续收敛中，以当前 CI 为准 |
| 性能测试 | 有专项入口与基线，不混入默认主门禁 | ⚠️ 需按需执行 |
| 代码覆盖率 | 作为补充证据，不单独替代发布判断 | ⚠️ 非默认阻断项 |

### 7.3 第三阶段（发布前补证）

| 标准 | 要求 | 当前状态 |
|-----|------|---------|
| 兼容性测试 | 关键能力域具备专项证据或互操作证明 | 持续收敛中 |
| 文档完整性 | 对外入口回指权威基线，无状态漂移 | 持续收口中 |
| 端到端测试 | 显式启用后真实执行，不允许早退假绿 | 已改为默认忽略、显式启用 |

---

## 八、缺陷跟踪

### 8.1 缺陷严重程度

| 级别 | 定义 | 响应时间 |
|-----|------|---------|
| P0 - 阻塞 | 系统不可用 | 立即修复 |
| P1 - 严重 | 核心功能失败 | 24小时 |
| P2 - 中等 | 非核心功能失败 | 1周 |
| P3 - 轻微 | 文档/优化建议 | 排期修复 |

### 8.2 测试结果报告

每次测试执行后建议生成：

```
测试执行报告
================
日期: <实际执行日期>
提交: <实际提交>
分支: <实际分支>

主门禁:
- cargo fmt --all -- --check: <结果>
- cargo clippy --all-features --locked -- -D warnings: <结果>
- cargo test --doc --locked: <结果>
- bash scripts/ci_backend_validation.sh: <结果>
- cargo test --test unit --features test-utils placeholder_scan_tests: <结果>

扩展验证:
- cargo test --test e2e -- --ignored --nocapture: <是否执行 / 结果 / 前置条件>
- coverage / benchmark / 专项能力验证: <是否执行 / 结果>

发现缺陷: <数量与摘要>
回归问题: <数量与摘要>
```

---

## 九、测试环境

### 9.1 本地测试

**先选实例，再导出 URL —— 两条路的端口和口令都不同，混用会打到 deploy 栈那台实例。**

```bash
# ── (A) 推荐：独立测试容器（127.0.0.1:55432），与 deploy 栈的 5432 完全隔离 ──
# 起容器 + 跑迁移 + 打印该用的 export 行（脚本自己会说连的是哪台）。
bash scripts/dev-test-setup.sh up

# 它打印的内容形如（口令 synapse 是这个 dev 容器的固定值，不是 deploy 栈的）：
export TEST_DATABASE_URL="postgres://synapse:synapse@localhost:55432/synapse_test"
export TEST_DB_TEMPLATE_SCHEMA=public
SQLX_OFFLINE=true cargo test --features test-utils --test integration -- --test-threads=2
```

```bash
# ── (B) 没有 dev 容器、想临时起一个一次性实例：同样用 55432，不要用 5432 ──
docker run -d --name synapse_postgres_test \
  -e POSTGRES_USER=synapse \
  -e POSTGRES_PASSWORD=synapse \
  -e POSTGRES_DB=synapse_test \
  -p 127.0.0.1:55432:5432 \
  postgres:16

export TEST_DATABASE_URL="postgres://synapse:synapse@localhost:55432/synapse_test"
cargo test --test integration
```

```bash
# ── (C) ⚠️ 只有当你**确实**要连 deploy 栈那台实例（5432）时才用这条 ──
# deploy 栈的口令是部署时随机生成的，只能用脚本读；库名要显式给。
# ⚠️ 这等于在**生产实例**上建/删 schema（`prepare_test_db.sh` 会 CREATE DATABASE、
#    `converge_public_schema.sh` 会在 public 上 DROP "不在 baseline 里"的对象）。
#    **不要在跑着真实数据的机器上这么干**；测试一律走 (A)/(B)。
export TEST_DB_PORT=5432
export TEST_DATABASE_URL="$(bash scripts/lib/db_credentials.sh url synapse_test)"
```

> 历史注记：本节此前直接写 `export DATABASE_URL="postgres://synapse:synapse@localhost:5432/synapse_test"`
> —— 那行在 deploy 栈运行时会把测试打到 5432 上的真实实例（口令还与之不符），
> 与 §9.1 上方"本地集成测试库固定用 127.0.0.1:55432"的约定自相矛盾。2026-10-29 改为按实例分列。

### 9.1.1 ⚠️ 本地测试库必须定期清理（否则 PostgreSQL 会变成小时级不可用）

测试夹具每个用例建一个隔离 schema。**2026-09-12 实测本地库累积到 23,662 个
残留 schema**，后果远比"catalog 变慢"严重：

| 现象 | 实测 |
|---|---|
| 单个 `DROP SCHEMA ... CASCADE` | 撞 `max_locks_per_transaction=256`，报 `out of shared memory`（模板 schema 有 1,197 个对象） |
| 单个普通 schema 的 `DROP` | 约 3.0 秒 |
| `pg_database_size()` | 超时 |
| **PostgreSQL 崩溃恢复的 pre-fsync** | **>60 分钟未完成**，日志刷 `syncing data directory (pre-fsync), elapsed time: NNNN s` |
| 单条测试用例 | 133 秒（catalog 缩小 8% 后同用例 162s→108s） |

根因不只是 catalog 膨胀，而是**数据目录的文件数膨胀**：21,778 个 schema ×
(658–1,229 个对象 + 索引 + 序列) ≈ **数百万个文件**。PostgreSQL 硬崩溃恢复的
`SyncDataDirectory()` 对**每一个文件**单独 `pg_fsync`，实测约 10 文件/秒。

**所以：任何 PostgreSQL 重启（含正常维护重启）都可能变成小时级事件。**

```bash
# 定期清理（默认是预演，不会改动任何东西）
bash scripts/cleanup_test_schemas.sh

# 确认目标无误后执行
bash scripts/cleanup_test_schemas.sh --apply
```

> 清理脚本覆盖 `test_*` / `media_test_*` / `synapse_test_*` 三个家族以及**被新
> 迁移指纹取代的陈旧模板**（迁移文件一改，模板名就变，旧模板永不删除——这部分
> 现已由 `init_template_schema` 自动剪枝）。
>
> **如果残留已经很多，不要逐个 `DROP SCHEMA`**：实测约 3 秒/个，2 万个要跑十几
> 小时。直接重建测试库（`DROP DATABASE` + `CREATE DATABASE` + 重放迁移）是秒级
> 的，且能一次性绕过 `max_locks_per_transaction` 限制。
>
> 完整报告与实测原始输出：`docs/archive/audit/P5_test_schema_accumulation_2026-09-12.md`。

#### ✅ 自动回收现状（2026-10-03 复核，口径已更新）

2026-09-12 的结论「**没有**自动回收机制」**已过时**。此后 schema 清理统一收敛到
`synapse_common::test_schema_guard`（janitor 监视 `Weak<PgPool>` + `atexit` 兜底 +
进程退出时 drain 池），三条建 schema 的路径
（`prepare_shared_test_pool` / `prepare_isolated_test_pool` /
`prepare_empty_isolated_test_pool`）都会调用 `register_schema_cleanup`。

但**两种跑法的表现天差地别**，这是本地全量测试耗时的决定性因素：

| 跑法 | 进程模型 | `SCHEMA_POOL` | 单例耗时（实测） | 残留 |
|---|---|---|---|---|
| `cargo test --test integration` | **单进程多线程** | ✅ 命中复用 | **~0.26s**（22 例 5.62s） | ~1（退出 drain） |
| `cargo nextest run` | **一用例一进程** | ❌ 永不命中 | **40–88s** | 超时被 SIGKILL 时仍泄漏 |

- nextest 每个用例 fork 一个进程；进程内 `static SCHEMA_POOL` **取一次、建一个
  schema、进程就退出**，「下一次取池」永不发生 ⇒ 每个用例都付一次完整
  `clone_schema_from_template()`（~255 表 / ~1197 对象）⇒ 40–88s/例。
- `cargo test` 下整个集成二进制跑在**同一进程**，池命中：前 N（N=并行度）例克隆，
  其余 `TRUNCATE`（~1.5s）后复用。
- 被 `slow-timeout` 强杀（SIGKILL）的用例仍会漏掉退出钩子 ⇒ 该 schema 仍泄漏，
  所以定期清理仍需要，只是不再是唯一防线。

**操作建议（双轨）：**

- **本地全量**：用 `cargo test`（单进程 ⇒ 池生效），不要用 nextest 跑全量。
- **CI 门禁**：保留 nextest（一用例一进程，隔离性/稳定性更好）。**不要**为提高
  吞吐把 `test-threads` 提到 ≥6 —— 共享锁表在 6 线程即爆 `53200 out of shared memory`。

> 旧版「正确修法（未实现）是让 `prepare_empty_isolated_test_pool` 返回守卫对象」
> 一段已作废：守卫对象（`SchemaCleanup::release_or_exit_drop` + janitor）现已实现。

### 9.2 CI测试环境

- **操作系统**: Ubuntu 22.04 LTS
- **Rust版本**: 1.75+
- **PostgreSQL**: 16
- **Redis**: 7.0+

---

## 十、相关文档

- [审计与测试报告索引](docs/audit/INDEX.md)
- [CI 安全评级](docs/security/ci-security-grading.md)
- [部署运维手册](docker/deploy/README.md)

---

## 当前约束

- 不再在本文件中给出“457/457”“100% 通过”“E2E 默认已通过”这类脱离当前证据的静态结论
- 当前测试状态、验证强度与发布判断，必须回指 `docs/INDEX.md` 和 `docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md`

## 修订历史

| 版本 | 日期 | 修改内容 | 作者 |
|-----|------|---------|------|
| 1.0 | 2024-01-15 | 初始版本 | Synapse Rust Team |
| 1.1 | 2024-01-20 | 添加性能测试规范 | Synapse Rust Team |
