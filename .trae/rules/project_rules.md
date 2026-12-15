# synapse-rust 项目规则

> 版本: v3.2.0
> 更新日期: 2026-12-15
> 定位: 本文件是**开发者/AI 编码时的操作手册**——每条规则都带判据与门禁命令，
> 能被 CI 或本地脚本证伪。架构叙事、协议口径与历史决策的**唯一来源**是
> `AGENTS.md`、`TESTING.md`、`docs/synapse-rust/` 下的契约文档；本文件只做
> 「照做就行」的收敛，不复述它们的论证过程。
> 变更摘要见 §23。

---

## 零、如何使用本文件

### 0.1 规则等级

| 标记 | 含义 | 违反后果 |
|---|---|---|
| **MUST** | 硬性约束，违反即为缺陷 | 对应门禁必红；无门禁覆盖时由 review 阻断 |
| **MUST NOT** | 禁止项 | 同上 |
| **SHOULD** | 默认做法，偏离需在 PR 描述里写明理由 | review 阻断 |
| **MAY** | 可选 | — |

### 0.2 「判据」栏的读法

每条规则后面给出的命令都是**可执行、可复现**的。命令一律放在代码块里，避免与
路径引用混淆。看到 `scripts/` 下的脚本时，直接运行即可，**不要凭记忆重写等价命令**：

- 同一判据出现第二份实现即视为缺陷（见 §9.6 反冗余铁律）。
- 门禁脚本报红时，先读脚本头部注释里写的「为什么存在」，再决定改代码还是改文档。

### 0.3 事实的唯一权威（冲突时的优先级）

| 事实 | 唯一权威 | 本文件的角色 |
|---|---|---|
| 代码规模、测试文件数、索引数 | `scripts/ci/check_doc_metrics.py` 现算 | 只引用脚本，不手抄 |
| 版本号 | 根 `Cargo.toml` 的 `[workspace.package].version` | 引用，不复制 |
| 工具链版本 | `rust-toolchain.toml` | 引用，不复制 |
| SQL 静态化细则 | `AGENTS.md` §SQLx 静态化规则 R1–R13 | 摘要 + 门禁命令 |
| 架构与分层 | `AGENTS.md` §High-level architecture | 职责矩阵 + 强制边界 |
| 测试判定 | `TESTING.md` | 命令 + 常见假绿 |
| 上游对齐基线 | `docs/synapse-rust/API_COVERAGE_REPORT.md` 头部 | 流程，不抄版本数值 |
| 路由契约差异 | `docs/synapse-rust/ROUTE_CONTRACT.md` | 登记要求 |
| MSC 语义 | `docs/synapse-rust/MSC_SEMANTICS.md` | 开关与台账要求 |
| 反冗余铁律与项目状态 | `AGENTS.md` §项目状态与反冗余铁律（1–12） | 摘要 + 操作判据 |
| 门禁与基线清单 | `docs/quality/BASELINE_INVENTORY.md` | 只引用「消费者 + 方向」，不复制清单 |
| 技术债与未收口事项 | `docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md`（living audit） | 只要求登记，不复制条目 |

**MUST**：发现上述文档与本文件冲突时，以权威文档为准并**在同一次提交里**修正本文件
中被推翻的那一句；不允许留下两份互相矛盾的口径。

---

## 一、项目概述

### 1.1 项目信息

| 项目 | 信息 |
|---|---|
| 项目名称 | synapse-rust |
| 项目类型 | Matrix homeserver（Rust 实现），兼容 Synapse (Python) 的 Client/Federation API |
| 主要语言 | Rust，Edition 2021，MSRV 由 `rust-toolchain.toml` 与 `Cargo.toml` 的 `rust-version` 共同约束 |
| 数据库 | PostgreSQL（唯一持久化真相源） |
| 缓存/队列 | Redis（缓存、跨进程任务队列） |
| 当前包版本 | v6.3.0（唯一源：`Cargo.toml` 的 `[workspace.package].version`） |
| 当前 DB 基线 | v12（唯一源：`migrations/` 下的基线文件名） |
| 代码规模 | **不手抄**，现算：`python3 scripts/ci/check_doc_metrics.py --print` |

包版本与 DB 基线版本是**两条独立的版本线**，不得互相推导：CHANGELOG 里必须分别写清
「包版本」与「schema 基线版本」（口径见 `CHANGELOG.md` 头部）。

### 1.2 核心技术栈

| 技术 | 用途 | 约束 |
|---|---|---|
| Rust | 主要语言 | 版本只看 `rust-toolchain.toml`；**MUST NOT** 在文档里手抄 rustc 小版本 |
| Axum + Tower | HTTP 层与中间件 | 路由必须登记进 ledger（§10） |
| sqlx | PostgreSQL 访问 | 编译期校验（§4），`SQLX_OFFLINE=true` 由 `.cargo/config.toml` 固定 |
| Redis | 缓存 / 任务队列 | 生产后台任务只走 `RedisTaskQueue`（§8.8） |
| Argon2 | 密码哈希 | 成本参数可配，禁止硬编码明文口令（§14.1） |
| tokio | 异步运行时 | 默认 multi-thread，**不要**在业务代码里自建 runtime |

### 1.3 Workspace 结构与职责边界

本项目是 **Cargo workspace**：9 个成员 crate + 1 个 thin binary 根 crate。
**不存在** `src/services/`、`src/storage/`、`src/web/routes/` 这类目录——它们分别属于
`synapse-services`、`synapse-storage`、`synapse-web`。

```
synapse-rust/                          # workspace 根（thin binary + 组装层）
├── Cargo.toml                         # [workspace] members / workspace.dependencies / lints
├── rust-toolchain.toml                # 工具链唯一源
├── migrations/                        # 数据库迁移（单基线）
│   ├── 00000000_unified_schema_v12.sql # 唯一迁移文件（统一基线，add-only）
│   ├── INDEXES.md                     # 索引清单（受 doc-metrics 门禁约束）
│   └── README.md                      # 迁移机制说明
├── src/                               # 根 crate：二进制入口 + 装配（薄）
│   ├── bin/                           # main / worker / healthcheck / 迁移工具
│   ├── server/                        # router、services 装配、telemetry、database
│   ├── worker/                        # 工作进程支持
│   └── tasks/、common/、storage/      # 薄转发层（只 re-export，§9.5）
├── synapse-common/                    # config、error、事件/PDU 模型、时间与校验、task_queue
├── synapse-cache/                     # 本地/远程缓存、失效、熔断
├── synapse-storage/                   # 数据访问层（event/room/user/membership/media/…）
├── synapse-e2ee/                      # 端到端加密：olm/megolm、backup、cross_signing、to_device、ssss
├── synapse-federation/                # 联邦：client、signing、server_acl、device_sync、edu
├── synapse-services/                  # 业务逻辑层 + ServiceContainer（container.rs）
├── synapse-web/                       # HTTP 层：routes/、middleware/、federation/
├── synapse-test-utils/                # 测试基建（EnvGuard、env_lock、IsolatedTestPool 联动）
├── synapse-alert-handler/             # Alertmanager webhook 接收器（publish = false）
├── tests/                             # 测试文件
│   ├── unit/                          # 单元测试（约 139 个文件）
│   ├── integration/                   # 集成测试（约 186 个文件）
│   ├── e2e/                           # E2E 测试（3 个文件）
│   ├── performance/                   # 性能测试（5 个文件）
│   └── common/                        # 共享测试夹具（http_mock、snapshots 等）
├── docker/                            # Dockerfile、compose、db_migrate.sh、entrypoint.sh
├── scripts/                           # ci/、quality/、contract/、api_test/、test/
├── benches/                           # Criterion 基准
├── monitoring/                        # Prometheus 配置与告警规则
└── docs/                              # 文档（契约、审计、性能基线）
```

> 上面两处「约 N 个文件」被 `scripts/ci/check_doc_metrics.py` 的正则锚定：
> 数字只能由 `--print` 粘贴，**改文案不改数字**同样会红（正则不匹配也判 FAIL）。

### 1.4 依赖方向

```
synapse-web ──▶ synapse-services ──▶ synapse-storage ──▶ synapse-common
     │                 │                   │
     └──▶ synapse-cache└──▶ synapse-e2ee ───┘
                │             ▲
                └──▶ synapse-federation ──┘
```

**MUST**：
- 依赖只能沿箭头方向；`synapse-common` **MUST NOT** 依赖任何上层 crate。
- 编译期 feature 只用于**模块裁剪**（`default` / `core-private-chat` / `privacy-ext` /
  `all-extensions`），**MUST NOT** 用 feature 表达运行时开关；运行时开关走配置（§11.4）。
- 新增 crate 前先问「能否并入已有 crate」；能并入就不新建（§9.6）。

判据：

```bash
python3 scripts/ci/check_feature_matrix.py
python3 scripts/ci/check_feature_arg_consistency.py
cargo metadata --locked --no-deps >/dev/null && echo "workspace 图可解析"
```

---

## 二、数据库字段与类型规范

### 2.1 通用命名规则

| 规则 | 说明 | 示例 |
|---|---|---|
| snake_case | 全小写 + 下划线 | `user_id`、`created_ts` |
| 避免自造缩写 | 只允许广泛认知的缩写 | `access_token` 而非 `acc_tok` |
| 布尔字段 `is_` / `has_` 前缀 | 明确表达布尔 | `is_revoked`、`is_admin`、`is_enabled` |
| 必填时间戳 `_ts` 后缀 | 毫秒级 BIGINT，NOT NULL | `created_ts`、`last_used_ts` |
| 可选时间戳 `_at` 后缀 | 可为空的毫秒级时间戳 | `expires_at`、`revoked_at` |
| 外键列 = 引用表主键名 | 不另起名 | `events.event_id`、`rooms.room_id` |
| 索引 `idx_<表>_<列…>` | 多列按查询选择性排序 | `idx_events_room_id_origin_server_ts` |

### 2.2 时间字段规范

**这一节的编号被 `scripts/ci/check_schema_timestamp_convention.py` 与
`scripts/ci/schema_timestamp_baseline` 的注释引用（§2.2），重排章节时 MUST 保持不变。**

| 字段类型 | 后缀 | 数据类型 | 可空性 | 说明 |
|---|---|---|---|---|
| 创建时间 | `created_ts` | BIGINT | NOT NULL | 毫秒级 |
| 更新时间 | `updated_ts` | BIGINT | `NOT NULL DEFAULT`（已统一） | 基线已收敛为 `NOT NULL DEFAULT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT`；计数由棘轮冻结（只许朝 NOT NULL 方向变，当前值见 `scripts/ci/schema_timestamp_baseline`）。选 NOT NULL 必须带 DEFAULT，否则每条 `INSERT` 都要自己写 |
| 过期时间 | `expires_at` | BIGINT | NULLABLE | 毫秒级 |
| 撤销时间 | `revoked_at` | BIGINT | NULLABLE | 毫秒级 |
| 最后使用 | `last_used_ts` | BIGINT | NULLABLE | 毫秒级 |
| 最后活跃 | `last_seen_ts` | BIGINT | NULLABLE | 毫秒级 |
| 添加时间 | `added_ts` | BIGINT | NOT NULL | 毫秒级 |
| 验证时间 | `validated_at` | BIGINT | NULLABLE | 毫秒级 |

**MUST**：
- 时间一律存 **毫秒级 BIGINT**，**MUST NOT** 使用 `TIMESTAMP` / `TIMESTAMPTZ` 列
  （跨语言序列化与客户端 DTO 的口径统一在前者）。
- 默认值只能用 `clock_timestamp()`；**MUST NOT** 用 `now()` 给"行内实际写入时刻"赋值
  （`now()` 是事务开始时间，长事务里会给出偏早的时间）。
- 新增时间列必须在**同一提交**里更新 `scripts/ci/schema_timestamp_baseline` 并跑门禁。

判据：

```bash
python3 scripts/ci/check_schema_timestamp_convention.py
python3 scripts/ci/check_ts_order_tiebreak.py
```

### 2.3 禁止使用的字段

| 禁止字段 | 替代字段 | 原因 |
|---|---|---|
| `invalidated` | `is_revoked` | 语义重复 |
| `invalidated_ts` | `revoked_at` | 命名不一致 |
| `created_at` | `created_ts` | 统一 `_ts` 后缀 |
| `updated_at` | `updated_ts` | 统一 `_ts` 后缀 |
| `expires_ts` | `expires_at` | 可选时间戳用 `_at` |
| `revoked_ts` | `revoked_at` | 可选时间戳用 `_at` |
| `enabled` | `is_enabled` | 布尔需要 `is_` 前缀 |
| `data` / `info` / `value` | 具体语义名 | 无语义的列名会吸引"什么都往里塞" |
| `metadata`（无固定 schema） | 明确列 或 `jsonb` + 注释写明结构 | 同上 |

### 2.4 PostgreSQL ↔ Rust 类型映射

