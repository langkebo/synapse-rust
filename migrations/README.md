# 数据库迁移说明

> 最后更新: 2026-12-03

## `schema_migrations` 的稳态（2 行，by-design）

统一基线只有一个迁移文件，因此 `schema_migrations` 的稳态就是 **2 行**：

| version | 来源 |
|---|---|
| `0` | 容器初始化时由 `docker/deploy/scripts/init-db.sql` 写入 |
| `00000000_unified_schema_v12` | `docker/db_migrate.sh` 记录的统一基线 |

**基线内容原地变更（add-only 自愈）不会新增行**：`db_migrate.sh` 用**文件内容哈希**
判定「已应用但内容变了」，命中时会重放该基线并 `ON CONFLICT (version) DO UPDATE`
刷新 `checksum` / `applied_ts`（不新增版本行，否则会撞 `uq_schema_migrations_version`）。
所以「仍是 2 行」是正确状态，并不代表自愈没生效。核对方法是比对库里的
`checksum` 与当前文件的 MD5：

```console
$ docker exec synapse-postgres psql -U synapse -d synapse \
    -tAc "SELECT version, checksum, applied_ts FROM schema_migrations ORDER BY id;"
$ md5sum migrations/00000000_unified_schema_v12.sql   # macOS: md5 -q
```

> 2026-11-15 实测：`00000000_unified_schema_v12` 的 `checksum` 与当前文件 MD5 一致，
> 说明 `71dbc3f33` 的 add-only 自愈已随最近一次迁移重放生效。

## 唯一真相源（single source of truth）

`migrations/` 是**唯一**的迁移目录。`docker/deploy/` 的 migrator 直接绑定挂载本目录：

```yaml
# docker/deploy/docker-compose.yml
- ../../migrations:/migrations:ro
```

历史上 `docker/deploy/migrations/` 曾是一份**手工同步的副本**，并因此静默漂移。
**漂移数字的唯一真相源就是本节**（`AGENTS.md` / `CLAUDE.md` / `docker/deploy/README.md` /
`docs/audit/DB_REVIEW_2026-09-17.md` §15.4 M10 只做简短引用，不重述口径）：

| 口径 | 数量 |
|---|---|
| 副本独有文件总数（相对权威 `migrations/`） | **131** |
| 其中 `archive/` 子目录（权威目录没有 `archive/`） | **49** |
| 其中非 `archive/` 的副本独有文件 | **82** |
| 其中 v7 血统**正向**迁移（再去掉 `.undo.sql` 回滚文件） | **42** |

同时该副本**缺失 13 个新迁移**（`schema_p1_federation_and_integrity`、
`schema_p2_data_integrity`、`schema_p3_perf`、`schema_cleanup_dedup_and_dead_code`、
`extend_room_version_check`、`event_relations_pagination_index` 等），
导致**全新部署建出的 schema 缺少这些修复**。该副本已删除（2026-09-11）。

复算命令（在死副本尚存的最后一个提交 `2b16dc3c^` 上；实测 `p=db386a51`）：

```console
$ p=$(git rev-parse 2b16dc3c^)
$ comm -23 <(git ls-tree -r --name-only $p -- docker/deploy/migrations | sed 's|docker/deploy/migrations/||' | sort) \
           <(git ls-tree -r --name-only $p -- migrations | sed 's|migrations/||' | sort) > /tmp/copy_only.txt
$ grep -c . /tmp/copy_only.txt                                    # 131  副本独有总数
$ grep -c '^archive/' /tmp/copy_only.txt                          #  49  其中 archive/ 子目录
$ grep -vc '^archive/' /tmp/copy_only.txt                         #  82  非 archive 的副本独有文件
$ grep -v '^archive/' /tmp/copy_only.txt | grep -vc '\.undo\.sql$' #  42  再去掉回滚文件的正向迁移
```

> ⚠️ **不要再创建 `docker/deploy/migrations/` 副本。**
> `scripts/check_migration_consistency.py` 会在检测到陈旧副本或 compose 未挂载权威目录时失败，
> 该检查是 CI 的阻塞步骤（`.github/workflows/ci.yml` 的 `Migration consistency`）。

> ℹ️ 曾尝试用符号链接替代副本，**不可行**：BSD/macOS `find` 不跟随作为搜索根的符号链接，
> `find "$MIGRATIONS_DIR" -maxdepth 1 -type f -name '00000000_unified_schema_v*.sql'`
> 会匹配为空，migrator 直接报 "找不到统一基线脚本"。

## 前置要求（Prerequisites）

基线脚本的第一段就是扩展声明，**依赖目标数据库已安装这两个扩展的 contrib 包**：

```sql
CREATE EXTENSION IF NOT EXISTS pgcrypto;   -- 提供 gen_random_uuid()
CREATE EXTENSION IF NOT EXISTS pg_trgm;    -- 提供 trigram 索引（GIN gin_trgm_ops）
```

| 项 | 要求 |
|---|---|
| PostgreSQL 版本 | **13+**（`gen_random_uuid()` 需 pgcrypto；PG13+ 内置 `gen_random_uuid()` 但本基线仍显式 `CREATE EXTENSION pgcrypto` 以兼容更早版本与复制环境） |
| 必需扩展 | `pgcrypto`（uuid 生成，用于 `devices` / `rooms` / `access_tokens` 等表默认值）、`pg_trgm`（模糊/trigram 索引） |
| 扩展安装包 | `postgresql-contrib`（Debian/Ubuntu）或 `postgresql13-contrib`（RHEL 系）；托管 PG（RDS / Cloud SQL / 阿里云 RDS）默认已含 |
| 建库角色权限 | 需要 **数据库级 `CREATE` 权限**（或 `SUPERUSER`）以执行 `CREATE EXTENSION`。若扩展已由 DBA 预先安装，迁移角色仅需 `USAGE`，无需 `CREATE` |
| `CREATEROLE` / 表空间 | 不需要；基线只创建表/索引/触发器，不创建角色、不指定表空间 |

