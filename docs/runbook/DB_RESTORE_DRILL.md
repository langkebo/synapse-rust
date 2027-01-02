# 数据库恢复演练与恢复 Runbook（synapse-rust）

> 依据：`docs/audit/DB_REVIEW_2026-10-15.md` §1、`docs/audit/DB_OPTIMIZATION_PLAN_2026-10-15.md` §B1。
> **本文件是"备份是否可信"的唯一判据来源** —— 没有演练记录的备份一律按"未验证"处理。

---

## 0. 一句话判据

**备份不是"有文件"，而是"能恢复出与源库一致的数据，且这个结论有实测记录"。**

---

## 1. 现状（2026-10-15 起）

| 能力 | 状态 | 落点 |
|---|---|---|
| 每日逻辑备份 | 有脚本（`scripts/backup_database.sh`）+ 定时模板（`docker/deploy/systemd/`） | `BACKUP_DIR`（**必须在数据卷之外**） |
| **备份信封加密** | ✅ `scripts/ops/backup_crypto.sh`：KEK/DEK（AES-256-CBC + HMAC-SHA256），KEK 支持 `env:`/`file:`/`kms:`/`hsm:` 引用；加密后回读校验并删除明文 dump | 配置 `BACKUP_ENCRYPTION_KEY_REF` 或 `BACKUP_ENCRYPTION_KEY_FILE` 即启用 |
| **加密备份演练** | ✅ `scripts/ci/backup_restore_drill.sh` 默认 `DRILL_ENCRYPT_BACKUP=true`：加密 → 错误 KEK/篡改密文必须被拒 → 解密还原后恢复比对 | `.github/workflows/backup-restore-drill.yml` |
| Redis 备份 | 同上（RDB） | 同上 |
| **WAL 连续归档（PITR 前提）** | ❌ **已关闭**（2026-10-30 起 `archive_mode=off`，`archive_command`/`archive_timeout` 一并注销） | 无落点：bind mount 已移除，历史目录（59 GB）已删除 |
| 异地副本 | 脚本支持（`BACKUP_OFFSITE_REMOTE`），**未配置时显式 WARNING**；systemd 经 `EnvironmentFile=-/etc/synapse-rust/backup.env` 注入（模板 `docker/deploy/systemd/backup.env.example`） | **机制已就绪；2026-12-03 决策按 R-3 显式例外接受**（不填 remote，每次发布记录写明接受该风险）；具备存储后填 `/etc/synapse-rust/backup.env` 即启用 |
| 备份可读性校验 | ✅ 每次备份自动做（`pg_restore --list` + 体积下限） | — |
| **备份可恢复性（自动化演练）** | ✅ 每周一 + 手动 + 备份/迁移脚本变更时自动跑 | `.github/workflows/backup-restore-drill.yml` → `scripts/ci/backup_restore_drill.sh` |

**RPO 的两种口径（必须分开说）**

- ~~**数据损坏 / 误删 / 误迁移**：靠 **PITR** 恢复到任意时刻~~ —— **2026-10-30 起不成立**：
  归档已关闭（无消费方，见下），这类事故的 RPO = 距**上次逻辑备份**（≤24h），只能恢复到备份点，
  备份点之后的写入**不可挽回**。
- **整机 / 磁盘损毁**：RPO = 距**上次异地同步**的时间（异地未配置前，等于"全丢"）。

**为什么关掉归档（2026-10-30）**：本部署的备份走 `pg_dump -Fc`，全仓没有 pg_basebackup /
`restore_command` / PITR 恢复流程 ⇒ 归档没有消费方。而它反而在制造故障：目录 9 天涨到
59 GB（约 6.5 GB/天、只写不删），且 `archive_command` 的 `test ! -f …/%f` 守卫遇到已存在
的同名段后恒假 ⇒ 归档自 2026-10-24 起永久失败（`failed_count=26979`、995 个 `.ready` 积压、
`pg_wal` 涨到 15.5 GB 无法回收）。关闭后 `pg_wal` 立即回落到 320 MB。
重新启用的前提条件（5 条，缺一不可）写在 `docker/config/postgres.conf` 的「WAL 归档」段。

**RTO**：以本文件 §2.3 的演练实测值为准（当前 **5s**，276MB 库、逻辑备份路径）。

---

## 2. 恢复演练（每季度一次，**必须留记录**）

### 2.1 演练步骤

```bash
# ① 取最新备份
DUMP=$(ls -t "$BACKUP_DIR"/synapse_pg_*.dump | head -1)

# ② 可读性（廉价，秒级 —— 备份"能不能被工具读"和"数据对不对"是两件事，都要查）
docker exec -i synapse-postgres pg_restore --list <"$DUMP" | head

# ③ 恢复到**临时库**（绝不覆盖生产库）
docker exec -u postgres synapse-postgres psql -U synapse -d postgres \
  -c "DROP DATABASE IF EXISTS synapse_restore_drill; CREATE DATABASE synapse_restore_drill;"

# ④ 计时恢复
time docker exec -i synapse-postgres pg_restore -U synapse -d synapse_restore_drill \
  --no-owner <"$DUMP"

# ⑤ 一致性核对：**行数逐项比对**（只比一个表不算数）
for t in events rooms users room_memberships event_edges audit_events; do
  a=$(docker exec -u postgres synapse-postgres psql -U synapse -d synapse   -tAc "SELECT count(*) FROM $t;")
  b=$(docker exec -u postgres synapse-postgres psql -U synapse -d synapse_restore_drill -tAc "SELECT count(*) FROM $t;")
  [ "$a" = "$b" ] && echo "OK   $t $a" || echo "FAIL $t 源=$a 恢复=$b"
done
# 索引/约束也要比（数据对了但索引丢了，性能会塌）
docker exec -u postgres synapse-postgres psql -U synapse -d synapse_restore_drill -tAc \
  "SELECT count(*) FROM pg_indexes WHERE schemaname='public';"

# ⑥ 清理（演练库不留痕）
docker exec -u postgres synapse-postgres psql -U synapse -d postgres -c "DROP DATABASE synapse_restore_drill;"
```

