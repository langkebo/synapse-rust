# auth_secrets 密钥运维手册

适用配置段：`auth_secrets:`（`token_signing`、`email_token_hmac`、`password_pepper`、`smtp_password`）。
相关文档：

- 设计依据：`docs/CLIENT_ACCESS_SECURITY_OPTIMIZATION_2026-12-27.md` §3.4
- 协议与固定向量：`docs/contracts/tjg-client-proof-v1.md`
- 监控告警：`docs/monitoring/client-access.md`
- 配置模板：`docker/config/homeserver.yaml` 的 `auth_secrets:` / `client_access:` 注释示例
- 运维脚本：`scripts/ops/auth_secret_rotate.sh`、`scripts/ops/auth_secret_rotation_drill.sh`

## 1. 密钥清单与边界

| 配置路径 | 用途 | 算法 / 格式 | 轮换策略 | 是否可下发前端 |
|---|---|---|---|---|
| `auth_secrets.token_signing.keys[*]` | 签发/校验 access token（JWT） | `ES256` 或 `EdDSA`；PKCS#8 PEM 私钥，算法必须与声明匹配 | 正常轮换双 key 过渡；泄露时应急轮换 | 禁止 |
| `auth_secrets.email_token_hmac.keys[*]` | 邮箱验证 token 的 HMAC 后落库 | 对称密钥，生产至少 32 字节 | 正常轮换，旧 key 保留至旧 token 过期 | 禁止 |
| `auth_secrets.password_pepper.keys[*]` | 密码 Argon2 前的服务端 pepper（`enabled: true` 时生效） | 对称密钥，生产至少 32 字节 | 正常轮换，登录成功时平滑升级 | 禁止 |
| `auth_secrets.smtp_password` | 覆盖 `smtp.password` | 任意非空串 | 在邮件服务商侧轮换后同步引用 | 禁止 |

原则：

- 真实密钥只进 `env:`、`file:` 或 `kms:`/`hsm:` 引用，禁止进入 Git、镜像层、日志或测试夹具；
- 各类密钥相互独立，禁止复用同一密钥或同一 `kid` 语义；
- `Debug`/配置转储/日志只允许出现 `kid`、算法与来源（`env`/`file`/`kms`），不得打印密钥值或明文 Token；`SmtpConfig` 的 `Debug` 已将 `password` 脱敏为 `***REDACTED***`；
- 启动时一次性解析并校验：引用缺失、对称密钥过弱、私钥无法解析为 PKCS#8、算法不匹配、`active_kid` 不存在、重复 `kid`、生产环境占位/默认值，均拒绝启动；
- **生产信任根（阶段一）**：生产环境默认只允许 `kms:`/`hsm:` 引用；配置了 `env:`/`file:` 会直接拒绝启动并报错，除非显式设置 `auth_secrets.allow_local_secret_refs: true`（或部署环境变量 `SYNAPSE__AUTH_SECRETS__ALLOW_LOCAL_SECRET_REFS=true`，仅限本地/迁移窗口，启动会输出 WARNING）。密钥引用支持 `${VAR:-default}` 环境占位符覆盖（如 `"${AUTH_TOKEN_SIGNING_KEY_REF:-file:/app/data/...}"`）；
- 配置校验阶段解析出的 `token_signing`/`email_token_hmac`/`password_pepper` 值会按配置指纹暂存为 prepared runtime，`initialize_from_config` 直接复用，不再二次读取 env/file/KMS/HSM；轮换与 `smtp_password` 变更均在重启后生效，无在线热重载。

## 2. 密钥来源

| 引用形式 | 解析方式 | 适用场景 |
|---|---|---|
| `env:VAR_NAME` | 读取环境变量 | 本地开发/迁移窗口（生产默认拒绝） |
| `file:/run/secrets/<name>` | 读取文件并去掉尾部 CR/LF；建议属主为服务用户、权限 `0600` | 本地开发/迁移窗口（生产默认拒绝） |
| `kms:<REF>` / `hsm:<REF>` | 调用环境变量 `SYNAPSE_AUTH_SECRETS_RESOLVER` 指定的外部命令，参数为完整引用字符串（如 `kms:projects/...` 或 `hsm:slot=0;label=token-signing`），stdout 输出密钥值 | 云 KMS / HSM |

KMS/HSM 解析器要求：

- 必须是可执行文件/脚本，启动期同步调用，**快速、非交互、无网络交互确认**；
- 成功 exit 0 且 stdout 仅输出密钥值（可带单个尾部换行）；失败返回非 0 或输出空值会阻止启动；
- 解析器自身凭据（如云 KMS 访问令牌）走运行环境，不要写进命令行参数；
- 解析结果只在进程内按 `kid` 缓存，请求热路径不访问 KMS/HSM；轮换后需重启或滚动重载；
- 本仓库不内置任何云厂商 SDK，解析器由部署方按环境提供（示例：`SYNAPSE_AUTH_SECRETS_RESOLVER=/usr/local/bin/fetch-auth-secret`）。