> **部署提示**：`CREATE EXTENSION` 需要超级用户或具备 `CREATE` 权限的库主。若运行迁移的
> 角色是受限角色（如仅 `DML`），请由 DBA 先在其数据库中执行上述两条 `CREATE EXTENSION`
> 语句，再运行迁移器；否则基线会在第一段直接失败。
>
> 自带白名单的托管 PG 若未启用 `pg_trgm`，可在控制台打开该扩展，或与 DBA 确认可用性。

## 目录结构

```
migrations/
├── 00000000_unified_schema_v12.sql           # v12 统一基线（当前活跃，新环境唯一建库入口）
├── INDEXES.md                                # 索引治理文档（部分索引/复合索引/设计原则）
└── README.md                                 # 本文件
```

**当前活跃链路**: **只有 1 个 forward SQL 文件**（`00000000_unified_schema_v12.sql`，已含全部扩展表）。历史时间戳迁移与扩展文件均已折入/删除，目录下不存在时间戳增量文件、扩展文件、`.undo.sql` 文件，也不存在 `archive/` 子目录。

> **目录下必须只有一个基线文件。** 历史基线（v8/v10/v11）一旦与最新基线并存，
> 迁移器会把它们当"增量迁移"再执行一遍并写进 `schema_migrations`，导致本地机器
> （磁盘可能有残留）与 CI 全新检出的 schema 分叉。两个入口都会按
> `00000000_unified_schema_v*.sql` 模式跳过所有历史基线，`tests/unit/migration_consistency_tests.rs`
> 也守着"只能有一个基线"这条不变式。v11 已随 v12 迭代从磁盘移除，
> 需要查阅时用 `git show bddd6109^:migrations/00000000_unified_schema_v11.sql` 取回；
> 下文凡引用 "v11 第 N 行" 的审计记录均为历史快照。

> 校验脚本位于 **`scripts/`**（本目录下没有）：
> - `scripts/check_migration_consistency.py` — 检查单一真相源、compose 挂载、undo 配对、命名一致性与**破坏性变更审计**（见「回滚（undo）」）
> - `scripts/check_baseline_consolidation.py` — 检查 v* baseline 是否吸收所有增量迁移

> 目录下不存在 `archive/` 子目录：v8 及更早基线已随 v11/v12 迭代从仓库移除。
> schema 健康回归统一走当前基线 —— `scripts/ci_schema_health_check.sh` 通过
> `docker/db_migrate.sh migrate` 建库，不再引用任何旧基线文件。新环境使用 v12 基线建库。

### 为什么只有一个 baseline：`ENABLED_EXTENSIONS` 不能裁剪表结构

`00000000_unified_schema_v12.sql` 是**全特性基线**，已包含全部扩展表（cas / saml /
friends）。历史上还有一个 `00000001_extensions_v10.sql`，它定义的 14 张表 + 1 个索引
**逐对象都已在 v12 中**、且同样使用 `IF NOT EXISTS` —— 也就是说应用它是个**空操作**，
它只是同一份 DDL 的第二份副本（违反"同一职责只允许一份实现"）。该文件及其过滤映射
`extension_map.conf` 已**删除**：

- `docker/db_migrate.sh`、`docker/deploy/scripts/container-migrate.sh`、
  `scripts/reset_database_v12.sh` 现在都只按文件名顺序应用 `migrations/*.sql`，
  没有任何扩展过滤分支；
- 测试模板（`synapse_common::test_isolation`）的基线字符串现在就是 v12 本身
  （内容指纹随之变化，会铸造一次新模板，属预期行为）。

`ENABLED_EXTENSIONS` 仍然存在，但它**只**决定 `deploy.sh` 编译哪些 cargo feature
（见 `--features` 选择），**不参与**建表。想要按特性裁剪表结构，唯一正确的做法是把
扩展表从 baseline 中拆出去（当前未做，也不建议在没有明确需求时做）。

## 新增迁移流程（务必同步折入 baseline）

CI 只用 `migrations/` 这一份迁移源建库（`docker/db_migrate.sh`，psql 逐文件、
autocommit），因此**每次新增时间戳迁移后，必须把幂等的增量变更（新表/新列/新索引，
须用 `IF NOT EXISTS` / `ADD COLUMN IF NOT EXISTS`）同步折入
`00000000_unified_schema_v12.sql` 尾部**，否则 CI 的 DB 会缺表/列/索引。

提交前请运行一致性检查：

```bash
python3 scripts/check_baseline_consolidation.py
python3 scripts/check_migration_consistency.py
```

历史上曾漏吸收 10 个迁移（federation_dead_letter_queue、login_tokens、
saml_pending_requests、room_event_txn_dedup 等，commit 2d453089/bf85f23f 已折入），
此检查脚本即为防止复发而设。

### 改 baseline 后必须让测试模板重新铸造（2026-09-18 修复）

集成测试的 schema 来自 `synapse-test-utils` 铸造的**共享模板**
（`test_template_v<rev>_<fingerprint>`），模板名由 `template_schema_fingerprint()`
计算，其输入**必须**包含 `migrations/` 下每个 `.sql` 的**内容**：

- 该函数原先写作 `PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations")`，
  即 `synapse-test-utils/migrations` —— 该目录不存在，`read_dir` 失败后指纹退化成
  常量 `migrations-dir-missing`。后果是**改 baseline 不会重建模板**：本次把
  `e2ee_audit_log.device_id` 改成可空后，测试仍跑在旧 schema 上，必须手动
  `DROP SCHEMA test_template_v2_*` 才生效。
