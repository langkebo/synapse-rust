# Cell 路由与双写迁移设计（Top 10 #9）

> 日期：2027-01-02
> 对应方案：[下一代端到端加密、去中心化 IM 演进方案](../next-gen-e2ee-im-plan-2027-01-01.md) §6 #9
> 状态：设计评审稿（staging 实机多实例演练见 [`STAGING_MULTI_INSTANCE_DRILL.md`](../runbook/STAGING_MULTI_INSTANCE_DRILL.md)）

## 1. 目标与非目标

**目标**：在已验证的“无状态 Worker 多实例 + 共享 PostgreSQL/Redis”拓扑之上，给出按房间
分片到 Cell 的可演进设计，覆盖全局目录路由、单写者一致性、双写迁移/回滚、单 Cell 故障
隔离与跨 Cell 一致性测试计划。

**非目标**：

- 本轮不修改 `synapse-rust` 现有事件存储、联邦队列或同步实现，不引入新运行依赖；
- 不把 Matrix 联邦协议改造成 Cell 内部协议：跨 Cell 仍走现有联邦/事件投递语义，
  内部路由只是把“本机房间”扩展为“某 Cell 负责的房间”；
- 不承诺跨 Cell 的全局 `stream_ordering`：每个房间内单调即可，客户端按房间同步。

## 2. 术语与不变量

- **Cell**：一组共享同一 PostgreSQL 主库（或同一逻辑分片）与 Redis 的 Worker 实例，
  负责一部分房间的全部写入与同步唤醒；Cell 内多 Worker 对同一房间仍是单写者。
- **全局目录（Global Directory）**：跨 Cell 共享的小型控制面数据，记录房间归属、
  迁移阶段、epoch 与回退 Cell；只存路由元数据，不存事件正文。
- **房间 epoch / fencing token**：每次归属切换单调递增。Cell 写入事件前必须携带当前
  epoch，存储层以 `(room_id, epoch)` 校验，旧 epoch 的写请求直接拒绝（fail-closed），
  防止脑裂下双写。

不变量：

1. 任一时刻一个房间只有一个 **active writer Cell**（由目录的 `active_cell` + epoch 唯一确定）；
2. 客户端可见事件不丢失、不因迁移重复出现在房间时间线（幂等键为 `event_id`）；
3. 迁移任何阶段都可停留在当前阶段，不要求一次性完成；回滚不得删除已确认的新 Cell 事件；
4. 房间归属查询失败时 fail-closed（503 可重试），不得猜测 Cell 或落到任意本地实例。

## 3. 参考拓扑与组件

```text
Client / Federation
        │
   Ingress (Nginx)
        │  room_id
        ▼
Global Directory (Postgres 小表 / 缓存)
        │  active_cell, epoch, phase, fallback_cell
        ▼
┌──────────────────────────────────────────────────────┐
│ Cell A (Postgres shard A + Redis A + Workers)        │
│   sync / events / media refs / federation outbound   │
└──────────────────────────────────────────────────────┘
              │ 跨 Cell 投递（内部签名请求或联邦语义）
              ▼
┌──────────────────────────────────────────────────────┐
│ Cell B ...                                           │
└──────────────────────────────────────────────────────┘
```

与现有组件的映射：

| 概念 | 现有组件 | 说明 |
|---|---|---|
| 房间路由查询 | 新增目录查询接口/缓存 | 输入 `room_id`，输出 `{active_cell, epoch, phase, fallback_cell}` |
| 单写者校验 | 事件写入前置守卫 | 拒绝 `epoch` 落后或 `phase` 不允许写入的请求 |
| 跨实例唤醒 | Redis 广播 | 已在 staging 演练中验证；Cell 化后只在目标 Cell 内广播 |
| 联邦出站队列 | 现有 federation queue | 按房间归属 Cell 消费；迁移期间只允许 active Cell 出站 |
| worker 拓扑 | `docker/docker-compose.staging.yml` | Cell = 一组同类 Worker + 独立连接池预算 |

## 4. 路由表与查询路径

全局目录表（示意）：

```sql
CREATE TABLE cell_room_routing (
    room_id        TEXT PRIMARY KEY,
    active_cell    TEXT NOT NULL,
    epoch          BIGINT NOT NULL DEFAULT 0,
    phase          TEXT NOT NULL CHECK (phase IN (
        'steady','planned','backfilling','dual_write','verifying','cutover','cleanup'
    )),
    target_cell    TEXT,
    fallback_cell  TEXT,
    updated_ts     BIGINT NOT NULL
);
```

查询路径：

1. 请求携带 `room_id`（客户端事件、同步、联邦入站、内部投递均如此）；
2. 入口先查本地缓存（TTL 秒级，按 `room_id` 分片），未命中查全局目录；
3. 若 `active_cell` 为本实例所属 Cell，直接进入本地处理；否则返回 307/内部转发到
   目标 Cell 入口（带原始认证头与 `X-Synapse-Room-Epoch`）；目标 Cell 在写路径再次
   校验 epoch；
