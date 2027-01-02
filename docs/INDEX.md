# synapse-rust 文档索引

> 最后更新: 2026-12-04（文档体系清理：删除 43 份已完成/过期文档，同步索引与归档导航；见
> [`audit/DOCS_CLEANUP_REPORT_2026-12-04.md`](./audit/DOCS_CLEANUP_REPORT_2026-12-04.md)）
> 最后复核: 2026-11-13 · 代码基线: `7d61dbffa`
> 维护原则: 现行文档集中在 `docs/` 下各子目录；历史/一次性报告统一进入 `docs/archive/` 或
> `docs/archive/audit/`，仅供溯源，不再作为契约引用。
> **契约真相**: 后端 HTTP 契约的机器权威是 `synapse-web/src/routes/route_ledger.rs` + 各模块
> `*_route_manifest()`（启动时校验、集成测试 PATCH 探测）；人工可读的权威清单见
> [`docs/synapse-rust/ROUTE_CONTRACT.md`](./synapse-rust/ROUTE_CONTRACT.md)。
> 任何人工文档与代码冲突时以代码为准。

---

## 一、入口与基线（仓库根目录）

| 入口 | 用途 | 状态 |
|------|------|------|
| [`README.md`](../README.md) | 项目门面、构建/运行/测试命令 | 现行 |
| [`AGENTS.md`](../AGENTS.md) | 给 Codex/Claude 的项目工作流指引（含路由契约纪律） | 现行 |
| [`CLAUDE.md`](../CLAUDE.md) | Claude IDE 项目规则 | 现行 |
| [`TESTING.md`](../TESTING.md) | 测试分层与门禁定义 | 现行 |
| [`CHECKLIST.md`](../CHECKLIST.md) | 发布前自检表 | 现行 |
| [`CHANGELOG.md`](../CHANGELOG.md) | 版本变更日志（包版本以 `Cargo.toml` 为准） | 现行 |
| [`.trae/rules/project_rules.md`](../.trae/rules/project_rules.md) | 数据库/代码/架构硬规则 | 现行 |

---

## 二、契约与接口（**现行 · 最高优先**）

| 文档 | 用途 |
|------|------|
| [`ROUTE_CONTRACT.md`](./synapse-rust/ROUTE_CONTRACT.md) | **路由契约事实清单**：从 `synapse-web/src/routes/**` 真实注册面提取，逐模块列出 `(method, path)` 与 manifest 覆盖状态 |
| [`ROUTE_HANDLERS.json`](./synapse-rust/ROUTE_HANDLERS.json) | 路由 → handler 归属的机器可读导出 |
| [`API_COVERAGE_REPORT.md`](./synapse-rust/API_COVERAGE_REPORT.md) | 相对 element-hq/synapse v1.162.0 的 API 覆盖率分析 |
| [`synapse-rust-vs-synapse-comparison.md`](./synapse-rust-vs-synapse-comparison.md) | 与上游 Synapse 的逐项能力对照（人工复核口径） |
| [`archive/ELEMENT_SYNAPSE_GAP_ANALYSIS_2026-07-28.md`](./archive/synapse-rust/ELEMENT_SYNAPSE_GAP_ANALYSIS_2026-07-28.md) | 历史快照（基线 v1.156.0，已归档）；现行上游基线以 `API_COVERAGE_REPORT.md` 的 v1.162.0 为准 |
| [`MSC_SEMANTICS.md`](./synapse-rust/MSC_SEMANTICS.md) | MSC 实现的语义口径（含"有意不实现"清单） |
| [`LEDGER_EXPORT_SCHEMA.md`](./synapse-rust/LEDGER_EXPORT_SCHEMA.md) | 账本导出 Schema 契约，`schema_version` 由 `tests/unit/ledger_export_tests.rs` 绑定 |
| [`E2EE_SPEC_COMPLIANCE.md`](./synapse-rust/E2EE_SPEC_COMPLIANCE.md) | E2EE 规范符合性核查（v1.1，基线 v6.3.0；已复核 v6.3.0 变更并补齐可执行回归） |
| [`key-transparency-prototype.md`](./synapse-rust/key-transparency-prototype.md) | Key Transparency 验证原型（Merkle/STH/inclusion/consistency/equivocation）与 notary 查询现状 |
| [`next-gen-e2ee-design-drafts-2027-01-02.md`](./synapse-rust/next-gen-e2ee-design-drafts-2027-01-02.md) | 下一代 E2EE 设计草案汇总（#6 PQ 混合 / #7 MLS-over-Matrix / #8 sealed sender / #9 Cell 化 / #10 AI Agent） |
| [`CONFIG_MAPPING.md`](./synapse-rust/CONFIG_MAPPING.md) | 上游 Synapse 配置 → synapse-rust 映射（注册/认证/密钥/根级键、bool `${VAR}` 规则与 env 覆盖告警） |
| [`admin-registration-guide.md`](./synapse-rust/admin-registration-guide.md) | 管理员注册流程 |
| [`DEPENDENCY_UPGRADE_TRACKER.md`](./synapse-rust/DEPENDENCY_UPGRADE_TRACKER.md) | 依赖重复/升级追踪（唯一权威口径） |
| [`UPSTREAM_ALIGNMENT_v1.167_PLAN.md`](./synapse-rust/UPSTREAM_ALIGNMENT_v1.167_PLAN.md) | **上游对齐方案（v1.166.0 / v1.167.0）**：逐条映射上游 CHANGES，含需动手项 2 / 需补测试 3 / 已确证未实现 1 / 天然免疫 7 / 不适用 6，附实施步骤与验证清单 |
| [`前缀命名空间治理方案-2026-10-08.md`](./前缀命名空间治理方案-2026-10-08.md) | `_matrix/client/v1` 与 vendor 前缀治理方案（实施中） |