- 现已改为从 `CARGO_MANIFEST_DIR` 向上查找含 `.sql` 的 `migrations/`（找不到即
  fail loudly，而不是静默沿用陈旧模板），并以**文件内容哈希**而非 `(长度, mtime)`
  参与指纹 —— `git checkout` 会改 mtime 而不改内容（多余重建），等长编辑则可能
  两者都不变（陈旧模板继续被使用）。
- 推论：**baseline 的任何改动都会让下一次集成测试重新铸造模板**（首次约 35–60s），
  这是预期行为，不要"优化"掉；反之，若改 baseline 后测试行为毫无变化，
  先怀疑模板指纹没有真的改变。

### 迁移器校验和是**内容** md5，内容漂移时容错重放（2026-09-18 修复）

`schema_migrations.checksum` 曾写入 `md5(filename)` —— 每个文件一个常量，因此
**看不出 baseline 被编辑过**。本仓库的约定是把 schema 变更直接折入
`00000000_unified_schema_v12.sql`，于是迁移器看到"版本相同、已应用"就静默跳过，
已部署的库根本无法通过 `migrate` 升级（commit `43c29105` 修复）。

现状（`docker/db_migrate.sh`）：

- `file_content_checksum()` 对文件**内容**取 md5（`md5sum` / BSD `md5` / `cksum` 兜底）；
- `init_database()` 比对 `schema_migrations` 记录值与当前内容哈希：不相同即打印
  `基线内容已变化，重放基线以应用变更`，并**以容错模式重放**基线（基线幂等：
  只有 `IF NOT EXISTS` / `DROP IF EXISTS`、幂等 seed，以及建唯一索引前的必要去重；
  其余数据修复见 §数据回填脚本）；
- 记录值缺失（列或行为空）同样走重放路径，不会静默放过。

判据：`grep -n 'file_content_checksum\|基线内容已变化，重放' docker/db_migrate.sh`。

## 死表清理（已于 2026-09-14 完成，原计划留待 v12）

v11 baseline 曾包含 `openclaw_connections` / `ai_conversations` / `ai_connections`
三张表及其触发器（openclaw 源码已于 commit 67e66bf4 彻底删除）。

**已于 2026-09-14 直接在本 baseline 中删除，未等到 v12**，理由：

1. 项目**未发布、无外部用户、无生产数据**（`AGENTS.md` 铁律 1），不存在"已应用过
   的迁移不可修改"的兼容义务 —— 该义务的前提是有存量部署需要保护。
2. 即使保留独立的 DROP 迁移也无效：当时的测试路径（`build_sqlx_migration_source.py`，
   已于 2026-09-20 随 `sqlx migrate run` 一并删除）只选 baseline + extension +
   `V*` 迁移，时间戳命名的 DROP 迁移**根本不会被执行**。因此"留待 v12"在实践中
   等于永久不清。

本次共删除 **23 张零引用表**（Rust 全仓 `\b<表名>\b` 引用计数为 0）：
`user_account_data`、`voice_messages`、`user_reputations`、`typing_stream`、
`security_events`、`room_stats_current`、`room_parents`、`receipts_linearized`、
`reaction_aggregations`、`presence_stream`、`password_history`、
`openclaw_connections`、`migration_audit`、`ip_blocks`、`federation_inbound_events`、
`federation_blacklist_config`、`event_forward_extremities`、`destination_retry_timings`、
`ai_messages`、`ai_generations`、`ai_conversations`、`ai_connections`、`ai_chat_roles`。

同时删除 25 条显式 `CREATE INDEX`、54 条 `COMMENT ON COLUMN`、4 处
`pg_constraint` FK 补丁、3 个 AI 触发器 DO 块。

> **验证方式**（这是迁移改动唯一可靠的证明）：把改动前/后的 baseline 分别应用到
> 两个**全新数据库**的 `public` schema，比对结果：
> 两侧均 0 error；表数 255 → 232（差恰好 23）；`EXCEPT` 双向差集为 23 / 0 ——
> 即除了这 23 张表，schema 完全一致。另验证 baseline + extensions 组合应用
> 亦为 0 error，且 `voice_messages` 不再被扩展文件重建。

> ✅ **2026-10-23 订正**：下面两条的原文写「尚未修复」，实际**早已修好**。实测
> `grep -c "table_schema = 'public'" migrations/00000000_unified_schema_v12.sql` → **0**：
> `typing` 的复合主键守卫已改成 `WHERE conrelid = 'typing'::regclass AND conname = 'pk_typing'`，
> `user` 表的约束块同样改为按对象名判定。也就是说两条失败模式（重复添加主键 / 约束已存在）
> 都不再成立。原描述保留作沿革 —— **"尚未修复"这类论断也要回 HEAD 验一遍再引用**。
>
> ⚠️ **（以下为 2026-09 的原始记录，状态见上）顺带发现两个既有缺陷**：
> 1. `-- typing composite PK` 的守卫写作
>    `WHERE table_schema = 'public' AND ...`，**硬编码 public**。若把 baseline 应用到
>    非 `public` schema（测试隔离正是如此），守卫会误判为"不存在"而重复添加主键，
>    报 `multiple primary keys for table "typing"`。
> 2. `-- user 表其他 user_id 字段` 的 DO 循环同样硬编码 `table_schema = 'public'`，
>    且是**全文件唯一没有 `IF NOT EXISTS` 守卫**的约束块 —— 重复执行必然报
>    `constraint ... already exists`。二者都应在 v12 重构时改为按实际 schema 判定。

