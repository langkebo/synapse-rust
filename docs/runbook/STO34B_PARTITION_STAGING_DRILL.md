# STO-34b：分区转换 · 全量副本演练（有存量部署时为 staging）

> 依据：`2026-12-05-synapse-rust-design-needed-items.md` §8.8（全量副本演练）、§8.9（验收）。
> 阶段 1（`room_memberships`，HASH(room_id)）：
> 转换脚本：`scripts/migration/partition_room_memberships.sql`；
> 验收脚本：`scripts/migration/verify_room_memberships_partitioning.sql`。
> 阶段 2（`events`，HASH(event_id)）：
> 转换脚本：`scripts/migration/partition_events.sql`；
> 验收脚本：`scripts/migration/verify_events_partitioning.sql`。
> §1–§10 的流程与判据以阶段 1 为范例；阶段 2 的**差异点**见 §11（脚本会自动处理
> `events` 周边对象，不需要照抄 §1–§10 里的手工步骤，但演练口径完全相同）。
> **演练判据（2026-12-11 口径统一）**：
> - **有存量生产部署**：必须用生产最近一次逻辑备份的全量副本，空库或合成数据不能替代；
>   记录回填后 `migrations/README.md` 的演练项才算完成。
> - **无存量部署（当前状态）**：项目未发布、无生产数据（`AGENTS.md` 铁律 1），
>   以「等规模合成数据（≥100 万行）+ `pg_dump -Fc` / `pg_restore` 全量副本」作为等效判据，
>   §9 记录须注明 `无生产副本（未发布）`；一旦出现存量部署，必须用生产副本重做。

---

## 0. 一句话判据

**演练不是"跑过转换脚本"，而是"在接近生产的数据量与并发下，量出 DDL 耗时与锁等待、
证明行数与结构守恒、验证回滚路径，并把数字写进记录"。**

---

## 1. 前置条件（缺一不可）

| 条件 | 要求 |
|---|---|
| 副本来源 | 有存量部署：**生产库最近一次逻辑备份**（`pg_dump -Fc`）恢复到 staging，不接受空库/合成数据；无存量部署（当前）：等规模合成数据集（≥100 万行）经 `pg_dump -Fc` / `pg_restore` 生成全量副本，记录注明 `无生产副本（未发布）` |
| PostgreSQL 版本 | 与生产**同大版本**（分区/`pg_inherits` 行为一致；生产为 16.x） |
| 磁盘 | `floor(可用空间) ≥ 2 × (room_memberships 表 + 索引 + 临时表)` |
| 时间窗 | 维护窗口或低峰；转换要拿 `ACCESS EXCLUSIVE` 锁，**期间的读写会排队** |
| 备份可信 | 发布前备份已按 `runbook/DB_RESTORE_DRILL.md` 验证可恢复 |
| 观测 | `log_lock_waits=on`；另开一路轮询 `pg_locks`（见 §4） |

---

## 2. 转换前快照（留档，后面逐项对比）

```bash
psql "$PGURL" -v ON_ERROR_STOP=1 <<'SQL'
SELECT c.relkind AS kind,
       pg_size_pretty(pg_total_relation_size('public.room_memberships')) AS total_size,
       (SELECT count(*) FROM room_memberships)      AS rows_all,
       (SELECT count(*) FROM ONLY room_memberships) AS rows_only
FROM pg_class c WHERE c.oid = 'public.room_memberships'::regclass;

SELECT indexrelname, pg_size_pretty(pg_relation_size(indexrelid)) AS idx_size
FROM pg_stat_user_indexes WHERE relname = 'room_memberships' ORDER BY indexrelname;

SELECT n_live_tup, n_dead_tup, last_autovacuum, last_analyze
FROM pg_stat_user_tables WHERE relname = 'room_memberships';

SELECT count(*) AS constraints FROM pg_constraint WHERE conrelid = 'public.room_memberships'::regclass;
SELECT count(*) AS triggers    FROM pg_trigger   WHERE tgrelid = 'public.room_memberships'::regclass AND NOT tgisinternal;
SELECT count(*) AS sequences   FROM pg_depend d JOIN pg_class s ON s.oid = d.objid
WHERE d.refobjid = 'public.room_memberships'::regclass AND s.relkind = 'S';
SQL
```

- 要求 `kind = r`（普通表）。若已是 `p`，说明副本取错了（已转换过），必须重取。
- 把输出贴进 §8 记录表；转换后逐项比对，**任何一项不等都要给出原因**。

---

## 3. 建立全量副本