| PostgreSQL | Rust | 约束 |
|---|---|---|
| `TEXT` / `VARCHAR` | `String` | 列可空 → `Option<String>` |
| `BIGINT` | `i64` | 时间戳、计数；`LIMIT` 参数见 §4.4 |
| `INTEGER` | `i32` | 新列优先 `BIGINT`（避免未来的扩容迁移） |
| `BOOLEAN` | `bool` | 列必须 NOT NULL DEFAULT |
| `JSONB` | `serde_json::Value` 或强类型 struct | 能强类型就**不要**用 `Value` |
| `BYTEA` | `Vec<u8>` | 大对象禁止入库（走媒体表 + 对象存储） |
| `TEXT[]` | `Vec<String>` | 宏下不支持 `Vec<Option<T>>`（§4.5） |
| `NUMERIC` | 不建议 | 金额/配额用 `BIGINT` 存最小单位 |

**MUST**：Rust 侧 DTO 的字段名与列名**同义**；需要改名时用显式列别名，不得依赖
`#[sqlx(rename)]`（`query_as!` 不识别它，见 §4.4）。

### 2.5 主键与标识符

| 对象 | 规则 |
|---|---|
| 事件表主键 | `event_id`（`TEXT`，Matrix 事件 ID） |
| 房间成员 | 复合主键 `(room_id, user_id)` |
| 计数/统计表 | 单列 `BIGINT` 自增或业务键，禁止无主键表 |
| 外部标识 | 一律存 Matrix ID 原文（`@user:server`），**MUST NOT** 另造内部 hash 替代 |

**MUST NOT** 使用 `SERIAL`；统一 `BIGINT GENERATED ... AS IDENTITY` 或业务主键。

---

## 三、Schema 设计与索引

### 3.1 单一真相源

`migrations/00000000_unified_schema_v12.sql` 是**唯一**的 schema 真相源。
**MUST NOT** 另外维护一份 DDL 副本（`docs/` 里的示例 DDL 只允许是片段，且必须注明
「以基线 SQL 为准」）。

**MUST**：新增表/列/索引一律**原地追加**到该基线里（add-only，见 §5.1），
并按 §5.4 的连带清单更新指纹与守卫。

### 3.2 索引判据

新增索引前 MUST 能回答三个问题，并写进 PR 描述：

1. **谁的查询需要它**？给出至少一条真实调用路径（`synapse-storage` 里的函数名）。
2. **为什么现有索引不够**？列出 `EXPLAIN (ANALYZE, BUFFERS)` 的对比结果。
3. **写放大是否可接受**？该表是热写表（`events`、`room_memberships`、
   `device_inbox`）时必须说明。

| 场景 | 规则 |
|---|---|
| 命名 | `idx_<表>_<列…>`，多列按**等值 → 范围**顺序排列 |
| 唯一性 | 业务上唯一就必须建 UNIQUE 索引，不能只靠应用层查重 |
| 建索引语句 | 一律 `CREATE INDEX IF NOT EXISTS`（幂等）；分区表见 §3.3 |
| 部分索引 | 只服务热路径子集时用 `WHERE` 收窄，并在 `INDEXES.md` 写明条件 |
| 表达式索引 | 必须与查询里的表达式**逐字一致**，否则不会被命中 |

**MUST NOT**：为「以后可能查」建索引；删除无查询引用的索引（属于死代码，§9.6）。

### 3.3 分区表约束

`events` 表按 `PARTITION BY HASH (event_id)` 分 16 区。

**MUST**：
- 父表上的索引会自动下推到分区，**MUST NOT** 在每个分区上重复建同名索引。
- 分区表**不支持** `CREATE INDEX CONCURRENTLY`；需要在线建索引时改为
  「停写窗口内建索引」或「先建新索引再切换查询」，并在 PR 里写明选择。
- 分区键一旦确定不可原地更改，新增分区键需求按新表 + 回填处理。

### 3.4 重复索引禁令

历史上已删除过一批与主键/唯一约束重复的索引（删除记录见 `migrations/INDEXES.md`）；
**MUST NOT** 重新引入。
主键/UNIQUE 约束已提供 B-tree，额外建同列索引只增加写放大。

判据（索引清单由基线 SQL 现算，`INDEXES.md` 只登记"为什么"）：

```bash
python3 scripts/ci/check_doc_metrics.py          # BASELINE_INDEXES vs INDEXES_DOC_ROWS
python3 scripts/check_baseline_consolidation.py
```

### 3.5 Schema 契约门禁

```bash
python3 scripts/check_schema_contract_coverage.py
python3 scripts/check_schema_table_coverage.py
python3 scripts/check_schema_blind_guards.py
python3 scripts/check_migration_consistency.py
```

这四个脚本分别回答：每个契约用例是否有对应的 schema 断言、每张表是否被测试覆盖、
守卫本身是否可能空转、迁移与基线是否一致。**报红时先修实现，不要下调覆盖要求**。

---

## 四、数据库访问与 SQL 静态化（核心）

> 本章是 `AGENTS.md` §SQLx 静态化规则 R1–R13 的可执行摘要。二者冲突时以 AGENTS.md
> 为准，并**在同一次提交**里修正本章。

### 4.1 访问边界

**MUST**：
- 只有 `synapse-storage` 持有 `PgPool` / `&mut PgConnection` 并发起查询；
  `synapse-services` 通过仓储函数访问数据，`synapse-web` **MUST NOT** 出现 SQL。
- 每个域一个模块目录（`event/`、`room/`、`user/`、`membership/`、`media/` …），
  仓储类型 `pub struct`，内部方法 `pub(crate)` 或 `pub` 按调用面最小化。
- 跨域事务由 `synapse-services` 编排，仓储只暴露「在给定连接上执行」的形态。

判据：

```bash
bash scripts/ci/check_route_storage_boundary.sh     # route 不得直接触达 storage
python3 scripts/ci/check_web_layering.py            # web 分层（allowlist 只许缩）
python3 scripts/ci/check_event_writer_routes.py
```

### 4.2 宏优先（R1）

**MUST**：新增/修改的 SQL 一律使用 `sqlx::query!` / `query_as!` / `query_scalar!` /
`query_file!` 宏，获得编译期列名、类型、可空性校验。

**MUST NOT**：
- 使用 `sqlx::query(...)` / `query_as::<_, T>(...)` 等运行时字符串查询（除非命中 §4.5 白名单）。
- 把 SQL 先赋给变量再喂给宏：

```rust
// ❌ 宏要求实参是调用点字面量，变量会被拒绝
let sql = r#"SELECT id FROM users WHERE user_id = $1"#;
sqlx::query_as!(User, sql, user_id)

// ✅ 直接写字面量（raw string 用 r#"…"#，见 §4.4）
let row = sqlx::query_as!(User, r#"SELECT id FROM users WHERE user_id = $1"#, user_id)
    .fetch_one(&pool)
    .await?;
```

- 需要按 `&mut PgConnection` / `&PgPool` 分支时，**先收敛连接**再写一次宏：

```rust
let mut conn = match tx { Some(tx) => tx.acquire().await?, None => pool.acquire().await? };
sqlx::query!(r#"UPDATE rooms SET updated_ts = $1 WHERE room_id = $2"#, ts, room_id)
    .execute(&mut *conn)
    .await?;
```

### 4.3 `.sqlx` 离线缓存（R2）

- `.sqlx/` 下的 `query-<sha256>.json` **MUST 全部入库**（数量现算：`ls .sqlx | wc -l`）。
  它们让 CI 与无数据库的开发机都能编译。
- **唯一生成入口**：

```bash
bash scripts/ci/sqlx_prepare.sh
```

**MUST NOT**：
- 直接跑 `cargo sqlx prepare`（它会先清空 `.sqlx/`，失败后留下残缺缓存）。
- 跑 `bash scripts/ci/check_sqlx_cache_fresh.sh --full`（会重建缓存，掩盖陈旧）。
- 手写、手改、手删 `.sqlx/*.json`。
- 把 `.sqlx/` 加进 `.gitignore` 或用 `git add -f` 绕过（反冗余铁律 4 的例外已在
  `AGENTS.md` 显式登记）。

**查询文本一旦变化，MUST 在同一提交里带上对应的 `.sqlx` 增量**；否则 CI 的
`--compile` 车道会红。

判据：

```bash
bash scripts/ci/check_sqlx_cache_fresh.sh --static    # 只比对哈希，快速
bash scripts/ci/check_sqlx_cache_fresh.sh --compile   # 离线编译，权威
```

### 4.4 宏语义陷阱（R3–R6）

| 编号 | 规则 | 反例 → 正例 |
|---|---|---|
| R3 | 宏内禁止 `SELECT *` / `RETURNING *` | 显式列清单；新增列时由编译器提醒你更新所有读取点 |
| R4 | 可空性三选一 | ① 让 Rust 字段与列可空性**对齐**；② 收紧 schema 为 NOT NULL；③ 在 SQL 里写 `AS "col!"` 并**在注释里写明理由**。`Option<T>` 字段**不能**反推列可空性 |
| R5 | 可选借用参数 | `&Option<T>` 传参在宏下用 `.as_deref()`；`LIMIT $n` 的 `$n` 按 `bigint` 定型，需 `i64::from(n)` |
| R6 | 别名与类型细节 | `query_as!` **不认** `#[sqlx(rename)]`；带引号的别名用 raw string `r#"… AS "col""#`；单列 `query!` 没有 `.execute()`；`fetch_optional().ok()` 得到 `Option<Option<T>>`；DDL/utility 语句也可以宏化；`query_as!` 不会忽略多余列、不能直接构造元组；`ORDER BY count` 这类别名若不在选择列里会 42703 |

补充硬规则：

- **MUST** 让 `query_as!` 的目标结构体字段名与结果列名完全一致；不一致就改 SQL 别名。
- **MUST** 对 `UNION`、无表表达式（`SELECT 1`）显式写出可空推断，别指望宏猜。
- 断言里引用的列名必须是**真实列名**，不是 `ORDER BY` 里用的别名。

### 4.5 例外白名单（R7）

只允许以下形态保留动态查询，且**白名单只减不增**：

1. 动态**标识符**（表名、schema 名、列名）——PostgreSQL 不允许参数化标识符。
2. `Vec<Option<T>>` 参数等宏类型推断不支持的形状。
3. DDL / 会话控制 / `pg_advisory_lock` 等无 Rust 类型映射的语句。
4. catalog 探测（`pg_stat_statements`、`_sqlx_migrations`），prepare 库里未必存在。

新增例外 MUST 在 `scripts/ci/sqlx_dynamic_ratio_baseline` 里写明原因与站点，
并同步上调对应基线；**没有登记的动态 SQL 会被棘轮判红**。

当前实测（现算，不手抄）：

```bash
python3 scripts/ci/sqlx_query_census.py --json | python3 -m json.tool | head -40
bash scripts/ci/check_sqlx_dynamic_ratio.sh
```

棘轮语义：`dynamic_production` / `dynamic_test` / `query_builder` **不得增加**；
`static` **不得减少**。取得进展时应**同时**下调动态、上调静态。

### 4.6 事务边界

| 场景 | 边界位置 |
|---|---|
| 单仓储内的多条写入 | `synapse-storage`（`pool.begin()` … `commit()`） |
| 跨仓储原子操作 | `synapse-services` 编排，把 `&mut PgConnection` 传进各仓储 |
| 只读多查询的一致性快照 | 显式事务 + `REPEATABLE READ`（仅当业务要求快照一致） |
| HTTP 请求 → 响应 | **MUST NOT** 把事务跨越 `await` 的业务 RPC 长期持有（见 §8.3） |

**MUST**：
- 事务必须在**所有** `?` 提前返回路径上回滚（依赖 `Drop` 的自动回滚即可，
  但**MUST NOT** 用 `std::mem::forget` 或把 `Transaction` 移进后台任务）。
- 隔离级别默认 `READ COMMITTED`；提高隔离级别必须在 PR 写明冲突处理策略。

**已知现状（MUST 知晓）**：仓库内**没有**死锁/序列化失败（`40P01` / `40001`）重试工具。
因此**MUST NOT** 在未实现重试的前提下选用 `SERIALIZABLE`；遇到并发写冲突优先用
「单条 UPSERT + `ON CONFLICT`」或乐观版本列，而不是加锁串行化（§9.6 铁律 7）。

### 4.7 连接池与会话超时

唯一配置点在 `src/server/database.rs`，**MUST NOT** 在别处新建 `PgPoolOptions`。

| 参数 | 默认 | 约束 |
|---|---|---|
| `max_connections` | `db.max_size`（默认 50） | 修改必须同步 `check_connection_budget.py` |
| `min_connections` | `db.min_idle` / `min_idle_floor`（默认 5） | 不得为 0（冷启动抖动的来源） |
| `acquire_timeout` | `connection_timeout` clamp 到 1–10s | **MUST NOT** 放大到几十秒：池耗尽要快速失败 |
| `max_lifetime` | 1800s | — |
| `idle_timeout` | 600s | — |
| `test_before_acquire` | `true` | 关掉它会把中间层静默切断的死连接交给业务 |

