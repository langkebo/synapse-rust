# 文档体系清理报告（2026-11-13）

> **范围**：仓库受 git 跟踪的全部 markdown（308 份非归档 + 三级归档区），重点 `docs/`、
> `README.md`、`AGENTS.md`、`CLAUDE.md`、`TESTING.md`、`CHECKLIST.md`、`.trae/rules/project_rules.md`。
> **代码基线**：清理时的 `main` 工作树，包版本 `6.3.0`（`Cargo.toml` 的 `[workspace.package].version`），
> DB 迁移基线 v12（`migrations/00000000_unified_schema_v12.sql`）。
> **处置口径**（用户确认）：历史/一次性报告走**分级处置**（失效则删、局部过时则改、重复则并）；
> 归档区断链走**标注免责**（在 archive README 声明"历史快照、链接不保证有效"，不逐条改写历史正文）。

---

## 一、判定标准

| 分类 | 判定依据 | 处置 |
|------|----------|------|
| 完全失效 | 所述功能/模块已被删除或整体重构；无任何现行文档、代码、脚本引用；结论已被后续文档明确取代且无溯源价值 | 删除 |
| 已被取代但有溯源价值 | 同上，但属于某一轮审计/排查的历史记录 | 移入对应 `archive/` 并在 README 登记原因 |
| 局部过时 | 主体结论仍成立，个别路径/版本号/数字/链接失效 | 就地修正 |
| 重复冗余 | 同一结论在多处维护，且已存在唯一权威口径 | 收敛到权威文档，其余改为指针或删除 |
| 待确认 | 无法仅凭静态信息判定"已落地/未落地"（如含未勾选验证项、或基线版本早于当前版本） | 保留 + 在本报告登记 |

判定的机器依据：引用关系（谁链接它）、守卫脚本（`check_doc_metrics.py` /
`check_doc_line_refs.py` / `check_script_refs.py` / `check_plan_doc_sections.py`）、
以及契约真相源 `synapse-web/src/routes/route_ledger.rs` 与各模块 `*_route_manifest()`。

---

## 二、已删除文档（14 份）

| # | 文件 | 删除理由 |
|---|------|----------|
| 1 | `docs/2026-09-19-synapse-rust-e2ee-optimization-plan-v2.md` | E2EE 去服务端私钥重构（2026-09-25）后方案前提不成立；方案中的服务端 SAS/设备信任已被移除 |
| 2 | `docs/2026-09-19-synapse-rust-e2ee-optimization-status.md` | 同上，配套状态页；结论已被现行 E2EE 文档取代 |
| 3 | `docs/AUDIT_COMPLETION_REPORT_2026-09-22.md` | 一次性审计收尾总结，结论已并入 `docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md` |
| 4 | `docs/COVERAGE_IMPROVEMENT_PLAN_2026-09-22.md` | 覆盖率提升计划已被 `docs/coverage_policy.md` + `scripts/ci/coverage_raise_queue.json` 台账化取代 |
| 5 | `docs/api-error.md` | 错误码说明与现行 `docs/sdk/errors.md` 重复，且早于后者口径 |
| 6 | `docs/merge-branch-analysis.md` | 一次性分支合并分析，分支已合并，无溯源价值 |
| 7 | `docs/quality/API_ENDPOINTS_STATUS.md` | 端点状态快照，与 `ROUTE_CONTRACT.md`（权威）冲突且长期未更新 |
| 8 | `docs/quality/FORMAT_STANDARDIZATION_AUDIT_2026-05-29.md` | 2026-05 格式化审计，现行口径在 `docs/quality/FORMAT_DRIFT_TRACKING.md` |
| 9 | `docs/quality/LOGGING_ENHANCEMENT.md` | 日志增强提案，相关改动已落地或以 `tests`/`scripts` 约束明示 |
| 10 | `docs/quality/PERMISSION_ANALYSIS.md` | 权限分析被 `docs/audit/PERMISSION_RBAC_AUDIT_2026-10-05.md` 与 RBAC 守卫覆盖 |
| 11 | `docs/superpowers/specs/2026-06-28-qa-optimization-design.md` | QA 优化设计稿，已被测试质量/门禁系列文档取代（该目录本身也在 gitignore 内） |
| 12 | `docs/synapse-rust-问题确认与优化方案.md` | 无日期、无引用的零散问题清单，条目已被 living audit 吸收 |
| 13 | `docs/后端问题真实性审查-2026-09-06.md` | 2026-09-06 一次性真实性审查，结论已被 10 月系列审计取代 |
| 14 | `docs/数据库优化ticket审计-2026-08-31.md` | 2026-08-31 ticket 审计，现行口径见 `docs/audit/DB_OPTIMIZATION_PLAN_2026-10-15.md` |

