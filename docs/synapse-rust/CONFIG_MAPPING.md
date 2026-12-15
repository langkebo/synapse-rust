# 上游 Synapse 配置 → synapse-rust 映射

> 适用基线：synapse-rust v6.3.0（配置审计阶段 B：注册 / 认证与上游语义不等价项 #7–#13）。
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

`listeners:`、`media_store:`、`sentry:` 仍会在启动时报错并指向替代配置
（`server.host`/`server.port`/`federation.federation_port`、`media.url_preview_enabled`、
`logging.*`/`telemetry.*`/`prometheus.*`）。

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