会话级超时通过 `after_connect` 注入：`statement_timeout=30s`、`lock_timeout=10s`、
`idle_in_transaction_session_timeout=60s`。**MUST NOT** 在业务代码里再设一遍。

判据：

```bash
python3 scripts/ci/check_connection_budget.py
python3 scripts/ci/check_memory_budget.py
```

### 4.8 查询性能规则

**MUST**：
- 列表接口一律 **keyset 分页**（`ORDER BY (ts, id) LIMIT n`），**MUST NOT** 用
  `OFFSET` 翻页；排序必须带**唯一 tiebreak 列**，否则翻页会漏/重（§2.2 的
  `check_ts_order_tiebreak.py` 就是守这条）。
- 循环里发查询前先问「能否一条 `= ANY($1)` 或 `JOIN`」；N+1 是 review 阻断项。
- 批量写入用 `UNNEST` / 多值 `INSERT`，单条 500 行以内分批；**MUST NOT** 在事务里
  做无上限循环。
- 新增或修改慢查询（P95 > 200ms 的候选）必须附 `EXPLAIN (ANALYZE, BUFFERS)` 输出，
  并确保命中索引（见 `scripts/quality/explain_check.sh`）。

**MUST NOT**：在 SQL 里做应用层能廉价完成的排序/去重；用 `SELECT COUNT(*)` 做在线
分页总数（改为维护计数表或返回"至少 N 条"）。

### 4.9 SQL 安全

**MUST**：
- 所有外部输入走**参数绑定**（`$1`、`$2`），包括 `LIMIT` / `OFFSET`。
- 动态标识符（列名/表名）只能来自**编译期常量集合**的白名单 `match`，
  **MUST NOT** 拼接用户输入：

```rust
// ❌ 注入面
let sql = format!("SELECT * FROM users ORDER BY {order_by}");

// ✅ 白名单映射到常量片段，用户输入只用于选择分支
let order = match order_by.as_str() {
    "created" => "created_ts DESC, user_id",
    "name" => "display_name ASC, user_id",
    _ => return Err(ApiError::bad_request("invalid order_by")),
};
```

- 记录查询日志时**MUST NOT** 打印参数值（可能含 token / 密码 / 事件内容）。
- 数据库账号按最小权限：应用账号**MUST NOT** 有 `SUPERUSER` / `CREATEDB`。

判据：

```bash
python3 scripts/ci/check_unauthorized_errcode.py
bash scripts/ci/supply_chain_gate.sh
```

### 4.10 每一批数据库改动的四道门禁（R8）

```bash
bash scripts/ci/check_sqlx_dynamic_ratio.sh            # 1. 棘轮不回退
bash scripts/ci/check_sqlx_cache_fresh.sh --compile     # 2. 离线缓存可编译
bash scripts/ci/check_clippy.sh changed                 # 3. clippy 快档
SQLX_OFFLINE=true cargo clippy --workspace --all-targets --features test-utils --locked -- -D warnings
```

第 4 条是**真 baseline 数据库往返**：在测试库里跑通相关集成测试
（`cargo nt --test integration <name>`）。删代码时额外跑：

```bash
python3 scripts/ci/check_ts_order_tiebreak.py
python3 scripts/ci/check_trait_ratchet.py
```

### 4.11 测试侧数据库规则（R9）

- 集成测试 MUST 使用 `IsolatedTestPool::new(<真 baseline>)` 建隔离 schema，
  **MUST NOT** 自建 schema 名或直接连生产库。
- 断言必须锚定 `current_schema()`，否则「跑在哪个 schema」不可证。
- `#[cfg(test)]` 内的查询宏**不进** `cargo sqlx prepare`（`--all-targets` 会 E0432），
  因此测试夹具允许保持动态 SQL，但要在基线里登记（§4.5）。
- 测试结束 MUST 清理数据库；残留库由 `scripts/ci/assert_no_leftover_test_databases.sh` 兜底。

---

## 五、数据库迁移规范

### 5.1 单基线 + add-only

**现状**：`migrations/` 下**只有一个**迁移文件 `00000000_unified_schema_v12.sql`
（`INDEXES.md`、`README.md` 为说明文档，不是迁移）。

**MUST**：
- schema 变更**原地追加**到该基线（add-only）：新增表、新增列（带 DEFAULT 或可空）、
  新增索引、新增约束。
- 幂等：所有 `CREATE` 语句带 `IF NOT EXISTS`；重放同一文件不得报错。
- 重放判定按**内容哈希**：内容变化 ⇒ 视为新版本执行；内容不变 ⇒ 跳过。
- 破坏性变更（删列、改类型、收紧可空性）**MUST** 走「新建表 + 回填 + 切换 + 删旧」，
  **MUST NOT** 在基线里留下不可重放的破坏语句。

**MUST NOT**：
- 新建 `YYYYMMDDHHMMSS_description.sql` 形式的增量迁移文件（历史形态已废弃）。
- 写 `-- +migrate Down` / 回滚脚本：单基线机制没有"回滚到上一版"的概念，
  回滚 = 恢复备份 + 重放旧基线（§13.5）。
- 跑 `cargo sqlx migrate` / `sqlx migrate run`：记账表不是 `_sqlx_migrations`，
  跑错会留下两套互相不知情的迁移状态。

### 5.2 唯一执行入口

```bash
bash docker/db_migrate.sh init       # 初始化数据库与记账表
bash docker/db_migrate.sh migrate    # 重放到 content hash 判定需要执行
bash docker/db_migrate.sh status     # 查看 schema_migrations 记录
bash docker/db_migrate.sh validate   # 校验 schema 与基线一致
```

**MUST**：所有环境（本地、CI、容器、生产）都用这一个脚本；**MUST NOT** 手工 `psql -f`
执行基线。脚本内部维护自建记账表 `schema_migrations`（`version`、`name`、
`applied_ts`、`executed_at`、`is_success` 等列）。

**MUST NOT**：让服务启动流程跑迁移。启动时只做 **schema 健康检查**（缺列/缺表即
返回明确错误并退出），迁移由部署步骤显式执行。容器里的顺序由 `docker/entrypoint.sh`
固定为：`migrate` → `validate` → `exec 主进程`，超时由 `MIGRATION_TIMEOUT` 控制。

### 5.3 改动迁移的连带清单（R10）

改 `migrations/` 下任何文件，MUST 在同一提交里完成：

1. 更新基线**内容指纹**常量（`EXPECTED_BASELINE_FINGERPRINT`）。
2. 更新受影响的守卫脚本与基线（`scripts/check_baseline_consolidation.py` 等）。
3. 更新受影响的 schema 契约用例（`tests/unit/`、`tests/integration/` 里断言列/表的用例）。
4. 跑 §4.10 的第 2、3 条门禁（缓存 `--compile` + clippy）。
5. `migrations/INDEXES.md` 若涉及索引，按 §3.4 的判据复核。

漏做任何一条，`db-migration-gate.yml` 与 `schema-health-check.yml` 会红。

### 5.4 迁移评审清单

- [ ] 新列有 `DEFAULT` 或可空，且对旧行语义合理
- [ ] 新索引有真实查询路径（§3.2）
- [ ] 时间列符合 §2.2（`clock_timestamp()` + 毫秒 BIGINT）
- [ ] 布尔列带 `is_` 前缀且 NOT NULL DEFAULT
- [ ] 没有 `SELECT *` 依赖新列位置的代码
- [ ] 迁移在**空库**与**已有数据的库**上都能跑通（`init` 与 `migrate` 各一次）
- [ ] `bash docker/db_migrate.sh validate` 通过

---

## 六、Rust 编码约定

### 6.1 所有权、借用与零成本抽象

**MUST**：
- 参数优先借用：`&str` 而非 `String`、`&[T]` 而非 `Vec<T>`；需要存下来才 `to_owned()`。
- 返回拥有值；**MUST NOT** 返回内部字段的引用（除非显式生命周期且生命周期等价于 `&self`）。
- 用 `Cow<'_, str>` 表达「通常借用、偶尔修改」，避免无谓分配。
- 用迭代器链与 `impl Trait` 表达零成本抽象；**MUST NOT** 为了"简洁"引入 `Box<dyn Trait>`
  到热路径（每请求路径上的动态分发需在 PR 里说明收益）。
- `clone()` 是最后手段：**MUST** 先问「能否移动/借用」；`redundant_clone` 已 `deny`。

**MUST NOT**：
- 用 `Rc` / `RefCell` 绕过所有权设计（异步上下文里尤其禁止 `Rc`）。
- 用 `unsafe` 优化（§6.4）。

### 6.2 类型设计

**MUST**：
- 领域标识用 newtype：`struct RoomId(String)` 而不是到处传 `String`；错误用 newtype 包装
  而不是 `String` 拼消息。
- 布尔参数**MUST NOT** 出现在公开 API 签名里（`fn send(room, is_state: bool)` 不可读）；
  改为枚举或两个函数。
- 枚举匹配必须穷尽；**MUST NOT** 用 `_ =>` 吞掉新增变体（新增变体时应让编译器报错）。
- `Option` 与"错误"语义分开：缺失用 `Option`，失败用 `Result`。

### 6.3 禁止 `unwrap` / `expect` / `panic`

`[workspace.lints.clippy]` 已 `deny` 这三项，以及 `unused_async`、`redundant_clone`、
`manual_ok_or`、`map_unwrap_or`。

**MUST**：
- 生产代码用 `?` + 明确错误（§7）；确实不可能失败时用 `match` 显式处理，
  不要用 `unwrap_or_default()` 吞错（它会静默返回默认值，把失败变成"看起来成功"）。
- 测试代码的例外由 `.clippy.toml` 的 `allow-unwrap-in-tests` 等开关提供，**只**覆盖
  `#[cfg(test)]` 与 `tests/`。

**已知口径冲突**：根 crate 的 `[lints.clippy]` 里 `panic = "allow"`（历史遗留）。
新增代码**MUST** 按 `deny` 执行；收敛这条配置需要单独批次（连同它的历史理由一起评估），
**MUST NOT** 顺手改。

### 6.4 `unsafe` 政策

**MUST NOT** 在新代码里使用 `unsafe`。当前基线：生产代码 **0 处**；测试侧仅有极少量，
且集中在 `std::env::set_var` 的封装——精确计数以 geiger 基线为准，**不要手抄**。

判据（用 cargo-geiger 与基线比对，不看单独的 `grep`）：

```bash
python3 scripts/ci/run_cargo_geiger.py
```

**MUST NOT** 为了让 `cargo geiger` 变绿而给 crate 加 `#![forbid(unsafe_code)]`——
那会把依赖里的 unsafe 也一并禁掉，且掩盖真实计数口径变更。

### 6.5 复杂度与体量上限

| 约束 | 阈值 | 执行者 |
|---|---|---|
| 单文件行数 | 600 | `scripts/ci/check_file_size_ratchet.py` |
| 函数参数 | ≤ 7 | `.clippy.toml`（pedantic 消费；本仓未开 pedantic，靠 review） |
| 嵌套深度 | ≤ 4 | review |
| 单函数行数 | ≤ 80 | review（超过先想能否拆成有名字的步骤） |

**MUST NOT**：为了让棘轮变绿而把代码搬到新文件（那只是把问题挪走）。
先找**结构性**拆分点：把"校验/查询/组装/副作用"分开。

### 6.6 格式化与命名

- 格式化**唯一入口**：`bash scripts/quality/format_check.sh`（写：`format_write.sh`）。
  配置见 `rustfmt.toml`（max_width 120、`use_small_heuristics = "Max"`、导入重排）。
- 命名：类型 `UpperCamelCase`、函数/变量 `snake_case`、常量 `SCREAMING_SNAKE_CASE`、
  模块名用名词而非动词。
- 公开项必须有文档注释（`#![deny(missing_docs)]` 在多处生效）；注释解释**为什么**，
  不复述**做了什么**。

判据：

```bash
bash scripts/quality/format_check.sh
bash scripts/check_fmt_ratchet.sh
python3 scripts/ci/check_clippy_allow_ratchet.py
```

`check_clippy_allow_ratchet.py` 守的是"`#[allow(clippy::…)]` 只许减"：新增 allow
必须同时在 allowlist 里写明理由与撤销条件。

---

## 七、错误处理规范

### 7.1 `ApiError` 的真实形态

**MUST** 按实际定义理解与使用，它是 **struct** 而非 enum：

```rust
// synapse-common/src/error.rs
pub struct ApiError {
    pub kind: ApiErrorKind,          // 决定 HTTP 状态码
    pub code: MatrixErrorCode,       // 响应体 errcode
    pub message: String,             // 面向用户的消息（Internal 会被脱敏）
    #[serde(skip)]
    pub cause: Option<ApiErrorCause>, // 内部根因，永不进响应体
}
```

