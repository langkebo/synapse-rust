# ARCH-04 `events` 冷归档实现计划（2026-12-15）

> **来源**：`COMPREHENSIVE_AUDIT_2026-10-22.md` 的 ARCH-04 / `REMAINING_PROBLEMS_AND_OPTIMIZATION_2026-10-29.md` 的 P2-3 归档子项。  
> **基线**：`4f8f06061`（工作区 clean）。  
> **状态**：`DONE` —— S1–S7 已全部完成（提交见 §8），恢复演练记录见 `docs/runbook/DB_RESTORE_DRILL.md` §7.5；**默认关闭**，未达容量触发线不启用。
> **范围**：仅覆盖 `events` 的「导出 → 校验 → 分批删除」冷归档；`room_memberships` 不纳入本计划（当前态表，见 §7）。
> **后记（2026-12-15）**：原列为 Phase 6 / 明确不纳入的后续项已全部落地——F1 S3/MinIO 后端（`bce3ae7fc`）、F2 真实库回灌工具（`322336cdc`）、F3 归档管理 HTTP 端点（`728b6026f`）、F4 成员墓碑清理（`d9bd87616`）、F5 容量度量与设计评估（`d9bd87616`，暂不迁移）。下文 §5 / §7 保留为当时计划快照。

---

## 0. 目标与红线

**目标**
1. 在 `retention` 到期删除前，把即将删除的历史消息批量导出到冷存储，保留可恢复副本。
2. 与现有 retention 策略共用同一套 `max_lifetime` 语义与同一条事件筛选谓词，**不产生两套口径**。
3. 任何导出/校验失败都**不删除**原表数据；任务中断可续跑、可幂等重跑。

**红线（验收一票否决）**
- `retention.archive.enabled = false`（默认）时，行为与当前完全一致，零额外查询、零额外写入。
- 删除前必须满足：对象已落盘/上传 + `row_count` / `bytes` / `checksum` 校验通过 + manifest 已置 `exported`。
- 不在本计划内做分区改型（`HASH` → `RANGE`）；不引入动态 SQL；新 SQL 一律 `query_as!` / `query_scalar!` 静态宏并更新 `.sqlx` 缓存。
- 归档只导/删**非状态事件**（`state_key IS NULL`）且排除现有豁免类型，避免破坏状态决议、历史可见性与房间基础元数据。

---

## 1. 触发条件（何时开始做）

满足任一条件才把本计划从 `PROPOSED` 推进到实施：

| 维度 | 建议阈值 |
|---|---|
| `events` 体量 | `pg_total_relation_size('events')` 持续 > **200 GB**，或总行数 > **1 亿** |
| retention 删除耗时 | 单轮 `run_scheduled_cleanups_detailed` 超过维护窗口 / 明显影响 autovacuum 或复制延迟 |
| 合规/审计诉求 | 明确要求“到期删除前保留 X 天可恢复副本” |

当前 dev 库：`events` 约 1,356 行 / 89 MiB，**远未触发**；本计划可作为契约先评审。

---

## 2. 数据结构（Phase 1：Schema）

### 2.1 新增 manifest 表

写入唯一事实来源 `migrations/00000000_unified_schema_v12.sql`（**不要**新建第二份 schema 文件）：

```sql
CREATE TABLE IF NOT EXISTS event_archive_manifests (
    id BIGSERIAL PRIMARY KEY,
    room_id TEXT NOT NULL,
    cutoff_ts BIGINT NOT NULL,
    object_key TEXT NOT NULL,
    format TEXT NOT NULL CHECK (format IN ('ndjson.zst')),
    row_count BIGINT NOT NULL DEFAULT 0 CHECK (row_count >= 0),
    bytes BIGINT NOT NULL DEFAULT 0 CHECK (bytes >= 0),
    checksum TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN ('exporting', 'exported', 'deleting', 'deleted', 'failed')),
    started_ts BIGINT NOT NULL,
    completed_ts BIGINT,
    error_message TEXT
);

CREATE INDEX IF NOT EXISTS idx_event_archive_manifests_status
    ON event_archive_manifests (status, started_ts);

CREATE INDEX IF NOT EXISTS idx_event_archive_manifests_room
    ON event_archive_manifests (room_id, cutoff_ts DESC);

-- 同一房间同时只允许一个未完成 manifest（防并发重复导出/重复删除）
CREATE UNIQUE INDEX IF NOT EXISTS uq_event_archive_manifests_active_room
    ON event_archive_manifests (room_id)
    WHERE status IN ('exporting', 'exported', 'deleting');
```