> 删除均通过 `git rm` 完成，历史仍可从 git 记录恢复。

---

## 三、已归档文档（7 份，移动而非删除）

`docs/synapse-rust/issues/` 整目录 → `docs/archive/synapse-rust/issues/`：

| 文件 | 理由 |
|------|------|
| `README.md` | 2026-07-23 的 M3 / ROUND2 issue tracker 总览 |
| `M3-ISSUE-1.md` … `M3-ISSUE-4.md`（4 份） | M3 里程碑 issue 卡，已关闭且不对应现行代码 |
| `ROUND2-ISSUE-1.md`、`ROUND2-ISSUE-2.md`（2 份） | 第二轮 issue 卡，同上 |

同步在 `docs/archive/synapse-rust/README.md` 的归档原因表追加 `issues/` 行，说明"已停止维护、
不对应现行代码"。

---

## 四、已更新文档

### 4.1 新建（归档免责声明）

| 文件 | 内容 |
|------|------|
| `docs/archive/README.md` | 只读历史声明；不作为契约；正文相对链接可能失效属预期；现行口径指向 `docs/INDEX.md` / `docs/audit/INDEX.md`；附内容速查表（`quality/`、`db/`、`api-option/`、`redundant-summaries/`、`unused-scripts/`、一次性日志） |
| `docs/archive/audit/README.md` | 同类声明；附归档类别表（早期系统审计总结 / 架构补救与 trait 分类 / 覆盖率首轮 / 门禁完整性 / 部署验证 / 全量测试隔离 / living audit closed-detail） |

### 4.2 索引与导航

| 文件 | 变更 |
|------|------|
| `docs/INDEX.md` | 整体重写为八节结构（入口与基线 / 契约与接口 / 路由契约纪律 / SDK 契约 / 质量安全运维 / 审计与追踪 / 归档区 / 文档维护规则）；补齐 4 条此前无入口的文档；新增"新增/过期/删除/校验"四步维护规则，校验步骤列出四个守卫脚本（第二轮已把其中已归档的 `issue-analysis/cache-event-rate-fix-plan.md` 条目移出） |
| `docs/audit/INDEX.md` | 新增「2026-10/11 专题」一节，把 17 份此前无入口的 `docs/audit/` 顶层文档按 ✅ 现行 / 🗄 快照 登记；登记本报告；头部注明"只有少数几份为现行，其余为当时结论快照，与代码冲突以代码为准" |
| `README.md` | 「文档」段落：`ELEMENT_SYNAPSE_GAP_ANALYSIS_2026-07-28.md` 明确标注为 v1.156.0 历史快照，现行口径改指 `synapse-rust-vs-synapse-comparison.md` §19（v1.163.0）；新增 `docs/audit/INDEX.md` 入口 |
| `CHECKLIST.md` | `docs/archive/` 索引项改为已勾选，注明本次补 README 与免责声明、历史正文不逐条改写 |

### 4.3 失效路径修正（指向已归档文件的链接）