**MUST**：
- 业务代码用构造器而非直接拼结构体字面量：`ApiError::bad_request`、`forbidden`、
  `not_found`、`conflict`、`internal_with_cause` 等（见模块 `constructors`）。
- 「内部错误 + 根因」一律用 `internal_with_cause(context, err)` /
  `database_with_cause(context, err)`；`context` 写**动作**（"loading room members"），
  不写"error"这种废话。
- `kind` 与 `code` 必须**语义一致**（401 配 `M_UNKNOWN_TOKEN`，403 配 `M_FORBIDDEN`）；
  需要非默认组合时用 `conflict_with(code, message)` 这类显式构造器。

### 7.2 `ApiErrorKind` ↔ HTTP

| Kind | HTTP | 用途 |
|---|---|---|
| `BadRequest` | 400 | 参数格式错误 |
| `Unauthorized` | 401 | 缺失/无效凭证 |
| `Forbidden` | 403 | 已认证但无权限 |
| `NotFound` | 404 | 资源不存在 |
| `Conflict` | 409 | 重复/状态冲突 |
| `Gone` | 410 | 永久移除（如已删除的房间） |
| `PayloadTooLarge` | 413 | 超限（`M_TOO_LARGE`） |
| `RateLimited` | 429 | 限流 |
| `Internal` | 500 | 未预期错误（message 脱敏） |
| `NotImplemented` | 501 | 有意未实现（§10.6 登记过的） |
| `BadGateway` | 502 | 上游依赖失败（内容扫描、ClamAV） |
| `Timeout` | 504 | 超时 |
| `ServiceUnavailable` | 503 | 依赖离线 |

**MUST NOT** 新增 `kind`：新增状态语义先在 `MatrixErrorCode` 里找对应 errcode。

### 7.3 `MatrixErrorCode`

定义在 `synapse-common/src/error/code.rs`，`as_str()` 输出 Matrix 规范字符串
（如 `M_FORBIDDEN`）。**MUST**：
- 客户端可见的错误必须用规范 errcode；自造 errcode 只能在 `M_UNKNOWN` 无法表达时新增，
  并在 `docs/synapse-rust/ROUTE_CONTRACT.md` 登记差异。
- 401 响应只允许 `M_UNKNOWN_TOKEN` / `M_MISSING_TOKEN` 一族（由
  `scripts/ci/check_unauthorized_errcode.py` 强制）。

### 7.4 领域错误 + `From` 映射

- 领域层用 `thiserror` 定义窄错误枚举（`RoomError`、`MediaError`…），
  **MUST NOT** 让领域层依赖 `ApiError`。
- 每个领域错误用 `impl From<DomainError> for ApiError` 映射到合适的 `kind` + `code`。
- **MUST NOT** 使用 `anyhow`：它在类型层面抹掉 `kind`/`code`，导致响应状态码只能靠
  字符串猜。仓库当前 `anyhow` 使用数为 0，**MUST** 保持。

### 7.5 `cause` 不泄露 + 脱敏

**MUST**：
- `cause` 只能通过 `std::error::Error::source` 给日志；**MUST NOT** 序列化进响应体
  （`#[serde(skip)]` 已保证，**MUST NOT** 改成可序列化）。
- `Internal` 错误的 `message` 对外统一为泛化文案；细节只进日志。
- 数据库错误文本可能包含 SQL 与参数，**MUST NOT** 直接返回给客户端。

判据：

```bash
python3 scripts/ci/check_internal_error_detail.py
```

### 7.6 `sqlx::Error` 的分类映射

`From<sqlx::Error> for ApiError` 按 SQLSTATE 分类（唯一实现，**MUST NOT** 在各仓储里
重复手写 `match sqlx::Error`）：

| SQLSTATE / 变体 | 映射 |
|---|---|
| `23505` unique violation | `Conflict` |
| `23503` foreign key violation | `BadRequest` |
| `23502` not null violation | `BadRequest`（属于上游校验缺失，应修校验） |
| `08006` / `Io` | `ServiceUnavailable` |
| `57014` query canceled（`statement_timeout`） | `Timeout` |
| 其他 | `Internal` + `database_with_cause` |

### 7.7 反模式

```rust
// ❌ 吞错：失败被伪装成"空结果"，调用方永远看不到问题
let room = repo.find(room_id).await.unwrap_or_default();

// ❌ 把上下文丢了，日志里只剩 "database error"
.map_err(|e| ApiError::internal(e.to_string()))?;

// ✅ 保留动作语义 + 根因（cause 进日志，不进响应）
.map_err(|e| ApiError::database_with_cause("loading room", e))?;
```

---

## 八、异步与并发

### 8.1 运行时

- 入口用 `#[tokio::main]`（默认多线程），**MUST NOT** 在业务代码里 `Runtime::new()`。
- **MUST NOT** 在异步上下文里做阻塞 IO / CPU 密集计算：超过 ~1ms 的工作放
  `tokio::task::spawn_blocking`（现有站点集中在密码哈希、媒体编解码/缩略图、
  文件系统读写、内容扫描）。
- 库函数**MUST NOT** 内部 `block_on`。

### 8.2 锁的选择

| 场景 | 用 |
|---|---|
| 跨 `await` 保护的异步状态 | `tokio::sync::Mutex` |
| 纯同步短临界区、读多写少 | `parking_lot::RwLock` |
| 纯同步短临界区、极短 | `std::sync::Mutex` |
| 高并发读写的 map | `dashmap::DashMap` |

**MUST NOT**：为"省事"把 `std::sync::Mutex` 用在跨 `await` 的临界区（会导致
`MutexGuard: !Send`，或编译不过后被迫改成 `tokio::Mutex` 而掩盖设计问题）。

### 8.3 持锁跨 `await`

**MUST NOT** 在持有任何锁的情况下 `await`（除测试里为构造竞态而故意为之，且必须注释）。
持锁 `await` 会把"锁的持有时间"绑定到"最慢的外部调用"，是死锁与尾延迟的头号来源。

**MUST**：需要「读-改-写」时，先取出所需数据 → 释放锁 → 执行 IO → 重新取锁校验
（乐观并发），或把状态收敛到一个 actor/任务里串行处理。

### 8.4 `spawn_blocking` 边界

**MUST**：
- 参数与返回值必须是 `'static`（用 `move` 与拥有值）。
- 不在里面再创建 runtime 或 `.await`。
- 长任务要能响应关闭：在循环里检查 `CancellationToken` / `select!` 分支。

### 8.5 后台任务的 `JoinHandle` 语义

`src/tasks/mod.rs` 与 `src/server/startup_tasks.rs` 里的后台任务是**有意 detach** 的：
返回的 `JoinHandle` 被丢弃，任务随 runtime 存活。

**MUST**：
- 新增长期后台任务必须能被 shutdown 信号取消（见 §8.6），否则进程无法优雅退出。
- **MUST NOT** 用 `JoinHandle::abort()` 代替取消信号（会跳过后台任务的清理）。
- 任务内 panic 必须被捕获并计数（`panic` lint 已兜住大部分，`spawn` 边界仍需
  `catch_unwind` 或统一的 wrapper）。

### 8.6 `select!` 与优雅关闭

**MUST**：所有循环型后台任务写成

```rust
loop {
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => break,
        msg = rx.recv() => { /* ... */ }
    }
}
```

- `biased;` 让关闭分支优先，避免"永远轮不到 shutdown"。
- 关闭时必须完成在途写（或明确丢弃），并在日志里写清丢弃了什么。

### 8.7 超时与重试

**MUST**：
- 任何跨进程调用（DB 之外：Redis、联邦出站、webhook）都要显式超时。
- 重试必须：有限次、带指数退避 + jitter、只对**幂等**操作重试。
- **已知现状**：仓库没有死锁/序列化失败自动重试工具。**MUST NOT** 假设"框架会重试"。

### 8.8 背压与并发上限

- 生产后台任务**唯一**合法实现是 `RedisTaskQueue`（`synapse-common/src/task_queue.rs`）；
  内存 `TaskQueue` 只在 `#[cfg(test)]` 下存在，**MUST NOT** 在生产路径引用。
- 并发扇出必须加 `Semaphore`（Web 侧已有四路限流在 `synapse-web/src/routes/state.rs`；
  联邦按 per-origin 限流）。
- **MUST NOT** 用 `futures::future::join_all` 处理无上限集合；用
  `buffer_unordered(n)` 或 `Semaphore` 限流。

### 8.9 时间与休眠

**MUST**：测试里**MUST NOT** 用 `sleep` 等固定窗口（flaky 源）。等待状态变化用轮询 +
超时、或用可控时钟/回拨 TTL。

判据：

```bash
python3 scripts/ci/check_sleep_ratchet.py
```

---

## 九、架构与分层

### 9.1 三层职责矩阵

| 层 | crate | 允许做 | **禁止**做 |
|---|---|---|---|
| Route | `synapse-web` | 解析/校验请求、鉴权中间件、组装响应、映射 `ApiError` | 业务规则、SQL、直接持有仓储、跨服务编排 |
| Service | `synapse-services` | 业务规则、权限判定、跨仓储事务、事件写入、后台任务投递 | SQL 字符串、直接读 `PgRow`、HTTP 类型 |
| Storage | `synapse-storage` | SQL、行 → 领域结构、仓储方法 | 业务规则、权限判定、`ApiError` 之外的 HTTP 概念 |

**MUST**：一次行为改动必须同时检查三层是否都受影响（route 参数、service 规则、
storage 查询）。只改一层的"顺手"改动是最常见的半成品来源。

判据：

```bash
bash scripts/ci/check_route_storage_boundary.sh
python3 scripts/ci/check_web_layering.py
bash scripts/quality/check_route_layering.sh
```

`check_web_layering.py` 的 allowlist 只许缩小；新增条目 MUST 写明目标与撤销条件。

### 9.2 依赖装配

- 所有服务实例在 `synapse-services/src/container.rs` 的 `ServiceContainer` 里装配，
  **MUST NOT** 在 handler 里 `new` 服务。
- 仓储通过 `Arc<dyn Trait>` 注入，便于测试替换；**MUST NOT** 让服务直接 `PgPool` 查库。
- 新增服务必须同时：注册进 container、加进 `AppState`、写最小单测。

### 9.3 配置

- 配置结构与默认值唯一源是 `synapse-common/src/config/`；`homeserver.yaml` 只提供值。
- 新增配置项 MUST 同时：加字段（带 `serde(default)` 或明确必填）、加默认值、
  在 `check_config_sections_wired.py` 覆盖的路径上被真正读取。
- **MUST NOT** 新增"读了但没人用"的配置项（属于死配置，§9.6）。

**配置面三原则（MUST）**：

1. **单一事实来源**：每个生效值只有一个配置源；环境变量只在「YAML 不能写」
   （bool / int 字面量）或显式临时覆盖时存在，且存在第二份来源时启动 MUST 可观测
   （`warn!` 或 `/health` 暴露），不得静默覆盖 YAML。
2. **写完必须生效或明确报错**：不存在「写了却被静默忽略 / 覆盖」的键。做不到生效的
   字段必须二选一：拒绝启动并给出替代建议，或启动 `warn!`；禁止静默吞掉。
3. **兼容靠诊断与映射，不靠双轨 schema**：保留本仓 `server:` 嵌套形状，不为照搬上游
   片段新增重复顶层字段或双轨 schema；对上游片段（如根级 `enable_registration`）给出
   定向错误提示 + 映射文档，而不是额外接受一套并行写法。

判据：

```bash
python3 scripts/ci/check_config_sections_wired.py
```

### 9.4 薄壳层

根 crate 的 `src/common/`、`src/storage/`、`src/services/`、`src/tasks/` 只允许
re-export，且**必须有实际使用者**。**MUST NOT** 在这些文件里写逻辑；
**MUST NOT** 保留无人使用的 re-export。

### 9.5 反冗余铁律（摘要，权威见 `AGENTS.md`）

1. 未发布、无外部用户、无生产数据 ⇒ **无向后兼容义务**：禁止 `#[deprecated]`、
   旧路径别名、双实现、feature 式死代码。
2. 同一职责只允许一份实现；新增前先搜 `synapse-common`。
3. 测试/bench 专用依赖只进 `[dev-dependencies]`。
4. 构建产物与派生缓存不入库（`.sqlx/` 的唯一例外已在 AGENTS.md 登记）。
5. `cargo metadata` 必须始终可用：vendored/独立 crate 必须进 `members` 或 `exclude`。
6. 薄壳禁止（§9.4）。
7. **消除冗余优先于绕过问题**：并发缺陷先问"能否从结构上消除共享"，
   而不是加锁/串行化/重试。