### 2.2 兼容性检查清单

- 新增表会被 `synapse-storage/src/baseline_tables.rs` 的 `include_str!` 自动解析：
  - 确认 `schema_health_check` / `database_integrity_tests` 中基于 `baseline_table_count()` 的断言仍通过（不手抄表数量）。
  - `BASELINE_PARTITION_CHILD_TABLES` 不变（manifest 是普通表，不是分区）。
  - 时间戳列统一 `*_ts`（毫秒），通过 `check_schema_timestamp_convention.py`。
- `migrations/INDEXES.md` 若由脚本派生，按仓库既有流程同步；否则无需手改。
- 所有新索引走 `CREATE INDEX IF NOT EXISTS`，与基线风格一致。

---

## 3. 配置（Phase 1：Config）

扩展 `synapse-common/src/config/retention.rs` 的 `RetentionConfig`，新增嵌套配置：

```rust
#[derive(Debug, Clone, Deserialize)]
pub struct ArchiveConfig {
    /// 默认关闭；关闭时 retention 行为与现状完全一致
    #[serde(default)]
    pub enabled: bool,
    /// 只统计候选行数/字节，不导出、不删除
    #[serde(default = "default_archive_dry_run")]
    pub dry_run: bool,
    /// 每批导出行数（默认 5_000）
    #[serde(default = "default_archive_batch_size")]
    pub batch_size: usize,
    /// 本地目录后端根路径（S3 后端见 Phase 6）
    #[serde(default = "default_archive_local_dir")]
    pub local_dir: String,
    /// 单轮回合最多处理的房间数（默认 10）
    #[serde(default = "default_archive_max_rooms_per_cycle")]
    pub max_rooms_per_cycle: usize,
}
```

- `RetentionConfig` 增加 `#[serde(default)] pub archive: ArchiveConfig`，同步 `Default` 与 `test_retention_config_default`。
- 其余字段默认值：`dry_run = true`（显式关闭才真正导出/删除）、`batch_size = 5000`、`local_dir = "./data/event-archive"`、`max_rooms_per_cycle = 10`。
- 配置序列化回归：`homeserver.yaml` 示例 / 部署配置如需暴露，保持注释与默认值一致；若进入上游配置映射表则同步 `docs/audit/CONFIG_MAPPING.md`（如果该文件存在对应条目）。

---

## 4. 存储层（Phase 2：Storage）

### 4.1 文件落点

- 新增 `synapse-storage/src/archive.rs`（对外类型与 manifest API）与 `synapse-storage/src/archive/db_tests.rs`（真库测试）。
- `synapse-storage/src/lib.rs` 注册 `pub mod archive;`。
- 每个文件控制在 600 行以内（行数棘轮）；如超限按目录模块拆分，不新增基线豁免。
- 所有 SQL 使用 `query_as!` / `query_scalar!` 静态宏，生成后更新 `.sqlx/` 缓存与 `docs/audit/SQLX_STATICIZATION_PLAN_2026-09-23.md` 的 `SQLX_CACHE_ENTRIES`。

### 4.2 `EventArchiveStorage` API