| 文件 | 修正数 | 说明 |
|------|--------|------|
| `AGENTS.md` | 3 | `FULL_SUITE_ISOLATION_VERIFY_2026-09-22.md` ×2 加 `archive/` 前缀；gap analysis 入口改为 §19 并注明 `OPTIMIZATION_EXECUTION_PLAN_2026-09-15.md` 仅为历史快照 |
| `CLAUDE.md` | 2 | `FULL_SUITE_ISOLATION_VERIFY_2026-09-22.md`、`LEDGER_CONTRACT_ISSUES_2026-09-13.md` 加 `archive/` 前缀 |
| `TESTING.md` | 5 | `P5_ci_test_scope_gap_2026-09-11.md`、`P4_performance_baseline_2026-09-11.md`（×3）、`P5_test_schema_accumulation_2026-09-12.md` 指向 `docs/archive/audit/` |
| `docs/synapse-rust/API_COVERAGE_REPORT.md` | 4 | `COMPARISON_REPORT_REVIEW_2026-09-22.md`（×2）、`OPTIMIZATION_EXECUTION_PLAN_2026-09-15.md`、`2026-09-23-msc3912-cascade-redaction.md` 加 `archive/` |
| `docs/synapse-rust-vs-synapse-comparison.md` | 3 | `docs/audit/WORKER_TOPOLOGY_VERIFICATION_AUDIT_2026-10-16.md` 链接改为相对 `audit/…` |
| `docs/LOW_MEMORY_TESTING_GUIDE.md` | 3 | 指向 `archive/audit/…` |
| `docs/SIGTERM_QUICK_REFERENCE.md` | 2 | 指向 `archive/audit/…` 与同目录自身 |
| `docs/observability-metric-fix-plan.md` | 1 | 头部引用改指 `docs/audit/INDEX.md` 与 `docs/archive/GATE_INTEGRITY_FOLLOWUP_2026-09-19_LOG.md §14.19` |
| `docs/PERFORMANCE_BASELINE.md` | 2 | 相对深度错一层：`../../synapse-common/...` → `../synapse-common/...`，`../../src/server/database.rs` → `../src/server/database.rs` |
| `tests/prometheus-custom-metrics.md` | 1 | 删除指向不存在目录的链接 `../../skills/prometheus-bottleneck-diagnosis/SKILL.md` |

> 判定原则：只改**真实 markdown 链接**。`CHANGELOG.md` / `AGENTS.md` 中描述"某个脚本已被删除"的
> 反引号文本属**有意的历史叙述**，不改写。

---

## 五、待确认 9 份的最终处置（2026-11-13 第二轮）

第一轮把这 9 份列为"保留待确认"。第二轮逐份核对代码与引用后**全部结清**：
5 份归档、4 份保留并加显式状态横幅（不再有"状态不明"的文档）。

### 5.1 已归档（5 份）

| 文档 | 归档后位置 | 判定依据 |
|------|-----------|----------|
| `docs/issue-analysis/cache-event-rate-fix-plan.md` | `docs/archive/issue-analysis/` | 三项改造均已落地：事件驱动同步经 `EventNotifier` 接入 `SyncService`/`SlidingSync`，缓存读路径已有 `get_raw_shared`（L1+L2），限流后端可配置。零引用、验证项未勾选属"方案写完后直接执行"的历史痕迹 |
| `docs/backend-binary-status.md` | `docs/archive/` | 其 P2 评估的"Histogram 原生 bucket 未实现"已不成立：`synapse-common/src/metrics.rs` 已按 `HISTOGRAM_BUCKETS` 导出 `le` 分桶 |
| `docs/synapse-rust/ELEMENT_SYNAPSE_GAP_ANALYSIS_2026-07-28.md` | `docs/archive/synapse-rust/` | 基线 v1.156.0，已被 v1.162.0（`API_COVERAGE_REPORT.md`）与 v1.163.0（`comparison.md` §19）双重取代 |
| `docs/audit/PERMISSION_RBAC_AUDIT_2026-10-05.md` | `docs/archive/audit/` | 其 P0/P1 已修复，现行断言由 `admin_rbac_*` 守卫承接 |
| `docs/audit/FULL_SYSTEM_TEST_REPORT_2026-10-05.md` | `docs/archive/audit/` | 一次性全系统测试报告，结论已进 `TEST_QUALITY_FINDINGS_2026-10-28.md` |