8. 门禁必须自证能变红；新增门禁必须写明**退役条件**与**合并对象**。
9. 同一工作树单写者；`git add` 逐路径，禁止 `git add -A`。
10. **先删后加**：新代码必须过 §19.1 五问，否则不写（没有调用方的能力是负债）。
11. **最小可行实现**：第二次出现再抽象；禁单实现 trait、单调用者抽象层、预留扩展点。
12. **技术债只能以「棘轮 + 台账 + 期限」存在**：无编号的 `TODO` 视为死注释（§18.4）。

---

## 十、API 与路由契约

### 10.1 路由必须登记进 ledger

每条 `(method, path)` 都在 `synapse-web/src/routes/route_ledger.rs` 的 `RouteLedger`
里登记（含 handler、模块归属、profile 门控）。运行时路由表由
`synapse-web/src/routes/derived_routes.rs` 的 `derived_route_manifest()` 生成。

**MUST**：
- 新增端点：先加 handler → 登记 ledger → 补路由契约用例 → 重导 fixture。
- 路径必须带 `/_matrix/client/v3/…` 或 `/_matrix/federation/v1/…` 前缀；
  自定义扩展用 `/_matrix/client/unstable/<vendor>.…`，vendor 前缀统一。
- 路径参数语法由 `scripts/ci/check_axum_path_syntax.py` 校验（`{id}` 而非 `:id`）。

判据：

```bash
python3 scripts/ci/check_axum_path_syntax.py
python3 scripts/ci/check_root_canonical_ledger.py
```

### 10.2 ledger 导出链路（跨仓契约）

```bash
bash scripts/contract/check_route_contract.sh      # 路由面与 ROUTE_CONTRACT.md 对账
bash scripts/generate_sdk_ledger_fixtures.sh       # 重导三条 profile 车道 fixture
```

- 导出产物：`tests/unit/fixtures/ledger_export_sdk/` 下的 `default.json`、
  `worker.json`、`all.json`（三条 profile 车道）。
- **MUST**：`SCHEMA_VERSION` 一旦变更，同步 SDK 侧 pin 与三条 fixture（跨仓，
  见工作区根 `CLAUDE.md` 的 Contract-Driven Chain）。
- **MUST NOT** 手改 fixture；它们是生成物。

### 10.3 响应与错误形状

- 成功响应：裸 JSON 对象（Matrix 规范形状），**MUST NOT** 包一层 `{data: …}`。
- 错误响应：`{"errcode": "M_…", "error": "…"}`（`ApiError` 的 `IntoResponse` 负责）。
- **MUST NOT** 在响应体里出现内部路径、SQL、堆栈、`cause`。
- 新增字段向前兼容：老客户端忽略未知字段；**MUST NOT** 改字段类型或语义。

### 10.4 分页

- 统一 keyset：`from` / `to` 用不透明 token（内部编码 `(ts, id)`），**MUST NOT**
  暴露原始 offset。
- 排序必须带唯一 tiebreak（§4.8）。
- `limit` 必须有服务端上限（默认 100），超限按上限截断并保持语义可预期。

### 10.5 幂等与限流

- 写接口支持 `txn_id` 的（发送消息、创建房间等）**MUST** 在服务层做幂等去重。
- 限流 MUST 在中间件层统一实施（按用户 + 按端点），**MUST NOT** 在 handler 里手写计数器。
- 限流命中返回 429 + `M_LIMIT_EXCEEDED`，并带 `retry_after_ms`。

### 10.6 有意不实现的端点

「有意不实现」的唯一来源是 `docs/synapse-rust/ROUTE_CONTRACT.md` 的清单 +
`scripts/contract/ledger_annotations.txt`（`unsupported=true`）。

**MUST**：
- 新增 `unsupported` 条目必须同时写进上面两处，并给出理由（上游行为、为何不适用）。
- 返回 501 `NotImplemented`（而非 404），由 `scripts/contract/check_unsupported_endpoints.py` 强制。

判据：

```bash
python3 scripts/contract/check_unsupported_endpoints.py
python3 scripts/contract/check_capability_ledger.py
```

---

## 十一、上游 Synapse 对齐与特性迁移

### 11.1 三条版本线，不许混用

| 口径 | 含义 | 唯一权威 |
|---|---|---|
| 上游 release 基线 | 我们对齐的 element-hq/synapse 版本 | `docs/synapse-rust/API_COVERAGE_REPORT.md` 头部声明 |
| Client API spec 版本 | `/_matrix/client/versions` 宣告的 `v1.x` 区间 | `synapse-services/src/capability_governance.rs` 的 `CLIENT_API_VERSION_SUPPORT` |
| MSC 开关 | 各 MSC 的运行时启用状态 | `synapse-common/src/config/experimental.rs` + `docs/synapse-rust/MSC_SEMANTICS.md` |

**MUST**：
- 本文件**不复制**上面三处的具体版本号/开关值（复制即漂移）。需要数字时读权威文件。
- 对齐报告、docs 索引、AGENTS.md 三处若出现不一致，以 `API_COVERAGE_REPORT.md`
  为准并修另外两处（这是历史上真实发生过的漂移）。
- 上游 release tag ≠ 本仓宣告的 spec 版本：前者是"我们跟到哪一版"，后者是
  "客户端能用哪些版本"，**MUST NOT** 互相推导。

### 11.2 增量对齐流程

1. **取证**：只认上游 `changelog.d` 与 CHANGES，不靠记忆或二手总结。

   ```bash
   gh api repos/element-hq/synapse/contents/changelog.d --jq '.[].name'
   ```

   **MUST NOT** 用裸 `grep` 扫 CHANGES 后凭关键词下结论（会漏掉 "MSC" 与
   行为修正混排的条目）。
2. **判类**：每条变更归入五类之一（登记在 `docs/audit/` 的对齐计划里）：
   - 已实现（补测试即可）
   - 已对齐仅补测试
   - 结构性不适用（Python 特性/进程模型差异）
   - 需新补（进入实现）
   - 未实施（写明阻塞原因与触发条件）
3. **落地**：实现 → 加契约用例 → 更新 `API_COVERAGE_REPORT.md` 的覆盖计数 →
   必要时重导 ledger fixture（§10.2）。
4. **收口**：同步 SDK pin（跨仓），见工作区根 `CLAUDE.md` 的 Cross-Repo PR Ordering。

### 11.3 兼容性差异台账

**MUST**：任何与上游行为**不一致**的地方，都必须在
`docs/synapse-rust/ROUTE_CONTRACT.md` 的对应附录里登记：差异是什么、为什么不改、
客户端可见影响。

典型例子（台账里已有，**MUST NOT** 在代码里"顺手对齐"而不同步台账）：

- `purge_history` 的响应与上游不同；
- admin `/users` 用 keyset 游标而非上游的 `from`/`limit` 语义；
- 404 / 501 / 500 三态**刻意不合并**（404=不存在，501=有意未实现，500=内部错误）。

### 11.4 MSC 用运行时开关，不用编译 feature

新增 MSC 支持的写法：

1. 在 `synapse-common/src/config/experimental.rs` 加 `mscNNNN_enabled: bool`（`serde(default)`，
   默认 `false`，除非规范要求默认开启）。
2. 在 `capabilities` 里按开关宣告对应 capability。
3. 端点/行为在开关关闭时返回 403 `M_FORBIDDEN`（capability 驱动），不是 404。
4. 在 `docs/synapse-rust/MSC_SEMANTICS.md` 登记语义与开关默认值。

**MUST NOT**：为 MSC 新增编译期 feature（那会让"是否支持"依赖构建参数，无法在运行时
和测试矩阵里表达）。

### 11.5 MSC 台账

| MSC | 名称 | 状态 | 备注 |
|---|---|---|---|
| MSC3245 | 语音消息（voice messages） | ⚠️ by-design（部分实现） | 只支持已上传音频事件，不含客户端录音链路；音频元数据字段按规范命名 |
| MSC4210 | 匿名化发送者（pseudo-ID） | ✅ 已实现 | 默认开启（唯一默认开启项） |
| MSC4452 | 预览 URL capability | ⚙️ 开关控制 | 默认关闭；关闭时 capability 不宣告并返回 403 |
| MSC3720 | 账号状态 | ⚙️ 开关控制 | 默认关闭 |
| MSC4075 | 认证元数据 | ⚙️ 开关控制 | 默认关闭，差异见 §11.3 台账 |
| MSC4512 | （按 MSC_SEMANTICS.md） | ⚙️ 开关控制 | 默认关闭 |

> 该表只用于"名称 + 状态"速查；**语义细节与默认值的唯一权威**是
> `docs/synapse-rust/MSC_SEMANTICS.md`。新增行 MUST 先在该文档落地。

---

## 十二、测试规范

### 12.1 TDD 是强制的

新增功能、修 bug、改响应形状的改动 MUST 先写失败测试（Red）→ 最小实现（Green）→
重构。判定标准与例外清单见 `TESTING.md`；纯格式化/纯文档/纯依赖机械升级可豁免。

**MUST NOT**：先写实现再补测试并声称"测试通过"——那不是 TDD，且常常只测到了实现
的副产品。

### 12.2 权威命令

```bash
# 全量 lib + unit（无 DB）
cargo nextest run --workspace --lib --all-features --locked --test-threads 4
cargo nextest run --test unit --features test-utils --locked --test-threads 4

# 单个用例
cargo nextest run --test unit <name> --features test-utils

# 集成（需要 PostgreSQL）
cargo nextest run --test integration --features test-utils --locked --test-threads 4

# 文档测试（不带 --workspace 时跑 0 个用例，永远 PASS —— 假绿陷阱）
cargo test --doc --locked --workspace
```

**MUST** 带 `--workspace`：根 `Cargo.toml` 既是 workspace 根又是 package，
不带它时只跑根 crate，8 个成员 crate 的 lib 单测**不会执行**（曾实测漏掉数千用例）。

### 12.3 测试分层

| 层 | 位置 | 判定 |
|---|---|---|
| 单元 | 各 crate 内 `#[cfg(test)]` + `tests/unit/`（约 139 个文件） | 无 IO、无全局状态、毫秒级 |
| 集成 | `tests/integration/`（约 185 个文件） | 真 PostgreSQL，经 HTTP 或 service 入口 |
| E2E | `tests/e2e/`（3 个文件） | 多组件串联 |
| 性能 | `tests/performance/`（5 个文件） | 阈值断言，只跑门禁要求的子集 |

> 「约 N 个文件」两处被 `scripts/ci/check_doc_metrics.py` 锚定，数字只能由
> `--print` 粘贴。

**MUST**：新增行为优先加**集成**测试（走真实 schema）；单元测试只测纯逻辑。
**MUST NOT**：为了覆盖率写"只断言不 panic"的形状测试。

### 12.4 数据库测试

- 用 `IsolatedTestPool::new(<真 baseline>)` 建隔离 schema（§4.11）。
- 断言 MUST 锚定 `current_schema()`。
- 测试结束清理；残留库由 `scripts/ci/assert_no_leftover_test_databases.sh` 兜底。
- **MUST NOT** mock `PgPool` 来"测 SQL"——测的只是 mock。

### 12.5 防假绿

| 手段 | 脚本 |
|---|---|
| 确认测试真的跑了（0 用例视为失败） | `scripts/ci/require_tests_ran.sh` |
| 形状测试/空断言检测 | `scripts/ci/check_shape_only_tests.py` |
| 测试 setup 必须 fail-closed | `scripts/ci/check_test_setup_fail_closed.py` |
| 改动面 → 必跑套件映射 | `scripts/ci/check_test_impact.py` |
| 跳过用例审计 | `scripts/quality/analyze_skipped_tests.py` |

**MUST**：新增 `#[ignore]` MUST 写明原因与恢复条件，否则按死代码处理。

### 12.6 快照测试

- 高频路由（login/register/sync/join/profile）的响应形状用 `insta` 锁定，
  快照在 `tests/integration/snapshots/`。
- 动态字段（`access_token`、`refresh_token`、`expires_in`、`origin_server_ts`、
  user id 后缀）MUST 用 `.redact()` 脱敏后入快照。
- **MUST NOT** 提交未审阅的快照（`cargo insta test --review` 逐个看）。

### 12.7 覆盖率

- 门禁是 **per-file ratchet**（`scripts/ci/coverage_baseline.json`）：只许升不许降。
- 覆盖率下降时**MUST** 先补测试；**MUST NOT** 手改基线。

```bash
bash scripts/ci/run_coverage.sh
```

`run_coverage.sh` 产出 lcov 后由 per-file 棘轮（基线 `scripts/ci/coverage_baseline.json`）
比对，逐文件只许升不许降。

---

## 十三、构建、CI 与部署

### 13.1 权威命令表

| 目的 | 命令 |
|---|---|
| 构建 | `cargo build --locked` |
| 运行 | `SYNAPSE_CONFIG_PATH=homeserver.yaml cargo run --release` |
| Worker | `cargo run --bin synapse_worker` |
| 格式化检查 | `bash scripts/quality/format_check.sh` |
| Clippy（快档，改动 crate） | `bash scripts/ci/check_clippy.sh changed` |
| Clippy（权威两档） | `bash scripts/ci/check_clippy.sh all` 与 `bash scripts/ci/check_clippy.sh production` |
| 本地 CI 复刻 | `bash scripts/ci_backend_validation.sh`（非 CI 入口） |

