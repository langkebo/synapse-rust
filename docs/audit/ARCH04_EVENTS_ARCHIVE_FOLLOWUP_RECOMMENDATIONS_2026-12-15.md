# ARCH-04 未纳入事项后续实施建议（2026-12-15）

> **定位**：本文件是 [`ARCH04_EVENTS_ARCHIVE_FINAL_REPORT_2026-12-15.md`](ARCH04_EVENTS_ARCHIVE_FINAL_REPORT_2026-12-15.md)
> §6「明确未纳入 / 后续事项」的实施建议，**不是已排期任务**，不改变 ARCH-04 已 `DONE` 的结论。
> 所有建议均以当前基线（S1–S7 提交后，`events` 冷归档默认关闭）为前提；
> 涉及新增 SQL / 新 `.rs` / 路由 / 文档时，沿用仓库现有门禁（`preflight.sh`、`check_doc_metrics.py`、`.sqlx` 静态宏、行数棘轮）。

---

## 0. 总览与优先级

| 编号 | 事项 | 原优先级 | 状态（2026-12-15） | 交付形态 |
|---|---|---|---|---|
| **F1** | 对象存储后端（S3 / MinIO） | **P1** | ✅ 已完成（`bce3ae7fc`）：`ArchiveBackend::{Local,S3}`、`s3_sink.rs`、ADR 已落 | 新增 `ArchiveSink` 实现 + 配置段，不改编排层 |
| **F2** | 恢复后的派生表处理与真实库回灌工具 | **P1** | ✅ 已完成（`322336cdc`）：`archive_restore_into_public.sh` + 真库自测 | 新 ops 脚本 + runbook 扩展 + 真库测试 |
| **F3** | 归档管理 HTTP 端点 | **P2** | ✅ 已完成（`728b6026f`）：`routes/admin/archive.rs` + 集成测试 | 只读端点先行，再补受控触发端点 |
| **F4** | `room_memberships` 瘦身 / 清理 | **P2（先度量）** | ✅ 已完成（`d9bd87616`）：`retention.membership_tombstone_ttl` 默认关闭的 `leave` 墓碑清理 | 优先做留存清理，不建议照搬冷归档 |
| **F5** | `events` 从 `HASH` 改 `RANGE` 分区 | **P3（先度量）** | ⏸ 度量已交付（`d9bd87616`），本轮暂不迁移 | 独立设计文档 + 迁移脚本，成本最高 |

**跨事项前置建议**：无论先做哪一项，都建议补一个最小观测面板/巡检脚本，持续输出
`events` 行数与分区体积、`event_archive_manifests` 各状态数量、归档对象目录/桶体积、
retention 周期耗时与失败数，作为 F1–F5 的触发判据。

> **实施状态（2026-12-15）**：该前置项已落地——巡检脚本 `scripts/ops/archive_observation.sh`、
> 隔离库自测 `scripts/ops/archive_observation_selftest.sh`、Grafana 面板
> `docker/deploy/grafana/dashboards/event-archive.json`，使用说明见
> [`../runbook/DB_RESTORE_DRILL.md`](../runbook/DB_RESTORE_DRILL.md) §7.7。
> F1（S3/MinIO 后端）、F2（真实库回灌工具）与 F3（归档管理 HTTP 端点）已分别提交完成。
> **F4 已实施**（`retention.membership_tombstone_ttl` 默认 `0` 关闭，仅清理非活跃房间的 `leave` 墓碑行）；
> **F5 已按门槛评估并暂不执行分区迁移**，本轮交付度量脚本
> `scripts/ops/archive_capacity_gate.sh`（自测 `scripts/ops/archive_capacity_gate_selftest.sh`）
> 与 S0 影响清单设计文档
> [`ARCH04_EVENTS_ARCHIVE_F5_PARTITION_DESIGN_2026-12-15.md`](ARCH04_EVENTS_ARCHIVE_F5_PARTITION_DESIGN_2026-12-15.md)。
> 本文件保留为设计建议记录。

---

## 1. F1：对象存储后端（S3 / MinIO）

> **状态（2026-12-15）**：已实现（`bce3ae7fc`）。配置 `retention.archive.backend` 支持
> `local` / `s3`，新增 `synapse-services/src/event_archive_service/s3_sink.rs`，
> 依赖选型见 `docs/audit/ARCH04_S3_CLIENT_ADR_2026-12-15.md`；`wiring/admin.rs` 按配置构造
> `ArchiveBackend`。以下保留实施前设计记录。

