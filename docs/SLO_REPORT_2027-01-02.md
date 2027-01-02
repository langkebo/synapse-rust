# SLO 与故障演练首份报告（2027-01-02）

> 对应计划：`docs/next-gen-e2ee-im-plan-2027-01-01.md` §6 Top 10 第 3 项
> 「建立生产级压测与 chaos 框架并产出第一份 SLO 报告」
> 对应出口判据：§4 阶段一「首份压测与故障演练报告可复现」
> 环境：本地单机参考栈（dev 配置），非生产/跨地域环境
> 工具：k6 v2.3.0（宿主机）+ `scripts/load-test/run_slo.py`（Python 标准库 + docker CLI）

## 1. 目的与范围

本报告记录第一套可复现的压测与 chaos 框架及其实测结果。框架覆盖四类场景：

| 场景 | 脚本 | 目标 |
|------|------|------|
| 长轮询并发 | `scripts/load-test/slo_long_poll.js` | N 个 `/sync?timeout=` 长连接 + 发送方持续发消息时的 `sync`/`send` 延迟与错误率 |
| 大房间 fanout | `scripts/load-test/slo_big_room.js` | M 成员房间全员并发发送时的 `send` P95、成员增量 `sync` 与可见事件数 |
| 联邦出站积压 | `scripts/load-test/slo_federation_backlog.js` | 远端不可达（blackhole）时本地 API 是否被拖累，以及 `federation_queue` 积压深度 |
| 故障注入（chaos） | `scripts/load-test/slo_probe.js` | 暂停/恢复 Redis、PostgreSQL 时的错误率、超时与恢复时间 |

统一入口为 `scripts/load-test/run_slo.py`，支持 `long-poll` / `big-room` /
`federation-backlog` / `chaos` / `all` 五个场景参数，并将各场景 k6 摘要与合并结果
写入 `--result-dir` 下的 `slo-summary.json`。

## 2. 可复现步骤

前置条件：

1. 被测实例使用 dev 配置启动并开放注册（生产栈默认关闭注册；本报告使用独立临时
   容器，避免影响主栈的 mTLS/app_only 锁定面）。至少需要：
   `SYNAPSE__SERVER__ENABLE_REGISTRATION=true`、
   `SYNAPSE__SERVER__ENABLE_REGISTRATION_WITHOUT_VERIFICATION=true`、
   `SYNAPSE__SERVER__REGISTRATION_REQUIRES_TOKEN=false`、
   `CLIENT_ACCESS_MODE=matrix_open`、`CLIENT_ACCESS_MTLS_MODE=off`。
2. 被测实例与本地 `synapse-redis`、`synapse-postgres` 在同一 docker 网络；
   chaos 场景通过 `docker pause` / `docker unpause` 注入故障。
3. 联邦积压场景需要 `--app-container <容器名>`，脚本会在容器 `/etc/hosts` 追加
   `192.0.2.1 blackhole.example`，并直接向共享库注入远端用户与房间成员。
4. 宿主机安装 `k6`（本报告测得 v2.3.0）与 `python3`。

命令：

```bash
# 全部场景（本地参考栈）
python3 scripts/load-test/run_slo.py all \
  --base-url http://127.0.0.1:18008 \
  --result-dir /tmp/slo-final \
  --app-container synapse-perf

# 单场景示例
python3 scripts/load-test/run_slo.py long-poll \
  --base-url http://127.0.0.1:18008 --result-dir /tmp/slo-final
python3 scripts/load-test/run_slo.py chaos \
  --base-url http://127.0.0.1:18008 --result-dir /tmp/slo-final
```

结果目录结构：`slo-summary.json`（合并摘要）+ 各场景目录下的
`long-poll.json`、`big-room.json`、`federation-backlog.json`、
`chaos-{baseline,redis_fault,redis_recovery,db_fault,db_recovery}.json`。

## 3. 测试环境

