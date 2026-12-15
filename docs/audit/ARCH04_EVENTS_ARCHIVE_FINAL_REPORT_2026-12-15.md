# ARCH-04 `events` 冷归档最终总结报告（2026-12-15）

> **依据**：[`ARCH04_EVENTS_ARCHIVE_PLAN_2026-12-15.md`](ARCH04_EVENTS_ARCHIVE_PLAN_2026-12-15.md)（基线 `4f8f06061`）、
> [`COMPREHENSIVE_AUDIT_2026-10-22.md`](COMPREHENSIVE_AUDIT_2026-10-22.md)、
> [`REMAINING_PROBLEMS_AND_OPTIMIZATION_2026-10-29.md`](REMAINING_PROBLEMS_AND_OPTIMIZATION_2026-10-29.md)。
> **状态**：DONE（S1–S7 全部完成并提交）；`ARCH-04` 与 `P2-3` 已关闭。
> **范围**：仅 `events` 非状态消息事件的「导出 → 校验 → 分批删除」冷归档；
> `room_memberships` 为当前态表，按计划 §7 明确不纳入。

---

## 1. 结论摘要

- 事件冷归档链路已完整落地：manifest 状态机表 → 默认关闭配置 → 存储层静态宏查询 →
  服务编排与 `LocalDirSink` → retention tick 接线 → 审计/runbook 文档 → 恢复演练脚本与实测记录。
- **默认关闭**：`retention.archive.enabled = false` 时行为、查询与计数与现状完全一致；
  开启后由归档服务独占“导出 → 校验 → 删除”，retention lifecycle 与后台 scheduler 跳过事件直删，
  避免绕过归档或重复删除。
- **失败不删**：对象写入、回读校验、行数/sha256/bytes 校验任一步失败都会保留原表事件；
  导出与删除阶段均支持断点续跑与幂等重跑，同房间通过唯一索引限制只允许一个活跃 manifest。
- **恢复边界明确**：归档只保证恢复 `events` 消息行；`event_search` / `state_group_state` 等
  派生表不导出，恢复后需重建。恢复演练脚本实测恢复 12/12 条样例消息，临时 schema 自动清理。
- **容量触发未到**：当前 dev 库 `events` 约 1,356 行 / 89 MiB，未达计划 §1 的 200 GB / 1 亿行阈值，
  因此上线后保持默认关闭，待触发条件满足再按 §5 灰度开启。§5 步骤 2–3 已在测试库隔离 schema
  完成演练（含 dry-run、真实周期、巡检与恢复演练，见 §4.3），未改生产默认值。

---

## 2. 交付物清单

| 阶段 | 提交 | 主要文件 | 内容 |
|---|---|---|---|
| S1 Schema | `b4e6260c4` | `migrations/00000000_unified_schema_v12.sql` | 新增 `event_archive_manifests`（状态/时间/房间三个索引，含同房间活跃 manifest 部分唯一索引） |
| S2 Config | `6596ab098` | `synapse-common/src/config/retention.rs` | `RetentionConfig.archive: ArchiveConfig`，默认 `enabled=false`、`dry_run=true`、`batch_size=5000`、`local_dir=./data/event-archive`、`max_rooms_per_cycle=10` |
| S3 Storage | `53f17e388` | `synapse-storage/src/archive.rs`（307 行）、`synapse-storage/src/archive/db_tests.rs`（248 行） | manifest CRUD、合法迁移校验、静态宏分页导出、按同谓词分批删除、4 条真库测试；`.sqlx` 1464 → 1472 |
| S4 Service | `98fabfb43` | `synapse-services/src/event_archive_service.rs`（576 行）、`sink.rs`（168 行）、`metrics.rs`（42 行）、`db_tests.rs`（589 行） | `EventArchiveService`、`ArchiveSink`/`LocalDirSink`（临时文件 + fsync + rename）、`run_archive_cycle`、状态机与续跑、12 条服务测试；`.sqlx` 1472 → 1473 |
| S5 Wiring | `464ed7248` | `synapse-services/src/wiring/admin.rs`、`wiring/admin/models.rs`、`src/server/startup_tasks.rs`、`synapse-services/src/retention_service.rs`、`retention_interop_tests.rs`（144 行） | 归档服务构造并注入 `AdminModuleServices`；retention tick 在 `archive.enabled` 时运行归档周期；retention lifecycle/scheduler 在归档开启时跳过事件直删；新增 3 条互操作真库测试 |
| S6 Docs | `356f464d8` | `COMPREHENSIVE_AUDIT_2026-10-22.md`、`REMAINING_PROBLEMS_AND_OPTIMIZATION_2026-10-29.md`（计划/runbook 状态见 S7 提交） | living audit 与剩余问题文档的 ARCH-04 / P2-3 关闭状态、汇总计数、附录 D 关闭依据与恢复边界（`preflight.sh` 全绿） |
| S7 Drill | `08fd0ce59` | `scripts/ops/archive_restore_drill.sh`（252 行）、`docs/runbook/DB_RESTORE_DRILL.md` §7 | 恢复演练脚本（manifest 校验 → 对象 bytes/sha256 校验 → 解压行数校验 → 临时 schema 导入 → `room_id` 查询）与实测记录 |