### 2.2 验收标准

| 项 | 标准 |
|---|---|
| 备份可读 | `pg_restore --list` 成功（非 0 即判失败，**不要**用"文件大小看着对"代替） |
| 数据一致 | 关键表 + `public` 索引数**逐项相等** |
| 实测 RTO | ≤ 目标值（当前目标 30min；实测已远低于） |
| 差异项 | 任何不一致都必须记录原因并定后续动作，不允许"大概差不多" |

### 2.3 演练记录

| 日期 | 执行人 | 备份文件 | 库大小 | 实测 RTO | 一致性 | 备注 |
|---|---|---|---|---|---|---|
| **2026-10-15** | AI（自动） | `synapse_pg_20261015_135329.dump`（17MB） | 276MB | **5s** | ✅ events 56246 / rooms 7868 / users 116 / room_memberships 7910 / event_edges 48380 / audit_events 110329 / public 索引 693 —— **全部相等** | 首次演练；同日启用 WAL 归档（`archived=1 failed=0`），归档段已落宿主目录 |

### 2.4 自动化演练车道（CI，2026-10-30 起）

`scripts/ci/backup_restore_drill.sh` 在单个 job 内做完整闭环：应用统一基线 schema →
灌种子数据（`restore_drill_probe`，默认 5000 行 + 索引）→ `pg_dump -Fc` →
`pg_restore` 到临时库 → **逐项比对**表行数 / 索引定义 / 约束 / 触发器 / 序列值 / 扩展 →
探针表行数与内容校验和 → 清理。任一项不一致即非零退出，差异文件（`fingerprint.diff`）
作为 artifact 保留。

**它证明什么、不证明什么**（两种口径不要混用）：

- 证明：备份格式与恢复链路可用，且结构与数据**逐项**一致；schema 改动若破坏可恢复性会当场红。
- 不证明：生产数据量下的 **RTO**，以及"备份内容与当前线上库一致" —— CI 用的是空 schema +
  合成种子数据。这两点仍以 §2.1 的人工演练（真实备份 + 真实库）为准，每季度一次、留记录。
- 异地副本演练：CI 车道现在会把密文复制到独立 `offsite` 目录、写/校验 sha256、删除本地
  明文与密文后仅从异地副本解密恢复，并在 summary 记录实测 `RTO`；设置
  `DRILL_OFFSITE_REMOTE=rclone:remote:path` 可将同一流程指向真实异地对象存储。
  真实云桶凭据与生产数据量 RTO/RPO 仍需部署方验收（§5.1 的遗留风险首条不变）。

---

## 3. PITR：恢复到"某个时刻"（**当前不可用**）

> ⛔ **2026-10-30 起归档已关闭（`archive_mode=off`），本节流程无法执行** —— 没有 WAL 段可重放。
> 本节保留作为「重新启用归档后」的操作模板；启用前提见 `docker/config/postgres.conf`。
> 当前的恢复能力只有 §2 的逻辑备份路径（RPO ≤ 24h，RTO 见 §2.2）。

```bash
TARGET_TIME='2026-10-15 14:30:00+08'          # 要回到的时刻（事故前）
DRILL_DIR=/tmp/pitr_drill                      # 演练目录（不要在 PGDATA 内）

# ① 取一个基础备份（逻辑备份不能做 PITR 的基座；这里用 pg_basebackup）
docker exec -u postgres synapse-postgres pg_basebackup -D "$DRILL_DIR" -Ft -z -X none

# ② 准备 recovery 配置（PG12+ 用 recovery.signal + restore_command）
#    restore_command 指向归档目录，PG 会按需拉取 WAL 段
cat >"$DRILL_DIR/recovery.signal" <<EOF
EOF
# postgresql.conf 里加：
#   restore_command = 'cp /var/lib/postgresql/wal_archive/%f %p'
#   recovery_target_time = '$TARGET_TIME'
#   recovery_target_action = 'promote'

# ③ 起一个**独立端口**的实例做验证（不要停生产库）
#    验证：目标时刻之后的事件不存在、之前的存在，且没有 2PC/时间线异常

# ④ 演练通过再谈真实恢复；真实恢复同样先备份当前状态（"恢复"本身也会写数据）
```

**恢复成功后的必做动作**：确认时间线（`pg_controldata` 的 `Latest checkpoint's TimeLineID`）、
重做一次全量备份（新基座）、把这次事故与恢复过程补进上面的记录表。

---

## 4. 异常分支

| 症状 | 处理 |
|---|---|
| 备份脚本退出非零 | 看 stderr：修复前版本会把 pg_dump 的报错吞掉（`2>/dev/null` + 管道取 gzip 退出码），现已改为透传 pg_dump 原始报错。若报"体积过小"⇒ 检查 `PG_CONTAINER` / 库名 / 是否空库（空库需显式 `BACKUP_MIN_BYTES=1`） |
| `pg_restore --list` 失败 | 备份文件损坏 ⇒ 用**上一天**的备份；同时查磁盘错误与备份目录所在卷余量 |
| 归档 `failed_count > 0` | **当前不适用**：归档已关闭（`pg_stat_archiver` 计数会冻结在停机前的值，属正常，不是故障）。重新启用归档后才有此分支：目录不可写/满盘时 PG 会保留 `pg_wal` 等重试，`pg_wal` 会增长，注意磁盘 |
| `wal_archive` 挂载丢失 | **当前不适用**：bind mount 已移除、目录已删除。重新启用归档时若忘记挂载，归档会写到容器内路径并随容器重建丢失 |
| 恢复后行数不一致 | **不要**直接上生产：保留现场，先查是否归档/备份跨越了某次 DDL 变更（schema 与数据版本错配） |

---

## 5. 遗留风险（明示）

