# ARCH-04 F5：`events` 分区键调整设计（按门槛暂不迁移，2026-12-15）

> **当前结论（2026-12-15）**：**不执行 S1–S3 分区迁移**，不修改现有
> `HASH(event_id)` 16 分区基线。仅交付可重复的容量门槛度量脚本与本文档（S0 影响清单 + 迁移/回滚设计）。
> 只有满足 §1.2 的触发条件并经运维评审后，才启动后续迁移实施。
>
> 关联文档：[`ARCH04_EVENTS_ARCHIVE_FOLLOWUP_RECOMMENDATIONS_2026-12-15.md`](ARCH04_EVENTS_ARCHIVE_FOLLOWUP_RECOMMENDATIONS_2026-12-15.md)
> §4（F4）、§5（F5）；[`ARCH04_EVENTS_ARCHIVE_FINAL_REPORT_2026-12-15.md`](ARCH04_EVENTS_ARCHIVE_FINAL_REPORT_2026-12-15.md)；
> 恢复演练与操作见 [`../runbook/DB_RESTORE_DRILL.md`](../runbook/DB_RESTORE_DRILL.md)。

---

## 0. 本次交付与 F4 状态

| 事项 | 状态（2026-12-15） | 说明 |
|---|---|---|
| **F4** `room_memberships` 墓碑清理 | **已实现（默认关闭）** | `retention.membership_tombstone_ttl` 默认 `0`（关闭）；开启后仅清理满足「`leave` + 超过 TTL + 房间无 `join` 成员 + 房间无近期事件」的 `leave` 行；`join` / `invite` / `ban` 永不清理；不依赖 `archive.enabled`；生命周期 summary / Prometheus 指标 / 日志 / `GET /_synapse/admin/v1/retention/status` 可观测 |
| **F5** `events` 改 RANGE 分区 | **按门槛评估后暂不迁移** | 本轮仅交付度量脚本 + 本设计文档；未改 schema、未改 `scripts/migration/partition_events.sql` |
| F4/F5 度量脚本 | **已交付** | `scripts/ops/archive_capacity_gate.sh`（只读），自测 `scripts/ops/archive_capacity_gate_selftest.sh` |

F4 相关实现落点：

- 配置：`synapse-common/src/config/retention.rs`（`membership_tombstone_ttl`）、`docker/config/homeserver.yaml` 示例；
- 存储 SQL：`synapse-storage/src/retention/membership.rs`（静态 `sqlx::query!` 批量删除，单批 1000 行）；
- 生命周期：`synapse-services/src/retention_service.rs` 的 `finish_lifecycle_cycle` 独立阶段（`archive.enabled=true` 时也执行）；
- 运维观测：`GET /_synapse/admin/v1/retention/status` 返回 `membership_tombstone_ttl` 与
  `last_run.expired_membership_tombstones_deleted`；Prometheus 指标
  `retention_lifecycle_membership_tombstones_deleted_total`、
  `retention_lifecycle_last_membership_tombstones_deleted`。

---

## 1. F5 门槛与冻结口径

### 1.1 度量脚本

```bash
# 只读采集（连接串优先 --database-url，其次 DATABASE_URL / TEST_DATABASE_URL）
bash scripts/ops/archive_capacity_gate.sh \
    --database-url "postgresql://..." \
    --membership-ttl-days 30

# 隔离 schema 自测（不触碰 public）
bash scripts/ops/archive_capacity_gate_selftest.sh
```

脚本输出 `key=value` 行，口径版本 `metrics.caliber=arch04-f4f5-v1`，退出码 `0` 表示采集成功
（门槛结论仅供参考，不自动改动任何配置）。主要字段：

