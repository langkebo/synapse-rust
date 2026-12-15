# 上游 Synapse 配置 → synapse-rust 映射

> 适用基线：synapse-rust v6.3.0（配置审计阶段 B–D：注册 / 认证语义 #7–#13、
> 配置段形状 #14–#18、重复/双源/陈旧值 #19–#25）。
> 原则：**保留本仓 `server:` 嵌套形状，不做双轨 schema**；把上游 `homeserver.yaml`
> 片段直接粘进来时，`deny_unknown_fields` 会给出定向错误并指向本文档里的目标键，
> 而不是裸 `unknown field`。

## 一、配置三原则

1. **单一事实来源**：每个生效值只有一个配置源。环境变量只在「YAML 不能写」
   （bool/int/float 字面量）或显式临时覆盖时使用；只要存在 `SYNAPSE__*` 覆盖，
   启动日志会打一条 WARN 列出被覆盖的键名（不打印值）。
2. **写完必须生效或明确报错**：不存在「写了却被静默忽略/覆盖」的键。做不到的字段
   要么拒绝启动并给替代建议，要么启动 warn。
3. **兼容靠诊断与映射**：上游根级键映射到本仓的 `server.*` / `security.*` /
   `identity.*`，并给出可操作的错误提示。

## 二、注册 / 认证相关键映射（审计 #7–#10）

| 上游 `homeserver.yaml` 根级键 | synapse-rust 位置 | 说明 |
|------------------------------|-------------------|------|
| `enable_registration` | `server.enable_registration` | 完全等价 |
| `enable_registration_without_verification` | `server.enable_registration_without_verification` | 默认 `false`；为 `true` 且未开 captcha 时注册 UIA 才公布 `m.login.dummy` |
| `enable_registration_captcha` | `server.enable_registration_captcha` | ⚠️ 语义不同：本仓走自有 `captcha_service`（`POST /_matrix/client/v3/register/captcha/send` / `verify`），需 `smtp.enabled` 或 `sms.enabled` 投递验证码；未配通道时启动 warn |
| `registration_requires_token` | `server.registration_requires_token` | 默认 `false`（与上游一致）；只有显式 `true` 才在注册 flows 公布 `m.login.registration_token`，且 `verify` 只在该开关下接受 token 阶段 |
| `registrations_require_3pid` | `server.registrations_require_3pid` | ⚠️ 本仓未实现该语义：**非空会拒绝启动**并提示替代方案（`registration_requires_token` / captcha+SMTP/SMS / `enable_registration_without_verification`） |
| `enable_3pid_changes` | `server.enable_3pid_changes` | 默认 `true`；`false` 时 3PID 写入口（`add_threepid`、邮箱验证申请、`delete_threepid`、`unbind_threepid`）返回 403 |
| `trusted_third_party_id_servers` | `identity.trusted_servers` | 列表形状不变 |
| `recaptcha_public_key` / `recaptcha_private_key` / `recaptcha_siteverify_api` | ❌ 不支持 | 本仓未实现 reCAPTCHA；启动报错并给出 `captcha_service` / `enable_registration_without_verification` / `registration_requires_token` 三种替代 |

### `password_config`（审计 #9）

本仓新增顶层 `password_config:`，字段与上游对齐（`enabled`、`policy.*`），
并由 `AuthService::with_password_policy` 单点注入 `Validator`：

```yaml
password_config:
  enabled: true            # false：登录不公布/拒绝 m.login.password，注册拒绝密码注册
  policy:
    enabled: true
    minimum_length: 8
    require_lowercase: true
    require_uppercase: true
    require_digit: true
    require_symbol: true
```

- 上游的 `localdb_enabled` 与 `pepper` **未建模**：写入会触发 `deny_unknown_fields`
  的明确报错（不静默忽略）。
- 本仓 `policy.enabled` 默认 `true`，用于保持既有硬编码密码强度校验的行为；上游
  未配置 policy 时不强制。迁移时按需显式写出。
- 其它登录方式（`m.login.token`、appservice、OIDC/SAML 等）不受
  `password_config.enabled` 影响。

## 三、服务器 / 密钥键映射（审计 #11、#13）