### 1.1 背景：为什么首期不做

首期只实现 `LocalDirSink`（本地目录、临时文件 + fsync + rename）是为了先把
「导出 → 校验 → 删除」状态机跑通并验证失败不删。本地目录在多实例部署、跨机容灾、
磁盘容量与人工误删方面都不适合作为长期唯一落点。

### 1.2 原建议设计（已按此落点实现）

- **只扩 sink，不动服务编排**：现有 `ArchiveSink` 只有 `put`/`get` 两个方法
  （`synapse-services/src/event_archive_service/sink.rs`），服务通过 `get` 回读校验 sha256。
  建议在 trait 上补充 `delete(&self, key)`（用于清理失败导出残留对象）与必要的 `head`，
  并保持 `LocalDirSink` 兼容实现。
- **配置二选一**：在 `synapse-common/src/config/retention.rs` 的 `ArchiveConfig` 中增加后端选择，
  而不是维护两套平行配置：

```yaml
retention:
  archive:
    enabled: false
    dry_run: true
    backend: local          # local | s3；默认 local，保证既有配置零变化
    local_dir: ./data/event-archive
    s3:
      bucket: synapse-event-archive
      prefix: events/
      endpoint: ""          # MinIO/自建 S3 时填写；AWS 留空
      region: cn-north-1
      force_path_style: false
      server_side_encryption: AES256   # AES256 | KMS | none
      kms_key_id: ""
```

- **凭据只从环境/实例角色读取**（`AWS_*` / 实例角色凭据 / MinIO 环境变量），**禁止写入 YAML**。
- **对象 key 与格式保持不变**：继续用 `{room_id}/{cutoff_ts}-{manifest_id}.ndjson.zst`，
  校验字段（`bytes` / `checksum` / `row_count`）语义不变，避免打破已导出的本地对象。
- **可靠性与大房间**：
  - 现有导出会把整个房间批次压缩在内存后一次 `put`；S3 实现至少要处理重试、超时、
    TLS 校验与可配的分片上传阈值（大房间/大 cutoff 时内存峰值可控）；
  - `put` 失败不得推进 manifest 到 `exported`；`get` 回读校验仍保留（可配置关闭二次下载但默认开启）；
  - 桶建议开启版本控制或对象锁 + 生命周期策略，明确归档对象保留期限与清理责任人。
- **依赖选择**：仓库当前未内置对象存储 SDK，实施前对比 `object_store`（轻量、统一 local/S3 接口）
  与 `aws-sdk-s3`（功能全但依赖重）后落一份 ADR；新增依赖需过依赖分裂/重复率门禁。
- **迁移/回滚**：切换 `backend` 只影响新 manifest；旧本地对象不自动迁移。
  回滚时把 `backend` 改回 `local` 并继续保留旧对象目录；如要搬迁，提供按 manifest 逐条重新
  `put` 后校验的离线脚本，不直接 `mv` 后改库。

### 1.3 改动落点

- `synapse-services/src/event_archive_service/sink.rs`（trait 扩展）
- 新文件 `synapse-services/src/event_archive_service/s3_sink.rs`（或 `sinks/` 子模块，保持单文件 ≤600 行）
- `synapse-common/src/config/retention.rs` + 配置测试
- `synapse-services/src/wiring/admin.rs`（按配置构造 sink）
- `docs/runbook/DB_RESTORE_DRILL.md` §7（补 S3 取对象命令与凭据说明）

### 1.4 验收

- 本地 mock/最小 S3 兼容端（或 MinIO 容器）上的真链路测试：导出 → 回读校验 → 删除 → manifest `deleted`；
- 失败注入：`put` 超时/5xx、`get` 校验不一致、`delete` 失败均不删除 `events` 行；
- 配置 `backend: local` 时所有既有归档测试与 `api_room_retention_tests` 保持全绿；
- 恢复演练脚本支持 `--backend s3` 或新增等价脚本，实测恢复行数与 sha256 校验通过。

---

## 2. F2：恢复后的派生表处理与真实库回灌工具

> **状态（2026-12-15）**：已实现。工具为 `scripts/ops/archive_restore_into_public.sh`
> （公共 S3/sha256 逻辑抽到 `scripts/ops/lib/archive_restore_common.sh`），真实库自测为
> `scripts/ops/archive_restore_into_public_selftest.sh`；操作步骤、恢复字段边界与失败注入记录见
> [`DB_RESTORE_DRILL.md`](../runbook/DB_RESTORE_DRILL.md) §7.5、§7.6。