---

## 三、路由契约纪律（来自 AGENTS.md）

- 每个特性/版本化路由必须在同一次变更中更新 `route_ledger` manifest
  （`*_route_manifest()` 或 `route_module::manifest_for`）。
- 启动时 `RouteLedger::validate` 校验所有 `(method, path)` 不重复；集成测试
  `tests/integration/api_route_ledger_tests.rs` 对每个声明做 PATCH 探测（断言 405）。
- `synapse-web/src/routes/handlers/versions.rs` 拥有 `/versions`、`.well-known`、`/capabilities`；
  改动版本/能力声明须用 typed builder 与 snapshot/contract 测试，禁止 ad hoc JSON 改写。

---

## 四、SDK 客户端契约（`docs/sdk/`）

| 文档 | 用途 |
|------|------|
| [`README.md`](./sdk/README.md) | SDK 契约总览 |
| [`sdk-guide.md`](./sdk/sdk-guide.md) | 接入指南 |
| [`authentication.md`](./sdk/authentication.md) | 认证端点契约 |
| [`rooms.md`](./sdk/rooms.md) | 房间端点契约 |
| [`messages.md`](./sdk/messages.md) | 消息端点契约 |
| [`media.md`](./sdk/media.md) | 媒体端点契约 |
| [`sync.md`](./sdk/sync.md) | 同步端点契约 |
| [`e2ee.md`](./sdk/e2ee.md) | 端到端加密契约 |
| [`devices.md`](./sdk/devices.md) | 设备管理契约 |
| [`directory.md`](./sdk/directory.md) | 房间目录契约 |
| [`discovery.md`](./sdk/discovery.md) | 服务发现契约 |
| [`appservices.md`](./sdk/appservices.md) | Application Service 契约 |
| [`rtc.md`](./sdk/rtc.md) | 音视频（RTC）契约 |
| [`friends.md`](./sdk/friends.md) | 好友（私有扩展）契约 |
| [`extensions.md`](./sdk/extensions.md) | vendor 扩展端点契约（阅后即焚等） |
| [`admin.md`](./sdk/admin.md) | 管理端点契约 |
| [`errors.md`](./sdk/errors.md) | 错误码契约 |
| [`FRONTEND_INTEGRATION_2026-12-01.md`](./sdk/FRONTEND_INTEGRATION_2026-12-01.md) | 前端对接说明（2026-12-01 六项问题：好友 400 / 语音 MIME / 媒体配额 / 设备信任 / Sliding Sync 探测） |

---

## 五、质量、安全与运维