4. 目录不可用：读请求可回退到本地只读缓存并标记 degraded；写请求返回 503
   `M_UNKNOWN`（可重试），不得写入未知 Cell。

缓存失效：路由变更（epoch/phase/target_cell）发布到 Redis pub/sub，各 Cell 收到后
失效对应 `room_id` 缓存；缓存项必须携带 epoch，过期或 epoch 不匹配即重查目录。

## 5. 迁移状态机与双写规则

状态迁移（只允许图中方向的单向推进，回滚见 §5.2）：

```text
steady ──▶ planned ──▶ backfilling ──▶ dual_write ──▶ verifying ──▶ cutover ──▶ cleanup
   ▲                          │              │              │
   └──────── rollback ◀───────┴──────────────┴──────────────┘
```

| 阶段 | 写行为 | 读行为 | 进入条件 | 退出条件 |
|---|---|---|---|---|
| `steady` | active Cell 写 | active Cell 读 | 默认 | 发起迁移计划 |
| `planned` | active Cell 写 | active Cell 读 | 目录写入目标 Cell 与计划 | 目标 Cell 就绪探活通过 |
| `backfilling` | active Cell 写；异步向目标 Cell 回填历史事件 | active Cell 读 | 任务队列与幂等键就绪 | 回填位点追平且校验和一致 |
| `dual_write` | active Cell 写主；同步/异步镜像到目标 Cell（幂等） | active Cell 读 | 回填完成 | 双写差异窗口连续 N 分钟为 0（或仅可解释差异） |
| `verifying` | active Cell 写主 + 镜像；后台逐房间校验摘要 | active Cell 读 | 差异指标可见 | 摘要校验通过、无高优告警 |
| `cutover` | 目录 epoch+1，目标 Cell 成为 active；旧 Cell 进入只读排空 | 目标 Cell 读 | 双写稳定窗口达标 | 旧 Cell 队列排空、读切换无错 |
| `cleanup` | 仅目标 Cell 写；清理旧 Cell 镜像/临时数据 | 目标 Cell 读 | 观测窗口无回归 | 回滚窗口结束后回到 `steady` |

双写关键规则：

- **幂等**：镜像写入以 `event_id` 为幂等键，重复投递返回已存在；事件排序在目标 Cell
  按 `(origin_server_ts, stream_ordering)` 重新分配本地 stream，不复制旧 stream；
- **顺序**：同一房间的镜像按 active Cell 的 stream 顺序投递；目标 Cell 发现空洞时
  暂停该房间 mirror 并告警，不得跳过空洞继续写；
- **冲突**：目标 Cell 若已有不同内容同 `event_id`，标记 `mirror_conflict` 并停止该房间
  迁移（fail-closed，需人工/回滚）；
- **认证与加密**：迁移只搬运已签名事件与密文/密钥上传记录，不解析或重写正文；
- **联邦出站**：仅 active Cell 消费/发送联邦出站；目标 Cell 在 `cutover` 前不发送
  房间事件出站，避免重复投递；
- **to-device / 同步**：迁移期间 sync 仍由 active Cell 服务（客户端无感）；`cutover`
  后以 epoch 失效旧 Cell 长轮询并触发客户端重新同步。

### 5.1 回滚

- `planned/backfilling`：直接改回 `steady` 并清空 `target_cell`，目标 Cell 临时数据标记
  待清理，不影响 active Cell；
- `dual_write/verifying`：目录回到 `steady`，停止镜像；目标 Cell 已写入的镜像进入
  `orphaned` 清理队列（按 epoch 隔离，不得合入正式时间线）；
- `cutover` 后：仅允许在 **尚未发生目标 Cell 新写入** 时原路回切（epoch+1 回旧 Cell）；
  一旦目标 Cell 接受新写入，回滚只允许“反向迁移”（旧 Cell 作为新目标重新走完整状态机），
  禁止直接切换造成事件丢失；
- 任何回滚都必须递增 epoch，旧 epoch 写入一律拒绝。

### 5.2 双写校验

后台 verifier 按房间分页比对 active 与目标 Cell 的事件摘要
`H(event_id || event_json_sha256)`，并核对 `membership` 投影与 `power_levels` 最新状态；
不一致即降低迁移阶段或告警，禁止进入 `cutover`。

## 6. 单 Cell 故障隔离与降级

- **故障域**：Cell 的数据库/Redis/Worker 故障不应拖垮其他 Cell；入口按 Cell 隔离连接池、
  超时与断路器，单 Cell 错误率触发熔断后快速失败并返回 503（带 `Retry-After`）；
- **同步**：故障 Cell 的客户端 sync 返回可重试错误，不返回空房间列表伪装成功；
  其他 Cell 的 sync 不受影响；