1. **异地副本未配置真实落点**（BE-08 机制已就绪）：主机/磁盘损毁 = 备份与数据同时丢失。配置入口是 `/etc/synapse-rust/backup.env` 的 `BACKUP_OFFSITE_REMOTE`（模板 `docker/deploy/systemd/backup.env.example`）；填上即生效，未填时脚本显式 WARNING，且 §6 的 R-3 要求发布记录里显式写明例外。**2026-12-03 决策**：按 R-3 显式例外接受该风险（每次发布在记录中复述，模板见 §6）；将来具备异地存储时填 env 即启用，无需改代码。配置异地同步时必须同时启用信封加密（`BACKUP_ENCRYPTION_KEY_REF` 或 `BACKUP_ENCRYPTION_KEY_FILE`），否则 `scripts/backup_database.sh` 直接失败；`scripts/ci/backup_restore_drill.sh` 已支持模拟异地副本（`DRILL_OFFSITE_DIR`）与 rclone 异地回拉（`DRILL_OFFSITE_REMOTE`）及 RTO 记录，真实云 KMS/HSM 凭据、异地桶与生产 RTO/RPO 实测仍需部署方提供并验收。
2. **无备份新鲜度告警**：定时任务失败目前只能靠 `systemctl --failed` 或日志发现（方案 B2.2）。
3. **无 PITR**（2026-10-30 起归档关闭）：任何事故最多只能回到最近一次逻辑备份，备份点之后的写入不可挽回。

---

## 6. 发布前置清单（Release preconditions）

> 每次生产发布（含热修复）在合并发布分支前，逐条在发布记录里留证据。**缺一条即视为“不可发布”**，
> 除非发布记录中显式写明例外与接受人。

| # | 前置项 | 证据（可直接粘贴到发布记录） | 不满足时 |
|---|---|---|---|
| R-1 | 最近一次备份**可读** | 明文备份：`docker exec -i <pg> pg_restore --list < "$(ls -t "$BACKUP_DIR"/synapse_pg_*.dump \| head -1)"` 退出码 0；加密备份（`.dump.enc`）：先用 `scripts/ops/backup_crypto.sh` 的 `backup_crypto_decrypt` 解密到临时文件后执行同一 `pg_restore --list`，并立即删除临时明文 | 阻断发布，先修备份 |
| R-2 | 恢复演练**在有效期内** | §2.3 记录表最近一行距今 ≤ 90 天，一致性列全绿 | 先补演练（§2.1），再发布 |
| R-3 | 异地副本状态**明确** | `BACKUP_OFFSITE_REMOTE` 已配置且最近一次同步成功；**或**发布记录写明“本次接受无异地副本风险” | 阻断发布（除非显式例外） |
| R-4 | 迁移策略与破坏性变更**已审** | 本次发布不含 `.undo.sql`；破坏性 DDL 已按 `migrations/README.md`「破坏性变更审计」逐条签字 | 阻断发布 |

> **R-3 例外记录模板（2026-12-03 决策：机制先行 + 显式例外）**，发布记录可直接粘贴：
> `R-3：最近一次本机备份已核验可读；异地副本未配置（BACKUP_OFFSITE_REMOTE 为空），本次发布接受无异地副本风险。接受人：<姓名/角色>；日期：<YYYY-MM-DD>`
>
> R-1/R-2 的定义源是本文件；R-3 的配置入口是 `/etc/synapse-rust/backup.env`
> （模板 `docker/deploy/systemd/backup.env.example`）；R-4 的判据见 `migrations/README.md`。
> 本清单与 `scripts/ci/backup_restore_drill.sh`（自动证明“备份格式/恢复链路可用”）互补：
> 自动车道证明**链路**，本清单证明**这次发布用的那份备份**。

---

## 7. 事件冷归档恢复演练（ARCH-04）

> ARCH-04 的冷归档是**应用层数据归档**（`events` 表到期消息导出后删除），与 §2 的整库逻辑备份互补：
> §2 恢复的是“备份时刻的整库”，本节恢复的是“备份之后被 retention 删掉、但已有归档对象的历史消息”。

### 7.1 启用与默认语义

配置项在 `retention.archive`（`synapse-common/src/config/retention.rs`）：

```yaml
retention:
  archive:
    enabled: false            # 默认关闭；关闭时 retention 行为与现状完全一致
    dry_run: true             # 开启后默认只统计候选，不导出不删除
    batch_size: 5000          # 每批导出/游标分页行数
    backend: local            # local | s3；默认 local，既有配置零变化
    local_dir: ./data/event-archive
    max_rooms_per_cycle: 10   # 单轮最多处理的房间数
    s3:                       # backend = s3 时生效
      bucket: synapse-event-archive
      prefix: events/         # 可选，仅拼接存储路径，不改 manifest.object_key
      endpoint: ""            # MinIO/自建 S3 时填写（如 http://127.0.0.1:9000）；AWS 留空
      region: cn-north-1
      force_path_style: false # MinIO/IP 端点通常需要 true
      server_side_encryption: AES256  # AES256 | KMS | none
      kms_key_id: ""          # 仅 KMS 模式必填
      request_timeout_secs: 30
      max_retries: 3
      multipart_threshold_bytes: 8388608
      multipart_part_size_bytes: 8388608
```

- S3 后端凭据**只从环境变量或云实例角色读取**，禁止写进 YAML：
  `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`（可选 `AWS_SESSION_TOKEN`），
  MinIO 可回退 `MINIO_ROOT_USER` / `MINIO_ROOT_PASSWORD` 或 `MINIO_ACCESS_KEY` / `MINIO_SECRET_KEY`；
  未设置环境变量时按 ECS 凭据 URI、EC2 IMDSv2 实例角色解析。
- `backend = s3` 但配置非法（缺 bucket、KMS 缺 key、阈值非法等）时归档写入 fail-closed
  （`UnavailableSink`），不静默回退本地目录，也不会删除 `events` 行。
- 选型说明见 [`ARCH04_S3_CLIENT_ADR_2026-12-15.md`](../audit/ARCH04_S3_CLIENT_ADR_2026-12-15.md)。

- `enabled = false`（默认）：`EventArchiveService::run_archive_cycle` 直接返回空汇总，不产生任何查询/写入；
  retention lifecycle 与后台 scheduler 照旧直删到期事件。
