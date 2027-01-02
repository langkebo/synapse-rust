# staging 多实例演练（Top 10 #9）

> 对应方案：[下一代 E2EE / 去中心化 IM 演进方案](../next-gen-e2ee-im-plan-2027-01-01.md) §6
> 对应 ADR：[ADR-009 Worker 多实例参考拓扑与 Cell 化](../synapse-rust/next-gen-e2ee-design-drafts-2027-01-02.md)
> 范围：在 staging 参考拓扑上验证 **无状态 Worker 多实例 + 共享 PostgreSQL/Redis** 的
> 跨实例同步唤醒、连接池容量、单实例故障不静默丢事件与回滚路径。
> Cell 化（全局目录 / Cell 路由表 / 双写迁移）仍属设计评审项，本演练不涉及。

## 1. 交付物

| 路径 | 作用 |
|---|---|
| `docker/docker-compose.staging.yml` | 叠加在 base + workers 之上的 staging 覆盖层：新增第二个 sync 实例 `sync_worker_b` 与 `staging-ingress`（nginx 轮询 `/sync`），并把 8 个进程的 `database.max_size` 覆写为 20 |
| `docker/nginx/staging-multi-instance.conf` | staging 反代：`/_matrix/client/*/sync` 与房间级 sync 到 `sync_worker` + `sync_worker_b` 的 upstream；其余与 `/_synapse/` 回 master |
| `scripts/test/staging_multi_instance_drill.sh` | 自动化演练脚本（起栈 → 断言 → 回滚 → 收栈），退出码 0 才代表通过 |
| `docs/runbook/STAGING_MULTI_INSTANCE_DRILL.md` | 本文（拓扑、判据、容量模型、回滚步骤） |

## 2. 参考拓扑

```text
                 ┌──────────────────────────┐
  client ──────► │ staging-ingress (nginx)  │
                 └───────┬──────────┬───────┘
                /sync RR │          │ 其余 / /_synapse/
                         ▼          ▼
              ┌──────────────┐  ┌───────────────────────────┐
              │ sync_worker  │  │ synapse-rust (master)     │
              │ sync_worker_b│  │  client_reader /          │
              └──────┬───────┘  │  event_persister(writer)  │
                     │          │  federation_reader /      │
                     │          │  media_repository /       │
                     │          │  synapse_worker(队列消费) │
                     ▼          ▼                           │
              ┌──────────────────────────┐                 │
              │ 共享 PostgreSQL(max=250) │◄────────────────┘
              │ 共享 Redis(扇出/队列)     │
              └──────────────────────────┘
```

- 每个根二进制进程是**无状态**实例，角色由 `WORKER_INSTANCE_NAME` / `SYNAPSE__WORKER__SURFACE_GATE` 决定；
- 写请求由 master（或经 master 转发）交给 `event_persister` 落库，再经 Redis 扇出唤醒所有 sync 长轮询；
- `sync_worker_b` 使用独立实例名与容器名（`${COMPOSE_PROJECT_NAME}-sync-worker-b`），避免与 `sync_worker` 争抢注册行；
  它不在 `homeserver.yaml` 的 `worker.instance_map` 中，静态拓扑校验会给出 warning（`topology.strict=false` 不阻断启动），
  这是 staging 覆盖层的已知预期，生产拓扑要加实例时须同步更新 `instance_map`。

## 3. 前置条件

1. Docker Engine + Compose v2 可用；
2. `docker/.env` 存在且包含非空 `DB_PASSWORD`、`REDIS_PASSWORD`、`WORKER_REPLICATION_SECRET`、
   `ADMIN_SHARED_SECRET`、`SYNAPSE_IMAGE_TAG` 等必填项；脚本会在临时目录生成缺失的
   compose secrets 占位文件（`TJG_SECRETS_DIR`）与 `docker/data` 缺失的数据密钥；若
   `docker/data/signing.key` 缺失，需提供 `FEDERATION_SIGNING_KEY`（env 或 `docker/.env`）
   以生成与 `federation.signing_key` 同种子的密钥文件；