> 审计补充（2026-09-04）：v11 baseline 同样存在 `events.reference_image` 死字段
> （v11 第 343 行），仅在 `test_mocks/event.rs` 中作为 fixture 写入，业务代码无任何
> 读/写访问。
>
> **已于 2026-09-30 清除**：从 v12 baseline 的 `events` 建表语句删除该列，并连带删除
> `RoomEvent.reference_image` 字段、`create_test_event` 的 fixture 赋值，以及
> `synapse-services/src/test_utils.rs` 中的 `ALTER TABLE events ADD COLUMN ... reference_image`
> —— 顺带修复了 `synapse-services` 与 `synapse-test-utils` 两份 `ensure_test_schema_contract`
> 的契约漂移（后者本就没有该行）。
>
> `idx_rooms_name_trgm` / `idx_rooms_canonical_alias_trgm` 等 5 条索引在 v11 中
> 各重复定义两次（后者由 append-only 生成策略导致），**已于 2026-09-16 去重时清除**，
> 见下文"baseline 去重"。

## baseline 去重（2026-09-16，6771 → 5426 行）

`00000000_unified_schema_v12.sql` 曾把**同一段内容重复 3 遍**：
3 个生成器 header、3 份 extensions 块（内联的 14 张扩展表）、3 份 p0 折入块。
加上主体内 5 条重复索引语句，全文有 1353 行纯冗余。

**根因**：`scripts/generate_next_baseline.py` 把 `current_path` 与输出路径都指向
`00000000_unified_schema_v12.sql`，执行 `body = header + current + ext_body + p0_sql`
后 `write_text(body)` —— **每跑一次就在自己的输出上再追加一段**，天然不幂等。
跑三次的净效果就是 3 份副本。该脚本与其输入片段 `scripts/p0_constraints_indexes.sql`
（已逐字节内联进 baseline）均已删除。

**危害不只是行数**：重复副本全是 `IF NOT EXISTS`，在"首次生效者决定 schema"的语义下
整体空转，于是"文件写了多少"与"库里实际有什么"脱钩。去重时按"这段看着像复制体"
直接删就会出事 —— 尾部那 3 份副本里**藏了主体没有的 10 个索引**
（`idx_device_signatures_user_device`、
`idx_e2ee_audit_log_device`、`idx_push_queue_user_pending`、
`idx_federation_queue_pending`、`idx_rooms_federated` 等）与 9 个约束 DO 块。

**去重后的结构**：1 个 header + 主体（含 14 张扩展表）+ 尾部唯一一份"完整性约束与性能索引
折入块"。**当前实测**：224 张表 / 360 个索引，表名、索引名**均无重复**（口径与
`tests/unit/migration_consistency_tests.rs::baseline_declares_each_object_exactly_once`
的解析器一致：剥除 `--` 注释行后匹配 `CREATE [UNIQUE] INDEX [CONCURRENTLY] IF NOT EXISTS`
与 `CREATE TABLE [IF NOT EXISTS]`）。

> **验证方式**（与死表清理同一判据）：改动前（HEAD 版）与改动后的 baseline 各自
> 应用到**全新数据库**，`pg_dump --schema-only` 归一化后**逐行完全一致**
> （15643 行，`SCHEMA IDENTICAL`），两侧均 0 error；折入块的 10 个索引在库中齐全。

> 守卫：`tests/unit/migration_consistency_tests.rs::baseline_declares_each_object_exactly_once`
> 逐行解析 `CREATE TABLE` / `CREATE [UNIQUE] INDEX` 名，断言无重复，并逐个断言
> 10 个折入索引与 7 个折入约束仍存在（防止"下次去重把唯一定义一起删掉"）。

## v11 变更摘要 (2026-09-04) — 历史，v11 文件已从磁盘移除

> 本节记录的 v11 基线文件已随 v12 迭代删除；行号引用见
> `git show bddd6109^:migrations/00000000_unified_schema_v11.sql`。

v11 基线相对 v8/v10 的主要变更：

- 吸收 36 个时间戳迁移（2026-06-19 ~ 2026-09-10），含：
  - **Matrix 字段扩展**：`events.redacts`/`redacted_by` 字段、`events` 不级联修复
    （原 `20260831060000_events_no_cascade.sql`）、MSC4242 state DAG prev_state
  - **认证流**：SAML/CAS pending requests、login tokens、QR 登录码、dehydrated
    devices 等新表
  - **同步**：`sliding_sync_*` 表、`thread_subscriptions`/`thread_read_receipts`
  - **E2EE**：megolm_vodozemac dual-write 吸收到 baseline、`burn_after_read_*`
  - **运维**：MV 刷新可配、room CHECK 约束、审计日志 append-only
- 物化视图 `rooms_summaries_mv` 与索引治理（参见 `INDEXES.md`）
- **⚠️ 吸收缺口（曾存在 23 个对象未折入，已全部补齐）**：原来 72 个时间戳迁移文件
  （36 forward + 36 undo）已在 `a0f2819d` 删除，但**有 23 个对象并未真正折入本 baseline**
  ——用有序活集模拟被删迁移得到的最终对象集中，23 个在 baseline 中不存在。完整清单与
  复现脚本见 `docs/archive/audit/PROJECT_ACTUAL_ISSUES_2026-09-14.md` §1。
  - **第一批（2026-09-14）**：`ux_burn_log_user_event`（burn 批量写入 `ON CONFLICT` 的仲裁索引
    ——缺失时每次 burn 清理都报 `42P10`）、`ck_rooms_room_version_valid` 正则化
    （硬编码 1..11 白名单会拒绝 v12/v13 联邦加入）、`trg_prevent_audit_delete`
    （`audit_events` 的 DB 级 append-only 强制）。
  - **第二批（2026-09-16）**：剩余 20 项已由 baseline 尾部的"完整性约束与性能索引
    折入块"提供 —— `fk_events_redacted_by`、`fk_backup_keys_room`、
    `uq_backup_keys_room_session`、`ck_events_depth_nonneg`、`ck_events_not_before_nonneg`、
    `ck_room_memberships_valid`、`uq_device_keys_user_device_algorithm_keyid`，
    以及 10 个 P1/P2/P3 性能索引（清单见 `INDEXES.md`）。
    折入块内的 `CREATE INDEX CONCURRENTLY` 不能在事务内执行，故该段保留
    `--no-transaction` 标记（`docker/db_migrate.sh` 用 `psql < file` 应用，本就是 autocommit）。