## 3. 密钥生成

统一使用脚本，避免手工格式/权限错误：

```bash
# token_signing（默认 ES256；EdDSA 用 --algorithm EdDSA）
scripts/ops/auth_secret_rotate.sh generate-key --kid 2027-01 --algorithm ES256 \
    --out /run/secrets/auth_token_signing_2027-01.pem --apply

# email_token_hmac / password_pepper（48 字节随机密钥）
scripts/ops/auth_secret_rotate.sh generate-secret --purpose email_token_hmac --kid 2027-01 \
    --out /run/secrets/auth_email_token_hmac_2027-01.secret --apply
```

约束：

- `kid` 仅允许 `[A-Za-z0-9._-]`，长度 1..64；建议使用 `YYYY-MM` 或 `YYYY-MM-emergency` 便于审计排序；服务端在配置校验、运行时解析与 JWT header 解析三处强制校验该字符集；
- 配置 `email_token_hmac` 时必须同时设置 `legacy_email_hash_valid_until`（RFC3339 UTC，如 `2027-06-30T00:00:00Z`），否则拒绝启动；超过该时间后不再生成或接受旧无前缀邮箱哈希；
- 私钥必须是 PKCS#8 PEM（`-----BEGIN PRIVATE KEY-----`），ES256 对应 P-256，EdDSA 对应 Ed25519；
- 文件权限固定 `0600`，脚本拒绝覆盖已存在的密钥文件；
- 不带 `--apply` 只做 dry-run，不写任何文件。

## 4. 正常轮换（旧会话不失效）

目标：新增 `kid` 并设为 `active_kid`，旧 key 留在密钥环中继续验证旧 token，直到旧 token 过期后再移除。

### 4.1 操作步骤

```bash
# 1) 预览（不写文件）
scripts/ops/auth_secret_rotate.sh normal-rotate --purpose token_signing --new-kid 2027-01 \
    --config docker/config/homeserver.yaml --secrets-dir /run/secrets

# 2) 执行：生成 0600 新密钥、备份配置、更新 active_kid 并在 keys 追加新条目
scripts/ops/auth_secret_rotate.sh normal-rotate --purpose token_signing --new-kid 2027-01 \
    --config docker/config/homeserver.yaml --secrets-dir /run/secrets --apply

# 3) 滚动重启所有服务实例
# 4) 验证新 token 的 kid 为 2027-01；旧 token 仍可用（旧 kid 仍在密钥环）
# 5) 等待旧 access token 过期且旧 refresh token 轮换完成（或确认无旧会话），再从 keys 移除旧 kid 并重启
```

> Docker Compose 部署提示：密钥文件位于宿主机 `docker/deploy/synapse-data/`（容器内挂载为 `/app/data/`）。脚本生成配置引用为 `file:<--secrets-dir>/...`，因此执行 `--secrets-dir docker/deploy/synapse-data` 后需把新增条目的引用前缀改为 `file:/app/data/` 再重启；演练/清理后删除生成的临时密钥和 `homeserver.yaml.bak.*` 备份（备份不入库）。

`email_token_hmac` / `password_pepper` 使用相同子命令，把 `--purpose` 换成对应值即可（对称密钥无需 `--algorithm`）。

### 4.2 运行时行为与验证点

- `auth_secrets.token_signing` 生效后 access token 为 ES256/EdDSA JWT；未配置时保持 HS256 旧行为；
- 启动会按 `db_metadata` 记录的上一 `active_kid` 与完整密钥环集合（`auth_secrets.token_signing.configured_kids`）差异对账：
  - 旧 `active_kid` 仍在密钥环 → 正常轮换，只记录审计（`auth_secrets.token_signing.rotate` / `token_signing_normal_rotation`），旧会话继续有效；
  - 旧 `active_kid` 已移除 → 应急轮换（见 §5.2）；
  - 仅移除非 active 旧 `kid` → 定向清理：删除该 `kid` 的 `token_client_bindings`，在同一事务内显式吊销其绑定的 access token（保留行 `is_revoked=TRUE` + 黑名单）与 refresh token（`revoked_reason='token_signing_kid_removed'`），清理对应 `client:binding:*` / `token:revocation_ok:*` 缓存，并记录 `token_signing_kid_removed` 日志与 `auth_secrets.token_signing.kid_removed` 审计；当前 active `kid` 的会话不受影响；