> 所有新增 `.rs` 文件均 ≤ 600 行；新增 SQL 全部使用 `query_as!`/`query_scalar!` 静态宏，
> `SQLX_CACHE_ENTRIES=1478` 与 `.sqlx/` 实际条目一致（含 F4 成员墓碑清理新增 1 条）。

---

## 3. 核心设计落地

### 3.1 归档谓词与 retention 完全一致

```sql
room_id = $1
AND origin_server_ts < $2
AND event_type NOT IN ('m.room.create', 'm.room.power_levels', 'm.room.join_rules', 'm.room.history_visibility')
AND state_key IS NULL
```

- `cutoff_ts = now_ts - max_lifetime`，与 retention 共用同一语义（含 `i64::MIN` 饱和边界测试）。
- 真库测试直接断言 `fetch_archive_batch` 选出的 `event_id` 集合与 retention 删除谓词一致，
  并用稳定游标 `(origin_server_ts, event_id)` 分页。

### 3.2 导出/校验/删除状态机

- manifest 状态：`exporting → exported → deleting → deleted`，任一步可转 `failed`；
  非法迁移返回错误（fail-closed），不静默成功。
- `exported` 必须满足对象已落盘 + `row_count` / `bytes` / `checksum`（压缩对象 sha256）校验通过。
- 中断续跑：`exporting` 重新导出并覆盖不完整对象；`exported` 校验后继续删除；
  `deleting` 直接续删；对象缺失时 fail-closed 不删除。
- `LocalDirSink` 对象 key：`{local_dir}/{room_id}/{cutoff_ts}-{manifest_id}.ndjson.zst`，
  路径分量白名单校验，写入走临时文件 + fsync + rename 原子替换。
- NDJSON 每行字段与 `ArchiveEventRow` 对齐：`event_id / room_id / sender / event_type /
  state_key / content / origin_server_ts / unsigned / redacts / is_redacted / redacted_at / redacted_by`。

### 3.3 与 retention 的互斥接线

- `archive.enabled = false`：`run_archive_cycle` 直接返回空汇总；retention 原路径直删不变。
- `archive.enabled = true`：归档服务独占导出→校验→删除；两个 retention lifecycle 入口通过
  `cleanup_expired_events(..., archive_enabled)` 跳过事件直删；后台 scheduler 也跳过
  `run_scheduled_cleanups`，只由 retention tick 触发归档周期。
- 互操作真库测试覆盖：开启时不双删、未归档房间不被 retention 直删、关闭时旧行为删除 1 条保持不变。

### 3.4 指标与日志

新增 10 个指标（`event_archive_service/metrics.rs`）：

- `event_archive_runs_total`
- `event_archive_exported_rows_total`
- `event_archive_exported_bytes_total`
- `event_archive_deleted_rows_total`
- `event_archive_failures_total`
- `event_archive_pending_manifests`（gauge）
- `event_archive_lag_seconds`（gauge）
- `event_archive_last_run_ts`（gauge）
- `event_archive_last_duration_ms`（gauge）
- `event_archive_cycle_duration_ms`（直方图）

灰度前观测面板与巡检脚本见 `docs/runbook/DB_RESTORE_DRILL.md` §7.7。

一轮周期记录 `ArchiveCycleSummary`（处理房间数、导出行数/字节、删除行数、失败房间数），
单房间失败隔离只记 `warn!` 与失败计数，不中断其余房间。

---

## 4. 验证证据

### 4.1 测试