| 前缀 | 含义 |
|---|---|
| `metrics.*` / `schema` | 口径版本、采集时间戳（毫秒）、当前 schema |
| `f4.memberships.*` | `room_memberships` 叶子分区合计行数、按 `membership` 分布、堆/索引/总字节、`leave`/`ban` 行数、墓碑候选数、候选占比、TTL 天数与 cutoff |
| `f4.gate` | `CLEANUP_CANDIDATES_PRESENT`（存在可清理候选）或 `NO_TOMBSTONE_CANDIDATES`（仅提示，不自动清理） |
| `f5.events.*` | `events` 的 `relkind`、分区键、叶子分区数、堆/索引/总字节、索引数、估计行数/精确行数（`rows_source=exact` 或 `estimate`）、各分区估计行数与总字节 |
| `f5.vacuum.*` | 父表+叶子分区汇总的 `n_live_tup`/`n_dead_tup`/`n_mod_since_analyze`、`seq_scan`/`idx_scan`、`autovacuum_count`/`vacuum_count`/`analyze_count`、最近自动/手工 vacuum 与 analyze 时间（epoch 秒） |
| `f5.manifests.*` | `event_archive_manifests` 各状态计数与总数；表不存在时输出 `f5.manifests.status=absent` |
| `f5.timeline.*` | 典型时间线查询的 `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` 结果：`planning_ms`、`execution_ms`、`scanned_partitions`、`shared_hit_blocks`、`shared_read_blocks`、`temp_written_blocks`；`--explain-output <path>` 可保留完整计划 JSON |
| `f5.events.row_threshold` / `bytes_threshold` | 门槛值，默认 `100000000` 行 / `214748364800` 字节（200 GiB） |
| `f5.gate` | `OVER_THRESHOLD`（行数或字节任一达到/超过门槛）或 `BELOW_THRESHOLD` |

### 1.2 触发条件（必须同时满足才启动 S0-S3）

1. `f5.gate=OVER_THRESHOLD`（`events` 总行数 ≥ 1 亿或表+索引+TOAST 总体积 ≥ 200 GiB）；
2. `retention.archive.enabled=true` 且已完成至少 **1–2 个 retention 周期**，`f5.manifests.*`
   显示导出/删除推进正常，且归档后 `f5.events.rows`、`f5.events.index_bytes` 与
   `f5.vacuum.*` 压力**没有回落到门槛以下**；
3. 典型时间线查询 `f5.timeline.scanned_partitions=16` 且 `execution_ms` / `shared_read_blocks`
   在业务时间窗（如 `--room-id` 选定活跃大房间）明显受 16 分区拖累；
4. 运维评审确认迁移窗口、磁盘余量（新表+索引约等于旧表+索引，至少预留 2 倍）、备份可恢复。

> `f5.gate` 只是度量信号，不等于自动执行迁移。复评时需把脚本完整输出与评审结论一并留档。

### 1.3 冻结口径（脚本与文档一致）

- 时间：毫秒 Unix 时间戳（与 `events.origin_server_ts` / `room_memberships.updated_ts` 一致）。
- F4 墓碑候选：`membership='leave'` 且 `updated_ts < cutoff_ms`，且房间内不存在
  `membership='join'` 的行，且房间内不存在 `origin_server_ts >= cutoff_ms` 的事件；
  `cutoff_ms = now_ms - ttl_days * 86400 * 1000`（`--membership-ttl-days` 必须 ≥ 1；
  配置项 `retention.membership_tombstone_ttl=0` 表示关闭，不触发清理）。该谓词与
  `delete_membership_tombstones_before` 的删除 SQL 完全一致。
- F5 体积：`events` 叶子分区（普通表则取自身）的 `pg_total_relation_size` 之和，含堆、索引与 TOAST；
  `heap_bytes` 为 `pg_relation_size` 之和，`index_bytes` 为 `pg_indexes_size` 之和。
- F5 字节门槛：`200 GiB = 200 * 1024^3 = 214748364800` 字节（脚本与本文档统一按 GiB 口径）。
- F5 时间线查询固定为：

```sql
SELECT event_id, event_type, sender, origin_server_ts
FROM events
WHERE room_id = $1
ORDER BY origin_server_ts DESC
LIMIT $2
```

默认 `$2=50`（`--timeline-limit` 可调）；未指定 `--room-id` 时自动选择最近 30 天内事件最多的房间
（`ORDER BY count(*) DESC, min(origin_server_ts) DESC LIMIT 1`），无事件则跳过并输出
`f5.timeline.status=skipped_no_events`。
- `scanned_partitions`：从 `EXPLAIN` JSON 中所有计划节点的 `Relation Name` 取交集，
  统计命中的叶子分区数（HASH 16 分区下全扫应为 16；RANGE 剪枝后可验证只扫 1–2 个分区）。

---

## 2. 现状基线（不改动）