```rust
pub struct EventArchiveStorage { pool: Arc<PgPool> }

pub struct ArchiveManifest { /* 对应表字段 */ }

impl EventArchiveStorage {
    pub async fn active_manifest_for_room(&self, room_id: &str) -> Result<Option<ArchiveManifest>, sqlx::Error>;
    pub async fn start_manifest(&self, room_id: &str, cutoff_ts: i64, object_key: &str,
                                format: &str, now_ts: i64) -> Result<ArchiveManifest, sqlx::Error>;
    pub async fn pending_manifests(&self, limit: i64) -> Result<Vec<ArchiveManifest>, sqlx::Error>;
    pub async fn mark_exported(&self, id: i64, row_count: i64, bytes: i64,
                               checksum: &str, now_ts: i64) -> Result<(), sqlx::Error>;
    pub async fn mark_deleting(&self, id: i64) -> Result<(), sqlx::Error>;
    pub async fn mark_deleted(&self, id: i64, now_ts: i64) -> Result<(), sqlx::Error>;
    pub async fn mark_failed(&self, id: i64, error: &str) -> Result<(), sqlx::Error>;
    /// 按与 retention 完全一致的谓词取一批待归档行（只读）
    pub async fn fetch_archive_batch(&self, room_id: &str, cutoff_ts: i64,
                                     after_ts: i64, after_event_id: &str, limit: i64)
        -> Result<Vec<ArchiveEventRow>, sqlx::Error>;
    /// 按与 retention 完全一致的谓词分批删除已归档行，并调 mark_vanished_for_events
    pub async fn delete_archived_events_before(&self, room_id: &str, cutoff_ts: i64)
        -> Result<i64, sqlx::Error>;
}
```

### 4.3 筛选谓词（必须与 `delete_local_messages_before` 逐条一致）

参照 `synapse-storage/src/retention.rs` 现有删除谓词：

```sql
room_id = $1
AND origin_server_ts < $2
AND event_type NOT IN ('m.room.create', 'm.room.power_levels', 'm.room.join_rules', 'm.room.history_visibility')
AND state_key IS NULL
```

- 建议把上述豁免类型列表提为 `pub(crate) const RETENTION_EXEMPT_EVENT_TYPES: &[&str]`，但 `query_as!` 宏要求 SQL 字面量：两处 SQL 仍写字面量，并**用真库测试断言两条查询选出的 `event_id` 集合一致**（防口径漂移）。
- 导出游标使用 `(origin_server_ts, event_id)` 保证稳定分页：本批末行的 `(ts, id)` 作为下批起点。
- 导出字段至少包含：`event_id`、`room_id`、`sender`、`event_type`、`state_key`、`content`、`origin_server_ts`、`unsigned`、`redacts`（若表有）等原样行；**不导出**关联的 `state_group_state` / `event_search` 等派生数据（恢复边界见 §5.5）。
- 删除阶段直接复用现有 `prune_in_batches(PRUNE_BATCH_SIZE, ...)` 与 `mark_vanished_for_events` 逻辑（可与 `retention.rs` 共用内部函数，避免复制粘贴）。

### 4.4 manifest 状态机（SQL 级约束）

- 允许迁移：`exporting → exported | failed`；`exported → deleting | failed`；`deleting → deleted | failed`。
- `mark_*` 用带 `WHERE id = $1 AND status = $2` 的条件更新，返回受影响行数；非法迁移返回 `sqlx::Error::Protocol`（fail-closed），不静默成功。
- `start_manifest` 冲突（同一房间已有活跃 manifest）通过唯一索引报错，调用方转为跳过并记日志。

---

## 5. 服务编排（Phase 3：Service）

### 5.1 文件落点

- 新增 `synapse-services/src/event_archive_service.rs`（编排 + 状态机 + 指标）；对象存储抽象与本地实现放 `synapse-services/src/event_archive_service/sink.rs`，避免单文件超 600 行。
- 在 `synapse-services/src/lib.rs` 注册 `pub mod event_archive_service;`。
- 服务由 `synapse-services/src/wiring/admin.rs` 构造并挂在 `AdminModules`（或紧邻 `retention_service` 的可选字段），避免在 `startup_tasks` 里直接 new。