| 范围 | 用例数 | 结果 |
|---|---|---|
| `synapse-storage` 归档存储真库测试（谓词等价/游标、self-destruct 标记、状态机与非法迁移、失败释放房间） | 4 | 全绿 |
| `synapse-services` 归档服务测试（配置/截止时间、关闭零副作用、dry-run、本地 sink 导出校验删除幂等、sink/校验失败不删、单房间失败隔离、4 类续跑、活跃 manifest 跳过、sink 单测、互操作） | 17 | 全绿 |
| 既有 retention 集成测试 `api_room_retention_tests` | 3 | 全绿 |

补充检查：

- `SQLX_OFFLINE=true cargo check -p synapse-services --all-features` 通过；
- `SQLX_OFFLINE=true cargo check --lib` 通过；
- S3–S7 每次提交前 `bash scripts/quality/preflight.sh` 通过（含 clippy 受影响 crate、
  文档 aspell/markdownlint、重复率棘轮、脚本引用可达性、文件行数棘轮等）。

> 集成测试注意：环境里若预设 `TEST_DB_TEMPLATE_SCHEMA=public` 会命中空 schema，
> 运行时需显式清空该变量且不要设置 `TEST_ISOLATED_SCHEMAS=1`：
>
> ```bash
> TEST_DATABASE_URL="postgresql://synapse:synapse@127.0.0.1:55432/synapse_test" \
> TEST_DB_TEMPLATE_SCHEMA= SQLX_OFFLINE=true \
> cargo test --locked --test integration \
>   --features "test-utils,privacy-ext,voice-extended,voip-tracking,beacons,server-notifications" \
>   api_room_retention_tests -- --nocapture
> ```

### 4.2 恢复演练实测（S7）

- 环境：本地 PostgreSQL 测试库临时 schema（`archive_drill_demo`）+ 本地目录后端样例对象；
- 样例：房间 `!drill:example.com`，12 条消息事件（2 种 `event_type`）；
- manifest：`id=1`、`format=ndjson.zst`、`row_count=12`、`bytes=432`、`sha256=3e82754a…eb8c0f`；
- 结果：`bytes` 与 sha256 校验一致；解压 NDJSON 12 行 = `row_count`；
  导入临时 schema 后 total/room 行数均为 12；按 `room_id` 查询
  `count=12`、`distinct_event_ids=12`、`ts_min=1760000000000`、`ts_max=1760000011000`、`event_types=2`；
- 脚本退出码 0，临时 schema `archive_restore_drill_97444` 自动清理，未触碰 `public.events`；
- 记录见 `docs/runbook/DB_RESTORE_DRILL.md` §7.5。

### 4.3 灰度演练实测（2026-12-15）

- 按 §5 步骤 2–3 在 PostgreSQL 16 隔离 schema 上用临时 harness 驱动真实
  `EventArchiveService`：dry-run 周期处理 A/B 两个有策略房间（候选 5/3，估算字节 1570/942，
  无 manifest/对象/删除），C 无 `max_lifetime` 被跳过；真实周期 1（`max_rooms_per_cycle=1`）
  仅处理 A（导出/校验/删除 5 行、对象 248 字节），周期 2 处理 A 空候选（0 行 manifest、不写对象）
  与 B（3 行、228 字节）；`events` 剩余 A=4/B=1/C=2，3 个 manifest 均 `deleted`。
- 指标核对：`runs=3`、`exported_rows=8`、`exported_bytes=476`、`deleted_rows=8`、`failures=0`、
  `pending_manifests=0`、`lag_seconds=0`；`archive_observation.sh` 四类输出完整且
  `checks.status=PASS`（`objects.bytes_delta=0`）；`archive_restore_drill.sh` 对 manifest 1/3
  校验 sha256、解压行数并导入临时 schema 全部通过（退出码 0）。
- 演练发现并修复共享删除谓词的跨分区误删缺陷：`DELETE ... WHERE ctid IN (SELECT ctid ...)`
  在 `HASH(event_id)` 分区表上会删除其他分区同 `ctid` 的行（首轮真实周期误删 14 行，
  含未到期/其他房间事件）；改为按 `event_id` 删除并加强真库回归测试后重跑全部通过。
- 完整记录见 `docs/runbook/DB_RESTORE_DRILL.md` §7.8。

---

## 5. 上线与回滚