- `enabled = true` + `dry_run = true`：只统计候选行数/估算字节，不写 manifest、不导出、不删除。
- `enabled = true` + `dry_run = false`：由归档服务独占“导出 → 校验 → 删除”；
  `src/server/startup_tasks.rs` 中的 retention lifecycle 与后台 scheduler **跳过事件直删**，避免绕过归档或重复删除。
- 归档谓词与 retention 删除谓词一致：`room_id = ? AND origin_server_ts < cutoff_ts
  AND state_key IS NULL AND event_type NOT IN ('m.room.create', 'm.room.power_levels',
  'm.room.join_rules', 'm.room.history_visibility')`；`cutoff_ts = now - max_lifetime`。

### 7.2 对象布局、格式与 manifest

- 对象 key：`{room_id}/{cutoff_ts}-{manifest_id}.ndjson.zst`。
  - `local` 后端落盘路径：`{local_dir}/{object_key}`（`LocalDirSink` 原子写入：临时文件 + fsync + rename）。
  - `s3` 后端对象路径：`{prefix}/{object_key}`（`prefix` 为空时不加前缀；manifest 仍记录不带前缀的 `object_key`）。
- 格式：zstd 压缩的 NDJSON（`format = 'ndjson.zst'`），每行是一个 `ArchiveEventRow` JSON：
  `event_id / room_id / sender / event_type / state_key / content / origin_server_ts /
  unsigned / redacts / is_redacted / redacted_at / redacted_by`。
- 校验字段（`event_archive_manifests`）：
  - `row_count` = NDJSON 行数；
  - `bytes` = 压缩对象字节数；
  - `checksum` = 压缩对象整体 sha256（hex）；
  - `status` 状态机 `exporting → exported → deleting → deleted`，失败置 `failed` 且**不删除**原表事件。
- 恢复边界：归档只保证恢复 `events` 的**消息事件行**；`event_search`、`state_group_state`、
  `event_relations` 等派生表不随归档导出，恢复后需要重建/接受搜索结果缺失；
  `room_memberships` 是当前态表，不纳入归档（见 `ARCH04_EVENTS_ARCHIVE_PLAN_2026-12-15.md` §7）。
  演练只要求能导入临时 schema 并按 `room_id` 查到历史消息，不要求在线房间可写回。

### 7.3 手工恢复校验步骤

**本地目录后端**

```bash
# ① 选一个已删除的 manifest（或指定 manifest id）
psql "$DATABASE_URL" -c "SELECT id, room_id, object_key, row_count, bytes, checksum, status
  FROM event_archive_manifests WHERE status = 'deleted' ORDER BY completed_ts DESC LIMIT 5;"

LOCAL_DIR=./data/event-archive
OBJECT_KEY='!room:example.com/1700000000000-123.ndjson.zst'

# ② 校验对象大小与 sha256（必须与 manifest 的 bytes / checksum 一致）
wc -c < "$LOCAL_DIR/$OBJECT_KEY"
shasum -a 256 "$LOCAL_DIR/$OBJECT_KEY"

# ③ 解压并核对 NDJSON 行数（= manifest.row_count）
zstd -dc "$LOCAL_DIR/$OBJECT_KEY" > /tmp/archive_restore.ndjson
wc -l < /tmp/archive_restore.ndjson
```

**S3 / MinIO 后端**

凭据同样只从环境变量或云实例角色读取（`AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`，
MinIO 可用 `MINIO_ROOT_USER` / `MINIO_ROOT_PASSWORD`），不要写进命令历史或配置。

```bash
S3_BUCKET=synapse-event-archive
S3_PREFIX=events/
OBJECT_KEY='!room:example.com/1700000000000-123.ndjson.zst'
# AWS S3（endpoint 留空时使用 --region；MinIO 追加 --endpoint-url http://127.0.0.1:9000）
aws s3api get-object \
  --bucket "$S3_BUCKET" \
  --key "${S3_PREFIX}${OBJECT_KEY}" \
  /tmp/archive-object.zst

# ② 校验对象大小与 sha256（必须与 manifest 的 bytes / checksum 一致）
wc -c < /tmp/archive-object.zst
shasum -a 256 /tmp/archive-object.zst

# ③ 解压并核对 NDJSON 行数（= manifest.row_count）
zstd -dc /tmp/archive-object.zst > /tmp/archive_restore.ndjson
wc -l < /tmp/archive_restore.ndjson
```

> 没有 `aws` CLI 时可直接用 `scripts/ops/archive_restore_drill.sh --backend s3 ...`，
> 脚本内置 Python3 标准库实现 SigV4 GET，不依赖额外工具。

### 7.4 演练脚本（本地目录 / S3 兼容后端，单房间样例）

本地目录后端：

```bash
bash scripts/ops/archive_restore_drill.sh \
  --local-dir ./data/event-archive \
  --manifest-id 123 \
  --database-url "postgresql://synapse:synapse@127.0.0.1:55432/synapse_test"
```

S3 / MinIO 后端：

```bash
export AWS_ACCESS_KEY_ID='...'
export AWS_SECRET_ACCESS_KEY='...'
bash scripts/ops/archive_restore_drill.sh \
  --backend s3 \
  --s3-bucket synapse-event-archive \
  --s3-prefix events/ \
  --s3-endpoint http://127.0.0.1:9000 \
  --s3-region us-east-1 \
  --s3-force-path-style \
  --manifest-id 123 \
  --database-url "postgresql://synapse:synapse@127.0.0.1:55432/synapse_test"
```

- `--s3-endpoint` 留空时访问 AWS S3（按 `--s3-region` 推导域名）；`--s3-force-path-style`
  用于 MinIO / IP 端点。
- 凭据也可用 `MINIO_ROOT_USER` / `MINIO_ROOT_PASSWORD`；`AWS_SESSION_TOKEN` 可选。
- 脚本需要本机有 `python3`（S3 SigV4 GET）、`zstd`、`psql`。

脚本做的事：