### 2.1 现状与边界（实施前盘点，保留作恢复契约）

当前归档只保证恢复 `events` 行；[`DB_RESTORE_DRILL.md`](../runbook/DB_RESTORE_DRILL.md) §7 的演练只导入临时 schema 的
最小 `events` 表，没有触发器、外键与派生表。现状基线中依赖 `events` 的约束/派生结构至少包括：

- 4 个入向外键：`state_groups`、`event_to_state_groups`、`state_group_state`、`event_search`；
- 自引用外键 `fk_events_redacted_by`（`ON DELETE SET NULL`）；
- 触发器 `sync_event_search`（维护 `event_search` 物化全文索引）；
- 其他由事件派生的搜索/关系/线程数据（实施前必须先枚举确认）。

由于 `event_search`、`state_group_state` 的 FK 是 `ON DELETE CASCADE`，归档删除会自动带走对应派生行；
但**恢复是反向过程**：把 NDJSON 行插回 `public.events` 时，需要显式处理外键依赖、触发器和派生重建。

### 2.2 先做盘点（实施前第一步）

```sql
-- 枚举所有引用 events 的外键及删除行为
SELECT conname, conrelid::regclass AS child, confdeltype, pg_get_constraintdef(oid)
FROM pg_constraint
WHERE confrelid = 'events'::regclass AND contype = 'f';

-- 枚举 events 上的用户触发器（含 sync_event_search）
SELECT tgname, pg_get_triggerdef(oid)
FROM pg_trigger
WHERE tgrelid = 'events'::regclass AND NOT tgisinternal;
```

把结果整理成「归档恢复契约」表：哪些派生数据可由触发器自动重算、哪些需要批量 SQL 重算、
哪些明确接受缺失，并写入 runbook §7。

### 2.3 建议工具：分阶段回灌，而不是直接往线上表灌

新增回灌脚本 `archive_restore_into_public.sh`（落点 `scripts/ops/`；或扩展
`archive_restore_drill.sh` 的 `--into-public` 子命令），流程：

1. **强前置检查**：确认已按 runbook §2 完成最近备份可读核验；锁定目标 `room_id`
   只允许单房间、单次运行（复用 `event_archive_manifests` 的活跃唯一索引思路，或运维互斥文件）；
2. **临时 schema 预检**：复用现有演练逻辑，校验 bytes/sha256/行数与 NDJSON 行数全部一致；
3. **外键预检**：检查恢复行中的 `redacted_by` / `redacts` 指向的事件是否在当前库或本批恢复集合中；
   缺失时列出明细并中止（不要静默置空，除非运维显式 `--allow-dangling-redaction` 并在记录中留证）；
4. **事务内导入**：`INSERT INTO public.events (...) ON CONFLICT (event_id) DO NOTHING`；
   默认依赖触发器自动填充 `event_search`；若触发器被禁用，则在同一脚本后置阶段执行等价的
   `event_search` 重建 SQL（幂等、分批提交，避免长事务锁表）；
5. **派生重建与核对**：按 2.2 的契约逐项重建/核对；至少验证恢复后 `event_search`
   对样例消息关键词可检索，以及按 `room_id`/时间范围的查询行数与导入一致；
6. **留痕**：把 manifest id、恢复行数、跳过冲突行数、派生重建项与耗时打印到标准输出，
   运维按 runbook 记录格式补演练/事故记录。

### 2.4 验收

- 在包含完整外键与触发器的隔离 schema/临时库上回灌一份归档对象：`events` 行数一致、
  `event_search` 可由触发器重建且全文检索命中、无外键孤儿；
- 失败注入：对象校验失败 / 外键悬空 / 中途断连，均不留下半恢复房间（事务回滚 + 幂等重跑）；
- 演练记录写入 `DB_RESTORE_DRILL.md` §7.5；
- 单房间恢复工具不触碰其他房间数据。

---

## 3. F3：归档管理 HTTP 端点

> **状态（2026-12-15）**：已实现。路由位于 `synapse-web/src/routes/admin/archive.rs`，
> 存储查询在 `synapse-storage/src/archive.rs`，服务聚合在
> `synapse-services/src/event_archive_service/status.rs`；`retention.archive.http_trigger_enabled`
> 默认 `false`，触发端点需显式开启且仅 `super_admin` 可达；集成测试见
> `tests/integration/api_admin_archive_tests.rs`。