| 文档 | 用途 |
|------|------|
| [`quality/FORMAT_DRIFT_TRACKING.md`](./quality/FORMAT_DRIFT_TRACKING.md) | 格式漂移追踪（工作流式维护） |
| [`quality/BASELINE_INVENTORY.md`](./quality/BASELINE_INVENTORY.md) | 基线文件清单：消费者、方向、三份 SQLx 基线不合并的理由 |
| [`security/ci-security-grading.md`](./security/ci-security-grading.md) | CI 安全评级 |
| [`coverage_policy.md`](./coverage_policy.md) | 覆盖率口径与门禁策略 |
| [`PERFORMANCE_BASELINE.md`](./PERFORMANCE_BASELINE.md) | 性能基线 |
| [`SLO_REPORT_2027-01-02.md`](./SLO_REPORT_2027-01-02.md) | 首份压测与故障演练 SLO 报告（长轮询 / 大房间 / 联邦积压 / Redis 与 DB 故障注入，可复现脚本见 `scripts/load-test/`） |
| [`LOW_MEMORY_TESTING_GUIDE.md`](./LOW_MEMORY_TESTING_GUIDE.md) | 低内存环境跑测试的实操指南 |
| [`SIGTERM_QUICK_REFERENCE.md`](./SIGTERM_QUICK_REFERENCE.md) | 优雅停机排查速查 |
| [`next-gen-e2ee-im-plan-2027-01-01.md`](./next-gen-e2ee-im-plan-2027-01-01.md) | 下一代端到端加密、去中心化 IM 演进方案（现状缺口 / Trusted Communication Mesh 蓝图 / 分阶段路线图 / AI-native 与性能安全治理） |
| [`observability-metric-fix-plan.md`](./observability-metric-fix-plan.md) | 观测面建设参考（PromQL/provisioning/指标名） |
| [`monitoring/monitoring-ops-guide.md`](./monitoring/monitoring-ops-guide.md) | 监控运维指南 |
| [`monitoring/alerting-rates.md`](./monitoring/alerting-rates.md) | 告警阈值与速率窗口 |
| [`monitoring/alerting-runbook.md`](./monitoring/alerting-runbook.md) | 告警处置手册 |
| [`monitoring/capacity-plan.md`](./monitoring/capacity-plan.md) | 容量规划 |
| [`monitoring/network-security.md`](./monitoring/network-security.md) | 网络与主机安全 |
| [`monitoring/nginx-security.md`](./monitoring/nginx-security.md) | Nginx 安全配置 |
| [`trigram-audit.md`](./trigram-audit.md) | pg_trgm 使用审计（2026-06-27，2026-10-06 追加更正） |
| [`后端冗余清除与功能完善优化方案-2026-10-08.md`](audit/后端冗余清除与功能完善优化方案-2026-10-08.md) | 2026-10-08 方案（基线 `2a411440b`）：冗余清除与功能完善批次、判据、验收；Batch 0–3 已执行、Batch 4–6 未执行 |
| [`runbook/DB_ORPHAN_OBJECT_AUDIT.md`](./runbook/DB_ORPHAN_OBJECT_AUDIT.md) | 数据库孤儿对象审计 runbook（只读脚本 `scripts/report_orphan_db_objects.py`） |
| [`runbook/DB_RESTORE_DRILL.md`](./runbook/DB_RESTORE_DRILL.md) | 备份可恢复性判据与恢复演练记录（"备份是否可信"的唯一判据来源） |
| [`runbook/STO34B_PARTITION_STAGING_DRILL.md`](./runbook/STO34B_PARTITION_STAGING_DRILL.md) | STO-34b `room_memberships` 分区转换的 staging 全量副本演练步骤与记录模板（§8.8/§8.9） |
| [`runbook/DEPLOYMENT_REPORT_2026-10-31.md`](./runbook/DEPLOYMENT_REPORT_2026-10-31.md) | 一次性部署记录（基线 `46222ba1b`，镜像 6.3.0） |
| [`runbook/DEPLOYMENT_REPORT_2026-11-05.md`](./runbook/DEPLOYMENT_REPORT_2026-11-05.md) | 一次性部署记录（零缓存重建 + 全功能验证） |

---

## 六、审计与问题追踪（`docs/audit/`）

> 除下表标为「现行」的少数几份外，`docs/audit/` 下其余文档均为**带日期的历史快照**，
> 反映当时结论，不代表当前状态。完整清单与说明见 [`audit/INDEX.md`](./audit/INDEX.md)。

