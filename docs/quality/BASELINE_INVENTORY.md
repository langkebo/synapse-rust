# 基线文件清单（Baseline Inventory）

> 2026-12-13 实测：`scripts/` 下共 **31 个**基线数据文件（不含
> `scripts/check_baseline_consolidation.py` —— 它是迁移合并检查器，名字含 baseline 但不是基线）。
> 复核命令：`find scripts -name '*baseline*' -type f | sort`。
>
> 本清单的唯一用途：**新增/删除基线前先查这里**，避免重复造门禁；每个基线必须写明
> 「消费者 + 方向」。方向约定：**只降** = 该指标不得增加；**只升** = 下限不得下降；
> **精确** = 值不得漂移。

## 一、门禁类基线

| 基线文件 | 消费者 | 方向 | 说明 |
|----------|--------|------|------|
| `scripts/.fmt-baseline` | `scripts/check_fmt_ratchet.sh` | 只降 | 格式漂移文件/行数 |
| `scripts/.missing-docs-baseline` | `scripts/check_missing_docs_ratchet.sh` | 只降 | `missing_docs` 违规项 |
| `scripts/ci/clippy_allow_baseline` | `scripts/ci/check_clippy_allow_ratchet.py` | 只降 | `#[allow(...)]` 数量 |
| `scripts/ci/coverage_baseline.json` | `scripts/ci/run_coverage.sh`、`classify_coverage_drift.py` | 只升 | 行覆盖率下限 |
| `scripts/ci/dashboard_metrics_baseline` | `scripts/ci/check_dashboard_metrics.py` | 只升 | 仪表盘指标接线数 |
| `scripts/ci/deny_unknown_fields_baseline` | `scripts/ci/check_deny_unknown_fields_ratchet.py` | 只降 | 缺 `deny_unknown_fields` 的 DTO 数 |
| `scripts/ci/doc_line_ref_baseline` | `scripts/ci/check_doc_line_refs.py` | 只降 | 文档行号引用失效数 |
| `scripts/ci/duplicate_deps_baseline` | `scripts/ci/check_duplicate_deps_ratchet.py` | 只降 | workspace 依赖版本分裂组数 |
| `scripts/ci/duplication_baseline` | `scripts/ci/check_duplication_ratchet.py` | 只降 | 文本克隆百分比 |
| `scripts/ci/file_size_baseline` | `scripts/ci/check_file_size_ratchet.py` | 只降 | 超限文件数与行数 |
| `scripts/ci/geiger_baseline.json` | `scripts/ci/run_cargo_geiger.py` | 只降 | `unsafe` 使用量 |
| `scripts/ci/internal_error_detail_baseline` | `scripts/ci/check_internal_error_detail.py` | 只降 | 内部错误明细泄漏点 |
| `scripts/ci/memory_budget_baseline` | `scripts/ci/check_memory_budget.py` | 精确 | 测试内存预算上限 |
| `scripts/ci/metric_instrumentation_baseline` | `scripts/ci/check_metric_instrumentation.py` | 只降 | 未埋点关键路径数 |
| `scripts/ci/mock_stub_drift_baseline` | `scripts/ci/check_mock_stub_drift.py` | 只降 | mock 与真实签名漂移数 |
| `scripts/ci/plan_doc_sections_baseline` | `scripts/ci/check_plan_doc_sections.py` | 只降 | 计划文档缺节数 |
| `scripts/ci/plan_doc_sections_baseline_sqlx` | 同上 | 只降 | SQLx 计划文档的专属豁免 |
| `scripts/ci/rand_rng_baseline` | `scripts/ci/check_rand_rng_ratchet.sh` | 只降 | 非 CSPRNG 使用点 |
| `scripts/ci/room_access_baseline` | `scripts/ci/check_room_access_ordering.py` | 只降 | 手写「先查存在、再看 view」的函数数（404/403 顺序） |
| `scripts/ci/schema_timestamp_baseline` | `scripts/ci/check_schema_timestamp_convention.py` | 只降 | 可空 `updated_ts` 计数 |
| `scripts/ci/script_ref_baseline` | `scripts/ci/check_script_refs.py` | 只降 | 失效脚本引用数 |
| `scripts/ci/sleep_baseline` | `scripts/ci/check_sleep_ratchet.py` | 只降 | 无 `sleep-reason:` 的 sleep |
| `scripts/ci/sqlx_dynamic_ratio_baseline` | `scripts/ci/check_sqlx_dynamic_ratio.sh` | 混合 | 生产/测试动态只降、静态只升、QueryBuilder 只降 |
| `scripts/ci/sqlx_literal_production_baseline` | `tests/unit/sqlx_dynamic_literal_guard_tests.rs` | 只降 | 逐文件 literal 动态 SQL |
| `scripts/ci/sqlx_param_production_baseline` | 同上 | 只降 | 逐文件 param 动态 SQL（当前 0/0，棘轮保留） |
| `scripts/ci/trait_count_baseline` | `scripts/ci/check_trait_ratchet.py` | 只降 | trait 数量 |
| `scripts/ci/ts_order_single_key_baseline` | `scripts/ci/check_ts_order_tiebreak.py` | 只降 | 单键时间排序点 |
| `scripts/ci/unreferenced_pub_baseline` | `tests/unit/unreferenced_item_guard_tests.rs` | 只降 | 未引用 `pub` 项 |
| `scripts/contract/v1_no_twin_baseline.txt` | `scripts/contract/check_v1_deprecation.py` | 只降 | v1 双实现 |
| `scripts/contract/v1_spec_keep_baseline.txt` | 同上 | 精确 | v1 必须保留项清单 |
| `scripts/contract/v1_surface_baseline` | 同上 | 只降 | v1 路由/字段面 |

## 二、三份 SQLx 基线为何不合并

| 基线 | 形状 | 消费者 | 独有维度 |
|------|------|--------|----------|
| `sqlx_dynamic_ratio_baseline` | 聚合计数（production / test / static / query_builder） | shell 门禁 | 只回答「总量有没有变坏」 |
| `sqlx_literal_production_baseline` | `文件 -> 计数` 逐文件 | Rust 测试 | 阻止「总量不变、站点在文件间搬家」 |
| `sqlx_param_production_baseline` | `文件 -> 计数` 逐文件，按 param 分类 | Rust 测试 | 单独锁住 D-14 参数传参形态 |

三者形状不同（聚合 vs 逐文件）、消费者不同（shell vs Rust 测试）、分类维度不同
（总数 vs literal/param）。合并会同时丢掉「文件级搬家」与「形态分类」两个防回归维度，
因此**保持三份**；`sqlx_literal_production_baseline` 的「逐文件计数 + 生成命令」格式
是 `sqlx_dynamic_ratio_baseline` 压缩时采用的模板。

## 三、维护约定

1. 新增基线必须在第一节登记（文件、消费者、方向、说明），否则视为重复门禁。
2. 基线值只允许朝「更严格」方向调整；确需放宽时，在基线文件头写明原因与收紧计划。
3. 基线文件内的变量**只赋值一次**（`check_sqlx_dynamic_ratio.sh` 已 fail-closed 校验），
   禁止用追加历史块覆盖旧值。