- `events` 为 `PARTITION BY HASH (event_id)`，16 个叶子分区 `events_p0`–`events_p15`
  （基线 `migrations/00000000_unified_schema_v12.sql`；存量转换脚本
  `scripts/migration/partition_events.sql`；验收脚本 `scripts/migration/verify_events_partitioning.sql`）。
- 约束：`pk_events PRIMARY KEY (event_id)`、`fk_events_room`、自引用
  `fk_events_redacted_by (redacted_by) REFERENCES events(event_id) ON DELETE SET NULL`；
  4 个入向外键全部引用 `events(event_id) ON DELETE CASCADE`：
  - `state_groups`（`fk_state_groups_event`）
  - `event_to_state_groups`（`fk_event_to_state_groups_event`）
  - `state_group_state`（`fk_state_group_state_event`）
  - `event_search`（`fk_event_search_event`）
- 触发器：`trg_event_search_insert` / `trg_event_search_update` 调用 `sync_event_search()`；
  序列 `events_stream_ordering_seq` 绑定 `events.stream_ordering` 默认值；
  `rooms_summaries_mv` 与 `public_room_directory` 依赖 `events`。
- 索引：约 24 个父表索引（时间/房间/流顺序/发送者/类型/内容 GIN/trigram/部分索引等），
  在 HASH 分区下每个分区各有一份本地索引。
- HASH 选型原因（`partition_events.sql` 注释）：`PK(event_id)`、外键与生产侧
  `ON CONFLICT (event_id)` 依赖 `event_id` 全局唯一；HASH 让这些对象逐字不变，
  代价是时间线查询跨 16 分区走 MergeAppend。

---

## 3. S0 设计（仅在触发后执行）

### 3.1 分区键与粒度选择

| 方案 | 优点 | 缺点 | 结论 |
|---|---|---|---|
| `RANGE (origin_server_ts)` | 时间线、归档 cutoff、retention 清理都带时间范围，可分区剪枝；冷数据分区可整分区归档/删除 | `event_id` 单列查询无法剪枝；PK/外键/`ON CONFLICT` 需改复合键 | **推荐（触发后）** |
| `RANGE (stream_ordering)` | 顺序写入局部性好，按流顺序范围可剪枝 | 时间线按 `origin_server_ts` 排序与归档 cutoff 无法剪枝；流顺序与时间可能错位 | 不采用 |
| `HASH (room_id)` | 按房间查询只扫 1 分区 | 时间线仍需跨房间分区聚合；全局时间范围/归档清理全扫；`event_id` 仍不能剪枝 | 不采用 |

**推荐方案**：`PARTITION BY RANGE (origin_server_ts)`，初始按 **UTC 自然月**分区：

- 边界：`FOR VALUES FROM (<month_start_ms>) TO (<next_month_start_ms>)`，边界值用
  毫秒 Unix 时间戳，月份按 UTC 计算；
- 命名：`events_yYYYYmMM`（如 `events_y2026m12`），另建 `events_default`
  `DEFAULT` 分区兜底；
- 粒度调整：先按月；若单月单分区总体积或写入速率经评审超过运维阈值（建议单分区 > 50 GiB
  或单月行数 > 2,000 万），再切换为按周（`events_yYYYYwWW`）；切换粒度需单独评审并重建分区边界；
- 预建策略：迁移时预建从最早 `origin_server_ts` 所在月到「当前月 + 3 个月」的全部分区；
  之后由维护任务（retention lifecycle tick 或独立 cron）每月预建未来 3 个月分区，
  并在默认分区出现行数时告警（默认分区行会阻止剪枝，必须尽快拆出后清空）；
- 冷分区：仅在归档 manifest 为 `deleted` 且该月无未归档行后，才允许 `DETACH`/`DROP`
  空分区；默认不自动删分区，先以手工 runbook 流程执行。

### 3.2 主键与唯一性

- PostgreSQL 分区表的唯一约束/主键必须包含分区键，因此：
  - `pk_events` 改为 `PRIMARY KEY (event_id, origin_server_ts)`；
  - 可额外建 `UNIQUE (event_id, origin_server_ts)`（由 PK 覆盖，无需重复）；
- **代价**：`event_id` 单列全局唯一不再由数据库主键强制；同一 `event_id` 不同
  `origin_server_ts` 可共存。必须增加应用层约束或辅助表（见 3.4）。