### 5.2 冷存储接缝

```rust
pub trait ArchiveSink: Send + Sync {
    /// 写入对象并返回 (bytes, sha256)
    async fn put(&self, key: &str, body: &[u8]) -> Result<ArchiveSinkReceipt, ArchiveError>;
    async fn get(&self, key: &str) -> Result<Vec<u8>, ArchiveError>;
}
```

- Phase 3 先实现 `LocalDirSink`：`{local_dir}/{room_id}/{cutoff_ts}-{manifest_id}.ndjson.zst`，写入走「临时文件 + fsync + rename」的原子替换；校验读取同一路径。
- S3/MinIO 后端作为 Phase 6 独立提交实现同一 trait，不改编排层。

### 5.3 单房间流程（`archive_room`）

1. 读取 `get_effective_policy(room_id)`；`max_lifetime` 为 `None` 则跳过。
2. 计算 `cutoff_ts = now_ts - max_lifetime`（与 retention service 抽共享 helper，确保同一公式）。
3. `dry_run = true`：仅统计满足谓词的行数/估算字节并打点日志，**不写 manifest、不导出、不删除**，返回。
4. 检查 `active_manifest_for_room`：若有未完成 manifest，跳过（下一轮续跑）。
5. `start_manifest` → 状态 `exporting`。
6. 分页 `fetch_archive_batch`（每批 `batch_size`），逐行序列化为 NDJSON，压缩 zstd 写入 sink 临时文件；累计 `row_count`、`bytes`、增量计算 sha256。
7. 落盘后回读/校验：对象存在、字节数一致、重新流式读一遍 sha256 与写入值一致（或等价的对象校验），然后 `mark_exported`；任一步失败 → `mark_failed`，**不删除**。
8. `mark_deleting` → `delete_archived_events_before(room_id, cutoff_ts)`（内部复用 `prune_in_batches`）；删除期间不中断状态更新。
9. 删除成功后 `mark_deleted(completed_ts = now)`；删除失败 → `mark_failed`（保留已导出的对象与 manifest 供人工续跑/排查，下次 `pending_manifests` 可继续删）。
10. 若导出 0 行：不创建对象也可直接 `mark_deleted`（或创建空对象走完整校验，二选一并写进测试固定语义）。

### 5.4 一轮调度（`run_archive_cycle`）

- 入口签名与现有 retention 风格对齐：`run_archive_cycle(&self, config: &RetentionConfig) -> ArchiveCycleSummary`（含 `dry_run`、`processed_rooms`、`exported_rows`、`deleted_rows`、`failed_rooms`）。
- 流程：`retention_service.get_rooms_with_policies()` → 过滤 `max_lifetime.is_some()` → 优先处理 `pending_manifests`（续跑）→ 再按 `max_rooms_per_cycle` 新开房间 → 每房间串行，避免同一房间并发。
- 失败隔离：单房间错误记 `warn!` + 指标 + 计入 `failed_rooms`，不中断其余房间；DB 连接错误等全局错误返回 `Err` 由调用方记录。
- 写归属：本任务只做归档与删除，不写 room DAG，不需要事件写流门；但只应在**单写者/后台任务归属**实例运行（与现有 retention/lifecycle 清理保持相同的部署约束）。

### 5.5 接线（`src/server/startup_tasks.rs`）

- 现有 retention tick（[startup_tasks.rs](../../src/server/startup_tasks.rs) 中 `retention_service.run_data_lifecycle_cycle...` 分支）：
  - `retention.archive.enabled == false`：保持现有路径**完全不变**。
  - `retention.archive.enabled == true`：在 `run_data_lifecycle_cycle` 内先对带策略房间执行归档流程（导出→校验→删除），并让 `run_scheduled_cleanups_detailed` 对该批到期事件不再重复删除（或归档删除后它们自然为空，二者任选其一，但需用测试固定“只删除一次、计数不重复”）。