**MUST NOT** 自己拼 clippy 参数：`scripts/ci/check_clippy.sh` 是唯一真相源
（feature 组合、`-D warnings`、`SQLX_OFFLINE` 都在里面固定）。

### 13.2 Makefile 的边界

Makefile 只提供：`migrate-status`（只读查询）、`migrate-audit`、`test-coverage*`、
`format*`、`route-contract-check`、`db-start/stop/logs`。

**MUST NOT** 添加 `make build` / `make test` / `make migrate`：
- build/test 被刻意留给 AGENTS.md 的权威命令（Makefile 转发容易漏 `--workspace` 造成假绿）；
- `make migrate` 会让脚本误判"调用方显式指定了目标"，打到宿主机自装的 PostgreSQL。

### 13.3 CI 车道

| Workflow | 守什么 |
|---|---|
| `ci.yml` | fmt/clippy/test/coverage/doc-test 主链；其 `repo-sanity` job 串联 30+ 结构门禁（分层、棘轮、文档、脚本引用…） |
| `db-migration-gate.yml` | 迁移一致性与 schema 健康 |
| `route-contract.yml` / `ledger-export.yml` | 路由契约与 fixture 新鲜度 |
| `drift-detection.yml` | 基线/文档漂移 |
| `docs-quality-gate.yml` | 文档链接、行号、度量（**有意排除** `.trae/`，见 §22） |
| `secrets-scan.yml` / `docker-security-scan.yml` | 密钥泄漏、镜像漏洞（依赖供应链门禁由 `supply_chain_gate.sh` 在 `ci.yml` 内执行） |
| `e2e-http.yml` / `e2ee-interop.yml` / `mutation-testing.yml` / `benchmark.yml` | 扩展验证车道（按需/定时） |

**MUST**：新增门禁必须在 `repo-sanity` 或独立 workflow 里挂载，并自证能变红（铁律 8）。

### 13.4 容器与启动顺序

- 镜像：`docker/Dockerfile`，多阶段构建；构建参数里的 feature 组合与
  `check_feature_arg_consistency.py` 保持一致。
- 启动：`docker/entrypoint.sh` 固定顺序 **migrate → validate → exec 主进程**，
  迁移超时由 `MIGRATION_TIMEOUT` 控制（默认 300s）。
- 健康检查：`src/bin/healthcheck.rs` 打 `/health`，内部含 `SELECT 1`；
  200=ok，503=unhealthy。**MUST NOT** 在健康检查里做重查询。
- compose：`docker/docker-compose.yml`（开发，须显式给 `SYNAPSE_IMAGE_TAG`）与
  `docker/deploy/docker-compose.yml`（部署：postgres/redis/migrator/synapse/worker/nginx）。
  **MUST NOT** 用 `latest` 部署：tag 必须显式（`build-and-push.sh` 按 workspace 版本产出
  `<version>-amd64`）。
- **MUST NOT** 让主进程回落成"连不上数据库就无限重试"——启动失败要退出并由编排层重启。

### 13.5 发布与回滚

- 版本唯一源：`Cargo.toml` 的 `[workspace.package].version`；CHANGELOG 按
  Keep a Changelog + SemVer，分别记录**包版本**与 **DB 基线版本**。
- 发布顺序（跨仓）：后端 → SDK（`contract:sync` + `codegen`）→ 前端（`sdk-pin.json`）。
- 回滚顺序相反（前端 → SDK → 后端）。
- 数据库**不走"降级脚本"**：回滚 = 恢复最近备份 + 重放旧基线（`db_migrate.sh migrate`），
  演练入口见 `backup-restore-drill.yml`。

### 13.6 全栈验证（跨仓）

```bash
cd synapse-rust && cargo nextest run --workspace && cargo clippy --workspace --all-targets -- -D warnings
cd matrix-js-sdk && pnpm test && pnpm lint && pnpm contract:codegen:check && pnpm quality:contracts
cd Tjg && pnpm vitest run && pnpm vue-tsc --noEmit && node scripts/check-ratchet.mjs && node scripts/verify-sdk-pin.mjs
```

**MUST**：声称"跨仓完成"前跑完上面三组；任何一组没跑就不能说完成。

---

## 十四、安全与合规

### 14.1 凭证

**MUST NOT**：
- 在代码、文档、规则、测试夹具、compose 默认值里写**可用的默认管理员凭证**
  （`scripts/ci/check_no_default_admin_credential.sh` 会红）。
- 在仓库里提交任何真实密钥（`secrets-scan` 覆盖）。

**MUST**：
- 管理员账号只能通过显式初始化流程创建（见 `docs/synapse-rust/admin-registration-guide.md`）。
- 测试需要管理员时**运行时生成**一次性账号/口令，并在结束时清理。
- 密码哈希用 Argon2，成本参数从配置读，**MUST NOT** 硬编码。

### 14.2 敏感数据

| 数据 | 规则 |
|---|---|
| 密码 | 只存 Argon2 哈希；日志与错误里 MUST NOT 出现 |
| Access/refresh token | 存哈希或加密值；日志 MUST NOT 打印 |
| E2EE 密钥材料 | 私钥 MUST NOT 落服务端明文（见 `docs/synapse-rust/E2EE_SPEC_COMPLIANCE.md`） |
| 事件内容 | 日志 MUST NOT 打印 `content` 字段原文 |
| 媒体 | 访问必须经鉴权；URL 不可枚举 |

### 14.3 输入面

- 所有入参在 route 层校验（长度、格式、范围），**MUST NOT** 只靠数据库约束兜底。
- 外发 URL（联邦、webhook、预览）MUST 做 SSRF 防护：禁止内网/环回/元数据地址，
  并且有独立开关（`fed_proxy_*` 系列）。
- 文件路径拼接 MUST 用白名单与规范化校验，**MUST NOT** 直接把用户输入拼进路径。

### 14.4 日志

**MUST**：结构化日志（`tracing`），字段名稳定；错误日志必须带
`context`（动作）+ `cause`（根因），但**MUST NOT** 带请求体原文。

### 14.5 依赖与镜像

```bash
bash scripts/ci/supply_chain_gate.sh
```

`cargo-audit` / `cargo-deny` 的 advisory 结果、镜像扫描结果都按 CI 口径处理；
**MUST NOT** 用 `#[allow]` 或忽略列表掩盖真实漏洞，只能升级或写明不可利用的理由。

---

## 十五、性能规范

### 15.1 服务目标

| 指标 | 目标 | 来源 |
|---|---|---|
| API P95 | < 200ms | `docs/PERFORMANCE_BASELINE.md` |
| 连接池利用率 | 70% 告警 / 85% 严重 / 95% 熔断阈值 | 同上 |
| 缓存命中率 | > 80% | 同上 |
| 池规模 | min 5 / max 50（可配） | §4.7 |

### 15.2 强制规则

**MUST**：
- 热路径（`/sync`、`/messages`、`/send`、`/rooms/*/state`）改动必须附性能对比，
  且跑对应门禁：

  ```bash
  bash scripts/ci/compute_perf_gate.sh
  bash scripts/ci/pagination_perf_gate.sh
  bash scripts/ci/sliding_sync_perf_gate.sh
  ```

- 新查询必须能命中索引（`scripts/quality/explain_check.sh`），且 `EXPLAIN` 输出进 PR。
- 缓存键必须包含租户/用户维度，**MUST NOT** 出现跨用户命中的键设计。

**MUST NOT**：
- 在请求路径上做全表扫描、无界 `collect()`、无界 `join_all`。
- 为了"以后可能要"预取大量数据；按需加载 + 分页。

### 15.3 基准

Criterion 基准在 `benches/`；编译/运行入口见 `CLAUDE.md` 的 Benchmarks 段。
基准结果变化超过阈值时 MUST 在 PR 里解释。

---

## 十六、依赖管理

### 16.1 统一声明

**MUST**：第三方 crate 的版本只在 `[workspace.dependencies]` 声明一次，成员 crate 用
`{ workspace = true }` 引用。**MUST NOT** 在成员 crate 里写具体版本号。

### 16.2 版本号语义（纠正）

- Cargo 的 `"1.2"` **等价于** `"^1.2"`（允许 `1.x` 内升级），**不是**"锁死 1.2"。
- 要锁死某一版本必须写 `"=1.2.3"`；要锁补丁线写 `"~1.2.3"`。
- 因此本项目的选择是：**默认用 `"1.2"`（兼容升级），需要稳定性时用 `"=x.y.z"` 并在
  注释里写明锁定原因**（例如与 sqlx 宏缓存/协议兼容强相关的 crate）。
- `Cargo.lock` 必须入库（本项目是应用而非库）。

### 16.3 新增依赖清单

新增前 MUST 回答：
1. 标准库/现有依赖能否满足？（先搜 `synapse-common` 是否已有封装）
2. 维护活跃度、license、unsafe 用量（会被 `run_cargo_geiger.py` 计入）。
3. 是否引入重复依赖（`cargo tree -d`）。

```bash
cargo tree -d
python3 scripts/ci/check_duplicate_deps_ratchet.py
bash scripts/ci/supply_chain_gate.sh
```

`check_duplicate_deps_ratchet.py` 是棘轮：重复版本数只许减。
升级/降级依赖 MUST 更新 `docs/synapse-rust/DEPENDENCY_UPGRADE_TRACKER.md`。

---

## 十七、重复代码治理

| 判据 | 门禁 |
|---|---|
| 新增重复块 | `scripts/ci/check_duplication_ratchet.py`（只许减） |
| 重复的 trait 实现 | `scripts/ci/check_trait_ratchet.py` |
| 第二份基础设施实现 | 人工 review（铁律 2） |

**MUST**：
- 提取公共逻辑前先确认"语义相同"而不只是"代码长得像"；把两处**不同**语义硬合成
  一个函数比重复更糟。
- 提取位置优先 `synapse-common`（纯逻辑）或目标层的 `mod.rs`（同层共享）。
- 删除重复后 MUST 同步下调棘轮基线，避免留下静默回归额度。

---

## 十八、架构防腐与代码质量红线

> 本章回答一个问题：**这个仓库什么时候开始变成屎山，以及在它变坏之前怎么报警**。
> 原则层（为什么这些红线存在、铁律 10–12）在 `AGENTS.md`；本章只给**判据、阈值、动作**。
> 基线清单的单一事实源是 `docs/quality/BASELINE_INVENTORY.md`，本章不复制它的表。

### 18.1 十条红线（违反即阻断合入）

| 编号 | 红线 | 判据 | 现状上限 |
|---|---|---|---|
| R-01 | 单文件超 600 行 | `python3 scripts/ci/check_file_size_ratchet.py --staged` | `scripts/ci/file_size_baseline`，只降 |
| R-02 | 文本克隆率上升 | `python3 scripts/ci/check_duplication_ratchet.py` | `scripts/ci/duplication_baseline`，只降 |
| R-03 | 抽象面膨胀（trait 数） | `python3 scripts/ci/check_trait_ratchet.py` | `scripts/ci/trait_count_baseline`，只降 |
| R-04 | lint 豁免膨胀（`#[allow]`） | `python3 scripts/ci/check_clippy_allow_ratchet.py` | `scripts/ci/clippy_allow_baseline`，只降 |
| R-05 | 零引用 `pub` 项（有实现、无入口） | `cargo nextest run --test unit --features test-utils no_unreferenced_pub_items_beyond_baseline` | `scripts/ci/unreferenced_pub_baseline`，**双向**：新增死代码红；基线项被引用后没删行也红 |
| R-06 | 注释掉的源码声明（"取消注释即可启用"） | `python3 scripts/ci/check_no_commented_structs.py` | 零豁免（自带 `--mutation-check` 自证能红） |
| R-07 | 配置段定义了但没接线 | `python3 scripts/ci/check_config_sections_wired.py` | 零豁免：新增配置必须同提交接线 |
| R-08 | 测试桩"忽略参数却假装成功" | `python3 scripts/ci/check_mock_stub_drift.py` | `scripts/ci/mock_stub_drift_baseline`，只降 |
| R-09 | "名字声称覆盖、内容自造字面量"的测试 | `python3 scripts/ci/check_shape_only_tests.py` | 零豁免 |
| R-10 | 门禁不可达（写了 `check_*` 没人调用） | `python3 scripts/ci/check_gate_reachability.py` | 零豁免 |