3. 镜像可用（脚本默认 `up -d --build` 构建；迭代时用 `SKIP_BUILD=1` 复用）；
4. 宿主端口空闲：默认 `DRILL_SYNAPSE_PORT=18108`、`DRILL_FEDERATION_PORT=28450`、
   `STAGING_INGRESS_PORT=18020`、`STAGING_SYNC_WORKER_B_PORT=18014`、`WORKER_SYNC_WORKER_PORT=18010`、
   `DRILL_DB_HOST_PORT=15433`；演练使用专用项目名 `synapse-staging-drill` 与独立网段 `192.168.99.0/24`，
   不与正在运行的 dev/deploy 栈冲突。

## 4. 演练步骤

```bash
# 0) 只做静态校验（不启动容器）
cd docker && docker compose --env-file .env \
  -f docker-compose.yml -f docker-compose.workers.yml -f docker-compose.staging.yml config -q
bash -n scripts/test/staging_multi_instance_drill.sh

# 1) 完整演练（会构建镜像并占用上述端口）
scripts/test/staging_multi_instance_drill.sh

# 2) 复用已有镜像 / 保留现场排查
SKIP_BUILD=1 scripts/test/staging_multi_instance_drill.sh
KEEP_STACK=1 SKIP_BUILD=1 scripts/test/staging_multi_instance_drill.sh

# 3) 失败现场手工清理
docker compose -p synapse-staging-drill \
  -f docker/docker-compose.yml -f docker/docker-compose.workers.yml \
  -f docker/docker-compose.staging.yml down --remove-orphans
```

## 5. 验收判据（脚本逐条断言）

| # | 判据 | 断言方式 | 通过标准 |
|---|---|---|---|
| 1 | 跨实例同步唤醒（双向） | 长轮询直连 `sync_worker_b`（`18014`）或 `sync_worker`（`18010`）且 `timeout=30000`，同时经 master 发送消息（经 `event_persister` 落库 + Redis 扇出） | 两侧均在 **< 20s** 内返回且响应体含新消息正文（未退化为 30s 超时）；事件在 `events` 表可直查 |
| 2 | 连接池容量 | `SHOW max_connections`、`pg_stat_activity` 当前库连接数 + 静态预算公式 | 静态：`8 进程 × STAGING_DB_MAX_SIZE(20) + 20 保留 = 180 ≤ max_connections(250)`；运行态：`当前连接 + 20 ≤ max_connections` |
| 3 | 单实例故障不静默丢事件 | `compose stop sync_worker` 后：ingress `/sync` 仍返 401/200；长轮询落 `sync_worker_b` 被 master 写入唤醒；直查 `events` 表 | 同步面不中断、事件在库、无 5xx 扩散；随后 `compose start sync_worker` 恢复 |
| 4 | 回滚路径 | `compose stop staging-ingress sync_worker_b`，保留 base+workers | 直连 master `/health` 仍 200；演练期间全部 `event_id` 在 `events` 表仍可查（数据不丢） |

说明：真实“故障注入造成连接中断/事件漏写”的负向演练（如 `docker kill event_persister` 期间写请求
返 503 而非假 200）属于下一阶段混沌演练；本脚本先锁定正向可用性与数据不丢的可重复基线。

## 6. 连接池容量模型

- `docker/config/homeserver.yaml`：`database.max_size: 50`、`min_idle: 10`；
- `docker/config/postgres.conf`：`max_connections = 250`；
- 生产参考部署（4 进程）：`50 × 4 + 20 = 220 ≤ 250`（见 `docker/deploy/README.md` 与
  `scripts/ci/check_connection_budget.py`，该门禁只校验生产 compose，不把 staging 覆写算入）；
- staging 多实例栈（8 进程）：`staging` 覆盖层把 `SYNAPSE__DATABASE__MAX_SIZE` 统一覆写为 20，
  `20 × 8 + 20 = 180 ≤ 250`；新增实例时按 `pool = floor((max_connections - reserve) / 进程数)` 重新计算，
  不得沿用生产默认 50。

## 7. 回滚路径

1. **拓扑回滚**（保留数据）：`docker compose ... stop staging-ingress sync_worker_b` —— 只停覆盖层新增的两个服务，
   base + workers 的 master 与单实例 sync 仍可服务，`events` 表数据完整（脚本断言 4）；