| 项目 | 值 |
|------|----|
| 被测服务 | `synapse-rust:rollback-20270102_070750` 临时容器（`synapse-perf`，映射 `127.0.0.1:18008`） |
| 拓扑 | 单机 docker；应用 + PostgreSQL + Redis 同网络；未启用 S3/对象存储、未部署多区域 |
| 服务端名 | `matrix.test` |
| 压测机 | 宿主机 macOS，k6 与 Python 同机（存在少量回环抖动） |
| 共享依赖 | 与主栈共用 `synapse-postgres` / `synapse-redis`；主栈后台任务会引入噪声 |
| 数据库 | 测试期间 `synapse-postgres` 内存上限由 1.5 GiB 调至 4 GiB（见 §7） |
| 参数默认值 | `LONG_POLL_VUS=20`、`SENDER_VUS=2`、`DURATION=20s`、`SEND_INTERVAL_MS=100`、`ROOM_MEMBERS=30`、`SEND_ITERS=5`、`FED_MESSAGES=20`、`PROBE_DURATION=5s`、`PROBE_TIMEOUT_MS=3000` |

说明：本报告是**本地单机基线**，延迟绝对值显著高于生产目标；规模扩展通过环境变量
调整（`LONG_POLL_VUS=1000/10000`、`ROOM_MEMBERS=1000` 等），但需要独立环境与足够
文件描述符/连接池资源，未在本地执行。

## 4. 实测结果（2027-01-02 09:02–09:04 +08:00）

### 4.1 长轮询并发（20 长轮询 VU + 2 发送 VU，20s）

| 指标 | 数值 |
|------|------|
| 总请求数 | 714 |
| HTTP 失败率 | 0% |
| 发送消息数 | 40 |
| 长轮询响应数 | 591 |
| `sync` 延迟 P95 / P99 | 1407 ms / 1744 ms |
| `send` 延迟 P95 / P99 | 1685 ms / 2195 ms |
| k6 退出码 / 阈值 | 0 / 通过 |

### 4.2 大房间 fanout（30 成员，每人 5 条，共 150 条）

| 指标 | 数值 |
|------|------|
| 总请求数 | 299 |
| HTTP 失败率 | 0% |
| 实际发送 / 预期发送 | 150 / 150 |
| 发送成功率 | 100% |
| `send` 延迟 P95 / P99 | 3567 ms / 4372 ms |
| 成员增量 `sync` 延迟 P95 / P99 | 888 ms / 977 ms |
| 成员观测事件总数 | 3000（30 成员 × 时间线截断 100 条） |
| k6 退出码 / 阈值 | 0 / 通过 |

### 4.3 联邦出站积压（blackhole 远端成员，20 条）

| 指标 | 数值 |
|------|------|
| 远端目标 | `@remote:blackhole.example`（`192.0.2.1`，不可达） |
| `federation_queue` pending（前 → 后） | 21 → 41（+20） |
| 本地 `send` 延迟 P95 / P99 | 80 ms / 199 ms |
| 本地 `sync` 延迟 P95 | 76 ms |
| 发送成功率 / HTTP 失败率 | 100% / 0% |
| k6 退出码 / 阈值 | 0 / 通过 |

结论：出站队列积压 20 条时，本地发送/同步延迟与错误率未出现劣化。

### 4.4 故障注入（chaos）

| 阶段 | `send` 成功率 | `sync` 成功率 | `send` P95 | `sync` P95 | 备注 |
|------|---------------|---------------|------------|------------|------|
| baseline（5s） | 100% | 100% | 74 ms | 63 ms | 50 次探针 |
| Redis 故障期（pause 5.94s） | 0% | 0% | 1009 ms | 1006 ms | 10 轮 × send+sync 全部失败，快速失败 |
| Redis 恢复 probe（故障解除后） | 100% | 100% | 169 ms | 98 ms | 44 轮全部成功 |
| PostgreSQL 故障期（pause 7.30s） | 0% | 0% | 3001 ms | 3007 ms | 2 轮探针均触发 3000ms 客户端超时 |
| PostgreSQL 恢复 probe | 100% | 100% | 656 ms | 221 ms | 30 轮全部成功；P95 含连接池预热 |

健康检查恢复时间（`/health` 返回 200 的等待耗时）：

| 故障 | pause 时长 | `/health` 恢复耗时 | 结果说明 |
|------|-----------|-------------------|----------|
| Redis | 5.94 s | 59.81 s | 预期内失败，熔断冷却后恢复 |
| PostgreSQL | 7.30 s | 0.02 s | unpause 后立即恢复 |