| 文档 | 用途 | 状态 |
|------|------|------|
| [`COMPREHENSIVE_AUDIT_2026-10-22.md`](./audit/COMPREHENSIVE_AUDIT_2026-10-22.md) | 综合审计（含度量数字，受 CI 守卫约束） | **现行** |
| [`REMAINING_PROBLEMS_AND_OPTIMIZATION_2026-10-29.md`](./audit/REMAINING_PROBLEMS_AND_OPTIMIZATION_2026-10-29.md) | 第八轮复核快照（`96d64c34d`）；最新待跟进见 2026-11-22 报告 §7 | 🗄 快照 |
| [`COMPREHENSIVE_LEGACY_ISSUES_REPORT_20261006.md`](./audit/COMPREHENSIVE_LEGACY_ISSUES_REPORT_20261006.md) | 遗留问题综合报告（`project_rules.md` §16 引用） | 现行基线 |
| [`UNRESOLVED_ISSUES_SUMMARY.md`](archive/audit/UNRESOLVED_ISSUES_SUMMARY.md) | 未解决问题总览（2026-10-06，头部已标 `STATUS: HISTORICAL`，仅作沿革保留） | 🗄 历史 |
| [`ROOM_V12_COMPLETION_PLAN_2026-09-27.md`](./audit/ROOM_V12_COMPLETION_PLAN_2026-09-27.md) / [`ROOM_V12_PLAN_STATUS_2026-09-27.md`](./audit/ROOM_V12_PLAN_STATUS_2026-09-27.md) | Room v12（MSC4304）实施计划与实时完成度 | 现行 |
| [`A5_LIVE_FEDERATION_INTEROP_TESTING.md`](./audit/A5_LIVE_FEDERATION_INTEROP_TESTING.md) | 联邦互操作测试指南 | 现行 |
| [`TEST_QUALITY_FINDINGS_2026-10-28.md`](./audit/TEST_QUALITY_FINDINGS_2026-10-28.md) | 测试质量发现 | 现行 |
| [`DOCS_CLEANUP_REPORT_2026-12-04.md`](./audit/DOCS_CLEANUP_REPORT_2026-12-04.md) | 文档体系清理报告（删除清单 / 目录范围 / 剩余统计 / 校验结果） | 现行 |
| [`archive/audit/`](./archive/audit/) | 已归档的一次性审计报告（含 2026-10-04 综合报告旧版） | 只读历史 |

---

## 七、归档区（只读历史，不作为契约引用）

| 位置 | 内容 |
|------|------|
| [`archive/`](./archive/) | 归档区唯一入口（见 `archive/README.md`）；下辖 `audit/`、`synapse-rust/` 与跨主题批量材料 `api-option/`、`db/`、`unused-scripts/`、`issue-analysis/` |
| [`archive/audit/`](./archive/audit/) | 已归档的审计 / 部署 / 验证快照（含 2026-10-04 综合报告旧版、2026-09 批次） |
| [`archive/synapse-rust/`](./archive/synapse-rust/) | 早期优化蓝图、迁移历史、`issues/`（2026-07 的 M3/ROUND2 tracker）、`ELEMENT_SYNAPSE_GAP_ANALYSIS_2026-07-28.md`（v1.156.0 快照） |

> 归档文档**只读**，不再维护；其正文中的相对链接可能指向已被删除的文件，属预期现象，
> 以本索引与 `docs/audit/INDEX.md` 为准。

---

## 八、文档维护规则

1. **新增**：现行文档放对应子目录，并在本索引登记；带日期的一次性报告放 `docs/audit/`
   并在 [`audit/INDEX.md`](./audit/INDEX.md) 登记。
2. **过期**：结论被取代时，移动至 `docs/archive/audit/` 或 `docs/archive/`，并在归档 README
   写明原因与替代文档；不要留在现行目录。
3. **删除**：只有"完全失效且无溯源价值"的文档才删除，且需同步本索引、
   `audit/INDEX.md` 与 `project_rules.md` 中的路径引用。
4. **校验**（提交前）：
   `python3 scripts/ci/check_doc_metrics.py`、
   `python3 scripts/ci/check_doc_line_refs.py`、
   `python3 scripts/ci/check_script_refs.py`、
   `python3 scripts/ci/check_plan_doc_sections.py`、
   `python3 scripts/ci/check_doc_links.py`。
5. **命名**：新文档统一 ASCII kebab-case（`lower-case-with-dashes.md`），避免中文/空格文件名
   （URL、grep、CI 路径都需额外转义）。存量中文名文件不批量重命名，**按触碰时重命名**，
   并同步本文档与 `audit/INDEX.md` 中的链接。
6. **复核水位**：每次系统性清理后更新本文件头部的「最后复核日期 + 代码基线 commit」，
   使"文档是否跟得上代码"可比较。