- 增加 `ArchiveCycleSummary` 日志字段与指标打点，沿用仓库现有 metrics 注册方式。
- 指标命名建议：
  - `event_archive_runs_total`
  - `event_archive_exported_rows_total`
  - `event_archive_exported_bytes_total`
  - `event_archive_deleted_rows_total`
  - `event_archive_failures_total`
  - `event_archive_pending_manifests`（gauge）
  - `event_archive_lag_seconds`（最老 pending manifest 等待时长）

### 5.6 恢复边界（写进文档与 runbook）

- 归档只保证恢复**消息事件行**（可还原 `events` 表内容）；`state_group_state`、`event_search`、`event_relations` 等派生表不随归档导出，恢复后需重建/接受搜索结果缺失。
- 恢复演练目标：解压 NDJSON，校验行数与 sha256，导入临时 schema 的 `events` 表，能按 `room_id` 查到历史消息；不要求在线房间可写回。

---

## 6. 测试清单（Phase 4）

### 6.1 单元测试

- `synapse-common`：`ArchiveConfig` 默认值、反序列化缺省字段、`RetentionConfig` 旧 YAML 兼容（不写 `archive` 也能加载且 `enabled=false`）。
- `synapse-services`：状态机非法迁移被拒；`dry_run` 零写；对象校验失败不删除；单房间失败不影响其他房间。

### 6.2 真库测试（`archive/db_tests.rs` + 服务级 fake sink）

命令模板：

```bash
TEST_DATABASE_URL="postgresql://synapse:synapse@127.0.0.1:55432/synapse_test" \
TEST_ISOLATED_SCHEMAS=1 cargo test -p synapse-storage --features test-utils archive -- --nocapture
```

必须覆盖：
1. **谓词等价**：同一房间/截止时间下，`fetch_archive_batch` 选出的 `event_id` 集合与 `delete_local_messages_before` 实际删除集合完全一致。
2. **豁免类型**：`m.room.create` / `power_levels` / `join_rules` / `history_visibility` 与所有 `state_key IS NOT NULL` 行永不进入导出与删除。
3. **成功路径**：写入 N 行 → 导出对象行数/字节/sha256 对上 → 删除后原表剩余行正确、manifest 为 `deleted`、`mark_vanished_for_events` 调度行被标记。
4. **失败不删**：注入 sink `put` 失败、校验失败、DB 更新失败，分别断言 `events` 行数不变、manifest 停 `failed`/`exporting`。
5. **中断续跑**：导出一半中断 → 下一轮从不完整 manifest 继续（不重复导出同一批）；删除一半中断 → 下一轮续删，最终不丢不重。
6. **并发互斥**：同房间同时只允许一个活跃 manifest（唯一索引返回错误，第二调用方跳过）。
7. **0 行路径**：无到期行不产生悬空 manifest；重复执行幂等。
8. **关闭态零影响**：`enabled=false` 跑 `run_data_lifecycle_cycle`，既有 retention 行为与计数不变（回归现有 retention 测试）。

### 6.3 既有测试回归

```bash
cargo test --locked --test integration --features "test-utils,privacy-ext,voice-extended,voip-tracking,beacons,server-notifications" \
  api_room_retention_tests -- --nocapture
```

并跑 `cargo clippy --workspace --all-targets -- -D warnings`（或仓库 preflight 内同款命令）。

---

## 7. 明确不纳入本计划

- **`room_memberships` 归档**：当前态表（`UNIQUE (room_id, user_id)`，对 `rooms` / `users` 均 `ON DELETE CASCADE`），没有历史行可冷存；如后续要瘦身，另立方案（移走到 `room_memberships_archive` 或按 `updated_ts` 清理 `leave/ban` 行）。
- **RANGE 分区改型**：仅在 §1 容量触发后单独立项。
- **HTTP 管理端点**：首期只做后台任务与配置文件，不暴露 admin API；如需手工触发，先通过 restart/配置开关验证。（后记：已由 F3 实现，HTTP 触发默认关闭。）
- **S3/MinIO 后端**：Phase 6 单独提交，首期只实现 `LocalDirSink`。（后记：已由 F1 实现。）