- refresh token 为不透明随机串：绑定会话在密钥环中记录签发时 `signing_kid`；被移除 `kid` 的已绑定 refresh token 会被吊销，客户端刷新失败后必须重新登录；未建立绑定的旧式 refresh token（例如 Proof 未启用时的历史会话）无法按 `kid` 区分，仍可用新 `active_kid` 换发 access token；
- refresh 轮换语义：旧 refresh token 以 CAS 标记 `Rotated`，同一事务内显式吊销旧 access token（保留行 + 黑名单）并解绑旧 access/refresh 绑定，随后清理 token 缓存、撤销检查标记与绑定缓存；旧 refresh token 再被使用按重放处理（吊销该设备会话链）；
- 过期 leeway 统一为 5 秒（`JWT_LEEWAY_SECS`）：token_signing、HS256 校验与 `validate_token` 一致；`user:logout_all` 标记与 Token `iat_ms` 为毫秒级，避免同秒签发/登出边界绕过；
- `email_token_hmac` 新 token 落库格式 `v1:<base64url(kid)>:<base64url(HMAC)>`，旧无前缀格式仅在 `legacy_email_hash_valid_until` 之前可校验/查询；
- `password_pepper` 新密码哈希带 `$tjg-pepper-v1$<base64url(kid)>$` 前缀，旧哈希登录成功后自动升级；未知 `kid` fail-closed；
- 参考部署已启用完整分层密钥：`docker/config/homeserver.yaml` 指向 `/app/data/auth_email_token_hmac_2026_12.secret` 与 `/app/data/auth_password_pepper_2026_12.secret`（`legacy_email_hash_valid_until: 2027-06-30T00:00:00Z`）；`docker/deploy/deploy.sh ensure_app_data_keys` 在文件缺失时用 `openssl rand -base64 32` 生成 0600 密钥且绝不覆盖已有文件，已有文件长度不足 32 字节会拒绝部署。

### 4.3 正常轮换检查清单

- [ ] 新 `kid` 未与现有 `kid` 冲突，密钥文件权限 `0600`；
- [ ] 配置备份 `<config>.bak.<UTC 时间戳>` 已生成；
- [ ] 启动日志无 `auth_secrets` 校验失败；日志/配置 dump 中仅出现 `kid`/来源，无密钥值和 SMTP 明文口令；
- [ ] 审计日志出现 `token_signing_normal_rotation`（或对应 kid 记录）；
- [ ] 监控 `ClientAccessRejectionRateHigh` / `ClientAccessProofVerificationSlow` 无异常；
- [ ] 监控 `ClientAccessOldKidBindingsRemain` 在移除旧 kid 后回落为 0，`ClientAccessKeyRotationEmergency` 无误报；
- [ ] 旧 `kid` 移除前已确认旧 token/旧密码哈希已过期或迁移完成；
- [ ] 确认 SecretRef 仅在启动时解析一次（KMS/HSM 解析器日志无重复读取），本次变更通过滚动重启生效。

## 5. 应急轮换（密钥泄露 / 强制全局重新登录）

触发条件（任一）：`token_signing` 私钥疑似泄露、配置文件/secret 文件权限失控、核心维护者设备丢失且存有密钥、审计要求立即吊销全部旧会话。

### 5.1 一键执行

```bash
# 默认 dry-run：只打印计划
scripts/ops/auth_secret_rotate.sh emergency-rotate --new-kid 2026-12-emergency \
    --config docker/config/homeserver.yaml --secrets-dir /run/secrets

# 执行：生成新 key、仅保留新 kid（移除全部旧 key）、备份配置
scripts/ops/auth_secret_rotate.sh emergency-rotate --new-kid 2026-12-emergency \
    --config docker/config/homeserver.yaml --secrets-dir /run/secrets --apply

# 可选：执行后立即重启（示例：docker compose 栈）
scripts/ops/auth_secret_rotate.sh emergency-rotate --new-kid 2026-12-emergency \
    --config docker/config/homeserver.yaml --secrets-dir /run/secrets --apply \
    --restart-cmd "docker compose -f docker/deploy/docker-compose.yml restart synapse"
```

`emergency-rotate` 专用于 `token_signing`（其它用途的应急处理见 §5.3）。

### 5.2 服务端自动动作（重启后启动对账）

当 `auth_secrets.token_signing.active_kid` 与 `db_metadata` 记录不同，且旧 `active_kid` 已不在密钥环中时，`src/server/client_access_tasks.rs` 判定为应急轮换：

1. 在同一事务内删除全部 `token_client_bindings`；对全部 `access_tokens` 显式吊销（保留行并置 `is_revoked=TRUE`，同时写 `token_blacklist` 兜底，不再 `DELETE` 行）；吊销全部 `refresh_tokens`（`revoked_reason='token_signing_emergency_rotation'`）；
2. 提交后清理缓存：`client:binding:*`、`client:installation:*`、`token:revocation_ok:*`，并写入 `user:logout_all:<user_id>` 强制登出标记（TTL 300s，值为毫秒时间戳，与 Token `iat_ms` 比较）；
3. 输出结构化审计日志（`target="security_audit"`，`event="token_signing_emergency_rotation"`，含 `request_id`/`user_id`/`install_id`/`kid`/`revoked_kid` 与吊销计数）；
4. 写入 `audit_events`：`action="auth_secrets.token_signing.emergency_rotate"`，`resource_id=<旧 kid>`，`details` 包含新旧 kid 与各项清理数量。