1. **默认态**：继续以 `retention.archive.enabled=false` 部署，仅观察 `events` 体量与 retention 清理耗时。
2. **演练态**：`enabled=true` + `dry_run=true`，核对候选行数/估算字节与周期耗时。
3. **本地后端灰度**：`enabled=true` + `dry_run=false`，小 `max_rooms_per_cycle`，
   核对 manifest 状态、对象校验、删除计数与 Prometheus 指标。
4. **对象存储扩展**：S3/MinIO 后端已实现（F1，`bce3ae7fc`），通过 `retention.archive.backend`
   切换，不改编排层；切换前先重跑 runbook §7 恢复演练。
5. **回滚**：将 `enabled` 置回 `false` 即回到原 retention 直删路径，无需回滚 schema；
   `event_archive_manifests` 残留行仅用于排查，不影响读路径。

---

## 6. 明确未纳入 / 后续事项

> 逐项设计建议、优先级与验收标准见
> [`ARCH04_EVENTS_ARCHIVE_FOLLOWUP_RECOMMENDATIONS_2026-12-15.md`](ARCH04_EVENTS_ARCHIVE_FOLLOWUP_RECOMMENDATIONS_2026-12-15.md)。
>
> **后续状态（2026-12-15）**：
> - **F1 已实施**：S3/MinIO 归档后端（`bce3ae7fc`），`ArchiveBackend::{Local,S3}` +
>   `s3_sink.rs`，依赖选型见 `docs/audit/ARCH04_S3_CLIENT_ADR_2026-12-15.md`。
> - **F2 已实施**：单房间回灌工具 `scripts/ops/archive_restore_into_public.sh`
>   （`322336cdc`）与真实库自测 `scripts/ops/archive_restore_into_public_selftest.sh`。
> - **F3 已实施**：归档管理 HTTP 端点（`728b6026f`），位于 `synapse-web/src/routes/admin/archive.rs`，
>   `http_trigger_enabled` 默认关闭且仅 `super_admin` 可达。
> - **F4 已实施**：新增 `retention.membership_tombstone_ttl`（默认 `0` 关闭，零查询/零行为变化），
>   仅清理满足「`leave` + 行超 TTL + 房间无 join 当前成员且无 cutoff 后事件」的成员墓碑，
>   带批量上限、Prometheus 指标、日志与 admin retention 状态字段；
>   真库测试覆盖谓词保守性、边界与非 join 语义不变。
> - **F5 按门槛暂不迁移**：已交付可重复只读度量脚本 `scripts/ops/archive_capacity_gate.sh`
>   （含隔离 schema 自测）与 S0 影响清单/分区设计文档
>   [`ARCH04_EVENTS_ARCHIVE_F5_PARTITION_DESIGN_2026-12-15.md`](ARCH04_EVENTS_ARCHIVE_F5_PARTITION_DESIGN_2026-12-15.md)；
>   当前 `events` 为 `HASH(event_id)` 16 分区，未触发 200 GiB / 1 亿行门槛，不执行 S1–S3 分区改型。

- **`room_memberships` 冷归档**：当前态表，不纳入本计划；瘦身已由 F4 墓碑清理承接。
- **`HASH` → `RANGE` 分区改型**：容量触发后单独立项。
- **派生表恢复**：已由 F2 回灌工具处理外键/触发器边界，见 runbook §7.5 与 §7.6。

---

## 7. 提交索引

| 阶段 | 提交 | 提交信息 |
|---|---|---|
| S1 | `b4e6260c4` | `feat(schema): 新增 ARCH-04 事件归档 manifest 表（S1）` |
| S2 | `6596ab098` | `feat(config): 新增 ARCH-04 归档配置段（默认关闭，S2）` |
| S3 | `53f17e388` | `feat(storage): 实现 ARCH-04 归档存储与真库测试（S3）` |
| S4 | `98fabfb43` | `feat(service): 实现 ARCH-04 事件冷归档服务（S4）` |
| S5 | `464ed7248` | `feat(service): 接线 ARCH-04 归档周期并避免 retention 重复删除（S5）` |
| S6 | `356f464d8` | `docs(audit): 更新 ARCH-04/P2-3 关闭状态与恢复边界（S6）` |
| S7 | `08fd0ce59` | `test(ops): 添加 ARCH-04 归档恢复演练脚本与实测记录（S7）` |