- `events.depth` / `events.not_before` CHECK 约束：✅ 已折入（`ck_events_depth_nonneg` /
  `ck_events_not_before_nonneg`）。

> **这些对象此前长期没被发现的原因**：当时的测试路径
> （`scripts/build_sqlx_migration_source.py`，已于 2026-09-20 删除）只选 baseline +
> extensions + `V*`，时间戳迁移压根不参与；而部署路径（`docker/db_migrate.sh`）会应用
> 目录下全部正向 SQL。于是"CI 建出来的库缺对象"只在生产路径被掩盖为"恰好有对象"。
> 时间戳迁移文件既已删除，两条路径现在都以 baseline 为准。

## 迁移执行顺序

1. `00000000_unified_schema_v12.sql` — 唯一基线（`IF NOT EXISTS`，可重复执行）

> `migrations/` 目前只有上述**唯一**一个正向文件（扩展文件已于 v12 折入后删除）；所有时间戳迁移已删除，
> 不存在"按时间戳顺序逐一应用"的步骤。测试路径（`scripts/init_test_public_schema.sh`）
> 与部署路径（`docker/db_migrate.sh`）现在都是 psql 逐文件应用目录下全部正向 SQL，
> 因此**任何未折入 baseline 的对象在两条路径上都缺失**——这正是 §1 缺口长期未被
> 测试发现的原因。

## 首次部署

```bash
bash docker/db_migrate.sh migrate
```

## 升级已有环境

```bash
bash docker/db_migrate.sh migrate
bash docker/db_migrate.sh validate
```

## 回滚（undo）

本目录**不存在** `.undo.sql` 文件（见 §1 缺口说明），因此不支持按时间戳逐版本回滚。
实际回滚策略为：

- **未部署正式环境**：直接重建数据库，重新执行幂等 baseline 即可（baseline 可重复执行，不会报错）。
- **已部署正式环境**：采用 **forward-fix**——新增一个时间戳迁移修正问题，禁止就地修改已应用的
  时间戳迁移。baseline 内已丢失/变更的对象同样只能靠 forward-fix 补回。

```bash
# 未部署环境：清空并重建（⚠️ 会丢失全部数据，仅限 dev/staging）
psql "$DATABASE_URL" -c 'DROP SCHEMA public CASCADE; CREATE SCHEMA public;'
bash docker/db_migrate.sh migrate
```

> ⚠️ 生产环境回滚请走 forward-fix，不要尝试执行不存在的 `.undo.sql`。

### 回滚演练与破坏性变更审计（BE-19，对应发布前置 R-4）

**回滚能力的真实定义**：本目录没有 `.undo.sql`，所以“回滚”= **恢复发布前的逻辑备份**
（RPO ≤ 24h），不是逐版本反向执行 DDL。演练即
`docs/runbook/DB_RESTORE_DRILL.md` §2.1：把发布前的那份备份恢复到临时库、逐表比对行数与
索引数。**禁止在发布事故中首次尝试恢复流程** —— 演练必须发生在发布之前。

**什么算破坏性变更**（增量迁移命中任一类别即需审计）：

| 类别 | 语句 |
|---|---|
| 删对象 | `DROP TABLE` / `DROP COLUMN` / `DROP CONSTRAINT` / `DROP INDEX` / `DROP TYPE` / `DROP SCHEMA` |
| 清数据 | `TRUNCATE` / `DELETE FROM` |
| 改类型 | `ALTER COLUMN ... TYPE` / `ALTER COLUMN ... SET DATA TYPE` |
| 重命名 | `ALTER TABLE ... RENAME` |

**审计流程（4 步，缺一不可）**：

1. 在迁移文件头写 `-- DESTRUCTIVE-REVIEW: <影响表与行数量级；发布前备份路径；回滚方式>`；
2. 发布前完成一次 `docs/runbook/DB_RESTORE_DRILL.md` §2.1 恢复演练（R-2 有效期内）；
3. 发布记录引用本条（R-4），并写明演练所用备份文件；
4. 先备份、后执行；执行后跑 `bash docker/db_migrate.sh validate` 复核。

**门禁**：`scripts/check_migration_consistency.py` 剥除 `--` 注释后扫描**增量迁移**
（唯一基线不参与，因为它本身就是幂等建库脚本），命中破坏性语句却没有
`DESTRUCTIVE-REVIEW:` 标记即非零退出。脚本每次运行先执行内置自检（合成用例，
`detector_self_test`），确保检测器本身能判红而不是恒绿。

## 扩展迁移选择（仅影响编译的 cargo feature）

`ENABLED_EXTENSIONS` 只决定 `deploy.sh` 用哪套 feature 编译，**不改变建表结果**：

```bash
# 全部功能（默认）
ENABLED_EXTENSIONS=all ./deploy.sh

# 仅核心 Matrix
ENABLED_EXTENSIONS=none ./deploy.sh

# 选择性启用
ENABLED_EXTENSIONS=voice-extended,friends ./deploy.sh
```

可用功能名称（与 Cargo feature flags 一致）：
`friends`, `voice-extended`, `saml-sso`,
`beacons`, `voip-tracking`, `widgets`, `server-notifications`,
`burn-after-read`, `privacy-ext`, `external-services`

## 字段命名规范

- 必填毫秒时间戳: `*_ts` (BIGINT NOT NULL)
- 可选时间戳: `*_at` (BIGINT NULLABLE)
- 布尔字段: `is_*` 前缀

## 数据回填脚本（非 schema 迁移）