上游把下列键放在**根级**，本仓全部收拢到 `server:` 下（把值原样移入即可，形状不变）：

| 上游根级键 | synapse-rust 位置 |
|------------|-------------------|
| `server_name` | `server.server_name`（缺省回退 `server.name`） |
| `public_baseurl` | `server.public_baseurl` |
| `registration_shared_secret` | `server.registration_shared_secret` |
| `macaroon_secret_key` | `server.macaroon_secret_key` |
| `signing_key_path` | `server.signing_key_path` |
| `max_upload_size` | `server.max_upload_size` |
| `media_store_path` | `server.media_path` |
| `admin_contact` | `server.admin_contact` |
| `web_client_location` | `server.web_client_location` |
| `map_style_url` | `server.map_style_url` |
| `serve_server_wellknown` | `server.serve_server_wellknown` |
| `allow_guest_registration` | `server.allow_guest_registration` |
| `inhibit_user_in_use_error` | `server.inhibit_user_in_use_error` |
| `request_token_inhibit_3pid_errors` | `server.request_token_inhibit_3pid_errors` |
| `expire_access_token` | `server.expire_access_token` |
| `expire_access_token_lifetime` | `server.expire_access_token_lifetime` |
| `auto_join_rooms` | `server.auto_join_rooms` |
| `autocreate_auto_join_rooms` | `server.autocreate_auto_join_rooms` |
| `presence_enabled` | `server.presence_enabled` |
| `app_service_config_files` | `server.app_service_config_files` |
| `allow_public_rooms_without_auth` | `server.allow_public_rooms_without_auth` |
| `allow_public_rooms_over_federation` | `server.allow_public_rooms_over_federation` |
| `encryption_enabled_by_default_for_room_type` | `server.encryption_enabled_by_default_for_room_type` |

### 密钥模型：上游三把 ↔ 本仓四把

| 上游密钥 | synapse-rust 对应 | 用途 |
|----------|-------------------|------|
| `macaroon_secret_key` | `server.macaroon_secret_key` | access token / macaroon 签名（本仓也从它派生服务端 megolm at-rest 密钥，除非显式配 `server.megolm_encryption_key_path`） |
| `form_secret` | `security.csrf_secret` | CSRF 表单/会话签名（上游键名不同，不是同名键） |
| `registration_shared_secret` | `server.registration_shared_secret` | 管理员注册共享密钥 |
| （上游无对应） | `security.secret` | 本仓自有 JWT/会话签名密钥；迁移时需新生成，不能复用上游任何值 |

### 已明确不支持的章节

以下上游段会在启动时报错并指向替代配置（不是裸 `unknown field`）：

| 上游段 | 替代 |
|--------|------|
| `listeners:` | `server.host` + `server.port`（客户端/联邦共用）、`federation.federation_port`；TLS 交给反向代理 |
| `tls:` | 同上，证书放反向代理 |
| `media_store:` | `media.url_preview_enabled`（仅 URL preview 开关；存储 provider/缩略图未建模） |
| `sentry:` | `logging.*` + `telemetry.*` / `prometheus.*` |
| `user_directory:` | `search.*` |
| `caches:` | `redis:` |
| `spam_checker:` | `content_scanner:` / `third_party_rules:` |
| `password_providers:` | `password_config:` / `oidc:` / `saml:` / `builtin_oidc:` |
| `server_notices:` / `account_validity:` / `consent:` / `deactivate_account:` | 未建模 |
| `stats:` | `prometheus:` |
| `experimental_features:` | `experimental:` |
| `modules:` / `oembed:` / `captcha:` | 未建模；注册验证用 `server.enable_registration_captcha` + `smtp.enabled`/`sms.enabled` |

## 四、bool / int 字段与环境变量（审计 #12）

YAML 里的 `${VAR}` 插值只对**字符串字段**生效。bool / int / float 字段不能写
`${VAR}`：反序列化失败时错误会附带 Hint，指出两种写法：

```yaml
# ❌ 不可行：bool 字段不能用 ${VAR}
server:
  enable_registration: "${ENABLE_REG}"
```

```bash
# ✅ 方案 A：临时/部署环境变量覆盖（启动时 WARN 列出所有覆盖键）
SYNAPSE__SERVER__ENABLE_REGISTRATION=true
# 兼容遗留单下划线别名：SYNAPSE_SERVER__ENABLE_REGISTRATION=true
```