**MUST**：撞红时合法的动作只有两个——**改小**（拆文件、合并实现、删入口）或**收紧基线并提交**（`--update`）。
**MUST NOT**：用以下方式"过红"：加 `--allow-new`、放宽基线、写"下不为例"注释、加 `#[allow(...)]`、把文件改名躲开扫描。
**MUST**：新增任何豁免（基线行、allowlist、`#[allow]`）必须在**同一处**写清**退役条件**（AGENTS.md 铁律 8 推论：什么情况下这道豁免失效、何时删）与**合并对象**（已有哪道门禁覆盖同一职责）；无退役条件的豁免按缺陷处理。
**MUST**：改动红线门禁自身后，用 `--mutation-check` 或故意违规文件证明它仍能变红（否则等于关掉了门禁）。

### 18.2 架构腐化预警指标（黄灯要写理由，红灯冻结新增）

| 指标 | 读数来源 | 黄灯（PR 里写一句"为什么现在不能拆"） | 红灯（先清理，暂停该处新增） |
|---|---|---|---|
| 单文件行数 | `scripts/ci/file_size_baseline` | 新增文件 ≥ 400 行，或存量文件单次 +50 行 | 破 600 行（R-01） |
| 单函数规模 | review | > 80 行 / 参数 > 7 / 嵌套 > 4 任一项 | 同时命中两项 |
| 跨层调用 | `python3 scripts/ci/check_web_layering.py` | 在已有例外清单里加一条 | 新增例外 |
| route 直连 storage | `bash scripts/ci/check_route_storage_boundary.sh` | "只是查一下" | 出现第二条独立路径 |
| 动态 SQL 生产站点 | `bash scripts/ci/check_sqlx_dynamic_ratio.sh` | 与基线持平但出现在新文件 | 任何上升 |
| 未实现端点 | `docs/synapse-rust/ROUTE_CONTRACT.md` | 新增 by-design 未登记 | 返回 501 却无台账条目 |
| 内部错误泄漏 | `python3 scripts/ci/check_internal_error_detail.py` | 与基线持平 | 任何上升 |
| 未收口审计条目 | `docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md` | 单轮新增 P3 ≥ 5 条 | P0/P1 越里程碑未关 |
| 测试有效性 | `python3 scripts/ci/check_shape_only_tests.py`、`python3 scripts/ci/check_mock_stub_drift.py` | 单文件出现 shape-only | 新增 shape-only 文件 |

**MUST**：黄灯必须在 PR 描述里给理由；同一处连续两个 PR 打黄灯，自动升级为红灯（先清理再继续）。
**MUST**：红灯期间该目录只允许"删除 / 拆分 / 合并"三类提交，不允许新增能力。

### 18.3 坏味道识别（看到就按对应动作处理）

| 症状 | 判定 | 动作 |
|---|---|---|
| 同一职责两份实现（含"新写一份更干净的"） | 全仓搜函数名/语义 | 删旧留新（铁律 1、2），不允许"并存一段时间" |
| 兼容残留：`#[deprecated]`、`*_v2`、`legacy_*`、feature 包住的死路径 | 唯一存在理由是"兼容旧行为" | 直接删（未发布无兼容义务） |
| 只做转发的模块/函数（一行调下一层） | 无逻辑、无类型收敛 | 内联回调用方或并入目标层（§9.4） |
| 注释掉的源码 / "取消注释即可启用" | R-06 判据 | 删除；真需要的能力用配置或 feature 正式实现 |
| 只有 1 个实现的 trait、1 个调用者的 helper、1 个变体的 enum | `grep -rn '<名字>' --include=*.rs` 计数为 1 | 内联；第二次出现再抽象（§19.2） |
| 布尔参数控制行为（`fn foo(x, strict: bool)`） | 调用点取值固定 | 拆成两个函数，或改成枚举表达意图 |
| 静默吞错：`unwrap_or_default()` / `.ok()` / `let _ =` 掩盖失败 | 失败会改变协议语义 | 改 `?` 传播或显式 `ApiError`（§7.7） |
| 手抄的常量（行数、文件数、版本、条数） | 与脚本 `--print` 不一致 | 改为引用现算脚本（§0.3） |
| 双份文档口径（同一事实两处描述） | 两处说法不一致 | 保留权威那份，另一处改成链接 |
| 预留扩展点：hook / 插件 / 事件总线 / 空 impl | 当前无第二实现 | 删除（§19.2） |
| 白名单只增不减 | 基线里有行但已无对应违规 | 收紧（`--update`） |
| "为了以后"的新表/新列/新配置 | 无调用方 | 不写（§19.1 Q3） |

### 18.4 技术债：只能以「棘轮 + 台账 + 期限」存在

**MUST NOT**：用 `TODO` / `FIXME` / `// 以后再说` / PR 评论当技术债台账——它们不会变红，也不会被检索。
**MUST**：技术债只有两种合法形态：

1. **棘轮冻结**：写进基线（方向只降），登记在 `docs/quality/BASELINE_INVENTORY.md`，并在基线文件头写明退役条件与合并对象。
2. **台账条目**：写进 `docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md`（living audit），带 P 级、证据（`路径:行号`）、关闭判据。

无编号的 `TODO` 视为死注释，review 阻断；带编号的必须同时存在台账条目。

清理批次 = 三件套，一次提交只做一件事：

1. **删除**：先删调用方、再删实现，同一提交内完成（避免留下中间态双实现）
2. **收紧基线**：`--update`，只降不升
3. **更新台账**：关闭条目附证据，不写"已完成"这类口水话

删代码批次必跑的附加门禁（棘轮会因"变好"而红，这是设计，不是 bug）：

```bash
python3 scripts/ci/check_ts_order_tiebreak.py
python3 scripts/ci/check_trait_ratchet.py
python3 scripts/ci/check_file_size_ratchet.py --staged
python3 scripts/ci/check_duplication_ratchet.py
```

节律：

- **每个里程碑收口**：跑 §18.5 清单，并至少关闭一条 P2 台账条目。
- **每个版本 tag 前**：`bash scripts/quality/preflight.sh` 全绿。
- 冻结项连续两个里程碑未动 → 在 living audit 升级为 P1，并在下一个里程碑开专属批次（不允许"永远 P3"）。

### 18.5 清理批次验收清单

- [ ] `git diff --stat` 里**只有删除与基线收紧**，没有顺带的功能改动（AGENTS R12）
- [ ] `cargo nextest run --test unit --features test-utils no_unreferenced_pub_items_beyond_baseline` 绿
- [ ] 基线 `--update` 后重跑对应门禁全绿，且数值只降不升
- [ ] 台账条目已关闭并附证据（`路径:行号` 或命令输出）
- [ ] 引用被删符号/文件的文档已同步（`python3 scripts/ci/check_script_refs.py`、`python3 scripts/ci/check_doc_line_refs.py`）
- [ ] `bash scripts/quality/preflight.sh` 绿

---

## 十九、功能开发边界与最小可行实现

> 本章治"过度开发"：**没被证明必要的代码是负债，不是资产**。第 1 条管"该不该做"，
> 第 2 条管"有没有做多"，第 3 条管"做到什么程度算够"。

### 19.1 需求必要性五问（MUST 在 PR / issue 里逐条回答）

| 问 | 内容 | 不合格示例 |
|---|---|---|
| Q1 上游依据 | spec 章节号 / MSC 编号 / Synapse 行为快照 / 或"上游也没有，因此 by-design" | "觉得应该有" |
| Q2 现有能力 | 先查 §10 路由契约、§11.5 MSC 台账、`synapse-common`；能靠配置或复用满足就不写新代码 | "没搜过，直接新写一份" |
| Q3 调用方 | 至少一条真实调用路径（函数名 + 调用点）；跨仓消费者（matrix-js-sdk / Tjg）也要点明 | "将来前端会用"（必撞 R-05） |
| Q4 维护成本 | 新增表 / 列 / 配置项 / 路由 / 后台任务 / 依赖，每项都是**永久负债**；逐项说明为什么现有结构放不下 | 只写"改动很小" |
| Q5 验收断言 | 一条**能先红**的测试 + 一条失败路径断言（§12.1） | 只写"手工验证过" |

结论必须显式三选一：

- **做** → 附五问答案，进入 §19.3
- **不做（by-design）** → 按 §19.4 登记到对应台账
- **延后** → 登记 + 写明触发条件（"什么信号出现才做"），**MUST NOT** 只写"排期未定"

### 19.2 过度设计校验（MUST NOT 清单）

| 反模式 | 为什么禁 | 判定 |
|---|---|---|
| 为"以后可能"加参数 / 开关 / 枚举变体 | 未发布无兼容义务（铁律 1） | 参数只有当前调用点会传的取值 |
| 单实现 trait、单调用者抽象层 | 多一层跳转、零收益 | 调用点计数 = 1 |
| 预留扩展点（hook / 插件 / 事件总线 / 空 impl） | 抽象会固化错误假设 | 当前无第二实现 |
| 新增 crate / 表 / 后台任务 / 依赖 | 每项都是长期负债 | 未过 §19.1 Q4 |
| 处理"不可能发生"的防御性分支 | 框架与内部契约已保证 | 需要构造非法状态才能触发 |
| 无数据的性能优化 | 不知道热点的优化是赌博 | 没有 `EXPLAIN` 或 bench 证据（§15） |
| 用 feature 表达运行时开关 | feature 只做模块裁剪（§1.4） | `#[cfg(feature = ...)]` 改变了运行时行为 |
| "完整但没人调"的 API | 死代码来源 | 新增 `pub` 项无调用方 |

**Rule of Three**：第二次出现再抽象。第一次只写具体实现——复制两份是允许的，第三份出现才提取。

### 19.3 最小可行实现（MVP）规范

实现顺序（MUST 按序，不许跳步）：

1. 在现有层里改**最小一处**，先跑通一条真实路径
2. 补一条能红的测试（§12.1），再补一条失败路径
3. 只有第二次出现同类需求时，才允许提取抽象 / 加配置 / 加开关

规模预算（review 判据；超标要在 PR 里解释或拆 PR）：

- 新增代码 ≤ 400 行（不含测试）
- 触达层 ≤ 3（route → service → storage 的实际改动层）
- 新增文件：每个都要回答"为什么不能放进已有文件的哪个位置"
- 单 PR 只允许一个动机（一个 bug / 一个能力 / 一次清理）

**最小 ≠ 简陋**：以下四项不允许省，缺一项即视为未完成：

- **错误映射**：每个失败分支都落到 §7.2 的 `ApiErrorKind`，不得"500 + 原样 Text"
- **超时与背压**：外部调用带超时，重任务带 `Semaphore` 或队列（§8.7–8.9）
- **可观测**：关键路径有日志或指标（否则 §18.2 的"未埋点"会持续累积）
- **测试**：一条端到端 + 一条反向

交付定义：PR 里给出红→绿的**命令与输出**（先证据、后结论）。

### 19.4 by-design 登记格式（"不做"也要留痕）

三列表，与 §11.5 同形：`能力 / 端点` | `上游行为` | `本实现口径（为什么不做 / 如何降级）`。

登记位置按类型选：路由 → `docs/synapse-rust/ROUTE_CONTRACT.md`；MSC → `docs/synapse-rust/MSC_SEMANTICS.md`；服务端语义 → living audit。
**MUST NOT** 只写"暂不支持"——必须写清客户端会看到什么（错误码 / 降级行为）。

### 19.5 反过度开发的可执行校验

```bash
python3 scripts/ci/check_config_sections_wired.py                      # 新增配置段必须接线
python3 scripts/ci/check_trait_ratchet.py                              # 抽象面只降
python3 scripts/ci/check_duplication_ratchet.py                        # 提取前确认"语义相同"，不是"长得像"
cargo nextest run --test unit --features test-utils no_unreferenced_pub_items_beyond_baseline
git diff --stat HEAD~1 -- '*.rs'                                       # 规模预算的人工判据
```

---

## 二十、迭代约束、重构与清理机制

### 20.1 重构的触发条件（不做"随手重构"）

**MUST 开独立重构批次**（任一满足即触发，不许"下次再说"）：

1. 同一函数在本里程碑内被修改第 3 次
2. 单文件接近或突破 600 行（R-01）
3. 同一逻辑被复制第 3 次（Rule of Three 到期）
4. 同一个 bug 修了第 2 次（说明结构错，不是实现错）
5. 为了写测试不得不 mock 内部实现（耦合信号）
6. 一次改动被迫横跨 3 层且无法在单层收口
7. 需要给门禁新增豁免才能通过（结构在对抗规则）
8. 两位以上 reviewer 指出同一处

**MUST NOT**：

- 在功能 PR 里夹带重构（AGENTS R12「先修再转」）
- 未记录 before 基线就重构（先量，再改，再量）
- 以"统一风格"为由全仓改名或格式化（走独立 PR）
- 用"重写"代替"删除"（先证明旧实现无入口，再删）

重构批次形态：**单意图 + 行为保持 + 测试不改即绿**。若必须改测试，那是改契约，必须在 PR 里单独说明并附理由。

### 20.2 迭代优先级判定