S3 故障注入：`not_run`。本地参考栈未启用 S3/对象存储依赖，staging 需配置 S3
故障注入目标后补跑。

## 5. 现象解读

- **Redis 熔断窗口**：Redis 故障期应用日志出现 `redis error err=Circuit breaker is open - Io`，
  随后在冷却结束后记录 `Circuit breaker transitioned to half-open state` 与
  `Circuit breaker closed - service recovered`。故障期探针在约 1s 快速失败；
  Redis unpause 后约 60s 内 `/health` 仍非 200、客户端 API 全部失败，说明本地栈的
  Redis 依赖熔断器的打开窗口是当前恢复时间的主导因素，而不是 Redis 进程本身恢复慢。
- **PostgreSQL 故障**：pause 期间请求在 3s 客户端超时处失败；unpause 后健康检查立即
  恢复，恢复期 P95 高于 baseline 是连接池与查询计划预热导致。
- **长轮询/大房间延迟**：本地环境与主栈共用同一台 PostgreSQL，且测试期间出现过
  Postgres 内存不足导致连接被重置（见 §7）；同步响应构建与 fanout 在并发成员下
  出现秒级 P95，属于需要在独立环境复测与优化的信号。

## 6. 建议 SLO 目标与当前差距

| SLO | 建议生产目标（staging 校准后定稿） | 本地实测 | 结论 |
|-----|-----------------------------------|----------|------|
| 消息发送 P95 | < 200 ms | 长轮询 1685 ms；大房间 3567 ms | 未达标（本地共享 DB 噪声 + fanout 路径） |
| 增量同步 P95 | < 300 ms | 长轮询 1407 ms；大房间 888 ms | 未达标，需独立环境复测 |
| 联邦积压隔离 | 本地发送 P95 劣化 < 10% | 本地 send P95 80 ms，无劣化 | 本地通过 |
| 依赖故障错误率 | 依赖故障期快速失败且无雪崩；恢复 ≤ 目标窗口 | Redis 全失败约 60s；DB 立即恢复 | Redis 熔断恢复窗口偏长，需评审 |
| 数据完整性 | 发送成功率 ≥ 99.9% | 非故障期 100% | 本地通过 |

## 7. 局限与已知问题

1. **本地共享 Postgres 内存不足**：测试期间 `synapse-postgres` 容器（1.5 GiB 上限）
   出现过 OOM，导致 sqlx 连接报 `Connection reset by peer` / 读取 5 字节 EOF，
   表现为偶发 500 与延迟抖动；已将本地容器内存上限临时调至 4 GiB 后复跑。
   数据库体积约 1012 MB（`to_device_messages` 437 MB、`audit_events` 265 MB），
   属于长时间本地测试数据堆积，非生产容量结论。
2. **规模未达到计划上限**：10 / 1,000 / 10,000 在线连接、1k 成员房间、跨地域
   同步与 S3 故障未在本地执行；脚本已参数化，需在 staging/独立压测环境补跑。
3. **Prometheus 指标未纳入本次采集**：被测实例的 `/metrics` 未在压测端口暴露
   （404），本次以 k6 指标、应用日志与数据库 `federation_queue` 查询为准；
   后续应在 staging 抓取 Prometheus 指标并关联 SLO 仪表盘。
4. **chaos 的副作用**：`docker pause` 的是与主栈共享的 Redis/Postgres 容器，
   演练期间会影响同机主栈约数秒；`run_slo.py` 用 `try/finally` 保证每次 pause
   都会 unpause。建议 staging 使用独立依赖实例。

## 8. 后续动作

- 评审 Redis 熔断器打开窗口与 `/health` 语义：依赖短暂故障后约 60s 全站 5xx
  是否可接受；如需缩短，调整熔断冷却/探测频率并补回归压测。
- 在独立 staging 环境按 `LONG_POLL_VUS=1000`、`ROOM_MEMBERS=1000` 复跑本框架，
  校准 §6 的生产 SLO 目标并纳入发布门禁。
- 补齐 S3 故障注入与 Prometheus `/metrics` 采集；对同步响应构建与 fanout 路径做
  性能剖析（本报告实测大房间发送 P95 3567 ms）。