1. 从 `event_archive_manifests` 读取指定 manifest（`object_key / format / row_count / bytes / checksum / room_id`）；
2. 按 `--backend` 读取对象（`local_dir/object_key` 或 S3 的 `prefix/object_key`），
   校验 `bytes` 与压缩对象 sha256；
3. 解压 `ndjson.zst` 为 NDJSON，校验行数 = `row_count`；
4. 创建临时 schema（默认 `archive_restore_drill_<pid>`），建最小 `events` 表并通过 `jsonb` 导入全部行；
5. 按 `room_id` 查询恢复行数、时间范围与事件类型分布，任一步不一致即非零退出；
6. 默认清理临时 schema（`--keep-schema` 保留现场）。

> 恢复演练只写入临时 schema，**不触碰**生产库 `public.events`。
> 若演练用的 manifest 位于独立 schema（例如测试库临时 schema），在调用脚本时加
> `PGOPTIONS='-c search_path=<schema>'` 指定 manifest 所在 schema。

### 7.5 演练记录

| 日期 | 执行人 | 样例 manifest | 对象校验 | 导入行数 | 查询结果 | 备注 |
|---|---|---|---|---|---|---|
| **2026-12-15** | AI（自动） | 测试库临时 schema `archive_drill_demo` 样例 manifest `id=1`：`!drill:example.com` / `1760000000000-1.ndjson.zst` / 12 行 | `bytes=432`、`sha256=3e82754a…eb8c0f` 与 manifest 一致；解压 NDJSON 12 行 = `row_count` | **12**（total=12 / room=12） | `count=12`、`distinct_event_ids=12`、`ts_min=1760000000000`、`ts_max=1760000011000`、`event_types=2` | 本地目录后端演练脚本实测（退出码 0）；临时 schema `archive_restore_drill_97444` 自动清理，未触碰 `public.events` |
| **2026-12-15** | AI（自动） | 测试库临时 schema `archive_s3_drill_demo` 样例 manifest `id=1`：`!s3drill:example.com` / `1760000000000-1.ndjson.zst` / 12 行 | `bytes=298`、`sha256=bd842086eaa05867e8534a67a40022f9f1f25e1560fb4594c868290a7f0c0473` 与 manifest 一致；解压 NDJSON 12 行 = `row_count` | **12**（total=12 / room=12） | `count=12`、`room_rows=12`、`distinct_event_ids=12`、`ts_min=1760000000000`、`ts_max=1760000011000` | S3 后端演练脚本实测（退出码 0，`--backend s3 --s3-bucket drill-bucket --s3-prefix events/ --s3-endpoint http://127.0.0.1:<mock> --s3-force-path-style`）；mock 端收到真实 SigV4 `Authorization` 与路径 `/drill-bucket/events/%21s3drill%3Aexample.com/1760000000000-1.ndjson.zst`；临时 schema 自动清理，未触碰 `public.events` |
| **2026-12-15** | AI（自动） | 测试库隔离 schema `f2_restore_selftest_<pid>`（`scripts/ops/archive_restore_into_public_selftest.sh`）：manifest 101–106，主路径 manifest 101 = `!f2s1:example.com` / 5 行 | 主路径与 manifest `bytes`/`sha256` 一致；manifest 105 故意写入错误 `sha256`，脚本在对象校验阶段中止且零写入 | **5**（`staged=5` / `restored=5` / `inserted=5` / `skipped_conflicts=0`）；幂等重跑 `inserted=0` / `skipped_conflicts=5` | `count=5`、`ts_min=1700000001000`、`ts_max=1700000005000`、`event_search=2`（触发器自动填充）、样例词 `zebralexeme` 命中 2、`fk_orphans=0`；其他房间 1 行未变 | 真实库（完整 263 表/外键/触发器）隔离 schema 实测，8 项断言全过；失败注入覆盖 sha256 不一致、悬空 `redacted_by`/`redacts`、中途断连回滚、同房间 advisory lock、禁触发器后 `event_search` 分批重建与重跑幂等；staging schema 均自动清理，未触碰 `public.events` |

### 7.6 真实库回灌工具（`archive_restore_into_public.sh`）

> §7.4 的演练脚本只写入临时 schema；真正把归档对象回灌到目标库（默认 `public`，由连接
> `search_path` 的 `current_schema()` 决定）使用 `scripts/ops/archive_restore_into_public.sh`。
> 它只回灌**单个房间**的历史事件，不创建房间、不触碰其他房间数据。

**前置条件（必须先满足）**

1. 按 §2 完成最近逻辑备份的**可读核验**，确认回灌异常时可回退；
2. 选定且只选定一个目标 `room_id`，该房间必须已存在于 `rooms` 表；
3. manifest 的 `format = 'ndjson.zst'`、`status ∈ exported|deleted`，且 `--confirm-room`
   必须与 manifest 的 `room_id` 完全一致（防误灌）；
4. 同一房间同时只允许一次回灌：脚本在导入事务内持有
   `pg_try_advisory_xact_lock(hashtext('archive_restore_into_public:' || room_id))`，
   获取失败即中止。

**命令示例**

本地目录后端：

```bash
bash scripts/ops/archive_restore_into_public.sh \
  --local-dir ./data/event-archive \
  --manifest-id 123 \
  --confirm-room '!room:example.com' \
  --database-url "postgresql://synapse:synapse@127.0.0.1:55432/synapse_test"
```

S3 / MinIO 后端参数与 §7.4 相同（`--backend s3 --s3-bucket ... --s3-prefix ... --s3-endpoint ... --s3-region ... --s3-force-path-style`），
凭据仍只从环境变量/实例角色读取。

**执行流程与失败语义**

1. 读取 manifest 并校验 `format` / `status` / `--confirm-room`；
2. 取对象（本地或 S3 SigV4 GET），校验压缩对象 `bytes` 与 `sha256`，解压后校验 NDJSON 行数
   = `row_count`；
3. 建立临时 staging schema（默认 `archive_restore_public_<pid>`，`--stage-schema` 可指定、
   `--keep-stage-schema` 保留现场），把 NDJSON 解析进带主键/非空约束的 staging `events`，
   校验事件字段、`event_id` 唯一、总行数与目标 `room_id` 一致性；