### 3.3 入向外键与自引用外键

4 个入向外键当前均为 `FOREIGN KEY (event_id) REFERENCES events(event_id) ON DELETE CASCADE`。
RANGE 分区后父表不存在 `(event_id)` 单列唯一约束，必须二选一：

- **方案 A（推荐）**：子表增加 `origin_server_ts BIGINT NOT NULL`（回填后校验再 NOT NULL），
  外键改为复合外键
  `FOREIGN KEY (event_id, origin_server_ts) REFERENCES events(event_id, origin_server_ts) ON DELETE CASCADE`。
  影响点：
  - `state_groups`：写入/查询在 `synapse-storage/src/state_groups.rs`，需同步写入时间戳；
  - `event_to_state_groups`：`synapse-storage/src/state_groups.rs:232/268` 等 upsert 需带时间戳；
  - `state_group_state`：状态组写入路径需补事件时间戳；
  - `event_search`：表本身已有 `origin_server_ts` 列，触发器 `sync_event_search()` 已写入该列，
    只需迁移外键；注意其 PK 仍为 `(event_id, key)`，触发器 `DELETE ... WHERE event_id = NEW.event_id`
    在子表上可继续按 `event_id` 删除（子表非分区），不依赖 events 剪枝；
  - 子表 PK 可保留原单列/组合（子表不分区，唯一约束不受分区键限制），但 `ON CONFLICT`
    目标若涉及新列需同步调整 INSERT 列表。
- **方案 B（备选，不推荐）**：移除 4 个 DB 外键，改应用层校验 + 定时孤儿清理。风险是
  归档删除 `events` 时不再自动 `CASCADE` 清理派生行，需要新增删除补偿任务，失败模式更多。

自引用外键 `fk_events_redacted_by (redacted_by) REFERENCES events(event_id) ON DELETE SET NULL`：

- 无法原样引用 `(event_id)`；推荐增加 `redacted_by_origin_server_ts BIGINT` 列，改为复合外键
  `(redacted_by, redacted_by_origin_server_ts) REFERENCES events(event_id, origin_server_ts) ON DELETE SET NULL`
  （需确认目标 PostgreSQL 版本对复合 `SET NULL` 的列支持；若版本不支持列级 `SET NULL`，
  则改为 `ON DELETE SET NULL` 全列置空或触发器手动置空 `redacted_by`）；
- redaction 写入路径（`synapse-storage/src/event/redaction.rs`）需查目标事件的
  `origin_server_ts` 一并写入；回填迁移需按 `event_id` 查原表补齐该列。

### 3.4 仅按 `event_id` 的查询路径与 `ON CONFLICT (event_id)`

RANGE 分区下，不带 `origin_server_ts` 谓词的 `WHERE event_id = $1` 会扫描全部分区
（且月分区数量会随历史增长），必须逐一改造。当前基线中的代表性路径：

- 事件基础读写：`synapse-storage/src/event/basic.rs:32`、`event/signature.rs:18/40/97`、
  `event/dag.rs:241`、`event/redaction.rs:118/144`、`event/pagination.rs:210`、
  `event/self_destruct.rs:153`；
- 已读/删除：`synapse-storage/src/room/read_marker.rs:15/73/180/186`、
  `server_notification/repository.rs:774`；
- 归档恢复与清理：`scripts/ops/archive_restore_into_public.sh`、`synapse-storage/src/archive.rs`、
  `synapse-storage/src/retention.rs` 中按房间时间范围的查询天然带 `origin_server_ts`，可剪枝。

缓解选项（S0 必须拍板）：

1. **全局事件定位表** `event_id_registry(event_id TEXT PRIMARY KEY, origin_server_ts BIGINT NOT NULL, room_id TEXT NOT NULL)`：
   写入 `events` 的同事务 upsert（`ON CONFLICT (event_id) DO UPDATE` 维护最新映射），
   按 `event_id` 查询先查映射再带 `origin_server_ts` 查 `events`；归档删除 `events` 时
   保留或按 manifest 清理映射（需与 F2/F3 对齐）；缺点是新增写入放大与一致性维护。
2. **查询路径携带时间**：调用方从上下文/关系表已带 `origin_server_ts`，逐路径改造；
   对无法携带时间的入口保留 fallback 全局扫描或禁用。