引用同步：`README.md`、`docs/INDEX.md`、`docs/audit/INDEX.md`、`API_COVERAGE_REPORT.md`、
`UPSTREAM_CHANGELOG_ALIGNMENT_PLAN_2026-10-13.md`、`COMPREHENSIVE_LEGACY_ISSUES_REPORT_20261006.md`、
`FINAL_AUDIT_SUMMARY_20261006.md` 及三个 archive README 均已改指新位置。

### 5.2 保留并加状态横幅（4 份）

| 文档 | 判定 | 已加的显式状态 |
|------|------|----------------|
| `docs/audit/A3_v1_deprecation_strategy.md` | **现行**（不是过期文档） | 头部声明"策略未执行，`/v1` 仍在服务，本文是 v1 退役的唯一依据"；路由数改由 `route_metrics.py` 提供 |
| `docs/audit/UNRESOLVED_ISSUES_SUMMARY.md` | **历史沿革**，原地保留 | 已有 `STATUS: HISTORICAL`；`docs/INDEX.md` / `audit/INDEX.md` 的状态列改为 🗄 历史 |
| `docs/synapse-rust/E2EE_SPEC_COMPLIANCE.md` | **限制引用**，需按 v6.3.0 重新取证 | 头部声明"基线 v6.2.0、v6.3.0 未复核、不得作为发布门禁或对外合规声明依据" |
| `docs/后端冗余清除与功能完善优化方案-2026-10-08.md` | **现行方案（部分执行）** | 头部声明"Batch 0/0.5/1/2/3 已执行，Batch 4/5/6 未执行"；提示执行前重新取证，勿套用旧 `路径:行号` |

> 这 4 份的共同点：**正文结论仍然有效**，缺的只是"读者如何判断它的时效边界"。
> 加横幅比删除或搬移更合适 —— 删除会丢掉唯一依据，搬进 archive 会误导读者以为已废弃。
> 其中 `E2EE_SPEC_COMPLIANCE.md` 的 v6.3.0 复核属**技术工作**，不在文档清理范围内。

---

## 六、校验结果（清理后）

| 检查 | 结果 |
|------|------|
| `python3 scripts/ci/check_doc_metrics.py` | ✅ 通过（块内 16 项 / 内联 39 处；基线索引 347 条） |
| `python3 scripts/ci/check_doc_line_refs.py` | ✅ 通过（漂移引用 53 ≤ 基线 56） |
| `python3 scripts/ci/check_script_refs.py` | ✅ 通过（未解析引用 **185 → 104**，只许下降） |
| `python3 scripts/ci/check_plan_doc_sections.py --no-head` | ✅ 通过（基线 111 条全部在位） |
| `cargo nextest run --test unit doc_credibility_guard --features test-utils --locked` | ✅ 20/20 通过 |
| 非归档区 markdown 断链全量扫描（308 份文件） | ✅ **0 处** |

扫描口径：解析相对链接 → 归一化路径 → `os.path.exists`；排除 `docs/archive/`（归档正文按免责声明
不保证有效）以及 `.worktrees/`、`.agents/`、`.trae/`、`docs/superpowers/`、`artifacts/` 等
gitignore 目录。第二轮已把这条扫描固化为 `scripts/ci/check_doc_links.py`（见 §7.4），
口径改为"归档区只告警"，并由 CI 执行。

---

## 七、文档结构优化（六条建议已全部执行，2026-11-13 第二轮）

> 本节原文是"后续建议，不在本次执行"，第二轮已全部落地。第 2 条按"低耦合优先"
> 缩小了范围，偏离原因见 7.2。

### 7.1 三级归档区合并 ✅

- `git mv docs/audit/archive docs/archive/audit`、`git mv docs/synapse-rust/archive docs/archive/synapse-rust`；
  `docs/archive/` 成为**唯一入口**，其 `README.md` 改为子集表（`audit/`、`synapse-rust/` +
  原有跨主题材料 `quality/`、`db/`、`api-option/` …）。
- 目录深度不变（都是 3 层），因此归档正文指向**非归档文档**的 `../../` 相对链接仍然有效；
  需要改的只有两个归档区互相引用（`../../<dir>/archive/` → `../<dir>/`），已全仓扫描确认 0 处残留。
