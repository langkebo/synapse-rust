# 文档体系清理报告（2026-12-04）

> 执行日期：2026-12-04
> 范围：仓库内受版本控制的 `*.md`（`git ls-files '*.md'`，不含 `target/`、`.worktrees/`）
> 结论：**删除 43 份**已完成 / 已过期文档，保留全部被源码、脚本、CI 或索引引用的文档；
> 同步更新 3 份索引/导航；非归档区断链归零，其余文档门禁通过（一条既有失败非本次引入）。
> 另经用户授权，删除 **91 份未跟踪（gitignored）的一次性文档**，详见 §七。

---

## 一、删除判据

只删除同时满足以下三条的文档，避免误删有效文档：

1. **零代码/脚本引用**：全仓 `grep` 未命中源码、`scripts/`、CI 配置对该路径的引用；
2. **零有效入链**：除本报告与归档索引外，无其他现行文档链接指向它；
3. **明确一次性且已完成**：文件名/正文自述为 "COMPLETE / FINAL / SUMMARY / 已交付" 等
   一次性优化或交付报告，结论已被后续文档或代码取代。

命中被源码 / 脚本 / CI / 索引声明为「✅ 现行」的文档一律保留（见 §三）。

---

## 二、删除清单（43 份）

### 2.1 `docs/audit/`（6 份，已完成的一次性审计/交付报告）

| 文件 | 类型 |
|------|------|
| `DOCS_CLEANUP_REPORT_2026-11-13.md` | 上一轮清理报告，已被本报告取代 |
| `O1_PHASE1_V12_IMPLEMENTATION_DETAILS.md` | Room v12 阶段实施明细（已完成） |
| `ROOM_V12_B2A_DELIVERY_2026-09-27.md` | Room v12 B2A 交付记录（已完成） |
| `ROOM_V12_UPSTREAM_ALIGNMENT_OPTIMIZATION_2026-09-28.md` | Room v12 上游对齐优化（已完成） |
| `W8_TASK_CARDS_2026-10-24.md` | W8 任务卡（已完成；`docs/archive/audit/` 保留归档副本） |
| `v12-pdu-graph-fields-integration.md` | PDU 图字段集成记录（已完成） |

### 2.2 仓库根（1 份）

| 文件 | 类型 |
|------|------|
| `TASK_COMPLETION_REPORTS.md` | 历史任务完成汇总，已被 `docs/audit/` 逐份报告取代 |

### 2.3 `docs/archive/quality/`（23 份，已归档的完成/修复报告批量冗余）

`COMPLETE_FIX_RECORD.md`、`COMPLETE_FIX_SOLUTION.md`、`COMPLETE_FIX_SUMMARY.md`、
`COMPLETE_OPTIMIZATION_PLAN.md`、`COMPLETE_SUCCESS_REPORT.md`、`COMPLETE_TEST_ANALYSIS.md`、
`FINAL_COMPLETION_REPORT.md`、`FINAL_FIX_REPORT.md`、`FINAL_FIX_SUMMARY.md`、`FINAL_REPORT.md`、
`FINAL_SUMMARY.md`、`FINAL_TEST_REPORT.md`、`FINAL_VERIFICATION_REPORT.md`、
`FINAL_VERIFICATION_REPORT_V2.md`、`FIXES_SUMMARY.md`、`OPTIMIZATION_SUMMARY.md`、
`PROJECT_COMPLETION_REPORT.md`、`PROJECT_DEFECTS_ANALYSIS.md`、`TEST_ANALYSIS_AND_FIX_PLAN.md`、
`TEST_SKIP_ANALYSIS_AND_OPTIMIZATION.md`、`defects_api_integration.md`、
`defects_integration_test_analysis.md`、`defects_integration_test_analysis_v2.md`

> 均为同一优化周期内反复产出的 `COMPLETE_*` / `FINAL_*` / `defects_*` 汇总，互相覆盖、
> 无溯源增量；目录删除后为空。

### 2.4 `docs/archive/redundant-summaries/`（13 份）

`BACKEND_OPTIMIZATION_PLAN.md`、`COMPLETE_SUMMARY.md`、`DEPLOYMENT_STATUS.md`、`FINAL.md`、
`FINAL_REPORT.md`、`FINAL_SUMMARY.md`、`OPTIMIZATION_COMPLETE.md`、
`OPTIMIZATION_COMPLETE_REPORT.md`、`PROJECT_COMPLETE.md`、`PR_DESCRIPTION.md`、
`README_OPTIMIZATION.md`、`TODOS.md`、`debug-integration-db-timeout.md`

> 目录名即自述 "redundant-summaries"（冗余汇总），入链仅来自已删文档；目录删除后为空。

---

## 三、保留清单与理由（被引用，禁止删除）