```bash
# ① 从生产导出一致性逻辑备份（pg_dump 自带一致性快照；不要在业务高峰做）
pg_dump -Fc --no-owner -d "$PROD_URL" -f /tmp/sto34b_staging.dump

# ② 恢复到演练库（**绝不拿生产库或唯一 staging 直接转换**）
createdb -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" sto34b_drill
pg_restore --no-owner -d "$PGURL_DRILL" /tmp/sto34b_staging.dump

# ③ 副本一致性：关键表行数 + public 索引数，与生产逐项相等
for t in users rooms room_memberships events; do
  a=$(psql "$PROD_URL" -tAc "SELECT count(*) FROM $t;")
  b=$(psql "$PGURL_DRILL" -tAc "SELECT count(*) FROM $t;")
  [ "$a" = "$b" ] && echo "OK   $t $a" || echo "FAIL $t prod=$a drill=$b"
done
psql "$PROD_URL" -tAc "SELECT count(*) FROM pg_indexes WHERE schemaname='public';"
psql "$PGURL_DRILL" -tAc "SELECT count(*) FROM pg_indexes WHERE schemaname='public';"
```

> 若 staging 本身就是生产副本（同一份 dump 恢复的常驻库），跳过 ①，但仍必须执行 ②③ 的
> 校验并留档；**不要**在演练库里反复转换后再当"干净副本"用。

---

## 4. 并发与锁等待观测（转换前开好）

```bash
# 会话 A：持续采样被阻塞的锁（每 0.2s，输出追加到文件）
: > /tmp/sto34b_lock_waits.txt
while true; do
  psql "$PGURL_DRILL" -tAc "SELECT COALESCE(max(EXTRACT(EPOCH FROM now() - waitstart)), 0)
    FROM pg_locks WHERE relation = 'public.room_memberships'::regclass AND NOT granted" \
    >> /tmp/sto34b_lock_waits.txt 2>/dev/null
  sleep 0.2
done &
POLLER=$!

# 会话 B：观察整体队列（转换执行期间人工盯）
watch -n1 "psql '$PGURL_DRILL' -c \"SELECT pid, mode, granted, now()-waitstart AS waited, wait_event
  FROM pg_locks l LEFT JOIN pg_stat_activity a USING (pid)
  WHERE relation = 'public.room_memberships'::regclass ORDER BY granted, pid\""

# 结束：kill "$POLLER"；取峰值
sort -g /tmp/sto34b_lock_waits.txt | tail -1
```

- **在线低峰演练**：保持应用只读流量，不要设 `lock_timeout`，靠监控判断是否需要
  `pg_cancel_backend` 中止（中止后无副作用，脚本可重跑）。
- **维护窗口演练**：在 `psql` 里先 `SET lock_timeout = '30s';`，排队超时立即失败，
  避免把整站读请求堆积在锁队列里。

---

## 5. 执行转换并计时

```bash
/usr/bin/time -f 'wall=%es' \
  psql "$PGURL_DRILL" -v ON_ERROR_STOP=1 \
    -c '\timing on' \
    -f scripts/migration/partition_room_memberships.sql
```

- 记录 `Time:`（DO 块的 DDL 耗时）与 `wall`（含连接/解析）。
- **停止条件**：出现任何 `ERROR`、或锁等待超过可接受上限 → 记录现场（`pg_locks` 输出、
  耗时）后中止；不要在不了解原因时重试覆盖。
- 转换只有一次数据搬迁，没有"增量补齐"；失败时库仍是普通表（脚本在事务内换名），
  确认 `relkind='r'` 后可直接重跑。

---

## 6. 验收（§8.9，必须全绿）

```bash
# ① 只读验收脚本：任一判据不满足即非 0
psql "$PGURL_DRILL" -v ON_ERROR_STOP=1 \
  -f scripts/migration/verify_room_memberships_partitioning.sql
echo "verify exit=$?"

# ② 行数守恒（与 §2 的 rows_all 必须相等）
psql "$PGURL_DRILL" -tAc "SELECT count(*) FROM room_memberships"
psql "$PGURL_DRILL" -tAc "SELECT count(*) FROM ONLY room_memberships"   # 必须为 0

# ③ Pruning：等值查询只命中 1 个分区
psql "$PGURL_DRILL" -c "EXPLAIN (COSTS OFF) SELECT * FROM room_memberships
  WHERE room_id = '@known:example.org'"

# ④ 结构数量与 §2 快照一致（约束/索引/触发器/序列）
psql "$PGURL_DRILL" -tAc "SELECT count(*) FROM pg_indexes WHERE tablename LIKE 'room_memberships%'"
```