应急轮换后的效果：所有用户 session 失效、旧 access token 401、旧 refresh token 刷新失败、客户端需重新登录并重新绑定设备与 Token。

### 5.3 其它密钥泄露时的应急处理

- `email_token_hmac`：`normal-rotate` 新增 `kid` 并立即移除旧 `kid` 条目（重写 `keys` 仅保留新 key）并重启，使未使用旧 HMAC 的邮箱 token 全部失效；通知相关用户重新发起邮箱验证；迁移截止时间由 `legacy_email_hash_valid_until` 控制，需确保在截止前完成过渡（截止后可移除旧无前缀哈希兼容逻辑）；
- `password_pepper`：无法无损吊销已加 pepper 的密码哈希。若确认泄露，除轮换 pepper 外需评估当前哈希是否依赖 pepper 的保密性，并强制受影响用户重置密码；记录事件并审计；
- `smtp_password`：在邮件服务商侧立即吊销旧凭据，更新引用后重启；
- 客户端设备密钥泄露/设备丢失：走管理员设备吊销接口（`DELETE`/吊销 `client_installations`），不要轮换服务端 `token_signing`（服务端轮换不能恢复泄露的设备私钥，只会导致全局登出）。

### 5.4 应急轮换检查清单

- [ ] 新 `kid` 唯一（建议带 `-emergency` 后缀）且新私钥权限 `0600`；
- [ ] 配置备份已生成，旧 key 文件保留在磁盘作为离线取证（不留在生效密钥环中）；
- [ ] 所有实例已重启，启动日志无校验失败；
- [ ] 审计日志出现 `token_signing_emergency_rotation`，`audit_events` 出现 `auth_secrets.token_signing.emergency_rotate`（含新旧 kid 与计数）；
- [ ] 抽查旧 access token 返回 401、旧 refresh token 刷新失败、客户端重新登录成功并建立新绑定；
- [ ] 监控 `ClientAccessCriticalRejections`（短时 `M_CLIENT_PROOF_REQUIRED`/`M_CLIENT_BINDING_MISMATCH`）回落，`ClientAccessActiveInstallationsZero` 不持续触发；
- [ ] 记录事件时间线（谁触发、何原因、影响范围、回滚决定）。

### 5.5 回滚

- 正常轮换：把 `active_kid` 改回旧 `kid`（旧 key 仍在 `keys` 中）并重启，或恢复配置备份并重启；
- 应急轮换后**不要**直接恢复旧 key 作为 `active_kid`，因为旧会话已被吊销；仅在确认旧密钥未泄露、且需要恢复旧签名能力时才回滚配置备份，且回滚本身也会再次触发对账逻辑（旧 kid 重新出现并成为 active → 已被显式吊销的 token 行仍保持 `is_revoked=TRUE` 且留在黑名单中，不会恢复）。回滚后仍需用户重新登录。

## 6. 演练（不触碰真实环境）

```bash
bash scripts/ops/auth_secret_rotation_drill.sh
```

演练在 `mktemp` 临时目录中自动验证：

1. dry-run 无副作用（配置校验和/密钥目录均不产生）；
2. `normal-rotate`：生成 0600 PKCS#8 私钥，旧 kid 保留，配置 YAML 仍可解析且注释保留，自动备份；
3. `emergency-rotate`：仅保留新 kid（旧 kid 被移除），输出应急审计校验提示；
4. `email_token_hmac` 对称密钥轮换（≥32 字节、0600）；
5. `password_pepper` 缺失段自动补全；
6. `generate-key`（ES256/EdDSA）与 `generate-secret` 可被 `openssl` 解析；
7. 非法 `kid`（路径穿越）返回 exit 2，缺少 `auth_secrets:` 段返回 exit 1；
8. 已存在密钥文件拒绝覆盖（exit 1）。

建议每季度或每次变更 `auth_secret_rotate.sh` 后运行演练，并在预发/测试环境做一次真实的正常轮换演练（重启 + 新 token `kid` 检查 + 旧 token 兼容检查）。

重启演练检查清单（预发环境）：

- [ ] 正常轮换：新增 kid → 重启 → 新 token 使用新 kid，旧 token 仍可用，无 `ClientAccessOldKidBindingsRemain`；
- [ ] 移除旧 kid：重启 → 旧 kid 绑定被定向清理，日志/审计出现 `token_signing_kid_removed`，`client_access_old_kid_bindings` 归零；
- [ ] 应急轮换：重启 → 全量吊销与 `user:logout_all` 生效，旧 access 返回 401，审计出现 `emergency_rotate`；
- [ ] 配置 dump/日志 grep 密钥值、SMTP 口令、Bearer Token 均无命中；
- [ ] 若启用了 KMS/HSM 解析器，确认一次启动仅调用一次/密钥。

