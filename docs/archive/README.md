# 历史归档区（docs/archive/）

> 最后更新: 2026-11-13

## 声明

本目录是**归档区唯一入口**，存放历史快照，包括：已关闭的一次性审计报告、已完成的修复计划、旧版门禁/部署验证记录，
以及 `quality/`、`db/`、`api-option/`、`unused-scripts/`、`redundant-summaries/` 等成批归档的专题材料。

三个归档区已合并到本目录，子集各有自己的 README：

| 子集 | 内容 |
|------|------|
| `audit/` | 2026-09 ～ 2026-10 的审计 / 部署 / 验证快照（46+ 份），见 [`audit/README.md`](audit/README.md) |
| `synapse-rust/` | 早期优化蓝图、SQLx 静态化历史、2026-07 的 `issues/` tracker，见 [`synapse-rust/README.md`](synapse-rust/README.md) |
| 本目录根 | 跨主题批量材料（见下方速查表） |

- **只读**：本目录内容不再维护，不随代码演进更新。
- **不作为契约**：本目录任何结论、数字、路径都不代表当前实现。
- **链接可能失效**：正文中的相对链接按归档时的目录结构写成，其中一部分目标文件已在后续清理中删除
  或迁移，属**预期情况**，不逐条改写历史正文。
- **现行口径**：以 [`docs/INDEX.md`](../INDEX.md) 与其中的「契约与接口」章节为准；
  审计类现行文档见 [`docs/audit/INDEX.md`](../audit/INDEX.md)。

## 内容速查

| 路径 | 说明 |
|------|------|
| `GATE_INTEGRITY_FOLLOWUP_2026-09-19_LOG.md` | 门禁完整性跟进的执行日志（体量大，仅作证据链） |
| `QUICKSTART_synapse-test-monitoring.md` | 早期测试监控快速上手（已被现行运维文档取代） |
| `quality/` | 代码质量专题的批量归档（格式审计、权限分析、日志增强等） |
| `db/` | 数据库专题的批量归档 |
| `api-option/` | API 可选项专题归档 |
| `redundant-summaries/` | 内容重复的阶段性总结 |
| `unused-scripts/` | 已停用脚本的说明 |
| `backend-binary-status.md` | 2026-09-22 的 Histogram 原生 bucket P2 评估（原生 bucket 已实现，评估结论作废） |
| `issue-analysis/cache-event-rate-fix-plan.md` | 2026-09-18 缓存/事件/限流诊断方案（相关改造已落地，零引用） |