有些数据形态变化不改变 schema，只在既有行上搬家，这类脚本**不放进 `migrations/`**，
而是放在 `scripts/migration/` 并按需手动执行（重复执行幂等）：

| 脚本 | 作用 | 用法 |
|------|------|------|
| `scripts/migration/backfill_friend_list_shards.py` | 把 v4 legacy `m.friends.list`（全部写在 `state_key=''`）按首字母搬到 W5 分片，并把 `''` 清空 | `--dry-run` 预览 / 无参执行 / `--verify` 校验不变量 |
| `scripts/migration/cleanup_thread_orphans.sql` | 清理 `thread_subscriptions` 中房间/用户已删除的孤儿行，并 VALIDATE 外键（STO-16） | `psql "$DATABASE_URL" -f scripts/migration/cleanup_thread_orphans.sql` |
| `scripts/migration/cleanup_beacon_orphans.sql` | 清理 `beacon_locations` 中 `beacon_info` 已不存在的孤儿行，并 VALIDATE 外键（STO-21） | `psql "$DATABASE_URL" -f scripts/migration/cleanup_beacon_orphans.sql` |
| `scripts/migration/cleanup_receipt_notifications_orphans.sql` | 清理 `event_receipts` / `event_receipts_stream` / `notifications` 中房间/用户已删除的孤儿行，并 VALIDATE 外键（2-R1） | `psql "$DATABASE_URL" -f scripts/migration/cleanup_receipt_notifications_orphans.sql` |
| `scripts/migration/dedupe_notifications.sql` | 清理 `notifications` 历史重复未读行（STO-33，基线已不再内联该 DML） | `psql "$DATABASE_URL" -f scripts/migration/dedupe_notifications.sql` |
| `scripts/migration/partition_room_memberships.sql` | 把存量库的普通表 `room_memberships` 一次性重建为 HASH(room_id) 16 分区表（STO-34b 阶段 1；新库由基线直接建分区表，无需执行） | `psql "$DATABASE_URL" -f scripts/migration/partition_room_memberships.sql` |
| `scripts/migration/verify_room_memberships_partitioning.sql` | 分区结构只读验收（STO-34b 阶段 1）：校验 `relkind='p'`、16 分区、`FROM ONLY` 行数为 0、约束/索引/触发器、`id` 序列默认值、Partition Pruning | `psql -v ON_ERROR_STOP=1 "$DATABASE_URL" -f scripts/migration/verify_room_memberships_partitioning.sql` |
| `scripts/migration/partition_events.sql` | 把存量库的普通表 `events` 一次性重建为 HASH(event_id) 16 分区表（STO-34b 阶段 2；新库由基线直接建分区表，无需执行） | `psql -v ON_ERROR_STOP=1 "$DATABASE_URL" -f scripts/migration/partition_events.sql` |
| `scripts/migration/verify_events_partitioning.sql` | 分区结构只读验收（STO-34b 阶段 2）：校验 `relkind='p'`、`pg_get_partkeydef='HASH (event_id)'`、16 分区、`FROM ONLY` 行数为 0、主键/两个外键/入向外键数=4、索引与触发器、序列默认值、Partition Pruning | `psql -v ON_ERROR_STOP=1 "$DATABASE_URL" -f scripts/migration/verify_events_partitioning.sql` |

> `scripts/check_migration_consistency.py` 会拒绝基线中的自连接去重 DML；
> 确需内联（例如建唯一索引前必须先清重复）时，须在同一文件写
> `-- DATA-REPAIR-REVIEW: <理由>`。

### STO-34b：分区策略

#### 阶段 1：`room_memberships`（HASH(room_id)）

- **新库**：`00000000_unified_schema_v12.sql` 直接把 `room_memberships` 建成
  `PARTITION BY HASH (room_id)`，并创建 16 个 `room_memberships_p0..p15` 分区；
  主键为 `(room_id, id)`（分区表主键必须包含分区键），`UNIQUE(room_id, user_id)` 保留。
- **存量库**：PostgreSQL 不支持 `ALTER TABLE … PARTITION BY`，需执行
  `scripts/migration/partition_room_memberships.sql` 一次性“建新表 → 迁数据 → 换名”。
  脚本幂等：仅当 `room_memberships` 仍是普通表（`relkind='r'`）时执行，已经是分区表
  则只打印 NOTICE。转换后重放基线不会报错（`IF NOT EXISTS` + `relkind='p'` 守卫）。
- **转换后验收（§8.9）**：执行
  `psql -v ON_ERROR_STOP=1 "$DATABASE_URL" -f scripts/migration/verify_room_memberships_partitioning.sql`，
  全部通过时退出码为 0；任一不满足（仍是普通表、`FROM ONLY` 不为 0、等值查询未命中单分区等）
  都会 `RAISE EXCEPTION` 并以非 0 退出。核心判据：`SELECT count(*) FROM ONLY room_memberships`
  必须为 0（数据全部落在 `room_memberships_p0..p15`），且 `WHERE room_id = <常量>` 的 `EXPLAIN`
  只出现 1 个分区（Partition Pruning 生效）。CI 的 `db-migration-gate.yml` 在
  `unified-schema-apply` 中对该 job 刚应用基线的库执行同一脚本（新库路径的真回放验收）。
- **全量副本演练（§8.8）**：分区变更必须先在**全量数据副本**上演练、记录 DDL 耗时与锁等待，
  再上生产；转换需要 `ACCESS EXCLUSIVE` 锁，应在低峰或维护窗口执行。**有存量生产部署时**
  必须使用生产最近一次逻辑备份；**项目当前未发布、无存量部署**（`AGENTS.md` 铁律 1），
  以等规模合成数据（≥100 万行）+ `pg_dump -Fc` / `pg_restore` 全量副本作为等效判据。
  完整可复跑步骤（副本校验、锁等待采样、验收、幂等重放、回滚 RTO、记录回填清单）见
  [`docs/runbook/STO34B_PARTITION_STAGING_DRILL.md`](../docs/runbook/STO34B_PARTITION_STAGING_DRILL.md)。
  当前状态：阶段 1、阶段 2 均已按等效口径完成（阶段 2 记录见下文「阶段 2 → 等规模演练记录」）。