4. 目标库预检：`rooms` 中存在目标房间；`event_id` 不与目标库其他房间冲突；外键引用预检
   （见下方「恢复契约」）；任一失败均中止且不写入目标库；
5. 在**单个事务**内获取 advisory lock、`INSERT INTO events (...) ON CONFLICT (event_id) DO NOTHING`，
   失败整体回滚（含连接中断），不会留下半恢复房间；重跑幂等；
6. 触发器启用时（`trg_event_search_insert` 的 `tgenabled ∈ ('O','A')`）在同一事务内核对
   `event_search` 行数，不一致立即回滚；触发器缺失/禁用时在后置阶段按 `event_id` 顺序
   每批 1000 行、独立事务重建 `event_search`（先删该批派生行，再按触发器等价谓词
   `m.room.message`/`m.room.name`/`m.room.topic` 且未红撤、`stream_ordering > 0` 重建，
   `ON CONFLICT (event_id, key) DO NOTHING`），失败时已回灌事件保留、修复后可幂等重跑；
7. 回灌后核对：恢复行数、时间范围、事件类型、同房间时间范围内行数、`event_search`
   期望/实际行数、样例消息关键词全文检索命中、外键孤儿数为 0；最后输出 manifest id、
   行数、跳过冲突数、派生动作与耗时并打印 `PASS: archive restore into public succeeded`。

**外键与派生数据恢复契约**

| 依赖/派生对象 | 关系 | 回灌处理 |
|---|---|---|
| `fk_events_redacted_by` | `events.redacted_by → events.event_id`，`ON DELETE SET NULL` | 预检 `redacted_by` 必须存在于目标库或本批恢复集合（否则列出明细并中止，不静默置空）；显式 `--allow-dangling-redaction` 时仅把悬空 `redacted_by` 置 `NULL` 并打印数量，数据库自引用外键继续兜底 |
| `redacts`（无数据库外键） | 指向被红撤事件 | 预检必须存在于目标库或本批；默认中止；显式 `--allow-dangling-redaction` 时保留原值并打印数量，由运维在记录中留证 |
| `fk_event_search_event` | `event_search.event_id → events.event_id`，`ON DELETE CASCADE` | 触发器 `trg_event_search_insert` 启用时自动填充；触发器缺失/禁用时后置分批重建（见上述第 6 步），并核对期望/实际数量与样例关键词可检索 |
| `fk_state_groups_event` / `fk_state_group_state_event` / `fk_event_to_state_groups_event` | `state_groups` / `state_group_state` / `event_to_state_groups → events`，`ON DELETE CASCADE` | 归档谓词只导出 `state_key IS NULL` 事件，且归档不包含状态派生表；**不重建**这些表（接受缺失） |
| `event_relations` 等关系/线程派生数据 | 无指向 `events` 的外键 | 不导出、不重建；恢复后关系/线程元数据缺失（接受缺失） |
| 原始签名 / 哈希 / DAG | — | 恢复行只保留归档字段：`event_id / room_id / sender / event_type / content / origin_server_ts / state_key / is_redacted / redacted_at / redacted_by / unsigned / redacts`；**不恢复** `signatures` / `hashes` / `prev_events` / `auth_events` / `depth` / `transaction_id` / 原始 `stream_ordering`（由目标库序列重新生成），不恢复 `state_groups` 等派生状态；按此最小字段契约使用恢复结果 |

**真实库自测（含失败注入与幂等）**

```bash
TEST_DATABASE_URL="$TEST_DATABASE_URL" \
  bash scripts/ops/archive_restore_into_public_selftest.sh
```

自测在隔离 schema（`TARGET_SCHEMA=f2_restore_selftest_<pid>`，用完 `DROP SCHEMA ... CASCADE`）
上运行，不触碰 `public`；覆盖正常回灌、幂等重跑、悬空引用预检与显式放行、sha256 校验失败、
中途断连回滚与修复后重跑、同房间 advisory lock 并发互斥、禁用触发器后的 `event_search`
重建与幂等、`--confirm-room` 不匹配及目标房间缺失中止。

### 7.7 灰度上线前归档观测面板与巡检脚本（ARCH-04）

> 对应 `docs/audit/ARCH04_EVENTS_ARCHIVE_FOLLOWUP_RECOMMENDATIONS_2026-12-15.md` §0 跨事项前置建议：
> 开启 `retention.archive.enabled` 灰度前，用只读面板/巡检持续产出 F1–F5 的触发判据。
>
> 交付物：
> - 巡检脚本 `scripts/ops/archive_observation.sh`（S3 对象列举复用 `scripts/ops/lib/archive_restore_common.sh` 的 SigV4 实现）
> - 隔离 schema 真库自测 `scripts/ops/archive_observation_selftest.sh`
> - Grafana 面板 `docker/deploy/grafana/dashboards/event-archive.json`（uid `event-archive`）

**巡检命令（local 后端）**

```bash
bash scripts/ops/archive_observation.sh \
  --backend local --local-dir ./data/event-archive \
  --metrics-url http://127.0.0.1:9090/metrics \
  --metrics-token-file /path/to/metrics-token \
  --database-url "postgresql://synapse:synapse@127.0.0.1:55432/synapse" \
  --max-failed-manifests 0 --max-stale-manifests 0 \
  --max-lag-seconds 7200 --max-object-drift-bytes 0
```

**巡检命令（S3 / MinIO 后端）**

```bash
export AWS_ACCESS_KEY_ID='...'
export AWS_SECRET_ACCESS_KEY='...'
bash scripts/ops/archive_observation.sh \
  --backend s3 --s3-bucket synapse-event-archive --s3-prefix events/ \
  --s3-region cn-north-1 --s3-endpoint http://127.0.0.1:9000 --s3-force-path-style \
  --metrics-file /tmp/synapse-metrics.txt \
  --database-url "postgresql://synapse:synapse@127.0.0.1:55432/synapse" \
  --max-failed-manifests 0 --max-stale-manifests 0
```

