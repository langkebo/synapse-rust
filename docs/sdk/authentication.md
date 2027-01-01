# 认证、注册与账户

覆盖从"检查用户名"到"停用账户"的完整生命周期。所有端点以 `/_matrix/client/v3/` 为默认前缀，
`v1` 变体在表中单独标出。

## 目录

- [认证模型](#认证模型)
- [注册](#注册)
- [登录](#登录)
- [登出与 refresh](#登出与-refresh)
- [当前用户 whoami](#当前用户-whoami)
- [用户资料 Profile](#用户资料-profile)
- [修改密码](#修改密码)
- [停用账户](#停用账户)
- [第三方标识 3PID](#第三方标识-3pid)
- [Guest 访客](#guest-访客)
- [QR 登录令牌](#qr-登录令牌)
- [客户端访问 Proof 与 app_only 接入](#客户端访问-proof-与-app_only-接入)
- [客户端易错点清单](#客户端易错点清单)

---

## 认证模型

1. **只有 `Authorization: Bearer <access_token>`** 会被读取；`?access_token=` 被忽略（401）。
2. `refresh_token` **只从请求体读**（见下），不接受放在 `Authorization` 头。
3. 登录成功后应保存 `access_token` + `refresh_token` + `device_id` + `user_id`；
   `expires_in` 单位是**秒**（默认 `3600`，来自服务端 `token_expiry()`；不是毫秒）。
   唯一例外是 QR 登录令牌 `POST /_matrix/client/v1/login/qr_token`，它返回 `expires_in_ms`。
4. 需要用户二次验证的操作走 **UIA**：不带 `auth` 时返回 **401** + `flows`/`session`，
   客户端选一个 flow 带上 `auth` 重试。标准 UIA 挑战体只含 `flows`/`params`/`session`
   （及 `completed`），**不带 `errcode`**（不再返回非标准 `M_UIA_REQUIRED`）；
   密码错误、会话失效等失败场景才携带标准 Matrix errcode（如 `M_FORBIDDEN`、`M_UNKNOWN`、
   `M_INVALID_PARAM`）。**不要把"401 没有 errcode"当成异常**。

---

## 注册

### 检查用户名可用性

**端点**：`GET /_matrix/client/v3/register/available?username=<localpart>`

**认证**：不需要

**响应（实测）**：

```json
{ "available": true, "username": "probe_sdk" }
```

- 用户名非法 → 400 `M_INVALID_USERNAME`（不是 `available: false`）。
- 用户名已被占用 → 400 `M_USER_IN_USE`。
- 配置 `inhibit_user_in_use_error=true` 时，合法 localpart 一律报 `available: true`
  且**不查库**（防止该端点在注册关闭时充当成员探测口）；真正注册时仍会因占用被拒。

### 创建账户

**端点**：`POST /_matrix/client/v3/register`

**认证**：不需要（UIA 自行管理）

**请求体**：

```typescript
interface RegisterRequest {
  username?: string;                    // 省略则服务端自动生成 localpart（auto+12 位 hex）
  password: string;                     // 非 guest 必填
  auth?: { type: 'm.login.dummy' | 'm.login.password'; session?: string; password?: string };
  displayname?: string;                 // ⚠️ 是 displayname，不是 display_name
  initial_device_display_name?: string;
  kind?: 'guest';                       // 走访客注册分支
  refresh_token?: boolean;              // 是否发放 refresh_token
}
```

> **字段名陷阱**：本服务读的是 `displayname`（`auth_compat.rs` 中
> `body.get("displayname")`）。传 `display_name` 会被**静默忽略**，资料不会被写入。
> 这与 `PUT /profile/{user_id}/displayname` 的字段名一致，但与部分 SDK 文档不一致。

**UIA：不带 `auth` 必得 401**（实测行为，`P-038`）：

```http
HTTP/1.1 401 Unauthorized
```
```json
{
  "flows": [{ "stages": ["m.login.dummy"] }, { "stages": ["m.login.registration_token"] }],
  "params": {},
  "session": "e0f1c0d4-...-..."
}
```

上面是 `server.enable_registration_without_verification=true` 且未开 captcha 时的形状：
- 默认（`enable_registration_without_verification=false`）只有 `m.login.registration_token`；
- 开启 `enable_registration_captcha` 时第一项换成 `m.login.registration_captcha`，dummy 不再公布。

客户端照 Matrix 语义处理：把 `session` 原样放回下一次请求的 `auth.session`，并选择上面公布的
任一阶段完成注册。**不要**把"401"当作"用户名密码错误"。

**成功响应**（与登录同一形状，平铺，无信封）：

```json
{
  "access_token": "...",
  "refresh_token": "...",
  "expires_in": 3600,
  "device_id": "ABCDEFGHIJ",
  "user_id": "@alice:matrix.test",
  "well_known": { "m.homeserver": { "base_url": "https://matrix.test" } }
}
```

**访客注册**（`kind: "guest"` 或 `?kind=guest`）额外带 `"is_guest": true`，且不返回 `refresh_token`。

**安全相关行为**

| 行为 | 说明 |
|---|---|
| `admin: true` 字段 | **被忽略**（仅记 warn 日志）。管理员必须走 `POST /_synapse/admin/v1/register`（共享密钥） |
| 注册关闭 | `server.enable_registration=false` 时 403 `M_FORBIDDEN` |
| 注册验证 | `server.enable_registration_without_verification=true` 且未开 captcha 时才公布 `m.login.dummy`（上游默认 false）；否则仅 `m.login.registration_token` |
| 验证码 | 配置启用时先 `POST /register/captcha/send` → `verify`，状态见 `GET /register/captcha/status` |
| 邮件验证 | `POST /register/email/requestToken` / `submitToken` |

**常见错误**

| 场景 | 状态 | errcode |
|---|---|---|
| 用户名已占用 | 400 | `M_USER_IN_USE` |
| 用户名格式非法 | 400 | `M_INVALID_USERNAME` |
| 密码不满足策略 | 400 | `M_INVALID_PARAM`（`error` 说明具体规则） |
| 缺密码（非 guest） | 400 | `M_BAD_JSON`（`error: Password required`） |
| 未完成 UIA | 401 | **无 errcode**，响应体只有 `flows`/`params`/`session`（按 401 + `flows` 处理） |

### 应用服务注册虚拟用户（MSC4190）

应用服务（AS）用**自己的 `as_token`** 调 `POST /register`，为它命名空间内的用户建号：

```http
POST /_matrix/client/v3/register
Authorization: Bearer <as_token>
Content-Type: application/json

{ "username": "asbot_alice", "inhibit_login": true, "displayname": "AS Alice" }
```

```json
{ "user_id": "@asbot_alice:example.org", "well_known": { "m.homeserver": { "base_url": "..." } } }
```

判据（缺一条就偏离上游）：

| 条件 | 结果 |
|---|---|
| `inhibit_login` 为 `true` | 建用户；**响应里没有 `access_token` / `device_id`**（这条路径不登录） |
| 缺 `inhibit_login` 或为 `false` | **400 `M_APPSERVICE_LOGIN_UNSUPPORTED`** —— 服务器不会替 AS 登录 |
| `username` 缺失 | 400 `M_BAD_JSON`（AS 注册**不**自动生成 localpart） |
| 用户不在该 AS 的 `users` 命名空间 | 403 `M_FORBIDDEN` |

> **身份判定看 token，不看 body 里的 `type`**：token 属于某个 AS 才走这条分支（与上游一致）。
> 校验用的是**任一** `users` 命名空间条目，**不要求 `exclusive`** —— `exclusive` 只在
> `/login` 的 `m.login.application_service` 冒充时要求。
>
> 要拿 token 请走 `POST /login`：`{"type": "m.login.application_service", "identifier": {"type": "m.id.user", "user": "asbot_alice"}}`。

---

## 登录

### 登录方式发现

`GET /_matrix/client/v3/login` 返回服务端当前可用的 `flows`。实测见
[discovery.md](./discovery.md#登录流程发现-get-login)——**不要**内置固定列表。

### 密码登录

**端点**：`POST /_matrix/client/v3/login`

```typescript
interface LoginRequest {
  type: 'm.login.password';
  identifier?: { type: 'm.id.user'; user: string };  // 推荐写法
  user?: string;                                      // 兼容写法（本服务两者都认）
  password: string;
  device_id?: string;                                 // 省略则服务端生成
  initial_device_display_name?: string;
  refresh_token?: boolean;
}
```

**成功响应**：与注册相同（`access_token` / `refresh_token` / `expires_in` / `device_id` /
`user_id` / `well_known`）。

**其他 `type`**：`m.login.token`（QR/一次性 token）、`m.login.application_service`（仅 AS，
且不出现在 `/login` 的 `flows` 中）。`m.login.password` 与 `m.login.token` **始终**出现在
`/login` 的 `flows` 里；OIDC / SAML / CAS / SSO 登录已移除，`flows` 不再出现
`m.login.sso` / `m.login.cas` / `m.login.oidc`，相关路由返回 **404 `M_UNRECOGNIZED`**。
详见 [discovery.md](./discovery.md#登录流程发现-get-login)。

**错误**

| 场景 | 状态 | errcode |
|---|---|---|
| 用户名或密码错 | 403 | `M_FORBIDDEN` |
| 账户已停用 | 403 | `M_USER_DEACTIVATED` |
| 失败次数超限 | 429 | `M_LIMIT_EXCEEDED`（带 `retry_after_ms` 与限流头） |
| 缺 `password` | 400 | `M_BAD_JSON` |

> 登录失败计数按 `(client_ip, username)` 维度累计，登录成功后清零。429 时应退避到
> `retry_after_ms` 之后再试，不要立即重试。

## 登出与 refresh

### 登出当前设备

`POST /_matrix/client/v3/logout` — 认证：是 — 响应：`{}`

吊销**当前 token** 及其 refresh token。

### 登出全部设备

`POST /_matrix/client/v3/logout/all` — 认证：是 — 响应：`{}`

吊销该用户所有 token 与设备（等价于"退出所有会话"）。

### 刷新访问令牌

**端点**：`POST /_matrix/client/v3/refresh`

**认证**：**不需要** `Authorization` 头。**refresh token 放在请求体**：

```json
{ "refresh_token": "<refresh_token>" }
```

```typescript
async function refresh(base: string, refreshToken: string) {
  const res = await fetch(`${base}/_matrix/client/v3/refresh`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ refresh_token: refreshToken }),
  });
  if (!res.ok) throw await res.json();       // 401 M_UNKNOWN_TOKEN “Invalid refresh token”
  return res.json() as Promise<{
    access_token: string; refresh_token: string; expires_in: number; device_id: string;
  }>;
}
```

**响应**：`{ access_token, refresh_token, expires_in, device_id }`
（`expires_in` 单位是**秒**，与登录响应一致）。

**实测两种错误**（这是最高频的接入错误）：

| 写法 | 结果 |
|---|---|
| `Authorization: Bearer <refresh_token>`，body 空 | 400 `M_BAD_JSON`，`error: Refresh token required` |
| body 里给错 token | 401 `M_UNKNOWN_TOKEN`，`error: Invalid refresh token` |

> refresh 会**轮换** refresh token：响应里的新 `refresh_token` 必须覆盖旧的，
> 否则并发刷新会互相失效。

---

## 当前用户 whoami

`GET /_matrix/client/v3/account/whoami`（另有 `v1` 变体）

**响应（实测字段）**：

```json
{ "user_id": "@alice:matrix.test", "device_id": "ABCDEFGHIJ", "is_guest": false }
```

**错误**：缺 token → 401 `M_MISSING_TOKEN`；token 无效 → 401 `M_UNKNOWN_TOKEN`。

---

## 用户资料 Profile

**路径是 `/profile/{user_id}`，不是 `/account/profile/{user_id}`**——后者在本服务中不存在（404）。

| 方法 | 端点 | 认证 | 说明 |
|---|---|---|---|
| `GET` | `/profile/{user_id}` | 否 | 返回 `{displayname?, avatar_url?}` 及已合并的 MSC4133 扩展资料字段（标准字段优先） |
| `GET` | `/profile/{user_id}/displayname` | 否 | `{displayname}` |
| `GET` | `/profile/{user_id}/avatar_url` | 否 | `{avatar_url}` |
| `PUT` | `/profile/{user_id}/displayname` | 是（本人或管理员） | 体：`{"displayname": "..."}` |
| `PUT` | `/profile/{user_id}/avatar_url` | 是（本人或管理员） | 体：`{"avatar_url": "mxc://..."}` |
| `GET`/`PUT`/`DELETE` | `/profile/{user_id}/{key_name}` | 读：否；写：本人 | MSC4133 扩展字段 |
| `GET` | `/profile/{user_id}/...`（`v1` 变体） | 否 | 与 v3 同义 |
| `GET` | `/user_directory/profiles/{user_id}` | 是 | 目录资料卡（**响应字段是 `displayname`**）；可见性规则见 [directory.md](./directory.md#13-目录资料卡) |

**没有** `PUT /profile/{user_id}`（整体替换）。只支持按字段写。

### 扩展 profile 字段（MSC4133）

`key_name` **不是**固定枚举（`about` / `birthday` 等由客户端约定），服务端只做长度与体积校验：

| 违反项 | 状态 | errcode |
|---|---|---|
| `key_name` > 255 字符 | 400 | `M_KEY_TOO_LARGE` |
| 写入后 profile 文档超上限 | 400 | `M_PROFILE_TOO_LARGE` |
| `key_name` 为空 | 400 | `M_MISSING_PARAM` |

能力发现：`capabilities.m.profile_fields.enabled`（当前 `true`）。

> `PUT /profile/{user_id}/avatar_url` 不会校验 `mxc://` 前缀之外的语义；传空字符串表示清除头像。

**已知限制（2026-12-26）**：整包 `GET /profile/{user_id}` 已合并 MSC4133 扩展资料文档中的非标准字段（如 `resume` / `sex`，标准字段优先）；但以下两个接口仍只返回标准字段，不包含 MSC4133 扩展字段，需要简介等扩展资料时请使用整包 `/profile/{user_id}` 或 MSC4133 端点：

- `POST /_matrix/client/unstable/org.matrix.msc4536/profile/query`（默认关闭；`fields` 白名单仅 `displayname` / `avatar_url`）
- `GET /user_directory/profiles/{user_id}`（目录资料卡仅 `user_id` / `displayname` / `avatar_url`）

---

## 修改密码

**端点**：`POST /_matrix/client/v3/account/password`（另有 `v1`）

**请求体**：

```json
{
  "new_password": "s3cret-new",
  "logout_devices": true,
  "auth": {
    "type": "m.login.password",
    "password": "<当前密码>",
    "session": "<可选>"
  }
}
```

> `logout_devices` 是 **body 顶层字段**（规范位置），默认 `true`（吊销所有会话）；
> 置 `false` 仅改密码、保留当前设备登录态。放在 `auth` 内部不会被读取。

**UIA 语义（本仓实测行为）**

- 不带 `auth.type` → **401**，体为 `{flows, params, session, completed}`（标准 UIA 挑战，不带 `errcode`）
  （`UiaService::get_password_change_flows()` 决定 `flows`：`m.login.password` 与
  `m.login.email.identity` 两个单阶段流，后者对应下面的邮箱改密流程）。
- `auth.type = m.login.password` 时校验 `auth.password`；`auth.identifier.user` /
  `auth.user` / `auth.user_id` 三种写法都接受，用于确定要改哪个账户。
- `logout_devices`（顶层，默认 `true`）决定是否吊销其它设备。
- 邮箱 UIA（`m.login.email.identity`）同样读顶层 `logout_devices`；
  `false` 仅在调用方以**被重置账户本人**的 access token（带 device）发起时保留该设备，
  否则返回 400（不会静默地把全部会话踢下线）。该校验在验证会话被消费**之前**完成，
  客户端可直接带 `logout_devices: true` 重试，无需重新 `requestToken`。

| 场景 | 状态 | errcode |
|---|---|---|
| 缺 `new_password` | 400 | `M_BAD_JSON`（`New password required`） |
| 未完成 UIA | 401 | 无 `errcode`（标准 UIA `flows`/`session` 挑战） |
| 当前密码错 | 403 | `M_FORBIDDEN` |
| 新密码不达策略 | 400 | `M_INVALID_PARAM` |
| `logout_devices: false` 但无可用设备上下文 | 400 | `M_BAD_JSON` |

邮箱辅助流程：`POST /account/password/email/requestToken` → `.../submitToken`。

---

## 停用账户

**端点**：`POST /_matrix/client/v3/account/deactivate`（另有 `v1`）

**认证**：是 + **UIA 必需**

```json
{ "auth": { "type": "m.login.password", "password": "<当前密码>" } }
```

不带 `auth` → 401 + `flows`/`session`（`require_deactivate_account_uia`）。

**停用会连带做四件事**（同一个后端流程，不是只改标记）：

1. 取消该用户全部 MSC4140 延迟事件；
2. 从所有房间 part；
3. 删除 pushers；
4. 吊销 token 与设备。

| 场景 | 状态 | errcode |
|---|---|---|
| 未完成 UIA | 401 | UIA 体（`flows` + `session`） |
| 已是停用状态 | 403 | `M_USER_DEACTIVATED` |
| `erase: true` | 501 | `M_UNKNOWN`（不实现内容擦除，明确拒绝而非静默忽略） |

---

## 第三方标识 3PID

| 方法 | 端点 | 说明 |
|---|---|---|
| `GET` | `/account/3pid` | 列出已绑定标识 → `{threepids: [{medium, address, validated_ts, added_at}]}` |
| `POST` | `/account/3pid` | 兼容入口（新增，**UIA 必需**） |
| `POST` | `/account/3pid/add` | 用 `sid` 完成新增（**UIA 必需**，体：`{"auth": {...}, "sid": "...", "client_secret": "..."}`） |
| `POST` | `/account/3pid/bind` | 绑定到当前账户（**UIA 必需**） |
| `POST` | `/account/3pid/delete` | 删除（推荐用 `/unbind` 语义） |
| `POST` | `/account/3pid/unbind` | 解绑 |
| `POST` | `/account/3pid/email/requestToken` | 发验证邮件 |
| `POST` | `/account/3pid/email/submitToken` | 提交邮件里的 token |

`medium` 取 `email`。`GET` 的 `validated_ts` 未验证时为 `0`（不是 `null`）。

三个新增/绑定挂载共用同一 handler，统一经 `require_add_threepid_uia` 做 UIA，可接受
`m.login.password` 或 `m.login.email.identity` 单阶段流。`sid` 只证明对地址的控制权、不证明
对账户的控制权，因此不能替代 UIA。不带 `auth`（或只有 `auth.session`）→ 401 + `flows`/`session`，
需两次往返；UIA 校验在消费 `sid` 之前，失败不会烧掉验证会话。

能力门控：`capabilities.m.3pid_changes.enabled`。

---

## Guest 访客

| 方法 | 端点 | 说明 |
|---|---|---|
| `POST` | `/register/guest` | 等价于 `POST /register` 带 `kind=guest`；返回 `is_guest: true` |
| `GET` | `/account/guest` | 当前账户是否访客 |
| `POST` | `/account/guest/upgrade` | 访客升级为正式账户（需 UIA） |

访客注册同样受 `server.enable_registration` 控制（关闭则 403 `M_FORBIDDEN`）。

---

## QR 登录令牌

| 方法 | 端点 | 说明 |
|---|---|---|
| `POST` | `/_matrix/client/v1/login/qr_token` | 已登录设备生成一次性 login token → `{login_token, expires_in_ms}` |
| — | `/_matrix/client/v1/rendezvous/{session_id}` 与 `.../messages` | MSC4108 rendezvous 通道（`POST` 建会话、`PUT` 发消息、`GET` 取状态） |

拿到 `login_token` 的新设备走 `POST /login` 且 `type: "m.login.token"`。

---

## 客户端访问 Proof 与 app_only 接入

当服务端 `client_access.mode` 为 `audit` 或 `app_only` 时，除豁免路径外，每个请求都必须携带
`TJG-Client-Proof v1` 请求头。完整字节级契约与测试向量见
[`docs/contracts/tjg-client-proof-v1.md`](../contracts/tjg-client-proof-v1.md)，本节是 SDK 接入摘要。

### 接入前提

- 客户端版本必须内置设备身份（P-256 密钥对 + `install_id` + `key_id`），并能对任意请求生成 Proof 头；
- `Tjg` 已通过 `VITE_CLIENT_PROOF_MODE=off|audit|enforce` 控制是否注入：默认 `off`（对接 `matrix_open`），
  `audit` 只记录失败，`enforce` 签不出 Proof 时直接阻断请求且生产构建禁止回退浏览器 fetch；
- Proof 私钥只存放在客户端 Rust 侧安全存储（桌面 keyring / Android Keystore / iOS Keychain），
  JS 层只拿公开身份与已签名 Header，禁止将私钥写入 localStorage 或上传服务端；
- 服务端 `app_only` 前必须先以 `audit` 模式灰度，确认拒绝原因中不再有正常客户端；
- 启用 `require_attestation=true` 时客户端还需在请求头附带 `X-Tjg-Attestation`（Play Integrity / App Attest /
  DeviceCheck 凭证），并将 `sha256_hex(attestation.trim())` 作为签名原文第 9 行绑定到 Proof（不带该头时保持 8 行）；
  启用 `require_mtls=true` 时需通过部署侧分发的客户端证书经可信网关访问。

### 请求头（每次请求与重试都要重新生成 timestamp/nonce）

```http
Authorization: Bearer <access_token>
X-Tjg-Proof-Version: 1
X-Tjg-Install-Id: <install_id>
X-Tjg-Key-Id: <key_id>
X-Tjg-Timestamp: <unix_ms>
X-Tjg-Nonce: <base64url 随机值，16..=64 字符>
X-Tjg-Token-Hash: <sha256 hex 或 anonymous>
X-Tjg-Public-Key: <base64url(规范化 JWK)，仅首次匿名绑定/登录注册时需要>
X-Tjg-Proof: v1.<base64url(payload JSON)>.<base64url(64字节 r||s)>
```

- `X-Tjg-Timestamp` 必须与服务端时钟偏差在 `proof_max_clock_skew_seconds`（默认 60s）内；
- `X-Tjg-Nonce` 在 `proof_nonce_ttl_seconds`（默认 120s）内不可复用；
- 匿名入口（登录/注册/密码重置等）`X-Tjg-Token-Hash` 与载荷 `token_hash` 固定为 `anonymous`，
  首次请求通过 `X-Tjg-Public-Key` 提交公钥并绑定 `install_id`；
- 已认证请求 `token_hash = sha256(access_token 原文)` 小写十六进制；刷新请求
  `token_hash = sha256(refresh_token 原文)` 小写十六进制，同时放在 `X-Tjg-Token-Hash` 头；
- 签名原文为 8 行 `\n` 分隔（末尾无换行）；携带 `X-Tjg-Attestation` 时在第 8 行后追加第 9 行 `sha256_hex(attestation.trim())`。8 行内容：`v1`、`install_id`、`key_id`、`ts`、`nonce`、`METHOD`（大写）、
  `path_with_query`、`token_hash`。

### 设备安装绑定与生命周期

| 时机 | 客户端动作 | 服务端动作 |
|---|---|---|
| 首次启动 | 生成/加载 P-256 密钥对与 `install_id`，计算 `key_id` | — |
| 登录/注册成功 | 沿用同一设备身份，`X-Tjg-Public-Key` 提交公钥 | upsert `client_installations`，写入新签发 access/refresh token 的 `token_client_bindings` |
| 普通请求 | 用 `sha256(access_token)` 生成 Proof | 校验 Proof + 设备状态 + Token 绑定 |
| 刷新 | 用 `sha256(refresh_token)` 生成 Proof | 校验后把新 access/refresh token 延续绑定到同一 `install_id`/`key_id` |
| 登出 | 正常调用 `/logout` 或 `/logout/all` | 删除对应 Token 绑定 |
| 设备被吊销 | 收到 `M_CLIENT_REVOKED`，停止使用旧 Token | 安装标记 `revoked`、删除该安装全部 Token 绑定并即时清理缓存 |
| 更换设备/重装 | 生成新密钥对与 `install_id`，重新登录完成绑定 | — |

### Proof 错误码

| errcode | HTTP | 含义 | 客户端处理 |
|---|---|---|---|
| `M_CLIENT_PROOF_REQUIRED` | 401 | 缺少/无效 Proof（版本、头、时间窗、签名、公钥格式、载荷不匹配、首次绑定冲突） | 校准时钟后用新 nonce/ts 重签重试一次；仍失败提示升级客户端 |
| `M_CLIENT_PROOF_REPLAY` | 403 | nonce 已使用 | 重新生成 nonce/ts 重签重试 |
| `M_CLIENT_FORBIDDEN` | 403 | Origin 不在允许列表、`app_only` 访问浏览器回退页、mTLS 客户端证书缺失或不受信 | 停止本次请求并提示环境不受支持；mTLS 场景检查客户端证书部署 |
| `M_CLIENT_REVOKED` | 403 | 设备安装已吊销 | 清理本地 Token/会话并重新登录/重新绑定 |
| `M_CLIENT_ATTESTATION_REQUIRED` | 403 | 需要有效应用证明凭证，或验证服务判定不通过 | 重新采集 `X-Tjg-Attestation` 后重试；无法采集时提示升级 |
| `M_CLIENT_BINDING_MISMATCH` | 403 | Token 未绑定安装，或 `install_id`/`key_id`/`token_hash` 与绑定不一致 | 清理本地会话与 Token，重新登录建立新绑定 |

### 客户端升级要求

- 旧版未实现 Proof 的客户端在 `app_only` 下会收到 `M_CLIENT_PROOF_REQUIRED`，必须升级到支持
  `TJG-Client-Proof v1` 的版本；仅支持 `matrix_open` 的构建不应对接 `app_only` 服务端；
- 新版本必须同时覆盖匿名首次绑定、access 请求、refresh 请求三类 Proof，并在重试时刷新 timestamp/nonce；
- 服务端可随时通过 `require_attestation` / `require_mtls` 收紧策略：客户端若收到
  `M_CLIENT_ATTESTATION_REQUIRED` / `M_CLIENT_FORBIDDEN`，属于策略不满足而非网络错误，不得无限重试；
- 协议版本升级将提升 `X-Tjg-Proof-Version`，服务端 `client_access.proof_version` 切换前会先灰度；
  客户端应按 `M_CLIENT_PROOF_REQUIRED` + 提示升级处理不兼容版本。

---

## 客户端易错点清单

| # | 易错点 | 正确做法 |
|---|---|---|
| 1 | 把注册成功响应当 `{status, data}` 解析 | 平铺取 `access_token`；`body.data` 是 `undefined` |
| 2 | 用 `display_name` 注册 | 用 `displayname` |
| 3 | refresh 用 `Authorization` 头 | 放 body：`{"refresh_token": ...}` |
| 4 | 把 `/account/profile/{id}` 当资料路径 | 用 `/profile/{id}` |
| 5 | 把注册 401 当"密码错" | 401 + `flows` = 需要 UIA，继续带 `auth.session` 重试 |
| 6 | 改密/停用不带 `auth` | 都会 401 + `flows`，先走 UIA |
| 7 | 忘掉 refresh 轮换 | 新 `refresh_token` 覆盖旧值 |
| 8 | 用 `?access_token=` 给 `<img>` 传 token | 用非鉴权 `/_matrix/media/v3/thumbnail/...`，或 fetch 成 blob |
| 9 | `app_only` 下普通请求不带 `TJG-Client-Proof` 头 | 按 [客户端访问 Proof](#客户端访问-proof-与-app_only-接入) 每次请求重签，重试刷新 timestamp/nonce |
| 10 | 刷新请求不把 `sha256(refresh_token)` 放进 `X-Tjg-Token-Hash` | 刷新 Proof 的 `token_hash` 必须是 refresh token 哈希，并与请求体一致 |
| 11 | 把 `M_CLIENT_REVOKED` / `M_CLIENT_BINDING_MISMATCH` 当网络错误重试 | 清理本地会话并重新登录绑定 |