| 级别 | 定义 | 例子 |
|---|---|---|
| P0 | 数据 / 安全 / 协议正确性 | 事件写入错误、鉴权绕过、联邦签名校验错误 |
| P1 | 假绿与静默失败 | 门禁不工作、错误被吞、测试自造数据 |
| P2 | 性能与可维护性 | N+1、重复实现、文件超限 |
| P3 | 体验与文档 | 日志措辞、文档过期 |

排序（MUST，冲突时按序）：**§18.1 红线 → 上游 spec 兼容与正确性 → 新增能力 → 体验与文档**。

同级别内的偏好（SHOULD）：删 > 加；降噪 > 增多门禁；收紧棘轮 > 新增门禁；小步 PR > 大改。

**MUST NOT**：

- 以覆盖率数字为目标写测试（会产出 shape-only，R-09）
- 以"顺便优化"扩大 PR 范围（R12）
- P0 未关闭时该模块仍接受新增能力（P0 期间该模块只允许修复）

优先级变更留痕：写入 living audit（谁改、为什么、影响哪条）。

### 20.3 死资产清理（六类，各有判据）

| 类型 | 判据 | 删除要点 |
|---|---|---|
| 死代码 | `no_unreferenced_pub_items_beyond_baseline`、`python3 scripts/ci/check_no_commented_structs.py` | 先删调用方再删实现，同提交完成 |
| 死配置 | `python3 scripts/ci/check_config_sections_wired.py` | 配置段 + `homeserver.yaml` 示例 + 文档三处同删 |
| 死路由 | `bash scripts/contract/check_route_contract.sh` + `docs/synapse-rust/ROUTE_CONTRACT.md` | ledger、路由、fixture、台账同批更新（§10.2） |
| 死表 / 死列 | 全仓搜索表名 / 列名零命中 | 按 §5 破坏性变更流程；同批更新 `migrations/INDEXES.md`、契约用例与文档计数 |
| 死文档 | `python3 scripts/ci/check_doc_links.py`、`python3 scripts/ci/check_doc_line_refs.py` | 过期计划标 HISTORICAL 或删除，不留在活跃索引里 |
| 死基线 | 门禁报"基线过期 / 变好也红" | `--update` 收紧或删行，同批更新 `docs/quality/BASELINE_INVENTORY.md` |

**MUST**：删除顺序固定为 调用方 → 实现 → 基线 → 台账 → 文档，一次提交内完成。
**MUST NOT**：留下"已停用"的中间态（注释掉的注册、恒 false 的开关、不会再被调用的 `pub`）。

### 20.4 每轮迭代自检（可直接贴 PR 描述）

- [ ] §19.1 五问已答，结论是"做"而不是"顺手做"
- [ ] 没有新增 trait / 配置项 / 表 / 依赖，或每一项都过了 Q4
- [ ] 没有新的 `TODO`、注释掉的代码、零引用 `pub` 项
- [ ] §18.1 红线全绿；§18.2 黄灯已写理由
- [ ] 测试先红后绿，且含一条失败路径
- [ ] 若本次是清理批次：走了 §18.5 清单

---

## 二十一、规则验证矩阵

跑完下面这组，本文件的"可执行、可验证"才算成立：

| 规则域 | 命令 | 红灯含义 |
|---|---|---|
| SQL 静态化 | `bash scripts/ci/check_sqlx_dynamic_ratio.sh` | 新增未登记的动态 SQL，或静态化回退 |
| `.sqlx` 缓存 | `bash scripts/ci/check_sqlx_cache_fresh.sh --compile` | 改了 SQL 没带缓存增量 |
| 迁移一致 | `python3 scripts/check_migration_consistency.py` | 基线与契约用例/schema 不一致 |
| 索引记账 | `python3 scripts/ci/check_doc_metrics.py` | `INDEXES.md` 与基线 SQL 索引数不符 |
| 时间字段 | `python3 scripts/ci/check_schema_timestamp_convention.py` | 新增可空时间列或漏 DEFAULT |
| 分层 | `bash scripts/ci/check_route_storage_boundary.sh` | route 越过 service 直接查库 |
| Web 分层 | `python3 scripts/ci/check_web_layering.py` | 新增 allowlist 或跨层调用 |
| 路由语法 | `python3 scripts/ci/check_axum_path_syntax.py` | 用了 `:param` 或非法路径 |
| 未实现端点 | `python3 scripts/contract/check_unsupported_endpoints.py` | 501/404 语义与台账不符 |
| 错误脱敏 | `python3 scripts/ci/check_internal_error_detail.py` | 内部细节进了响应体 |
| lint | `bash scripts/ci/check_clippy.sh all` | 命中 deny 级 lint（unwrap 等） |
| unsafe | `python3 scripts/ci/run_cargo_geiger.py` | 生产 unsafe 计数上升 |
| 文档度量 | `python3 scripts/ci/check_doc_metrics.py` | 文档数字漂移（含本文件两处锚点） |
| 脚本文档引用 | `python3 scripts/ci/check_script_refs.py` | 文档引用了不存在的脚本 |
| 配置接线 | `python3 scripts/ci/check_config_sections_wired.py` | 配置项读了但没生效 |
| 文件体量（R-01） | `python3 scripts/ci/check_file_size_ratchet.py --staged` | 文件破 600 行，或基线外新增 |
| 复制粘贴（R-02） | `python3 scripts/ci/check_duplication_ratchet.py` | 克隆率高于基线 |
| 抽象面（R-03） | `python3 scripts/ci/check_trait_ratchet.py` | trait 数上升 |
| lint 豁免（R-04） | `python3 scripts/ci/check_clippy_allow_ratchet.py` | `#[allow]` 计数上升 |
| 零引用 `pub`（R-05） | `cargo nextest run --test unit --features test-utils no_unreferenced_pub_items_beyond_baseline` | 新增「有实现、无入口」的项 |
| 注释代码（R-06） | `python3 scripts/ci/check_no_commented_structs.py` | 注释里出现源码声明 |
| 测试桩漂移（R-08） | `python3 scripts/ci/check_mock_stub_drift.py` | 桩忽略参数却回报成功 |
| 假绿测试（R-09） | `python3 scripts/ci/check_shape_only_tests.py` | 测试名字声称覆盖、内容自造字面量 |
| 门禁可达性（R-10） | `python3 scripts/ci/check_gate_reachability.py` | 新增 `check_*` 没挂任何车道 |
| 架构防腐总闸（§18） | `bash scripts/quality/preflight.sh` | 任一红线或预警门禁未过 |

另：本文件引用的所有仓库路径由本地守卫
`workspace_rules_reference_paths_exist`（在 `tests/unit/doc_credibility_guard_tests.rs`）
校验存在性——它同时覆盖 markdown 链接与反引号路径，且 `.trae/` 在 CI 缺席时跳过。

---

## 二十二、相关文档

| 文档 | 用途 |
|---|---|
| `AGENTS.md` | 架构、SQLx 静态化 R1–R13、反冗余铁律的**唯一权威** |
| `TESTING.md` | 测试金字塔、门禁分层、改动面 → 必跑套件 |
| `CLAUDE.md` | 常用命令、踩坑经验 |
| `docs/synapse-rust/API_COVERAGE_REPORT.md` | 上游对齐基线与覆盖计数 |
| `docs/synapse-rust/ROUTE_CONTRACT.md` | 路由契约与差异台账 |
| `docs/synapse-rust/MSC_SEMANTICS.md` | MSC 语义与开关默认值 |
| `docs/synapse-rust/E2EE_SPEC_COMPLIANCE.md` | E2EE 合规口径 |
| `docs/synapse-rust/DEPENDENCY_UPGRADE_TRACKER.md` | 依赖升级台账 |
| `docs/synapse-rust/admin-registration-guide.md` | 管理员初始化 |
| `migrations/README.md` | 迁移机制（单基线、内容哈希、记账表） |
| `migrations/INDEXES.md` | 索引清单与理由 |
| `docs/PERFORMANCE_BASELINE.md` | 性能基线与阈值 |
| `docs/audit/` | 审计报告与未收口事项登记 |
| `docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md` | living audit：技术债台账（P 级 + 关闭判据） |
| `docs/quality/BASELINE_INVENTORY.md` | 棘轮基线清单（消费者 + 方向 + 退役条件） |
| `CONTRIBUTING.md` | PR 流程、提交规范、DCO |
| `CHANGELOG.md` | 版本变更（包版本 / DB 基线双线） |

---

## 二十三、版本历史

### v3.2.0（2026-12-15）

§9.3 新增「配置面三原则（MUST）」：单一事实来源（环境变量仅限 YAML 不能写或显式临时
覆盖，且启动必须可观测）、写完必须生效或明确报错（禁止静默忽略/覆盖）、兼容靠诊断
与映射而非双轨 schema（保留 `server:` 嵌套形状，对上游片段给定向错误 + 映射文档）。

### v3.0.0（2026-12-12）

**修正的事实性错误**（旧版会误导 agent 写出被 CI 拒绝的代码）：

1. 删除 `query_as::<_, User>(...)` 示例，改为 `query_as!` 宏（旧示例与 SQL 静态化
   规则 R1 完全相反）。
2. `ApiError` 由虚构的 `enum { BadRequest(String), … }` 更正为真实的
   `struct { kind, code, message, cause }`，并补 `ApiErrorKind` ↔ HTTP 全表。
3. 迁移规范由 `YYYYMMDDHHMMSS_description.sql` + 回滚脚本，更正为
   **单基线 add-only + 内容哈希重放 + 自建 `schema_migrations`**，并明确
   回滚 = 恢复备份 + 重放基线。
4. 删除明文默认管理员凭证（与 `check_no_default_admin_credential.sh` 冲突）。
5. 更正 Cargo 版本锁定语义（`"1.2"` 等价 `"^1.2"`）。
6. 更正路由清单函数名为 `derived_route_manifest()`（旧文写作
   `declared_route_manifest_for()`，该符号不存在）。
7. 删除手抄的代码行数/文件数/rustc 小版本，改为指向现算脚本与
   `rust-toolchain.toml`（历史上这些数字持续漂移）。
8. 删除未执行的"服务合并建议"清单（与铁律 1/7 冲突：臆测清单会诱导无谓重构）。
9. 明确根 crate 的 `panic = "allow"` 与 workspace 的 `panic = "deny"` 冲突，
   新代码一律按 `deny` 执行。

**新增章节**：§0 使用说明与权威映射、§4 数据库访问与静态化（重点）、§7 错误处理、
§8 异步与并发、§11 上游对齐与 MSC 迁移、§13 构建/CI/部署、§21 规则验证矩阵。

**结构变更**：章序重排为「概述 → 字段 → Schema → DB 访问 → 迁移 → 编码 → 错误 →
异步 → 架构 → API → 上游 → 测试 → 构建 → 安全 → 性能 → 依赖 → 去重 → 验证 →
文档 → 历史」。**§2.2 编号保持不变**（被 `check_schema_timestamp_convention.py`
与 `schema_timestamp_baseline` 引用）。

### v3.1.0（2026-12-12）

**新增章节**（针对"防屎山 / 防过度开发"，原则层同步写进 `AGENTS.md` 铁律 10–12）：

1. **§18 架构防腐与代码质量红线**：十条红线（R-01…R-10，每条附可执行判据与基线方向）、
   九项架构腐化预警指标（黄灯写理由 / 红灯冻结新增）、十二条坏味道识别表、
   技术债「棘轮 + 台账 + 期限」三要素与清理节律、清理批次验收清单。
2. **§19 功能开发边界与最小可行实现**：需求必要性五问（Q1–Q5）、过度设计 MUST NOT 清单
   与 Rule of Three、MVP 实现顺序与规模预算、四项非功能底线、by-design 登记格式。
3. **§20 迭代约束、重构与清理机制**：八条重构触发条件与四条禁止项、P0–P3 优先级与
   排序规则、六类死资产清理判据与固定删除顺序、每轮迭代自检清单。

**事实性修正**：迁移一致性脚本的路径更正为 `scripts/check_migration_consistency.py`
（旧文误挂在 `scripts/ci/` 下，该脚本实际在 `scripts/` 根）；
§9.5 反冗余铁律摘要由 9 条扩到 12 条，与 `AGENTS.md` 对齐。

**结构变更**：§18/§19/§20 原为「规则验证矩阵 / 相关文档 / 版本历史」，本次让位给新章节，
三者顺延为 §21/§22/§23，正文内部引用同步更新。**§2.2 编号与 §1.3 的测试文件数锚点
保持不变**（分别被时间戳门禁与 `check_doc_metrics.py` 锁定）。

### v2.7.3（2026-12-12）

时间字段统一为 `NOT NULL DEFAULT` 的棘轮登记；补充 `updated_ts` 口径。

### v2.7.0（2026-12-09）

新增 SQLx 静态化章节与四道门禁；补充 `.sqlx` 缓存入库要求。

### v2.6.0（2026-11）

补充分层边界与路由契约要求；加入反冗余铁律摘要。