```yaml
# ✅ 方案 B：直接写字面量
server:
  enable_registration: true
```

`SYNAPSE__*` 覆盖在启动日志中统一记为一条 WARN（`configuration keys are overridden
by environment variables ...`，只列键名、不打印值）；注册开关另有专门的
effective-value WARN。遗留别名支持的段见 `synapse-common/src/config/loader_support.rs`
的 `ENV_ALIAS_SECTIONS`（已包含 `password_config`）。

## 五、配置段形状映射（审计 #14–#18）

### `database:`（#14）

本仓只接受**扁平字段**，不接受上游 SQLAlchemy 的 `name: <driver>` + `args: {...}`。
驱动名（`psycopg2` / `psycopg2cffi` / `asyncpg` / `sqlite3`）出现在 `database.name`
时即使反序列化通过也会被 `reject_upstream_shapes` 拒绝启动。

| 上游 `database.args` / 字段 | synapse-rust 扁平字段 |
|-----------------------------|-----------------------|
| `user` | `database.username` |
| `password` | `database.password` |
| `dbname` / `database` | `database.name`（库名，如 `synapse`） |
| `host` | `database.host` |
| `port` | `database.port` |
| `cp_min` | `database.min_idle` |
| `cp_max` | `database.max_size` |
| （连接超时） | `database.connection_timeout` |
| （其它） | `max_lifetime_secs` / `idle_timeout_secs` / `min_idle_floor` / `statement_timeout_secs` / `lock_timeout_secs` / `idle_in_transaction_timeout_secs` |

`DATABASE_URL` 只被部署 entrypoint / migrator / backup 脚本消费，应用配置不读它。

### `redis:`（#15）

扁平字段：`enabled` / `host` / `port` / `username` / `password` / `key_prefix` /
`pool_size` / `connection_timeout_ms` / `command_timeout_ms` / `circuit_breaker`。
**`redis.dbid` 不支持**：本仓固定 Redis DB 0；写了会启动报错并提示移除。
`REDIS_URL` 同样只被部署脚本消费，应用配置用 `REDIS_HOST`/`REDIS_PORT`/`REDIS_PASSWORD`
插值或扁平字段。

### `url_preview:`（#18）

- 开关只有**一个事实来源**：`media.url_preview_enabled`（bool 字面量；临时覆盖用
  `SYNAPSE__MEDIA__URL_PREVIEW_ENABLED=true`）。上游 `url_preview.enabled` 或根级
  `url_preview_enabled` 会报错并指向该键。
- 唯一接受的 `url_preview:` 键是 `ip_range_blacklist`（CIDR 列表）；上游根级
  `url_preview_ip_range_blacklist` 会定向映射到 `url_preview.ip_range_blacklist`。
- 其余 `url_preview.*` / `url_preview_*` 键（allowlist、URL blacklist/allowlist、
  `max_spider_size`、`check_root_domain` 等）**未实现**，明确拒绝启动并提示删除。

### 其它根级键 / 段（#16、#17）

| 上游根级键 / 段 | synapse-rust 位置 |
|-----------------|-------------------|
| `email:`（`smtp_host` / `smtp_port` / `smtp_user` / `smtp_pass` / `notif_from` / `enable_tls` / `force_tls`） | `smtp.host` / `smtp.port` / `smtp.username` / `smtp.password` / `smtp.from` / `smtp.tls` / `smtp.force_tls`，并设 `smtp.enabled: true` |
| `log_level` | `logging.level` |
| `log_config` | `logging:` |
| `metrics` | `prometheus:` |
| `opentracing` | `telemetry:`（OTLP；不支持 Jaeger/Zipkin exporter） |
| `oidc_providers` | `oidc:`（单外部 provider）或 `builtin_oidc:` |
| `saml2_config` | `saml:` |
| `turn_uri` / `turn_uris` / `turn_shared_secret` / `turn_user_lifetime` / `turn_allow_guests` | `voip.turn_uris` / `voip.turn_shared_secret` / `voip.turn_user_lifetime` / `voip.turn_allow_guests` |
| `rc_*`（限流规则） | `rate_limit:` 段 + `docker/config/rate_limit.yaml`（`per_second` → `per_second`，`burst_count` → `burst_size`） |