`events` 表本身的 `INSERT ... ON CONFLICT (...)` 位置（需改冲突目标为
`(event_id, origin_server_ts)`，或改为不依赖唯一索引的写法）：

- 生产代码：`synapse-storage/src/event/create.rs:71`（`DO NOTHING`）、`event/create.rs:227`
  （power levels `DO UPDATE`）；
- 测试/夹具：`synapse-storage/src/retention.rs:484`、`room/db_tests.rs:760/810`、
  `state_groups/db_tests.rs:33`、`sticky_event/db_tests.rs:69`、`thread/db_tests/mod.rs:89`、
  `tests/integration/mod.rs:915`；
- 运维脚本：`scripts/ops/archive_restore_into_public.sh:493`（NDJSON 已含
  `origin_server_ts`，可改复合目标）；
- 非 `events` 表的 `ON CONFLICT (event_id)`：`event_self_destruct`、`burn_events`、
  `burn_redaction_jobs`、`event_to_state_groups`、`application_service_events`、
  `worker_events` 等目标表未分区，本身可保留；若这些表按 §3.3 方案 A 增加
  `origin_server_ts` 列，则对应 INSERT 列表与冲突目标需同步检查。

### 3.5 触发器、序列、物化视图与索引

- 触发器：`trg_event_search_insert` / `trg_event_search_update` 在父表重建后会传播到分区，
  `sync_event_search()` 逻辑保持；若 `event_search` 外键改复合，函数中 INSERT 的
  `origin_server_ts` 已存在，需确认与 `NEW.origin_server_ts` 一致。
- 序列：`events_stream_ordering_seq` 默认值仍在 `events.stream_ordering` 上，转换时沿用
  `partition_events.sql` 的 `OWNED BY NONE` → `OWNED BY events.stream_ordering` 与 `setval` 逻辑。
- 物化视图：`rooms_summaries_mv` 与下方 `public_room_directory` 在重建 `events` 前需按依赖
  保存定义并 DROP，转换后按依赖顺序重建并回填；`partition_events.sql` 已实现动态收集，可复用。
- 索引：24 个父表索引在 RANGE 分区下会传播到每个叶子分区；需评估：
  - 迁移时分区表/分区不支持父表 `CREATE INDEX CONCURRENTLY`，需在维护窗口建索引，
    或逐分区并发建后 `ATTACH INDEX`；
  - 无时间谓词的部分索引（如 `idx_events_redacts`、`idx_events_redacted_by`、
    GIN/trigram）每个分区各存一份，整体索引体积和 vacuum 成本上升——这与当前
    度量 `f5.vacuum.*` / `f5.events.index_bytes` 一致，是触发前必须复测的指标；
  - `idx_events_sync_covering`、`idx_events_room_time`、`idx_events_not_redacted` 等
    时间线索引在剪枝后可显著减少扫描页数，迁移后需用 §1.3 固定 SQL 重测
    `f5.timeline.scanned_partitions` 与 `execution_ms`。

### 3.6 校验脚本与基线同步

- `scripts/migration/verify_events_partitioning.sql` 当前断言
  `HASH (event_id)`、16 分区、`event_id` 等值查询仅命中 1 个分区；启动 RANGE 迁移时必须
  新增/替换为 RANGE 验收脚本（校验分区策略 `RANGE (origin_server_ts)`、月分区边界、
  默认分区行数=0、`pk_events(event_id, origin_server_ts)`、复合外键、按时间范围查询
  命中预期分区数）。
- `migrations/00000000_unified_schema_v12.sql` 与 `migrations/README.md` 中关于 HASH
  选型的说明需在真正迁移时同步更新；schema 契约测试与 `.sqlx` 缓存需重新生成。
- 本轮**不修改**上述文件与脚本。

---

## 4. 迁移步骤（S1–S3，未来执行）

### S1：前置改造与影子表回填

1. 完成 §3 代码改造（复合主键/外键列、`ON CONFLICT`、`event_id` 查询路径、redaction 时间戳、
   恢复脚本）并先在现有 HASH 表上兼容发布：增加列与 `(event_id, origin_server_ts)` 唯一约束，
   保留 `pk_events(event_id)` 直到切换（旧 `ON CONFLICT (event_id)` 在双写阶段仍可用）。