## 7. 审计与日志脱敏

- 结构化审计日志统一 `target="security_audit"`，字段：`event`、`request_id`、`user_id`、`install_id`、`kid`、`details`；
- 覆盖事件：登录成功（密码/`m.login.token`/`m.login.application_service`）、refresh、管理员建号/批量建号、管理员设备吊销、`token_signing` 正常轮换与应急轮换；
- 禁止记录：密钥值（含 KMS/HSM 解析结果）、明文 access/refresh token、密码、SMTP 口令（`SmtpConfig` 的 `Debug` 已脱敏为 `***REDACTED***`，日志/配置 dump 不得打印 `smtp.password`）；
- `audit_events` 表同步记录管理类与密钥轮换事件，便于与日志/指标交叉核对。

## 8. 客户端接入相关运维开关

- `client_access.mtls_mode`：`off` / `optional` / `required`（参考部署已切换为 `required`：`docker/deploy/.env` 显式 `CLIENT_ACCESS_MTLS_MODE=required`，`docker/deploy/docker-compose.yml` 对 synapse/worker 默认 `required`；`homeserver.yaml` 的 `:-optional` 仅作为未注入环境变量的本地/CI 开发栈兜底；旧 `require_mtls=true` 等价于 `required`，显式 `mtls_mode` 优先）。
  - `optional`：未携带客户端证书放行（`MtlsStatus::Missing`），携带了证书但证书头格式、转发者或指纹校验失败会以 `mtls_invalid` 拒绝（返回 `M_CLIENT_FORBIDDEN`），适合证书分发过渡期；
  - `required`：缺失证书返回 `mtls_required`，无效证书返回 `mtls_invalid`（均返回 `M_CLIENT_FORBIDDEN`）；
  - 非 `off` 模式必须配置 `mtls_trusted_proxies`（可信网关 IP/CIDR），由网关终止 mTLS 并透传 `mtls_client_cert_header`（默认 `x-forwarded-client-cert`，支持纯 PEM、percent-encoded PEM、XFCC `Cert="..."`）；可配置 `mtls_allowed_cert_sha256` 指纹白名单，或在白名单为空时显式设置 `mtls_trust_gateway_chain_validation: true` 确认由网关负责链/有效期/CRL 校验。服务端会校验 peer IP 属于可信代理，非可信来源伪造的证书头会被忽略并拒绝。
  - **多级可信代理链**：`mtls_trusted_proxy_hops`（默认 1，含直连 peer 的总层数）与 `mtls_proxy_chain_header`（默认 `x-forwarded-for`）。携带链头时其条目数必须**精确等于 hops**：第 1 条为客户端地址（不得命中可信代理网段），其余 `hops-1` 条为从客户端到直连 peer 之间的每一级中间代理，且必须全部命中 `mtls_trusted_proxies`；客户端伪造额外 XFF 条目会因长度不匹配被拒绝。`hops > 1` 时链头必须存在。
  - **转发者身份（可选）**：`mtls_allowed_forwarder_identities` 非空时，要求 XFCC `By="..."` 命中白名单，用于确认客户端证书由指定网关校验（Envoy/支持 XFCC 的代理可透传 `By`）。
  - **单级网关 Nginx 示例**：`ssl_client_certificate ...; ssl_crl ...; ssl_verify_client optional; proxy_set_header X-Forwarded-Client-Cert $ssl_client_escaped_cert; proxy_set_header X-Forwarded-For $remote_addr;`（`mtls_trusted_proxy_hops: 1`；nginx 始终按 optional 握手以兼容匿名探测，强制级别由应用层 `mtls_mode` 控制）。
  - **两级代理示例**（边缘 `edge` 终止 mTLS 并清洗 XFF，内层 `inner` 追加转发链；两级 IP 均列入 `mtls_trusted_proxies`，`mtls_trusted_proxy_hops: 2`）：
    ```nginx
    # edge：覆盖客户端可能自带的 XFF，避免伪造额外条目
    proxy_set_header X-Forwarded-Client-Cert "By=\"edge-gateway\";Cert=\"$ssl_client_escaped_cert\"";
    proxy_set_header X-Forwarded-For $remote_addr;
    # inner：透传证书头并追加 edge 地址；直连 synapse 的 peer 为 inner（不在 XFF 中）
    proxy_set_header X-Forwarded-Client-Cert $http_x_forwarded_client_cert;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    ```
  - **客户端证书生命周期/CA/CRL**：统一使用 `scripts/ops/client_mtls_cert.sh`（目录默认 `docker/deploy/ssl`，可用 `MTLS_SSL_DIR` 覆盖）：
    - `init`：初始化或复用 `client-ca.pem/client-ca.key`，创建 OpenSSL CA 数据库 `mtls-ca/`（`index.txt`/`serial`/`crlnumber`/`openssl.cnf`）并生成 `client-ca.crl`；
    - `issue <name> [days]`：签发 `<name>.pem`（`clientAuth`，默认 365 天）与 `0600` 私钥；已存在且通过 CA 校验/CRL 未吊销/未临近过期的证书不重复签发；
    - `revoke <name|cert.pem>`：写入 CA 数据库并立即刷新 `client-ca.crl`；
    - `crl`：刷新 CRL（默认 30 天有效期，需通过部署或定时任务持续刷新，否则 nginx 会因 CRL 过期拒绝证书）；
    - `status`：打印 CA 有效期、CRL 时间窗与有效/已吊销数量；
    - `selftest`：在临时目录自动演练签发 → 校验通过 → 吊销后 `openssl verify -crl_check` 失败 → 同名重签生成新序列号并通过校验，用于变更脚本后的回归。
  - **管理员签发/首次绑定取证书流程**（当前无自助注册接口，全部由运维/管理员在受控主机执行）：
    1. 管理员在受管 CA 主机执行 `MTLS_SSL_DIR=... scripts/ops/client_mtls_cert.sh issue <device-or-install-name> 365`，登记证书序列号、SHA-256 指纹、有效期、绑定对象（安装批次/设备编号/账号归属）到发证台账；
    2. 通过受控交付渠道（企业内部 MDM/设备管理、安装包侧载、或线下导入）把 `client-ca.pem` 与客户端证书/私钥部署到设备系统/应用证书库；不在聊天/邮件中传输私钥；
    3. 首次绑定/登录阶段：参考部署已切到 `CLIENT_ACCESS_MTLS_MODE=required`，客户端登录/绑定必须携带客户端证书；真实参考部署证书与契约文件已分发到 `/Users/ljf/Desktop/hu_ts/Tjg/certs/client-mtls/`（`client-tjg.pem`、`client-tjg.key` 0600、`client-ca.pem`、`client-access-contract.json`、`tjg-client-proof-v1.md`、`HANDOFF.md`、`handoff-manifest.json`），由前端开发接入 Tauri Rust 侧 HTTPS/WebSocket 客户端身份；过渡期若需兼容未装证书客户端，可显式临时降为 `optional` 并重启，验证完成后切回 `required`；
    4. `required` 下无证书、证书链无效、证书头格式错误或已吊销（CRL 命中）客户端均返回 403 `M_CLIENT_FORBIDDEN`（`mtls_required`/`mtls_invalid`）；豁免路径 `/health`、`/_matrix/client/versions`、`/.well-known/*` 仍可用于无证书探活；
    5. 证书丢失/换机按“吊销后重签”处理：`revoke <name>` 刷新 CRL，再为新设备 `issue` 新名称（同名字重签会生成新序列号）；服务端 `install_id` 吊销仍走管理员设备吊销接口，两者独立但应在台账中关联。
  - **证书与 `install_id`/设备身份关联策略**：`install_id` 由客户端首次安装生成并随 Proof 上报，服务端绑定 Token 与 `install_id`/`key_id`；客户端证书用于传输层设备准入。当前中间件校验证书链/CRL/可选指纹与可信代理链，不解析证书 CN 做 `install_id` 强绑定，因此关联由管理员签发台账保证（建议 CN 使用 `install_id` 或设备资产编号，台账记录 `install_id` ↔ 证书序列号 ↔ 用户/设备），证书吊销可立即阻断该设备继续访问，设备吊销则阻断其会话；后续如需密码学强绑定，可在签发时把 `install_id` 写入 SAN/CN 并在中间件增加校验扩展。
  - **`mtls_allowed_cert_sha256` 的职责**：这是固定指纹白名单，用于对少量已知/应急/测试证书做 DER SHA-256 精确钉扎；**不是** CA/链校验替代品。白名单非空时证书指纹必须命中；白名单为空时必须显式设置 `mtls_trust_gateway_chain_validation: true`，由 nginx `ssl_client_certificate` + `ssl_crl` 负责 CA 链、有效期与吊销校验，后端只信任 `mtls_trusted_proxies` 中网关透传的头并校验代理链。常规多设备签发使用 CA + CRL，不维护逐证书白名单。
  - **CRL/OCSP 与 CA 私钥托管/轮换**：当前采用 nginx `ssl_crl /etc/nginx/ssl/client-ca.crl`（无在线 OCSP responder）；CRL 默认 30 天有效，需定时（建议每月/每次吊销后）执行 `crl` 并同步到 nginx 挂载目录，监控证书有效期与 CRL 有效期避免过期导致全量拒绝。部署主机的 CA 私钥仅用于签发/吊销，生产应把 CA 根私钥移出应用部署主机，放入离线的受管密钥存储/HSM/CA 服务，应用主机只保留签发所需的最小权限或改为调用受管 CA 接口；轮换流程：新建 CA 目录（`init` 新 CA）→ 生成新 CA CRL → 把 nginx `ssl_client_certificate` 配置为新旧 CA bundle（双信任过渡）→ 用新 CA 批量重签/分发客户端证书 → 过渡期结束后移除旧 CA bundle 并吊销旧证书；已签发会话的 Token 不因证书轮换被清理（证书准入与 Token 会话解耦），仅当旧证书被吊销且请求携带该证书时才拒绝。CA 私钥不进入仓库/镜像/日志，`docker/deploy/ssl/` 已加入 `.gitignore`。
  - 部署侧 `docker/deploy/deploy.sh ensure_mtls_client_certs` 调用脚本签发 `client-tjg` 测试证书并确保 CRL 存在；`docker/deploy/nginx/conf.d/default.conf` 已启用 `ssl_client_certificate`、`ssl_crl /etc/nginx/ssl/client-ca.crl`、`ssl_verify_client optional`，并用 `$ssl_client_escaped_cert` 覆盖入站证书头、`$remote_addr` 清洗 XFF。参考部署已切 `CLIENT_ACCESS_MTLS_MODE=required`，证书已分发到 `Tjg/certs/client-mtls/`；注意仅分发客户端证书/私钥/CA 与契约文件，`client-ca.key`、`key.pem`、`rootCA-key.pem`、`attestation_verifier_token`、token 签名私钥、email HMAC/password pepper、`.env`、Google/Apple 凭据等后端密钥严禁交付前端。