## 六、单一事实来源与陈旧值收敛（审计 #19–#25）

| 审计 | 收敛后的唯一来源 | 说明 |
|------|------------------|------|
| #19 `server_name` | `server.server_name`（缺省回退 `server.name`） | 加载时自动补全 `federation.server_name` 与 `worker.replication.server_name`；省略即继承。部署 `homeserver.yaml` 只保留 `server.name`，不再双写。三者不一致时启动 WARN |
| #20 `federation.key_id` | `federation.key_id`（默认 `ed25519:auto`） | YAML 与 compose 默认值统一为 `ed25519:auto`，不再出现 `ed25519:local` 分歧 |
| #21 旧环境变量名 | `REGISTRATION_SHARED_SECRET` / `ADMIN_SHARED_SECRET` | federation-test 的 `.env.a/.env.b`、entrypoint、测试脚本和两个 `api-integration_test.sh` 全部收敛；不再接受 `REGISTRATION_SECRET` / `ADMIN_SECRET` 旧名 |
| #22 `rate_limit.trusted_proxies` | 环境变量 `SYNAPSE_NETWORK_SUBNET` | `homeserver.yaml` 与 `rate_limit.yaml` 都写 `"${SYNAPSE_NETWORK_SUBNET:-192.168.97.0/24}"`，compose 网络的 `ipam.subnet` 也读同一个变量；`RateLimitConfigFile::load`/`reload` 会展开占位符 |
| #23 连接池双源 | `homeserver.yaml` 的 `database:` 段 | compose 与 `.env.example` 不再注入 `SYNAPSE__DATABASE__*`；`scripts/ci/check_connection_budget.py` 改为检测 compose 中出现的 `SYNAPSE__DATABASE__*` 并报错 |
| #24 `telemetry.service_version` | 二进制 `CARGO_PKG_VERSION` | 部署 YAML 不再硬编码陈旧版本；显式写其它值会启动 WARN |
| #25 `prometheus.public` | 部署 YAML 显式为 `false` | `/metrics` 走 bearer token（`PROMETHEUS_AUTH_TOKEN_FILE`）；若改为 `true`，启动 WARN 提示无鉴权暴露 |

## 七、非上游自定义段（本仓自有 schema）

以下顶层段在上游 `homeserver.yaml` 中不存在或名称不同，属于本仓自有配置。
`Config` 顶层启用 `deny_unknown_fields`，写错会直接拒绝启动；下游子结构（如
`database` / `redis` / `url_preview` / `circuit_breaker`）同样拒绝未知键。

- **本仓自有**：`performance`、`policy_server`、`mas`、`self_destruct`、`rendezvous`、
  `admin_registration`、`translate`、`identity`（上游为 `trusted_third_party_id_servers`）、
  `security`（含 `csrf_secret` / `secret` / `cors` 等）、`worker`、`rate_limit`、
  `url_preview`、`media`、`password_config`（部分对齐上游）、`task_scheduler`（对齐上游
  `task_scheduler.max_concurrent_tasks`）、`matrix_rtc`。
- **`matrix_rtc:`** 是本仓扩展：`transports` 条目需要 `livekit_api_key` +
  `livekit_api_secret` 才能签发 LiveKit token。若设了
  `advertise_msc4195_stable: true` 但没有任何 transport 凭据齐全，启动会 WARN
  （避免向客户端宣告一个签不出 token 的能力）；缺凭据的 transport 也会逐条 WARN。
- **与上游同名但语义不同**：`server:`（本仓集中承载上游根级服务器键）、
  `experimental:`（替代上游 `experimental_features:`）、`smtp:`（替代上游 `email:`）、
  `prometheus:`（替代上游 `metrics:`）、`telemetry:`（替代上游 `opentracing:`）、
  `oidc:` / `builtin_oidc:` / `saml:`（替代上游 `oidc_providers` / `saml2_config`）。
- 这些自定义段在部署用 `docker/config/homeserver.yaml` 中均有注释说明；上游配置
  迁移时按第五节映射改写即可。
