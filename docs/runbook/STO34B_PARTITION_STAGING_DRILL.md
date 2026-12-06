# STO-34b：`room_memberships` 分区转换 · staging 全量副本演练

> 依据：`2026-12-05-synapse-rust-design-needed-items.md` §8.8（staging 演练）、§8.9（验收）。
> 转换脚本：`scripts/migration/partition_room_memberships.sql`；
> 验收脚本：`scripts/migration/verify_room_memberships_partitioning.sql`。
> **本文件是「staging 演练是否真的做过」的唯一判据来源** —— 只有记录回填后，
> `migrations/README.md` 的 staging 演练项才算完成；空库或合成数据上的演练不能替代。

---

## 0. 一句话判据

**演练不是"跑过转换脚本"，而是"在接近生产的数据量与并发下，量出 DDL 耗时与锁等待、
证明行数与结构守恒、验证回滚路径，并把数字写进记录"。**

---

## 1. 前置条件（缺一不可）

| 条件 | 要求 |
|---|---|
| 副本来源 | **生产库最近一次逻辑备份**（`pg_dump -Fc`）恢复到 staging，不接受空库/合成数据 |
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
| YYYY-MM-DD | | | | | | | | | | |

回填两处：本表 + `migrations/README.md` 的「staging 演练（§8.8）」条目。任何"大概差不多"
都不算通过；不达标项必须写原因与后续动作（例如锁等待超限 → 改维护窗口/分批方案再演练）。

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