2. 备份与可恢复性核验：按 [`DB_RESTORE_DRILL.md`](../runbook/DB_RESTORE_DRILL.md) 完成最近备份校验；
   预留至少 2 倍当前 `events` 总体积的磁盘。
3. 建影子表 `events_range_new (...)`：`PARTITION BY RANGE (origin_server_ts)`，预建最早事件月
   至当前月+3 的月分区与 `events_default`；暂不建父表索引与触发器，避免回填放大。
4. 回填：按月份分批 `INSERT INTO events_range_new SELECT ...`（每批一个时间窗并提交，
   避免长事务与 WAL 峰值）；大表回填期间记录每批起止时间、行数、max(stream_ordering)。
   写入切换策略二选一：维护窗口停写（推荐，逻辑简单）；或双写触发器/增量补偿（需评估
   写入延迟与冲突）。
5. 回填后为影子表建索引、外键、触发器并 `ANALYZE`（可先不建指向外部的入向外键，切换后统一建）。

### S2：校验、原子切换与观察

1. 校验：逐月行数对比、抽样 checksum、`(event_id, origin_server_ts)` 唯一性、入向子表
   复合外键孤儿检查、`redacted_by` 可解析性、`events_stream_ordering_seq` 最大值对齐；
   跑新 RANGE 验收脚本；对固定时间线 SQL 比较 `EXPLAIN (ANALYZE, BUFFERS)` 扫描分区数/耗时。
2. 切换（单个事务，`ACCESS EXCLUSIVE` 锁，低峰窗口）：
   - 停止写入或确认双写追平；
   - `ALTER TABLE events RENAME TO events_hash_legacy;`
   - `ALTER TABLE events_range_new RENAME TO events;`
   - 重建入向外键、自引用外键、触发器、物化视图、序列归属与 `setval`；
   - 提交后执行冒烟查询与写入测试；
   - 旧表 `events_hash_legacy` 保留为只读回滚副本，至少观察 1–2 个 retention 周期。
3. 观察：持续跑 `archive_capacity_gate.sh` 与 `archive_observation.sh`，确认
   `f5.timeline.scanned_partitions` 下降、默认分区行数为 0、归档/清理失败数为 0。

### S3：清理旧表与长期维护

1. 观察期通过且业务确认后，`DROP TABLE events_hash_legacy`（释放旧表与旧索引空间）。
2. 启用月分区预建任务（未来 3 个月），监控默认分区行数、单分区体积、
   `f5.vacuum.n_dead_tup` / `autovacuum_count` 与归档周期耗时。
3. 需要在归档后回收空间时，按 manifest `deleted` 与空分区检查流程手工 `DETACH`/`DROP`
   冷分区；不默认自动执行。

### 回滚方案

- **切换前失败**：直接丢弃 `events_range_new` 与临时对象；原 `events` 未改动，零数据损失。
- **切换后未产生新写入**：单事务重命名换回 `events_hash_legacy` 并恢复入向外键/触发器/物化视图。
- **切换后已产生新写入**：优先保留 `events_hash_legacy`，把新表 `events` 中新增/变更的行
  按 `(event_id, origin_server_ts)` 补偿回旧表并校验行数/外键；若新表已发生归档删除，
  旧表可能仍有已归档行，需结合 manifest 与 `archive_restore_into_public.sh`
  （F2 工具）核对或恢复；无法无损回滚时按最近可恢复备份恢复（RPO = 最近备份/归档对象，
  RTO 按恢复演练记录），此风险必须在评审时确认。

---

## 5. 审计结论

- 当前基线已处于 `HASH(event_id)` 16 分区，冷归档默认关闭；在没有生产度量证明
  「1 亿行 / 200 GiB 门槛且归档 1–2 周期后仍劣化」前，RANGE 迁移会引入主键、4 个入向
  外键、自引用外键、`ON CONFLICT`、仅按 `event_id` 查询路径与恢复脚本的大范围改造，
  成本与风险高于收益，因此**本轮不执行迁移**。
- 本轮已完成 F4 实现（默认关闭）与 F5 度量脚本/设计文档交付；F4 的运维度量同样由
  `scripts/ops/archive_capacity_gate.sh` 的 `f4.memberships.*` 输出覆盖。
- 复评入口：先跑 `scripts/ops/archive_capacity_gate.sh`，按 §1.2 逐条核对，再决定是否启动 S0-S3。