- metrics 来源三选一：`--metrics-url`（可另配 `--metrics-token` 或 `--metrics-token-file`，二者互斥）、
  `--metrics-file`、`--skip-metrics`；未提供或混用均 exit 2。
- S3 凭据读取环境变量（`AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`，可回退
  `MINIO_ROOT_USER` / `MINIO_ROOT_PASSWORD` 或 `MINIO_ACCESS_KEY` / `MINIO_SECRET_KEY`），
  缺失即 exit 2；不把凭据写入配置或命令行参数。
- 脚本只读：不修改数据库、归档对象或 schema（`schema` 取自连接串当前的 `current_schema()`）。

**四类输出**

输出为 `key=value` 行（stdout；失败时 stderr 追加 `FAIL: ...` 并 exit 1）：

1. `events.*`：`schema=<current_schema>`、`events.relkind=p`（必须为分区父表）、
   `events.partition.<name>.rows/heap_bytes/index_bytes/total_bytes`（逐分区 `count(*)` 精确计数）、
   `events.partition_count`、`events.total_rows`、`events.heap_bytes` / `events.index_bytes` / `events.total_bytes`。
2. `manifests.*`：`manifests.total`、`manifests.status.{exporting,exported,deleting,deleted,failed}`、
   `manifests.active`（`exporting + deleting`）、`manifests.stale_active`（活跃且 `started_ts` 早于
   `now - --stale-seconds`）、`manifests.object_bytes`（`exported/deleting/deleted` 的 `bytes` 之和）、
   `manifests.last_started_ts`、`manifests.last_completed_ts`。
3. `objects.*`：`objects.backend`（`local`/`s3`）、`objects.root`（local）或
   `objects.bucket`/`objects.prefix`（s3）、`objects.count`、`objects.bytes`、
   `objects.bytes_delta`（实际对象字节 − `manifests.object_bytes`）。
   local 递归统计普通文件；s3 通过 SigV4 ListObjectsV2 分页累加 `Contents/Size`。
4. `metrics.*` 与指标值：`metrics.status=ok|skipped`、`metrics.source=<url|path|none>`，以及
   `archive.runs_total / exported_rows_total / exported_bytes_total / deleted_rows_total / failures_total /
   pending_manifests / lag_seconds / last_run_ts / last_duration_ms / cycle_count / cycle_sum_ms` 与
   `retention.cycles_total / cycles_failed_total / events_deleted_total / last_run_ts / last_failure_ts /
   last_duration_ms / last_failed_tasks / last_events_deleted / cycle_count / cycle_sum_ms`。
   必需 Prometheus 指标共 21 项（归档 11 项 + retention 10 项），缺任一即 exit 1。

**阈值与退出码**

| 参数 | 默认 | 判定 |
|---|---|---|
| `--stale-seconds` | `3600` | 活跃 manifest 停留超过该秒数记为 stale |
| `--max-failed-manifests` | `0` | `checks.failed_manifests` 超过该值则 FAIL |
| `--max-stale-manifests` | `0` | `checks.stale_manifests` 超过该值则 FAIL |
| `--max-lag-seconds` | 不设置 | 设置后 `archive.lag_seconds` 超过该值则 FAIL；需 metrics 来源（不能与 `--skip-metrics` 同用） |
| `--max-object-drift-bytes` | 不设置 | 设置后 `\|checks.object_bytes_delta\|` 超过该值则 FAIL |

退出码：`0` 采集成功且 `checks.status=PASS`；`1` 采集失败或阈值检查 `FAIL`（面板仍完整输出到 stdout）；
`2` 参数或环境错误（非法整数、互斥选项、目录/凭据缺失、未指定 metrics 来源等）。

**真实库自测**

```bash
TEST_DATABASE_URL="$TEST_DATABASE_URL" \
  bash scripts/ops/archive_observation_selftest.sh
```

在隔离 schema（`TARGET_SCHEMA=archive_obs_selftest_<pid>`，结束 `DROP SCHEMA ... CASCADE`）上运行，
不触碰 `public`。夹具含 16 个 `events` 分区、3 条事件、6 条 manifest
（`exporting=2` / `exported=1` / `deleting=1` / `deleted=1` / `failed=1`，`active=3`、`stale_active=2`、
`object_bytes=600`）和 3 个本地归档文件（600 字节）；覆盖 metrics 文件与 URL + Bearer token、
`--skip-metrics`、缺必需指标、lag/漂移/默认阈值失败路径、S3 ListObjectsV2 分页 mock 与参数校验，
实测全部通过。

**Grafana 面板**

自动加载 `docker/deploy/grafana/dashboards/event-archive.json`（uid `event-archive`，标题「事件冷归档（ARCH-04）」）。
面板只使用已注册的 Prometheus 指标（经 `scripts/ci/check_dashboard_metrics.py` 校验）：
归档/retention 周期运行速率、行与字节速率、待处理 manifest、lag、距上次运行、上次耗时、
`*_cycle_duration_ms` 的 P50/P95 与平均耗时、失败速率、删除事件速率、上次失败任务与删除量。
DB 与存储的物理信息（分区行数/体积、manifest 状态分布、local/S3 对象体积与字节漂移）由
`archive_observation.sh` 定期巡检输出，面板与巡检脚本共同覆盖四类判据。

### 7.8 灰度演练实测（演练态 + 本地后端小范围真实周期）

> 对应 `docs/audit/ARCH04_EVENTS_ARCHIVE_FINAL_REPORT_2026-12-15.md` §5 步骤 2–3：
> 先在隔离测试 schema 上跑 `enabled=true, dry_run=true`，再用
> `enabled=true, dry_run=false`、小 `max_rooms_per_cycle` 跑真实周期。

**环境与夹具**

- PostgreSQL 16 测试库隔离 schema `archive_canary_1797339575`（完整基线 263 表 / 16 个 `events` 分区），
  临时本地归档目录 `/tmp/archive_canary_1797339575/objects`，不触碰 `public`。