| 文档 | 引用证据 |
|------|----------|
| `docs/audit/ROOM_V12_PLAN_STATUS_2026-09-27.md` | `synapse-services/src/room/state_record.rs:5`、`synapse-common/src/room_versions.rs:107,142` |
| `docs/audit/ROOM_V12_COMPLETION_PLAN_2026-09-27.md` | `synapse-common/src/room_id.rs:28` |
| `docs/audit/MIXED_MODULE_PRIVATE_ROUTES_PLAN_2026-10-08.md` | `synapse-web/src/routes/room.rs:117` |
| `docs/audit/DB_OPTIMIZATION_PLAN_2026-10-15.md` | `docker/db_migrate.sh:616`、`scripts/backup_database.sh:30` |
| `docs/audit/BACKEND_CONTRACT_SURFACE_*` | `scripts/contract/check_query_unknown_decisions.py`、`scripts/ci/check_deny_unknown_fields_ratchet.py` |
| `.trae/documents/TDD落地执行清单.md` | 7 处代码/测试引用 |
| `.trae/documents/E2EE验证去服务端私钥重构.md` | `tests/unit/doc_credibility_guard_tests.rs:81` |
| `docs/superpowers/STORAGE_MIGRATION_MAP.md` | 唯一被 git 跟踪的 `superpowers/` 文件 |
| `docs/audit/SQLX_STATICIZATION_PLAN_2026-09-23.md` | `check_plan_doc_sections.py` 棘轮覆盖对象 |

---

## 四、索引 / 导航同步

| 文件 | 变更 |
|------|------|
| `docs/INDEX.md` | 头部更新为本次清理说明与基线；§六审计表把 `DOCS_CLEANUP_REPORT_2026-11-13` 行替换为本报告；§七归档区移除 `quality/`、`redundant-summaries/` 说明 |
| `docs/audit/INDEX.md` | 头部更新为 2026-12-04；Room v12 表删去 3 条已完成文档（保留 2 份被源码引用者）；联邦表删去 `v12-pdu-graph-fields-integration.md`；清理报告行替换为本报告 |
| `docs/archive/README.md` | 最后更新日期改 2026-12-04；速查表删去 `quality/`、`redundant-summaries/` 两行；声明中的归档枚举同步 |

---

## 五、校验结果

| 门禁 | 结果 |
|------|------|
| 本地相对链接（等价 `check_doc_links.py`，脚本因已删文件仍在 git 索引而临时适配） | `870 links / 270 markdown`，**非归档区断链 0**；归档区 195 条为历史正文既有失效，符合 `docs/archive/README.md` 免责政策 |
| `scripts/ci/check_doc_line_refs.py` | ✅ 漂移引用 52 ≤ 基线 56 |
| `scripts/ci/check_script_refs.py` | ✅ 未解析引用 96 ≤ 基线 185 |
| `scripts/ci/check_plan_doc_sections.py` | ✅ SQLX 37 条 / UPSTREAM 112 条章节棘轮全绿 |
| `scripts/ci/check_doc_metrics.py` | ⚠️ 唯一失败在 `docs/synapse-rust-vs-synapse-comparison.md` 代码规模数字（545,284 vs 实测 545,352），**本次未改动该文件，属既有残留** |
| `tests/unit/doc_credibility_guard_tests.rs` | ✅ 引用的 `docs/**` 路径均存在 |

> 残留引用说明：全仓仅剩 `docs/archive/audit/PERMISSION_RBAC_AUDIT_2026-10-05.md:253`
> 指向已删的 `docs/archive/quality/defects_integration_test_analysis.md`，位于归档区，
> 按归档政策只告警、不改写历史正文。

---

## 六、剩余文档统计

| 口径 | 数量 |
|------|------|
| 清理前受版本控制的 `*.md` | 315 |
| 本次删除 | 43 |
| 清理后受版本控制且磁盘存在的 `*.md` | 272 |
| 磁盘上 `docs/` 下的 `*.md` | 205 |
| 全仓 `*.md`（不含 `target/`、`.worktrees/`） | 603（第二批删除 91 份后为 513） |

`docs/` 主要子目录现存 markdown：

| 目录 | 数量 |
|------|------|
| `docs/archive/audit/` | 62 |
| `docs/audit/` | 32 |
| `docs/archive/synapse-rust/` | 18 |
| `docs/sdk/` | 18 |
| `docs/synapse-rust/` | 7 |
| `docs/monitoring/` | 6 |
| `docs/runbook/` | 4 |
| `docs/archive/db/` | 2 |
| `docs/archive/api-option/`、`docs/archive/issue-analysis/`、`docs/quality/`、`docs/security/` | 各 1 |
| `docs/archive/unused-scripts/` | 0（仅目录） |

---

## 七、未处理项（需显式授权 / 非本次引入）

1. **未跟踪（gitignored）的一次性文档：已按用户显式授权删除 91 份（2026-12-04）**
   - `docs/superpowers/plans/`：36 份已完成的实施计划（全部删除）；
   - `.trae/specs/`：45 份已完成的 spec（全部删除）；
   - `.trae/documents/`：10 份已完成计划（删除）。
   - **保留 3 份**：`TDD落地执行清单.md`、`E2EE验证去服务端私钥重构.md`（被代码/测试引用，见 §三），
     以及 `测试覆盖率提升至80%优化方案-v2.md`（被受版本控制的
     `.claude/skills/tdd-rust/SKILL.md` 以链接引用，删除会造成断链）。
   > 初版报告按 92 份估算，实测可删 91 份，差额即上述 v2 覆盖率方案。
2. **`check_doc_metrics.py` 的对比文档数字漂移**：属既有残留 / 他人工作分支，
   本次不修改。
3. `docs/archive/quality/` 与 `docs/archive/redundant-summaries/` 两个空目录：git 不跟踪空目录，
   无需处理。