- 受控文件中的绝对路径已批量替换（`.md/.rs/.py/.sh/.yml/.yaml/.toml/.json/.js/.mjs`，排除
  `docs/archive/` 自身）；无扩展名的 [Dockerfile](../../docker/Dockerfile)、
  `scripts/ci/sqlx_literal_production_baseline`、`sqlx_dynamic_ratio_baseline` 另行手工更新。
- 编译面：`tests/unit/test_isolation_unification_tests.rs` 的 `DESIGN_DOC` 常量随批量替换改到
  新路径，目标文件仍然存在，断言未变。

### 7.2 `docs/audit/` 顶层瘦身 ✅（46 → 34）

归档 12 份到 `docs/archive/audit/`：`CAS_ROUTER_PREFIX_MISSING_2026-09-29`、
`DEPENDENCY_UPGRADE_BATCH2_2026-10-21`、`ISSUE_REVIEW_2026-09-28`、
`SHIT_MOUNTAIN_AUDIT_2026-10-23`、`SQLX_STATICIZATION_REVIEW_2026-10-15`、
`TEST_FAILURE_TRIAGE_2026-10-23`、`V12_ROOM_VERSION_AND_ANIMATED_THUMBNAIL_IMPLEMENTATION_PLAN`、
`W8_TASK_CARDS_2026-10-24`、`D-12_EVENT_REPORT_HISTORY_STATS_FIX_PLAN`、
`FINAL_AUDIT_SUMMARY_20261006`、`REMAINING_ISSUES_SWEEP_2026-10-17`、`UNRESOLVED_ISSUES_SUMMARY`；
`docs/audit/INDEX.md` 的状态列同步改为 `📦 已归档`，14 个文件的链接按新位置重算。

**偏离说明**：原文"其余全部按日期归档"会把被**代码/CI 按路径引用**的文档一起搬走 ——
例如 `DB_REVIEW_2026-09-17.md`、`PROJECT_REMAINING_ISSUES_2026-09-14.md`、
`TEST_QUALITY_FINDINGS_2026-10-28.md`、`CI_LANE_BLINDNESS_2026-10-27.md`、`WORKER_*`、
`ADMIN_RBAC_SURFACE_*` 出现在 `.rs` 注释、Python 守卫、YAML 门禁里（`check_script_refs.py`
的引用面也是这些）。搬走它们必须连带改代码注释与基线，收益与风险不成比例。因此**只归档外部引用
100% 来自 markdown 的 12 份**；被代码引用的留在原位，等对应注释自然退役时再动。

### 7.3 `docs/` 根目录散落专题归位 ✅

- `DEPLOYMENT_REPORT_2026-10-31.md`、`DEPLOYMENT_REPORT_2026-11-05.md` → `docs/runbook/`
  （同目录已有两份 DB runbook，同类归一）；`docs/runbook/` 三份文档已补进 `docs/INDEX.md` 第五节。
- `后端冗余清除与功能完善优化方案-2026-10-08.md` → `docs/audit/`（带日期的一次性方案）。
- 根目录现只留 `INDEX.md` 与跨主题文档（`PERFORMANCE_BASELINE.md`、`coverage_policy.md`、
  `trigram-audit.md`、`synapse-rust-vs-synapse-comparison.md`、`前缀命名空间治理方案-*.md`）。

### 7.4 断链守卫进 CI ✅

新增 [check_doc_links.py](../../scripts/ci/check_doc_links.py)，接入
[docs-quality-gate.yml](../../.github/workflows/docs-quality-gate.yml)（lychee 之后）。

- **分工**：lychee 判"访问得到"（外链 / HTTP 状态，需联网）；本步判"仓库内是否真有这个文件"
  （离线可跑、覆盖 `git ls-files` 跟踪的全部 markdown，含 lychee 用 `-not -path "*/archive/*"`
  整体排除的归档区）。
- **判据**：非归档区断链 ⇒ **红**；归档区断链 ⇒ 只告警（归档正文是历史快照，
  见 `docs/archive/README.md` 的免责声明）。