2. **完全回滚**：`docker compose ... down --remove-orphans`（不带 `-v`，保留 db/redis 数据卷）；
3. **配置回滚**：移除 `-f docker/docker-compose.staging.yml` 即回到原 workers 拓扑，base/workers 文件未被修改；
4. 如 `sync_worker_b` 的拓扑 warning 影响后续严格校验，上线前须把它登记进 `worker.instance_map` 或保持覆盖层不用于生产。

## 8. 本轮实测结果（2027-01-02，本机 Docker）

- 环境：本机 Docker Engine + Compose v2，叠加 base + workers + staging 三层共 11 个容器
  （`db`、`redis`、master、`sync_worker`、`sync_worker_b`、5 个 worker 进程、`staging-ingress`）；
  镜像由当前工作区 release 构建（`SYNAPSE_IMAGE_TAG=latest`，`SKIP_BUILD=1` 复用）；
  因宿主 `18014` 被占用，使用 `STAGING_SYNC_WORKER_B_PORT=18017`。
- `docker compose --env-file .env -f docker-compose.yml -f docker-compose.workers.yml -f docker-compose.staging.yml config -q`：**exit 0**（叠加配置可解析、锚点覆写已合并）；
- `bash -n scripts/test/staging_multi_instance_drill.sh`：**通过**；
- 实机演练脚本（`SKIP_BUILD=1 STAGING_SYNC_WORKER_B_PORT=18017 bash scripts/test/staging_multi_instance_drill.sh`）：**exit 0，4 项验收全部通过**：
  1. 跨实例唤醒：长轮询落 `sync_worker_b`（`18017`）与 `sync_worker`（`18010`），master 写入后均 **1s** 返回并带回消息正文（< 20s），事件均在 `events` 表可查；
  2. 连接池：`SHOW max_connections=250`，当前库连接 **71**（活动 1），静态预算 `8×20+20=180 ≤ 250`、运行态 `71+20=91 ≤ 250`；
  3. 单实例故障：`compose stop sync_worker` 后 ingress `/sync` 返回 **401**（未 5xx），长轮询落 `sync_worker_b` 仍 **1s** 被唤醒并落库；
  4. 回滚：停 `staging-ingress` + `sync_worker_b` 后，3 个演练 `event_id` 全部直查 `events` 表可读回，master `/health` 200。
- 本轮为打通实机演练修复的自包含问题：
  - 干净检出无 `docker/secrets/*`：脚本在临时目录生成 `admin_shared_secret` 等占位 secret 并通过 `TJG_SECRETS_DIR` 注入；
  - `docker/data` 为空导致启动 fail-closed：脚本按需生成 `auth_token_signing_2026_12.pem`、`*.secret`、`attestation_verifier_token`、`megolm.key` 与同 `FEDERATION_SIGNING_KEY` 种子的 `signing.key`（已存在不覆盖）；
  - `sync_worker_b` 缺少 `SYNAPSE__AUTH_SECRETS__ALLOW_LOCAL_SECRET_REFS`（生产校验拒绝 `file:` 引用）已补到 `docker-compose.staging.yml`；
  - app_only 的 Tauri Proof/mTLS 无法由 curl 构造：脚本在 `SYNAPSE_DEPLOYMENT_LOCKDOWN=0` 的演练栈临时叠加 `CLIENT_ACCESS_MODE=audit`（不修改仓库 compose）；
  - 断言修正：event_id 为 v4 无域名格式（`$<base64>`），`while read` 循环内 `docker compose exec psql` 需 `</dev/null` 防止吞 stdin；
  - `teardown` 先 `compose down --remove-orphans -v`（清理演练专用一次性数据卷）再删临时 secrets，并用 EXIT trap + `main || status=$?` 保证失败时也收栈与输出结论。
- `nginx -t` 未单独执行：`staging-multi-instance.conf` 的 upstream 主机名（`sync_worker_b` 等）只在 compose 网络内可解析，
  脱离 compose 网络启动 nginx 必然失败（与 `docker/nginx/worker-routing.conf` 同一约束）。