- **本地演练记录（2026-12-06，非 staging）**：按
  [`docs/runbook/STO34B_PARTITION_STAGING_DRILL.md`](../docs/runbook/STO34B_PARTITION_STAGING_DRILL.md)
  §1–§8 在本地 Docker PostgreSQL 16.15 上全流程复跑（**非 staging、非生产副本**）。
  源库由旧基线（提交 `d55050ad2`）建立并灌入 100 万行（5 万房间 × 20 成员、1 万用户），
  转换前快照：`relkind='r'`、100 万行、表+索引 392 MB（堆 89 MB / 索引 303 MB）、
  7 约束 / 10 索引 / 1 触发器、序列 `last_value=1000000`。全量副本用容器内 `pg_dump -Fc`
  （9.3 MB）导出、`pg_restore` 恢复到副本库（约 15 s），行数与 `sum(id)`/`min`/`max`/
  `hashtext` 聚合、结构计数、序列值逐项一致。
  - **DDL 耗时**：21.86 s（`time -p psql -f scripts/migration/partition_room_memberships.sql`）。
  - **锁等待**：转换期间 0.2 s 轮询 `pg_locks`（`granted=false`），最大等待 **7.06 s**、
    最大排队 1（并发 8 s 长读事务 `BEGIN; SELECT count(*); pg_sleep(8); COMMIT` 持有
    `ACCESS SHARE`，转换的 `ACCESS EXCLUSIVE` 等待其结束）。
  - **验收**：`verify_room_memberships_partitioning.sql` 退出码 0；`relkind='p'`、16 分区、
    行数 100 万守恒、`SELECT count(*) FROM ONLY room_memberships`=0、等值查询命中单分区；
    转换后 16 分区合计 373 MB（堆 89 MB / 索引 283 MB）。
  - **幂等与重放**：二次执行转换只打印 `nothing to do`（退出码 0）；重放 HEAD 基线
    （含分区 DDL）0 个 `ERROR`，仍为 16 分区、行数不变（耗时约 42 s）。
  - **回滚**：将同一 dump 恢复到 `sto34b_drill_rollback`，`relkind='r'`、行数守恒，
    **RPO=0**（同备份），恢复 **RTO=25.27 s**。
  **该记录按 2026-12-11 口径统一后的等效判据视为阶段 1 完成**（无存量部署，不要求生产副本）；
  一旦出现存量部署，必须用生产全量副本在 staging 重做并回填 runbook §9。
- **回滚（§8.8）**：本仓库没有 `.undo.sql`，回滚口径是「**恢复发布前逻辑备份 + forward-fix**」
  （见上文「回滚（undo）」节）。分区表对读写语义透明、转换不丢失行；若必须在已切换的库上
  在线反向，按「建普通表 → `INSERT … SELECT` → 换名切换」对称执行，同样先按 runbook 全量
  副本判据演练并
  单独评审（不提供常驻反向脚本，避免第二条破坏性路径）。
#### 阶段 2：`events`（HASH(event_id)）

- **分区键选择**：`PARTITION BY HASH (event_id)`、16 个 `events_p0..p15`。选 `event_id`
  而不是 `room_id`/`origin_server_ts`，是为了保住 `event_id` 的**全局唯一**：
  `pk_events (event_id)` 合法、4 个入向外键（`event_search` / `event_to_state_groups` /
  `state_group_state` / `state_groups`，均 `ON DELETE CASCADE`）与生产侧
  `INSERT … ON CONFLICT (event_id)` 都不需要改语义。代价是房间时间线查询
  （`WHERE room_id = $1 ORDER BY origin_server_ts DESC`）会跨 16 个分区做
  `MergeAppend`；该路径依赖 `idx_events_room_ts` 在每个分区的局部有序合并。
- **新库**：基线 `CREATE TABLE events (…) PARTITION BY HASH (event_id)` + 16 分区守卫块
  （`relkind='p'` 守卫，已是分区表则不重复建）。⚠️ 分区表不支持
  `CREATE INDEX CONCURRENTLY`，基线里的 `idx_events_sync_covering` /
  `idx_events_friend_list` 因此写成普通 `CREATE INDEX IF NOT EXISTS`（新库空表，
  无需并发建）。
- **存量库**：PostgreSQL 不支持 `ALTER TABLE … PARTITION BY`，执行
  `scripts/migration/partition_events.sql` 一次性转换。脚本处理的事件周边对象：
  ① 依赖 `events` 的两个物化视图（先收集定义、删除、转换后按依赖顺序重建）；
  ② 所有非约束索引（`pg_get_indexdef` 收集后在新表上原样重建）；
  ③ 自引用外键 `fk_events_redacted_by`（clone 到每个子分区，转换期间需先删再建）；
  ④ 4 个外部入向外键；⑤ `event_search` 的两个触发器；⑥ 序列
  `events_stream_ordering_seq` 的 `OWNED BY` 归属（必须先 `OWNED BY NONE` 再 DROP 旧表，
  否则序列被级联删除）。脚本幂等：仅当 `events` 是普通表（`relkind='r'`）时执行。