**应用冒烟**（staging 指向演练库时）：登录 → `/sync` → 加入房间 → 成员列表 → 发送消息 →
读取历史 → 退房；重点看成员读写路径 `room_memberships` 是否正常。

| 验收项 | 标准 |
|---|---|
| 验收脚本 | 退出码 0（16 分区、`FROM ONLY`=0、Pruning 命中单分区） |
| 行数守恒 | 转换前后 `count(*)` 完全相等 |
| 结构 | 索引/约束/触发器/序列数量与 §2 快照一致（主键变 `(room_id, id)` 属预期） |
| 冒烟 | 上述 7 个动作全部成功，无 5xx |

---

## 7. 幂等与基线重放

```bash
# 二次执行：应只打印 NOTICE，不产生 DDL
psql "$PGURL_DRILL" -v ON_ERROR_STOP=1 -f scripts/migration/partition_room_memberships.sql; echo "rerun exit=$?"

# 转换后重放当前基线：必须不报错、不改变分区结构
psql "$PGURL_DRILL" -q -v ON_ERROR_STOP=1 -f migrations/00000000_unified_schema_v12.sql; echo "replay exit=$?"
psql "$PGURL_DRILL" -tAc "SELECT count(*) FROM pg_inherits WHERE inhparent='public.room_memberships'::regclass"  # 16
```

---

## 8. 回滚演练（同一副本上做）

**回滚口径是「恢复发布前逻辑备份 + forward-fix」，不做反向 DDL。**

```bash
# 从 §3 的 dump 恢复到独立库并计时（RTO 证据）
time pg_restore --no-owner -d "$PGURL_ROLLBACK" /tmp/sto34b_staging.dump
```

- 记录 `pg_restore` 耗时，以及应用切回该库所需步骤（连接串/配置发布）。
- 在演练记录里写明：回滚会**丢失转换后写入**（RPO = 距上次备份），因此只用于转换引发
  不可接受故障的场景；普通问题优先 forward-fix。

---

## 9. 记录回填（不填 = 没做）

| 日期 | 执行人 | 副本来源（dump 名 / 备份时间） | 行数 | 表+索引大小 | DDL 耗时 | 最大锁等待 | 验收 / 一致性 | 幂等+重放 | 回滚 RTO | 结论 |
|---|---|---|---|---|---|---|---|---|---|---|
| 2026-12-06 | 本地代跑 | 无生产副本（未发布）：旧基线 `d55050ad2` 建库 + 100 万行合成数据，容器内 `pg_dump -Fc`（9.3 MB）/ `pg_restore` | 1,000,000（转换前后守恒） | 392 MB → 373 MB（堆 89 MB，索引 303→283 MB） | 21.86 s | 7.06 s（并发 8 s 长读持有 ACCESS SHARE） | `verify_room_memberships_partitioning.sql` 退出 0；16 分区、`ONLY` 计数 0、等值查询单分区 | 二次执行 `nothing to do`；重放基线 0 ERROR（约 42 s） | RTO 25.27 s，RPO 0 | 阶段 1 等效口径通过 |
| 2026-12-11 | 本地代跑 | 无生产副本（未发布）：旧基线 `8ad14e1cf` 建库 + 100 万 events / 100 万 event_search / 100 万 event_to_state_groups / 10 万 state_group_state / 5 万 state_groups；容器内 `pg_dump -Fc`（133.8 MB）/ `pg_restore` | 1,000,000（转换前后守恒） | 1432 MB → 1200 MB（堆 230 MB，索引 1202→970 MB；368 个子索引 = 23×16） | 35.66 s（含转换等待） | 转换自身等待 7.77 s；读请求排队最长 32.19 s、队列峰值 11 | `verify_events_partitioning.sql` 退出 0（16 分区、`ONLY`=0、入向外键=4、`event_search` 2 触发器、父索引在 16 子分区挂载、剪枝命中 1 分区）；event_search/event_to_state_groups/state_group_state 行数守恒；**依赖 `events` 的物化视图重建结果未记录** | 二次执行 notice=1（`nothing to do`）；重放 HEAD 基线 7.31 s、0 ERROR | RTO 34.35 s（重复测量 30.56–40.31 s），RPO 0 | 阶段 2 等效口径（结构性验收）通过；**6 项冒烟未记录**，待生产副本演练按 §11 补齐；转换需 `ACCESS EXCLUSIVE`，读请求排队可达 32 s，须在维护窗口执行 |