- **联邦**：故障 Cell 的入站事件先落持久化重试队列（或由入口缓冲），恢复后按序投递；
  出站队列按房间归属隔离，禁止跨 Cell 抢占；
- **目录**：全局目录读写不依赖单个业务 Cell；目录本身高可用（主从/多副本），查询缓存
  允许短暂陈旧但不允许跨 epoch 写；
- **迁移任务**：`backfilling` / `dual_write` 任务由全局调度器持有租约（lease + epoch），
  Cell 故障后租约过期由其他调度器接管，幂等续跑；
- **降级观测**：断路器 OPEN、镜像空洞、epoch 冲突、目录失败均需指标与告警（见 §8）。

## 7. 跨 Cell 一致性测试计划

| 用例 | 场景 | 期望 |
|---|---|---|
| 路由基本 | `steady` 房间在 Cell A；请求查目录后本地写/读 | 不跨 Cell，事件与 stream 正常 |
| 迁移前向 | A→B 走完 `planned→cutover→cleanup` | 历史事件可读、新事件仅 B 写、无重复/丢失 |
| 双写幂等 | 重复投递同一 `event_id` 到 B | 只落一条，无 stream 重复 |
| 镜像空洞 | 故意丢失中间事件 | B 暂停 mirror 并告警，不进入 `verifying/cutover` |
| 冲突拒绝 | B 预置同 `event_id` 不同内容 | 迁移停在 `dual_write` 前并标记冲突，不覆盖 |
| 旧 epoch 写 | 迁移后带旧 epoch 写 A | 拒绝（fencing），A 返回 403/409 语义 |
| 单 Cell 故障 | 停 Cell A 的全部 Worker/DB | 入口对 A 熔断；B 房间正常读/写/同步；A 恢复后事件补投 |
| 目录故障 | 目录不可用 | 写请求 503、读可降级但标记 degraded；恢复后自动重查 |
| 跨 Cell 事件 | A、B 各自房间互发联邦/内部事件 | 双方按房间时间线正确落库，无跨 Cell 串房 |
| 回滚 | `dual_write` 回 `steady`；`cutover` 无新写时回切 | 旧 Cell 继续服务；镜像清理不污染正式时间线 |
| 迁移续跑 | `backfilling` 中杀掉调度器 | 租约过期后接管，幂等续跑至追平 |

测试分层：

- **单元**：路由表解析、epoch fencing 守卫、迁移状态机非法跳转拒绝、镜像幂等键；
- **集成（单库/schema 隔离）**：双写校验器、冲突检测、回滚清理；
- **staging 多实例**：扩展现有 `staging_multi_instance_drill.sh`，增加 Cell A/B 两套
  Worker + 目录开关，覆盖单 Cell 故障、迁移中故障与回滚；
- **故障注入**：kill Worker、断开 Redis、阻断 DB 连接、延迟目录查询、重复投递镜像事件。

## 8. 容量、成本与观测

- 容量模型：按活跃房间数与每房间事件速率估算 Cell 数；每 Cell 连接池预算沿用 staging
  演练口径（`8 进程 × 20 + 20 保留 = 180 ≤ max_connections 250`），迁移双写期间目标
  Cell 预留 1.5× 写放大余量；
- 成本模型：目录查询可缓存、跨 Cell 转发只增加一跳内部请求；双写只在迁移窗口内存在，
  `cleanup` 后释放目标 Cell 临时存储；
- 指标（命名在实现时按现有 `ServerMetrics` 规范登记）：
  - `cell_route_requests_total{result=hit|miss|error}`
  - `cell_route_stale_epoch_rejections_total`
  - `cell_dual_write_lag_events` / `cell_dual_write_conflicts_total`
  - `cell_migration_phase{phase}`、`cell_migration_lease_renewals_total`
  - `cell_circuit_breaker_open`、`cell_federation_retry_queue_depth`
- 告警：旧 epoch 写入、镜像空洞/冲突、双写差异超阈值、断路器 OPEN、目录错误率。

## 9. 评审检查清单与待定项

评审前需确认：

- [ ] 目录缓存 TTL 与 epoch 失效策略是否满足目标 RTO；
- [ ] 迁移期间 `to_device`/`presence`/`receipts` 的房间归属与幂等策略；
- [ ] 中间 Cell 转发是否复用联邦签名或引入内部 mTLS；
- [ ] staging 实机演练的 Cell 数量、数据规模与验收延迟阈值；
- [ ] 回滚窗口与清理任务保留期（与备份/RPO 策略对齐）。

**未完成声明**：本文是 Cell 路由、双写迁移与一致性测试的设计稿；staging 实机多实例
读写分离演练仍需在 staging 环境执行并回填实测延迟/连接数；Cell 相关代码与迁移工具
尚未实现。