- **转换后验收**：`psql -v ON_ERROR_STOP=1 "$DATABASE_URL" -f scripts/migration/verify_events_partitioning.sql`。
  判据包括 `pg_get_partkeydef='HASH (event_id)'`、16 个叶子分区、
  `SELECT count(*) FROM ONLY events = 0`、主键与两个外键、**入向外键数 = 4**
  （统计时排除克隆到子分区的自引用约束）、父表索引 `indisvalid` 且每个都挂在 16 个子分区上、
  两个 `sync_event_search` 触发器、`stream_ordering` 默认值绑定 `events_stream_ordering_seq`、
  等值查 `event_id` 只命中 1 个分区。CI 的 `db-migration-gate.yml` 在刚应用基线的库上
  执行同一脚本（新库路径真回放验收）。
- **转换锁与窗口**：与阶段 1 一样需要 `ACCESS EXCLUSIVE` 锁；`events` 通常是最大的表，
  应在低峰/维护窗口执行，并先按
  [`docs/runbook/STO34B_PARTITION_STAGING_DRILL.md`](../docs/runbook/STO34B_PARTITION_STAGING_DRILL.md)
  在 runbook 定义的全量副本上演练（有存量部署用生产副本；当前用等规模合成副本）、记录 DDL
  耗时与锁等待。回滚口径同为「恢复发布前逻辑备份 +
  forward-fix」，不提供常驻反向脚本。
- **本地验证记录（2026-12-07，非 staging）**：本地 Docker PostgreSQL 16 上跑通：
  ① 新库回放改后基线 → 16 分区 + 验收通过；② 旧基线建普通 `events` 灌入 40 条事件及
  `state_groups` / `event_to_state_groups` / `state_group_state` / `event_search` 依赖行后转换
  → 验收通过，数据与序列守恒（`events=40`、`sum(stream_ordering)=860`、`event_search=40`、
  两个物化视图以 `relkind='m'` 重建、索引 23 个、入向外键 4 个）；③ 触发器与
  `ON CONFLICT (event_id)` 在分区表上工作正常；④ 转换脚本二次执行只打印
  `events is not a plain table; nothing to do`；⑤ 转换后重放基线、以及存量**未转换**库
  直接重放基线均 exit=0 且不破坏数据（分区守卫生效）。
- **等规模演练记录（2026-12-11，等效口径、非 staging）**：旧基线 `8ad14e1cf` 建库，灌入
  5 万 rooms / 100 万 events / 100 万 `event_search`（触发器维护）/ 5 万 `state_groups` /
  100 万 `event_to_state_groups` / 10 万 `state_group_state`（灌数 2232 s）。容器内
  `pg_dump -Fc`（133.8 MB，5.75 s）→ `pg_restore`（32.85 s）到副本库，行数逐表一致。
  转换 **35.66 s**：转换自身等待 `ACCESS EXCLUSIVE` **7.77 s**（8 s 长读事务），
  转换期间读请求排队最长 **32.19 s**、队列峰值 11。转换后 16 分区、`ONLY events`=0、
  各依赖表行数守恒；表+索引 1432 MB → **1200 MB**（堆 230 MB，索引 1202→970 MB，
  368 个子索引 = 23×16）。`verify_events_partitioning.sql` 退出 0（入向外键 4、
  `event_search` 2 个触发器、父索引在 16 子分区挂载、剪枝命中 1 分区）；二次执行只打印
  `nothing to do`；重放 HEAD 基线 7.31 s、0 ERROR、仍为分区表。回滚：同一 dump 恢复 **RTO 34.35 s**
  （重复测量 30.56–40.31 s），RPO=0，恢复后为普通表且行数守恒。
  **结论**：等效口径通过（结构性验收）；转换的 `ACCESS EXCLUSIVE` 会让读请求排队至 32 s，
  必须在维护窗口执行。**未记录项**：依赖 `events` 的物化视图重建结果、6 项冒烟
  （发消息 / 时间线回读 / `/sync` 增量 / 事件搜索 / `state_groups` 关联 / 联邦拉取），
  待出现存量部署后用生产副本按 runbook §11 补齐。出现存量部署后需用生产副本重做并覆盖 runbook §9。

```bash
export DATABASE_URL=postgresql://user:pass@host:port/db
python3 scripts/migration/backfill_friend_list_shards.py --dry-run
python3 scripts/migration/backfill_friend_list_shards.py
python3 scripts/migration/backfill_friend_list_shards.py --verify
```

> 未回填期间读路径会把 `''` 与各字母 shard 合并并按 `user_id` 去重，
> 因此回填只影响写入侧的整洁度与后续迁移，不是读正确性的前置条件。
> 执行时请让好友写入静默（停服或只读），避免与并发的 `add_friend` 相互覆盖。

## 合并历史

### 第六轮合并 (2026-08-31) — v11 基线

将 v10 baseline + 22 个时间戳迁移（2026-06-19 ~ 2026-08-31，共 25 个文件）合并
为 1 个统一基线 v11。详见 v11 头部注释和本目录的 27 个 timestamp 迁移。

### 第五轮合并 (2026-06-12) — v10 基线（已废弃）

将 v8 系列归档，升级至 v10 双文件基线。

### 第四轮合并 (2026-06-04) — v8 基线（已归档）

v8 基线将 v7 基线 + 8 个批次迁移 + 14 个增量迁移（共 25 个文件）合并为 2 个文件。（v8 文件已随 v11/v12 基线迭代从仓库移除，本目录下不再有 `archive/`，本段仅存历史。）

### 历史合并记录

- 第一轮 (2026-04-22): 26 个增量 → 4 个分组
- 第二轮 (2026-05-07): 5 个扩展 → 1 个，创建 v7 批次
- 第三轮 (2026-05-09): 14 个增量 → 3 个分组

## 相关文档

- `INDEXES.md` — 索引治理文档（partial / composite / 设计原则 / 维护指南）
- `docs/audit/DB_REVIEW_2026-09-17.md` — 数据库/schema 审查报告（含索引重复治理）
- `docs/audit/COMPREHENSIVE_LEGACY_ISSUES_REPORT_20261006.md` — 遗留问题全面审计报告