- `client_access.require_attestation`、`attestation_platform_policy`、`attestation_verifier_mode`：按 `X-Tjg-Platform` 分组（`android`/`ios`/`desktop`/`unknown`）配置 `exempt`/`optional`/`required`。未显式配置时 `desktop` 恒为 `optional`（禁止设为 `required`），移动端与 `unknown` 由 `require_attestation` 决定；`require_attestation=true` 且 policy 无任何生效的 `required` 平台时启动校验拒绝。
  - 平台包名：`attestation_expected_package_names`（`android`/`ios`，参考配置 `com.tjg.app` / `com.tjg.ios`）优先于兼容字段 `attestation_expected_package_name`；服务端向验证服务发送按平台解析的 `expected_package_name`。
  - 验证器模式：`attestation_verifier_mode: development | production`（别名 `dev`/`dev_stub` 等价 `development`；参考配置经 `CLIENT_ACCESS_ATTESTATION_VERIFIER_MODE` 默认 `production`（本地非锁定开发栈可显式改回 `development`）；启动会对 development 输出强告警）。`mode=app_only` 且仍为 `development` 时必须显式设置 `client_access.allow_development_verifier=true`（通过 `CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER` 透传，默认 `false`），否则启动校验直接失败；生产必须切 `production` 并保持该开关为 `false`。`production` 启动校验要求 HTTPS 且非回环 `attestation_verification_url`、`attestation_verifier_auth_token`、以及所有 `required` 平台的包名映射；服务端响应校验要求验证器明确返回 `nonce` 与 `challenge` 且两者均等于请求 nonce，`package_name` 必须匹配平台期望值。
  - 内嵌验证器（`src/bin/attestation_verifier.rs`）支持 `ATTESTATION_VERIFIER_MODE=development|production`：
    - `development`：契约 stub，按 `ATTESTATION_VERIFIER_EXPECTED_PACKAGE_NAMES`（如 `android=com.tjg.app,ios=com.tjg.ios`）校验包名并回显 nonce/challenge/package_name，不做平台签名校验；
    - `production`：调用真实平台验证能力。Google Play Integrity 标准 API 需要 `ATTESTATION_GOOGLE_SERVICE_ACCOUNT_FILE`（service account JSON，RS256 JWT 换 OAuth2 token，调用 `decodeIntegrityToken`，校验 `requestDetails.nonce`/`requestPackageName`/`timestampMillis`、`appRecognitionVerdict` 与 `deviceRecognitionVerdict`）；Apple DeviceCheck 需要 `ATTESTATION_APPLE_DEVICECHECK_KEY_FILE`（P-256 PKCS#8 `.p8` 私钥）、`ATTESTATION_APPLE_KEY_ID`、`ATTESTATION_APPLE_TEAM_ID`（ES256 JWT 调用 `validate_device_token`；DeviceCheck 令牌本身不含 nonce，防重放依赖 Proof 的 nonce/timestamp，后续可迁移 App Attest 实现内嵌挑战绑定）。可用 `ATTESTATION_VERIFIER_PLATFORMS`（默认 `android,ios`）裁剪平台；启动前必须为每个启用平台提供对应凭据，上游不可达/认证失败返回 503（后端映射 `M_CLIENT_ATTESTATION_UNAVAILABLE`），凭证/包名/nonce/verdict 校验失败返回 200 + `valid=false`（后端映射 `M_CLIENT_ATTESTATION_REQUIRED`）。
  - 参考部署当前仍使用容器内回环契约验证器（`ATTESTATION_VERIFIER_EMBEDDED=true`，Token 文件 `/app/data/attestation_verifier_token`，由 `deploy.sh ensure_attestation_verifier_token` 生成 0600 不入库），仅用于内网链路验收。切换 `CLIENT_ACCESS_ATTESTATION_VERIFIER_MODE=production` 时必须同时满足下列四项，否则 `deploy.sh check_env_file` 与容器 `entrypoint.sh`（共用 `docker/scripts/check_client_access_runtime_env.sh`）都会在启动/下线前 fail-fast：
    1. `ATTESTATION_VERIFIER_EMBEDDED=false`（关闭内嵌契约 verifier；未设置时 compose 默认 true 会被拒绝）；
    2. `CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER=false`；
    3. `ATTESTATION_VERIFICATION_URL=https://<独立 verifier 主机>/v1/client-attestation`（必须 HTTPS 且非回环 `localhost`/`127.*`/`::1`/`0.0.0.0`）；
    4. 共享 Bearer Token 文件 `synapse-data/attestation_verifier_token` 非空且 0600，独立 verifier 通过 `ATTESTATION_VERIFIER_TOKEN_FILE` 使用同一 Token。
    独立 production verifier 的完整配置占位示例见 `docker/deploy/attestation-verifier.production.env.example`（`ATTESTATION_VERIFIER_MODE=production`、platforms、包名映射、Google service account JSON、Apple DeviceCheck `.p8`/Key ID/Team ID、HTTPS 反代说明）；按平台核对包名（Android `com.tjg.app`，iOS `com.tjg.ios`）。参考部署默认保持 development 契约 stub。