### 3.1 实施范围（原建议）

复用 `synapse-web/src/routes/admin/retention.rs` 的鉴权（管理员提取器）、错误映射与审计写法，
新增 `synapse-web/src/routes/admin/archive.rs` 并在 `synapse-web/src/routes/admin/mod.rs` 挂载。
先做只读，再做受控触发，避免一开始就暴露危险写操作：

| 端点 | 行为 |
|---|---|
| `GET /_synapse/admin/v1/archive/status` | 返回 `enabled` / `dry_run` / `backend`（不含凭据）、各状态 manifest 计数、`pending_manifests`、`lag_seconds`、失败数 |
| `GET /_synapse/admin/v1/archive/manifests` | 按 `room_id` / `status` 过滤，游标分页（沿用 admin 列表分页风格） |
| `GET /_synapse/admin/v1/archive/manifests/{id}` | 单条 manifest 详情（`object_key`、`row_count`、`bytes`、`checksum`、`error_message`、时间字段） |
| `POST /_synapse/admin/v1/archive/run` | 触发单轮归档周期；仅在 `archive.enabled=true` 时允许，返回本轮 `ArchiveCycleSummary`（异步/短超时保护） |

### 3.2 设计约束

- **权限**：沿用 admin 鉴权提取器；触发类端点建议再加显式配置开关（默认禁用 HTTP 触发，只允许定时任务）
  或最高权限角色校验，避免普通管理员误触发大批量删除；
- **并发保护**：`run` 与定时 tick 共用进程内互斥（或复用活跃 manifest 唯一索引兜底），
  正在运行时返回 `409 Conflict`，不排队堆积；
- **不绕过状态机**：HTTP 只调用 `EventArchiveService::run_archive_cycle`，不直接写 manifest、
  不直接删事件；`enabled=false` 返回 `409` 并说明配置原因；`dry_run=true` 允许预览但不导出不删；
- **审计**：触发操作记录审计事件（复用现有 `record_audit_event`，属于既有审计例外白名单范畴）；
- **路由与门禁**：新增路由后需重新生成派生路由表（`derived_route_table_always.inc.rs`），
  通过 `check_route_auth.py` 与 `preflight.sh`；不要返回对象内容或凭据；
- **响应体**：只返回元数据；列表端点限制单页大小与时间范围，避免长查询。

### 3.3 验收

- 管理员鉴权、非管理员 403、`enabled=false` 时 `run` 409、并发 `run` 409 的集成测试；
- 列表过滤/分页与计数和数据库真值一致（真库测试）；
- 审计事件落库；路由鉴权覆盖率与派生路由表门禁通过；
- 既有 retention admin 端点回归全绿。

---

## 4. F4：`room_memberships` 瘦身 / 清理

> **状态（2026-12-15）**：已实现（默认关闭）。配置项 `retention.membership_tombstone_ttl`
> 默认 `0`（关闭时零查询、零行为变化）；开启后仅清理满足「`leave` + 超过 TTL + 房间无 `join`
> 成员 + 房间无近期事件」的行，`join`/`invite`/`ban` 永不清理，且不依赖 `archive.enabled`。
> 删除 SQL 在 `synapse-storage/src/retention/membership.rs`（静态宏、单批 1000 行），
> 生命周期接入 `synapse-services/src/retention_service.rs` 的 `finish_lifecycle_cycle` 独立阶段；
> 观测见 `retention_lifecycle_membership_tombstones_deleted_total`、
> `retention_lifecycle_last_membership_tombstones_deleted` 指标、
> `DataLifecycleCleanupSummary.expired_membership_tombstones_deleted` 与
> `GET /_synapse/admin/v1/retention/status`。真库测试见
> `synapse-storage/src/retention/membership/db_tests.rs` 与
> `synapse-services/src/retention_service/db_tests.rs`。

### 4.1 结论前置：不建议照搬 events 冷归档

`room_memberships` 是**当前态表**（成员关系可反复 join/leave，唯一键 `(room_id, user_id)`），
不是只追加的历史日志；成员列表、权限、`/sync`、联邦状态都直接读当前行。把它做成冷归档再恢复，
复杂度高且收益有限。更合理的路径是：**先度量，若确实膨胀，只做墓碑行留存清理**。