- 3 个房间策略（`ORDER BY room_id`）：
  - `!canary_a:example.com`：`max_lifetime=1800000`（30 分钟），9 条事件：5 条到期消息
    （`$ca1`–`$ca5`）+ 1 条到期状态事件 `m.room.topic`（`state_key=''`）+ 1 条到期豁免类型
    `m.room.power_levels` + 2 条近期消息（`$ca8`、`$ca9`）；候选 5。
  - `!canary_b:example.com`：`max_lifetime=3600000`（1 小时），4 条事件：3 条到期消息
    （`$cb1`–`$cb3`）+ 1 条近期消息；候选 3。
  - `!canary_c:example.com`：`max_lifetime=NULL`（server 默认也为 `NULL`），2 条到期满消息；
    应被整房间跳过。
- 临时集成 harness 直接驱动真实 `EventArchiveService`、`LocalDirSink`、
  `EventArchiveStorage`、`RetentionStorage` 与 `MetricsCollector`（含 `RetentionService`
  注册的 retention 指标），验证后删除、不提交。

**演练态（`enabled=true, dry_run=true, max_rooms_per_cycle=2, batch_size=2`）**

- `processed_rooms=2`（A、B）、`exported_rows=0`、`exported_bytes=0`、`deleted_rows=0`、`failed_rooms=0`。
- 逐房间 `archive_room`：A 候选 5（估算 NDJSON 字节 1570）、B 候选 3（估算 942）、
  C `skipped=true`（`candidate_rows=0`）。估算字节按 `serde_json::to_vec(row).len() + 1` 逐行累计，
  压缩后实际对象字节见下表。
- `events` 仍为 15 行、`event_archive_manifests` 0 行、本地目录 0 个对象。

**真实周期（`dry_run=false, batch_size=2`）**

| 周期 | `max_rooms_per_cycle` | `processed_rooms` | `exported_rows` | `exported_bytes` | `deleted_rows` | `failed_rooms` | 备注 |
|---|---|---|---|---|---|---|---|
| 1 | 1 | 1 | 5 | 248 | 5 | 0 | 仅房间 A；B/C 未动 |
| 2 | 2 | 2 | 3 | 228 | 3 | 0 | A 0 候选（新建空 manifest、不写对象）+ B 3 行 |

- 最终 `events` 行数：A=4（状态/豁免/近期保留）、B=1、C=2，总计 7。
- manifest（全部 `status=deleted`、`error_message` 为空、`completed_ts` 已写入）：

| id | 房间 | 截止时间 `cutoff_ts` | 行数 | 字节 | 对象校验 | 对象 key |
|---|---|---|---|---|---|---|
| 1 | `!canary_a:example.com` | `1797338283995` | 5 | 248 | `sha256=c20b79cb…717512`，解压 NDJSON 5 行 = `row_count`，事件集合 `$ca1`–`$ca5` | `!canary_a:example.com/1797338283995-1.ndjson.zst` |
| 2 | `!canary_a:example.com` | `1797338284069` | 0 | 0 | `checksum=""`，不创建对象文件 | `!canary_a:example.com/1797338284069-2.ndjson.zst` |
| 3 | `!canary_b:example.com` | `1797336484069` | 3 | 228 | `sha256=adf13dde…ae77d6`，解压 NDJSON 3 行 = `row_count`，事件集合 `$cb1`–`$cb3` | `!canary_b:example.com/1797336484069-3.ndjson.zst` |

- 对象目录仅 2 个文件，总字节 476 = manifest `bytes` 合计 = `exported_bytes_total`。

**Prometheus 指标（3 轮周期后快照）**

`event_archive_runs_total=3`、`event_archive_exported_rows_total=8`、
`event_archive_exported_bytes_total=476`、`event_archive_deleted_rows_total=8`、
`event_archive_failures_total=0`、`event_archive_pending_manifests=0`、
`event_archive_lag_seconds=0`、`event_archive_last_run_ts=1797340084110`、
`event_archive_last_duration_ms=40.39625`、`event_archive_cycle_duration_ms_count=3`、
`event_archive_cycle_duration_ms_sum=225.309874`；`retention_lifecycle_*` 10 项必需指标均为
注册态（`cycles_total=0`、`cycles_failed_total=0`、`events_deleted_total=0`）。

**巡检与恢复演练**

- `archive_observation.sh --backend local --local-dir ... --metrics-file ... --max-lag-seconds 60`
  退出码 0：`events.partition_count=16`、`events.total_rows=7`、`manifests.total=3`
  （`deleted=3`，`active=0`）、`objects.count=2`、`objects.bytes=476`、`objects.bytes_delta=0`、
  `checks.status=PASS`（`failed_manifests=0`、`stale_manifests=0`）。
- `archive_restore_drill.sh --manifest-id 1`（房间 A，5 行，`bytes=248`）与 `--manifest-id 3`
  （房间 B，3 行，`bytes=228`）均退出码 0：manifest 校验、对象 sha256、解压行数、
  临时 schema 导入与 `room_id` 查询全部通过，临时 schema 自动清理。

**演练发现并修复的缺陷（关键）**

- 首次真实周期中 `deleted_rows` 为 14 而非 5，房间 B/C 的事件（含未到期行与状态事件）被误删。
- 根因：共享删除函数 `delete_local_messages_before_with_pool` 使用
  `DELETE FROM events WHERE ctid IN (SELECT ctid FROM events WHERE ... LIMIT ...)`；
  `events` 是 `HASH(event_id)` 16 分区父表，`ctid` 只在单分区内唯一，
  外层 `DELETE` 会把其他分区中相同 `ctid` 的行一并删除。
- 修复：改为按分区键 `event_id` 删除
  `DELETE FROM events WHERE event_id IN (SELECT event_id FROM events WHERE ... LIMIT ...)`
  （`synapse-storage/src/event/mod.rs`），同步更新 `.sqlx` 离线缓存；
  回归测试 `fetch_batch_matches_retention_delete_predicate_with_stable_cursor`
  将其他房间事件由 1 条增至 8 条，确保 `ctid` 误删必现并断言跨房间零误删。
- 修复后重建隔离 schema 并重跑整套灰度演练，以上所有断言、巡检与恢复演练均通过。