- **外部告警转发**：Alertmanager 只投递到 `alert-handler`；外部渠道（钉钉/企业微信/任意 webhook）由 `synapse-alert-handler` 统一出口转发。在 `docker/deploy/.env` 配置 `ALERT_FORWARD_URL`、`ALERT_FORWARD_FORMAT`（`raw` / `dingtalk` / `wecom`）、`ALERT_FORWARD_TIMEOUT_SECONDS`（默认 5）；配置后可通过 `GET /status` 查看 `forwarding_configured`、`forward_format`、`webhook_auth_configured` 与成功/失败计数（不返回 URL/密钥）。`ALERT_WEBHOOK_SECRET` 可开启入站共享密钥认证（配置前需同步为 `alertmanager.yml` 的 webhook 添加对应 header）。参考 `.env.example` 已列出这些变量；未配置 `ALERT_FORWARD_URL` 时告警只写容器日志。
- `client_access.require_origin`：默认 `false` 兼容无 Origin 的原生客户端；设为 `true` 时所有受保护请求必须携带匹配 `allowed_client_origins` 的 `Origin`，否则返回 `M_CLIENT_FORBIDDEN`。Origin 仅作浏览器来源辅助约束，不能替代 Proof。
- Redis nonce 防重放：`app_only`/enforce 下 Redis `SET NX PX` 失败会 fail-closed（返回 500 `M_UNKNOWN`，日志 `Client proof nonce store unavailable; failing closed`），不再退回单进程内存表；`audit` 模式仍允许本地回退并告警。多实例部署必须保证 Redis 高可用，监控 `ClientAccessCriticalRejections` 与 Redis 错误指标。注意：Redis 故障时，非限流豁免路径（如 `/login`）可能先被限流中间件 fail-closed 返回 429 `M_LIMIT_EXCEEDED`；验收 nonce fail-closed 请使用 `/sync` 等限流豁免路径并携带有效 access token，以确认到达 client_access 中间件并返回 500 `M_UNKNOWN`。
- 设备密钥 backing 与绑定冲突：客户端上报 `X-Tjg-Key-Backing`，服务端记录 `client_access_key_backing_reports_total{backing}` 与 `client_key_backing`/`client_key_backing_refresh` 审计日志（`software` 额外 warn）；绑定冲突分类记录 `client_access_binding_conflicts_total{reason}`；旧 kid 绑定残留记录 `client_access_old_kid_bindings`；对应告警见 `docs/monitoring/client-access.md`。
- 过期绑定清理：`binding_cleanup_interval_seconds`（60–86400，默认 3600）与 `binding_cleanup_legacy_grace_seconds`（0–2592000，默认 604800）；监控 `client_access_binding_cleanup_deleted_total`/`client_access_binding_cleanup_failures_total` 及告警 `ClientAccessBindingCleanupFailures`，密钥轮换监控 `client_access_key_rotations_total{kind}` 与 `ClientAccessKeyRotationEmergency`。应急/正常轮换启动对账在重启后生效，当前不提供在线热重载。
- 启用上述开关后同步观察 `docs/monitoring/client-access.md` 中的 `mtls_required` 等拒绝原因与 `ClientAccessCriticalRejections` 告警。