### 4.2 度量命令（灰度前先跑）

```sql
SELECT membership, count(*)
FROM room_memberships
GROUP BY membership
ORDER BY count(*) DESC;

SELECT pg_size_pretty(pg_total_relation_size('room_memberships')) AS total_size,
       count(*) AS rows
FROM room_memberships;

-- 非活跃房间里的离场/封禁墓碑候选
SELECT count(*)
FROM room_memberships m
WHERE m.membership IN ('leave', 'ban', 'knock')
  AND m.updated_ts < extract(epoch FROM now() - interval '90 days') * 1000
  AND NOT EXISTS (
      SELECT 1 FROM room_memberships j
      WHERE j.room_id = m.room_id AND j.user_id = m.user_id AND j.membership = 'join'
  );
```

（阈值与字段以实际表结构为准；脚本化前先冻结口径，结果写入审计/度量记录。）

> 已冻结为只读脚本，直接输出 `room_memberships` 叶子分区合计行数/分布/体积、
> `leave`/`ban` 行数与墓碑候选（谓词与清理 SQL 完全一致，仅计 `leave`）：
>
> ```bash
> bash scripts/ops/archive_capacity_gate.sh --database-url "postgresql://..." \
>     --membership-ttl-days 30
> ```
>
> 输出字段 `f4.memberships.*` 与 `f4.gate`，口径见设计文档 §1.1–§1.3；
> 隔离库自测 `bash scripts/ops/archive_capacity_gate_selftest.sh`。

### 4.3 建议方案

- **若增长可忽略**：明确登记为「无需处理」，只在容量看板保留 `room_memberships` 体积与
  `leave/ban` 占比指标，避免以后重复讨论。
- **若墓碑行确实膨胀**：新增配置 `retention.membership_tombstone_ttl`（默认关闭或很大的 TTL），
  由 retention 周期分批删除满足条件的 `leave` 墓碑行；
  - **默认只清 `leave`**，`ban` 是否清理需单独评估（删 ban 可能改变重入/封禁语义），`join`/`invite` 永不清；
  - 删除前要求房间不活跃（无 join 当前成员、房间无近期事件），避免破坏权限重算；
  - 接口仍走 `RetentionStorage` 静态宏 SQL + 指标/日志，不新建 manifest；
  - 保留与 `events` 归档的互斥语义：`archive.enabled` 与否不影响成员清理，但同一 tick 内分阶段执行并记录计数。
- **不建议**：把 membership 行导出成对象再删除——恢复时与当前 state 事件/权限缓存的一致性成本远高于收益。

### 4.4 验收

- 清理前后 join/invite/ban 语义与联邦成员查询回归全绿；
- 真库测试证明候选谓词只命中符合 TTL + 非活跃 + 非 join 条件的行，事件/状态不受影响；
- 默认关闭时零查询、零行为变化；指标与日志可观测清理行数。

---

## 5. F5：`events` 从 `HASH` 改 `RANGE` 分区（高成本，先度量）

> **状态（2026-12-15）**：按门槛评估后**本轮不执行 S0–S3 分区迁移**，不修改现有
> `HASH(event_id)` 16 分区基线与 `scripts/migration/partition_events.sql`。已交付只读度量脚本
> `scripts/ops/archive_capacity_gate.sh`（自测 `scripts/ops/archive_capacity_gate_selftest.sh`）
> 与 S0 影响清单/迁移回滚设计文档
> [`ARCH04_EVENTS_ARCHIVE_F5_PARTITION_DESIGN_2026-12-15.md`](ARCH04_EVENTS_ARCHIVE_F5_PARTITION_DESIGN_2026-12-15.md)。
> 度量口径固定：`events` 行数/体积（叶子分区合计，含索引与 TOAST）、
> 200 GiB（`214748364800` 字节）/ 1 亿行门槛、固定时间线查询的
> `EXPLAIN (ANALYZE, BUFFERS)` 扫描分区数与耗时；仅当 `f5.gate=OVER_THRESHOLD` 且归档
> 1–2 个周期后仍劣化时才启动后续迁移。

### 5.1 为什么最后做

当前 `events` 为 `HASH(event_id)` 16 分区，主键 `PK(event_id)`，并有 4 个入向外键
（`state_groups`、`event_to_state_groups`、`state_group_state`、`event_search`）与自引用
`fk_events_redacted_by`。改成按 `origin_server_ts`（或 `stream_ordering`）`RANGE` 分区：