---

## 8. 落地顺序与命令（逐提交）

| 步骤 | 内容 | 验证 |
|---|---|---|
| S1 ✅ | Schema：manifest 表 + 索引写入 baseline；补齐文档/基线断言影响 | `cargo test -p synapse-storage schema_health_check`、`tests/unit/migration_consistency_tests` |
| S2 ✅ | Config：`ArchiveConfig` + 默认关闭 + 配置单测 | `cargo test -p synapse-common retention` |
| S3 ✅ | Storage：`archive.rs` + `db_tests.rs`，`query_as!` 静态宏 | 生成 `.sqlx` 缓存；真库 storage 测试全绿 |
| S4 ✅ | Service：`event_archive_service.rs` + `LocalDirSink` + `run_archive_cycle`（未接线） | 单测 + 服务级 fake/local sink 测试（`98fabfb43`） |
| S5 ✅ | 接线：`startup_tasks.rs` + 指标 + 日志；`enabled=false` 路径不变 | `api_room_retention_tests` + 既有 retention 单测全绿（`464ed7248`） |
| S6 ✅ | 文档与门禁：更新 living audit ARCH-04/P2-3 状态、runbook、`SQLX_STATICIZATION_PLAN` 计数；如新增 `.rs` 则按暂存区真值同步 `TESTING.md` / `docs/synapse-rust-vs-synapse-comparison.md` / `COMPREHENSIVE_AUDIT_2026-10-22.md` | `bash scripts/quality/preflight.sh` 通过 |
| S7 ✅ | 恢复演练脚本 + 演练记录（本地目录后端，单房间样例） | 能从归档对象恢复全部导出消息；写入 runbook（`scripts/ops/archive_restore_drill.sh`，记录见 runbook §7.5） |

提交要求沿用仓库约束：逐路径 `git add`（禁用 `git add -A`）、中文提交信息、每次提交前 `bash scripts/quality/preflight.sh`、SQLx 新查询先跑 `scripts/ci/sqlx_prepare.sh` 并还原无关污染缓存文件。

---

## 9. 上线与回滚

1. **默认态**：`retention.archive.enabled=false` 部署，先只观察容量指标/告警，不启用任务。
2. **演练态**：`enabled=true` + `dry_run=true`，在测试库/预发跑若干轮，核对候选行数与耗时。
3. **本地后端灰度**：`dry_run=false` + `local_dir`，限定小房间/低 `max_rooms_per_cycle`，核对 manifest、对象校验、删除计数与日志。
4. **对象存储灰度**：切换到 S3 后端（Phase 6）后先单房间验证恢复演练，再放开。
5. **回滚**：将 `enabled` 置回 `false` 即回到原 retention 直删路径；无需回滚 schema，`event_archive_manifests` 残留行只用于排查，不影响任何读路径。已导出对象按存储侧生命周期策略保留/清理。

---

## 10. 完成定义（DoD）

- [x] 默认关闭时零行为变化，既有 retention 回归与 `preflight.sh` 全绿。
- [x] 导出、校验、删除三段均有失败注入测试，证明“失败不删”。
- [x] 中断续跑、重复执行、并发同房间互斥测试通过。
- [x] 归档筛选谓词与 retention 删除谓词由真库测试锁死一致。
- [x] 恢复演练可从归档恢复单房间全部导出消息并校验 sha256（S7）。
- [x] 指标、日志、runbook、审计文档（ARCH-04 / P2-3）状态同步更新。
- [x] 新增 `.rs` 文件均 ≤600 行、新 SQL 全部静态宏且 `.sqlx` 缓存与计数文档同步。