回填两处：本表 + `migrations/README.md` 的「全量副本演练（§8.8）」条目。任何"大概差不多"
都不算通过；不达标项必须写原因与后续动作（例如锁等待超限 → 改维护窗口/分批方案再演练）。
无存量部署时，结论必须写「等效口径通过」或「未执行」，不得留空或用 `N/A` 了事；一旦出现
存量部署，必须用生产副本重做并覆盖对应行。

---

## 10. 判据清单

- [ ] 副本来自生产逻辑备份，关键表行数与 `public` 索引数逐项相等
- [ ] 转换前快照（`relkind='r'`、行数、表+索引大小、约束/索引/触发器/序列计数）已留档
- [ ] DDL 耗时与最大锁等待有实测数值（不是"很快""无明显阻塞"）
- [ ] `verify_room_memberships_partitioning.sql` 退出码 0
- [ ] 转换前后行数守恒、`FROM ONLY`=0、Pruning 命中单分区
- [ ] 应用冒烟 7 个动作通过
- [ ] 二次转换与基线重放幂等
- [ ] 回滚路径（恢复备份）实测 RTO 已记录
- [ ] 记录已回填本文件 §9 与 `migrations/README.md`

**本演练证明什么 / 不证明什么**

- 证明：staging 数据量下的 DDL 耗时、锁等待窗口、数据与结构守恒、回滚可用性。
- 不证明：生产峰值并发下的阻塞时长（staging 流量通常更低）、主从复制延迟、多节点发布
  时序；这些仍需在发布窗口按 `migrations/README.md` 的「回滚（undo）」节执行并观察。

---

## 11. 阶段 2：`events`（HASH(event_id)）差异点

演练口径与 §1–§10 相同（同一份生产全量副本、同版本 PG、同样量 DDL 耗时与锁等待、
同样做幂等重放与回滚 RTO），仅对象与周边依赖不同：

| 项 | 阶段 1 `room_memberships` | 阶段 2 `events` |
|---|---|---|
| 分区键 | `HASH (room_id)`，16 分区 | `HASH (event_id)`，16 分区 |
| 磁盘余量 | `≥ 2 ×` 表+索引 | 同口径；`events` 通常是最大表，额外预留**两个依赖物化视图**的重建空间 |
| 转换前快照 | §2 的 SQL 把表名换成 `public.events` | 额外记录：依赖 `events` 的物化视图（`relkind='m'`）数量与定义、**外部入向外键数（应为 4）**、`event_search` 的两个触发器 |
| 锁观测 | `relation = 'public.room_memberships'::regclass` | 换成 `'public.events'::regclass`；`INSERT … ON CONFLICT` 的写入方会一起排队 |
| 转换 | `partition_room_memberships.sql` | `partition_events.sql`（内部负责：删/重建物化视图、收集并重建全部非约束索引、重建自引用与 4 个外部入向外键、重建 `event_search` 触发器、迁移序列归属） |
| 验收 | `verify_room_memberships_partitioning.sql` | `verify_events_partitioning.sql`（额外校验 `pg_get_partkeydef='HASH (event_id)'`、入向外键数=4、父索引在 16 个子分区都挂好） |
| 冒烟 | 成员读写 7 个动作 | 发消息、时间线回读、`/sync` 增量、事件搜索、`state_groups` 关联查询、联邦事件拉取 |
| 幂等 | 二次执行打印 `nothing to do` | 二次执行打印 `events is not a plain table; nothing to do` |

**为什么 `events` 的转换必须先删自引用外键**：`fk_events_redacted_by` 从 `events(event_id)`
指向自身，会被 PG 克隆到 16 个子分区，且依赖主键索引；先删 `fk_events_redacted_by`、
再删 `fk_events_room`、最后删 `pk_events` 才能避免 `cannot drop constraint … because
other objects depend on it`。脚本已内置该顺序，演练时无需手工干预，但若失败回滚证据里出现
这条错误，说明脚本顺序被改动。

**本地非 staging 验证（2026-12-07，不能替代 staging）**：在旧基线建的普通 `events` 表上
灌入 40 条事件与 `state_groups` / `event_to_state_groups` / `state_group_state` /
`event_search` 依赖行后执行转换：验收退出码 0，`events=40`、`sum(stream_ordering)=860`、
`event_search=40`、两个物化视图以 `relkind='m'` 重建、索引 23 个、入向外键 4 个；
插入新事件触发 `event_search` 同步，`INSERT … ON CONFLICT (event_id) DO UPDATE` 在分区表
上成功；二次执行幂等；转换后重放基线、以及存量未转换库直接重放基线均不破坏数据。