- **收益**：按时间范围查询可分区裁剪，旧数据可 `DETACH/DROP PARTITION`，与归档/retention 时间窗天然对齐；
- **代价**：`PRIMARY KEY (event_id)` 必须改为包含分区键的复合主键，所有外键引用、`ON CONFLICT (event_id)`
  冲突目标、跨分区按 `event_id` 查询与测试夹具都要改；迁移需要重建大表 + 切换窗口，风险高。

因此在容量触发（计划 §1 的 200 GB / 1 亿行）之前**不建议启动**；即使归档开启，也应先用实测数据
证明「按 `room_id + origin_server_ts` 查询扫描 16 分区」是真实瓶颈。

### 5.2 启动前的度量与判定

- 对典型时间线查询跑 `EXPLAIN (ANALYZE, BUFFERS)`，记录分区裁剪/扫描分区数、p95 延迟；
- 观察归档开启并清理 1–2 个周期后，`events` 总行数、索引体积、vacuum/autovacuum 压力是否下降；
- 若归档把表稳定压在阈值内、查询 p95 无劣化 ⇒ 明确不做 F5，把结论记入审计文档；
- 若仍劣化 ⇒ 先写独立设计文档（含主键/外键/冲突目标/查询路径逐项影响清单），再进入实施。

> **当前结论（2026-12-15）**：不执行迁移；度量命令已脚本化（只读）：
>
> ```bash
> bash scripts/ops/archive_capacity_gate.sh --database-url "postgresql://..." \
>     --membership-ttl-days 30 [--room-id <room_id>] [--explain-output /tmp/plan.json]
> ```
>
> 输出 `f5.events.*`、`f5.vacuum.*`、`f5.manifests.*`、`f5.timeline.*` 与
> `f5.gate=BELOW_THRESHOLD|OVER_THRESHOLD`；逐项影响清单、S0 设计、S1–S3 步骤与回滚方案见
> [`ARCH04_EVENTS_ARCHIVE_F5_PARTITION_DESIGN_2026-12-15.md`](ARCH04_EVENTS_ARCHIVE_F5_PARTITION_DESIGN_2026-12-15.md)。

### 5.3 若决定实施：建议分阶段

1. **S0 设计评审**：确定分区键（优先 `origin_server_ts`，与归档谓词一致）、粒度（按月或按周）、
   未来分区预建策略、默认分区兜底；
2. **S1 基线 schema + 迁移脚本**：新库直接按复合主键建表；存量库提供
   `scripts/migration/partition_events_range.sql`（影子表 + 分批回填 + 校验行数 + 原子 rename），
   保留回滚方式（切换前逻辑备份 + 旧表保留观察期后清理）；
3. **S2 代码适配**：所有 `REFERENCES events(event_id)` 改复合外键并评估是否可 `DEFERRABLE` /
   调整删除策略；`ON CONFLICT` 补分区键；事件按 `event_id` 的查询评估是否需携带时间或保留全局索引表；
4. **S3 演练与切换**：在恢复演练库/隔离 worktree 完整跑备份 → 迁移 → 全量回归 →
   恢复演练 → 切换记录；上线后按周监控分区裁剪与 autovacuum。

### 5.4 验收（若实施）

- 迁移前后 `events` 行数、主键/外键/索引/触发器逐项一致；业务读写与联邦路径回归全绿；
- 典型时间线查询出现分区裁剪，p95 不劣化；
- `event_archive_service` 与 retention 谓词在新分区表上继续通过全部真库测试；
- 保留可执行的切换回滚步骤并记录。

---

## 6. 原建议实施顺序与完成情况

1. **F1 + F2（生产开启 `archive.enabled` 前置）**：✅ 已完成（`bce3ae7fc` / `322336cdc`），
   runbook §7 已记录实测。
2. **F3 只读端点随 dry-run 起步**：✅ 已完成（`728b6026f`），HTTP 触发默认关闭且限 `super_admin`。
3. **F4 先跑度量再决定清理**：✅ 已完成（`d9bd87616`），默认关闭的 `leave` 墓碑清理，
   度量统一走 `scripts/ops/archive_capacity_gate.sh`。
4. **F5 以度量为门槛**：⏸ 已交付度量脚本与 S0 设计文档，待 `f5.gate=OVER_THRESHOLD`
   且归档后仍劣化再评审启动 S0–S3。