- **口径边界**：`file://` 且目标在 `docs/` 之外的引用（即指向源码的绝对路径）交给
  `check_doc_line_refs.py` 的"漂移基线"口径 —— 模块搬家/整类删除会让这些链接**合理地**失效，
  用"文件必须存在"卡它们会与既有分工冲突。
- **首跑结果**：895 条本地链接 / 308 份 Markdown ⇒ 非归档区 **10 处断链**（全部由本次搬迁产生：
  `docs/audit/{COMPREHENSIVE_AUDIT_2026-10-22, COMPREHENSIVE_LEGACY_ISSUES_REPORT_20261006,
  A3_v1_deprecation_strategy, 后端冗余清除与功能完善优化方案-2026-10-08}.md`、
  `docs/audit/INDEX.md`、`docs/synapse-rust/API_COVERAGE_REPORT.md` 的相对链接未跟着目录深度以外的
  位置变化重算）→ 逐条修正后 **0**；归档区 223 处只告警。

### 7.5 索引复核水位 ✅

`docs/INDEX.md` 头部新增 `最后复核: 2026-11-13 · 代码基线: 7d61dbffa`，并在维护规则里写明
"每次系统性清理后更新该行"。它把"文档是否跟得上代码"变成可比对的坐标，而不是阅读判断。

### 7.6 文件命名规范 ✅

写入 `docs/INDEX.md` 第八节第 5 条：新文档统一 ASCII kebab-case；中文文件名
（`前缀命名空间治理方案-2026-10-08.md`、`后端冗余清除与功能完善优化方案-2026-10-08.md`）
在 URL、grep、CI 路径里都要额外转义，**存量不批量重命名**（一次性大改会引发大面积断链），
按触碰时重命名并同步两处索引。

### 7.7 复验（第二轮末）

| 检查 | 结果 |
|------|------|
| `python3 scripts/ci/check_doc_metrics.py` | ✅ 块内 16 项 / 内联 39 处；基线索引 347 条 |
| `python3 scripts/ci/check_doc_line_refs.py` | ✅ 漂移引用 53 ≤ 基线 56 |
| `python3 scripts/ci/check_script_refs.py` | ✅ 未解析引用 96 ≤ 基线 185 |
| `python3 scripts/ci/check_plan_doc_sections.py --no-head` | ✅ 基线 111 条全部在位 |
| `python3 scripts/ci/check_doc_links.py` | ✅ 895 条本地链接 / 308 份 Markdown；非归档区 **0 断链**，归档区 223 处只告警 |
| 归档区互相引用残留（`../../{audit,synapse-rust}/archive/`） | ✅ 0 处 |

---

## 八、结论

- 完全失效文档 14 份已删除，12 份过期/一次性报告已归档（7 份 issue tracker + 5 份
  第二轮结清项），归档区已补齐免责声明与索引。
- 非归档区 markdown 断链从若干处降为 **0**；三个索引（`docs/INDEX.md`、
  `docs/audit/INDEX.md`、三级 archive README）与 README 文档段落已对齐当前代码状态。
- 现行/快照边界已在 `docs/audit/INDEX.md` 头部与 🗄 标记中显式表达；
  与代码冲突时以 `route_ledger.rs` + `*_route_manifest()` 为唯一机器权威。
- 第一轮登记的 9 份"待确认"文档已**全部结清**（见第五节）：5 份有代码级证据证明结论失效 ⇒ 归档；
  4 份正文仍有效、缺的只是时效边界 ⇒ 原地保留并加显式状态横幅。
  仓库内已无"状态不明"的文档；`E2EE_SPEC_COMPLIANCE.md` 的 v6.3.0 复核是后续技术工作，不属文档清理。
- 第二轮（§7）把结构本身收敛了：归档区三级合一为 `docs/archive/{audit,synapse-rust,…}` 单一入口、
  `docs/audit/` 顶层 46 → 34、根目录散落专题归位、断链守卫进 CI、索引带复核水位、命名规范成文。

**最后审核**：2026-11-13
