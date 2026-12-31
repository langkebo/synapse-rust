# 桌面端与后端密钥及授权管理方案（无 Web 客户端 / 部署强制 app_only）

- 日期：2026-12-31（结合项目实际修订：项目不提供 Web 客户端，后端部署强制 `app_only`）
- 状态：设计稿，待按第七章分阶段落地
- 适用范围：桌面端（`Tjg` Tauri，含 macOS/Windows/Linux）、移动端（iOS/Android 同源 Tauri 构建）、后端 `synapse-rust`、nginx、coturn、attestation verifier 及部署/备份辅助服务
- 明确不包含：普通浏览器 Web 客户端。项目不发布可独立运行的 Web 端，也不为浏览器访问后端提供降级入口
- 强制约束：**所有后端部署环境必须开启 `client_access.mode=app_only`，对外部署同时要求 `client_access.mtls_mode=required`**；部署脚本、容器入口和运行时校验均不得允许放宽为 `matrix_open`、`audit`、`mtls=optional/off`
- 目标：共享型密钥与授权凭证全部来自**预置的固定配置**；仓库与构建产物零明文密钥；开发/测试/生产隔离可审计；桌面端/移动端、后端各自使用符合自身信任边界的存储方式；同时通过“固定开发凭证包 + Tauri 运行时”保证前端开发便利、通过“显式预置 + 一键校验部署”保证后端部署便利；具备轮换、最小权限、异常审计与可验证的验收标准

---

## 一、约束、术语与安全边界

### 1.1 “固定配置”的准确含义

本方案中的“固定配置”指：**凭证值在环境初始化时一次性预置，此后所有构建、重启、扩容、清缓存、重新部署和客户端升级都读取同一个固定值；直到明确执行受控轮换，才切换到带版本号的新值。**

固定配置不等于“把值写进代码或仓库”，而是：

1. 凭证值存在于仓库之外的权威密钥库（Vault/KMS/HSM，单机部署可用受控的本机密钥目录）；
2. 仓库只保存**配置引用**（路径、环境变量名、`kid`、版本号）与非敏感的清单元数据；
3. 部署脚本、容器入口、应用启动逻辑**不得在缺失时随机生成新值或静默回退**，必须 fail-closed；
4. 同一凭证在所有消费端（后端、coturn、桌面端证书、验证器）必须指向同一版本，启动前做一致性校验；
5. 重建镜像、清空构建缓存、重启容器、重新执行部署、升级客户端，均不得改变已有凭证；
6. 轮换是显式生命周期操作，不是随机生成：新增版本 → 双版本接受 → 切换活跃版本 → 等待过期 → 下架旧版本。

### 1.2 固定配置的适用边界（必须明确的例外）

以下凭证**不能**做成“所有客户端共用同一个固定值”，否则会直接破坏安全模型：

| 类别 | 例子 | 处理方式 |
|---|---|---|
| 共享型凭证 | TURN 共享密钥、SMTP 口令、管理员共享密钥、token 签名/HMAC 密钥、mTLS 客户端证书、attestation verifier token | 属于本方案“固定配置”范围，预置、版本化、跨端一致、禁止自动随机生成 |
| 实例专属凭证 | 桌面端每安装实例的设备 Proof 私钥、E2EE 设备密钥、会话 access/refresh token | 不跨实例共享；按实例生成一次并持久化，纳入版本/吊销/轮换管理，不能每次启动重新随机生成 |
| 公开配置 | homeserver URL、`VITE_CLIENT_PROOF_MODE`、平台包名、公钥、`key_id`、证书 SHA-256 指纹 | 可入仓、可进前端产物，不属于密钥 |

> 结论：**共享密钥全部固定预置；实例密钥“固定持久化、一实例一份”，绝不退化为全端共享密钥。** 如果把设备 Proof 私钥、E2EE 密钥也做成全端固定值，任何一台设备被逆向都会导致全部客户端身份可伪造，因此明确不采用。

### 1.3 信任边界

```text
Tauri 桌面端/移动端 WebView（项目不支持浏览器 Web 客户端）
  ├─ 前端 JS 只持有公开配置，不持有任何共享密钥或私钥明文
  ├─ 原生层（Tauri Rust）持有 mTLS 证书与设备私钥，JS 不可读取私钥明文
  └─ 通过 HTTPS + mTLS + Proof 访问 nginx
            │
            ▼
nginx（mTLS 终止、客户端证书链/CRL 校验）
  ├─ 只持有服务器证书私钥、客户端 CA 公钥与 CRL
  └─ 不持有客户端 CA 私钥、业务共享密钥
            │
            ▼
synapse-rust / coturn / attestation verifier / SMTP
  ├─ 强制 app_only，仅接受 Tauri 客户端来源与有效 Proof
  ├─ 只读取自身需要的固定凭证（只读 secret 文件）
  └─ 启动校验、脱敏日志、失败关闭
            │
            ▼
权威密钥源（KMS/Vault/HSM 或受控本机密钥库）
  └─ 仓库中永远没有真实值
```

### 1.4 部署强制 `app_only` 与开发便利性的统一

项目为了安全明确**不支持 Web 端**：浏览器既无法通过原生层安全持有 mTLS 私钥与设备 Proof，也容易把 Token 暴露在脚本/插件环境中。因此后端的客户端访问策略不再保留“上线后灰度回退到开放模式”的常规路径。

| 场景 | 后端访问策略 | 客户端形态 | 便利性设计 |
|---|---|---|---|
| 生产部署（prod） | `app_only` + `mtls=required` + `VITE_CLIENT_PROOF_MODE=enforce`；生产 attestation | Tauri 桌面/移动端正式包，只允许 Tauri 来源 | 通过预置密钥目录一键校验/挂载；运维只需维护固定 secret 文件与非敏感清单 |
| 预发/共享测试部署（staging/test） | `app_only` + `mtls=required` + `enforce`；测试 CA/证书独立；不使用生产凭证 | 测试签名 Tauri 包 | 与生产同构，避免“测试能过、上线被拦”；测试凭证包一次预置 |
| 本地开发（dev-local） | 默认同样 `app_only`；mTLS 推荐 `required`，使用固定开发证书包。仅允许绑定 `127.0.0.1` 的显式 dev-local 配置将 mTLS 降为 `optional`，不得监听 `0.0.0.0`、不得冠以部署环境名 | 前端联调使用 `pnpm td` / `pnpm tauri:dev` 启动 Tauri 运行时；禁止用浏览器直连后端 | 开发凭证包一次导入后固定复用；后续一条命令启动，不要求每次生成/配置证书 |
| 纯 UI 预览/组件测试 | 不连接后端，不携带任何凭证 | 浏览器/Storybook 仅使用 mock 数据 | 允许 `pnpm dev` 做纯视觉调试，但不得配置 homeserver、不得发起登录/业务请求、不得产出发布用 Web 包 |

硬性规则：

1. **后端部署永远先过模式门禁**：`deploy.sh`、容器 entrypoint、运行时校验三处都检查 `client_access.mode=app_only` 与 `mtls_mode=required`；发现 `matrix_open`、`audit`、`optional`、`off` 直接拒绝启动，不提供环境变量临时放宽入口。
2. **故障排查不得降级认证模式**：出现 403/证书/Proof 问题时，只能修证书分发、密钥一致性或客户端版本，禁止切回开放模式绕过。回滚只回滚上一版本程序，仍保持 `app_only + required`。
3. **开发与部署同构**：本地开发默认也走 `app_only + mTLS + Proof`，通过固定开发凭证包降低配置成本；只有无需后端的纯 UI 调试才允许浏览器 mock。
4. **不允许浏览器降级入口**：`allowed_client_origins` 只包含 Tauri 来源；后端不提供“浏览器临时跳过 mTLS/Proof”的开关，也不发布独立 Web 构建产物。

---

## 二、现状盘点与主要差距

基于当前仓库与部署脚本的实际实现：

| 项目 | 现状 | 与目标差距 | 处理方向 |
|---|---|---|---|
| 客户端 mTLS 证书 | `scripts/ops/client_mtls_cert.sh init` 在缺失时生成客户端 CA；`docker/deploy/deploy.sh` 会自动签发/准备 `client-tjg` 证书；桌面端默认读取 `<app_data_dir>/client-mtls/` 下的 PEM 文件 | 部署过程存在“缺失即生成”路径；桌面端所有安装共享同一张客户端证书；私钥以文件形式落在应用数据目录；没有按平台/环境拆分凭证 ID | 改为显式预置与校验；按环境/平台签发独立固定证书；桌面端迁移到系统钥匙串，JS 不接触私钥 |
| 部署访问模式 | `docker-compose.yml` 默认值为 `CLIENT_ACCESS_MODE=app_only`、`CLIENT_ACCESS_MTLS_MODE=required`；但环境变量仍可覆盖为 `audit/matrix_open/optional/off`，部署脚本未硬性拒绝 | 与“后端部署必须 app_only”不一致；一次误配置即可绕过 Proof 或 mTLS | 增加部署模式硬门禁：`deploy.sh`、容器 entrypoint、运行时校验三处拒绝非 `app_only + required` 部署配置；本地 dev-local 独立标记 |
| 后端 TURN | `TURN_SHARED_SECRET` 在 `.env` 中，coturn 配置中为 `static-auth-secret`，当前值手工保持一致 | 没有统一清单、版本号、一致性启动校验和轮换流程；coturn 是独立容器，不在 compose 生命周期内 | 纳入 secret 文件挂载 + 版本清单 + 启动比对；明确轮换窗口 |
| 后端 auth 密钥 | `auth_secrets.token_signing`、`email_token_hmac`、`password_pepper` 等支持 `env:`/`file:` 引用；部署脚本存在生成 token signing 私钥与 attestation token 的逻辑 | 部分部署路径仍会自动随机生成；`file:` 解析尚未覆盖所有字段（如 `voip.turn_shared_secret`、`smtp.password`） | 统一 SecretRef 解析层；部署脚本只校验不生成；轮换用 `kid` 双版本 |
| 管理员/SMTP/数据库/Redis | 主要通过 `docker/deploy/.env` 注入容器环境变量 | 单文件集中明文存放；部分值进入 `docker inspect`/进程环境；无最小权限拆分 | 拆分为 Docker secrets 只读文件；仅非敏感参数留在环境变量；按服务最小授权 |
| 客户端设备 Proof | 桌面 Rust 侧保存每安装实例 P-256 私钥，服务端登记公钥；这是正确的实例专属模型 | 需要纳入统一的密钥版本、吊销、异常审计；不能与“全端固定共享密钥”混淆 | 保留实例专属；加入设备身份注册/吊销/重置审计与钥匙串存储校验 |
| Tauri WebView 前端资源 | `VITE_*` 目前用于 homeserver、proof mode 等公开配置；项目不发布 Web 客户端 | 仍需防止 `VITE_*SECRET` 误入产物；`pnpm dev` 浏览器模式需明确限制为纯 UI mock，不得引导连接后端；`VITE_CLIENT_PROOF_MODE` 不应在联调构建中使用 `off/audit` | 只允许白名单公开变量；构建后扫描 `dist` 与安装包；开发联调统一走 `pnpm td`（Tauri 运行时）；不产出可独立部署的 Web 包 |
| 仓库门禁 | `.gitignore` 已忽略 `.env*`、`*.key`、`docker/ssl/`、`docker/nginx/ssl/` 等；CI 有 gitleaks 扫描本次变更 | 无本地 pre-commit 强制门禁；无构建产物/安装包扫描；未覆盖 `.p12/.pfx/.p8/.mobileprovision` 等；gitleaks 全树因历史测试夹具噪音无法直接阻断 | 增加 pre-commit、产物扫描、精确路径白名单；清理测试夹具中的真实形态密钥 |
| 部署流程 | `docker/deploy/deploy.sh` 存在 `openssl rand`、`generate-secrets.sh` 自动补齐、`ensure_attestation_verifier_token` 等自动生成/补值路径 | 清缓存/重建/换机器时可能悄悄换密，导致全端不兼容或令牌全部失效 | 部署阶段禁止自动生成；拆出一次性 `provision` 命令并强制显式执行 |

---

## 三、凭证清单与分级

### 3.1 清单（实际落地需形成非敏感的 `manifest` 并纳入检查）

| 凭证 ID | 用途 | 持有方 | 存储与注入方式 | 是否可进前端/仓库 | 建议轮换周期 |
|---|---|---|---|---|---|
| `pki.server_tls_key` | nginx HTTPS 服务器证书私钥 | nginx | 主机 secret 目录只读挂载，权限 `0600` | 禁止 | 90 天或按 CA 策略 |
| `pki.client_ca_key` | 签发客户端 mTLS 证书的 CA 私钥 | 离线 CA/密钥管理机 | 不放在应用主机；签发放行机/HSM | 禁止 | 3–5 年，配合旧 CA 过渡 |
| `pki.client_cert.<env>.<platform>` | 客户端固定 mTLS 身份（每环境、每平台/渠道独立） | 对应客户端安装包/设备钥匙串 | 预置分发到系统钥匙串；仓库仅存证书指纹与 `credential_id` | 禁止进入仓库/JS/安装包明文目录 | 180–365 天，支持双证书过渡 |
| `turn.shared_secret` | Matrix TURN REST 动态凭据 HMAC 共享密钥 | synapse-rust、coturn | 两边各自只读挂载同一 secret 文件；启动校验一致 | 禁止 | 90 天 |
| `auth.token_signing.<kid>` | 服务端会话/绑定票据签名私钥 | synapse-rust | `/run/secrets/auth_token_signing_<kid>.pem` | 禁止 | 90 天，双 `kid` 过渡 |
| `auth.email_token_hmac.<kid>` | 邮箱验证码 token HMAC | synapse-rust | `/run/secrets/auth_email_token_hmac_<kid>` | 禁止 | 90 天，双 `kid` 过渡 |
| `auth.password_pepper.<kid>` | 密码 Argon2 pepper（启用时） | synapse-rust | secret 文件 / KMS | 禁止 | 180 天，按 `kid` 平滑迁移 |
| `security.admin_shared_secret` | 管理注册 HMAC 共享密钥 | synapse-rust / 管理工具 | secret 文件 | 禁止 | 90 天，双版本校验后切换 |
| `security.registration_shared_secret` | 注册共享密钥 | synapse-rust | secret 文件 | 禁止 | 90 天 |
| `security.admin_mfa_shared_secret` | 管理员 MFA 共享密钥（Base32） | synapse-rust | secret 文件；仅在服务器侧使用 | 禁止 | 90 天 |
| `security.token_hash_secret` | 服务端 token 哈希密钥 | synapse-rust | secret 文件 | 禁止 | 180 天；切换前支持旧值验证或强制重新登录 |
| `smtp.password` | QQ/企业邮箱 SMTP 授权码 | synapse-rust | secret 文件；禁止写入 YAML、`.env.example`、日志 | 禁止 | 跟随邮件服务商，建议 180 天 |
| `attestation.verifier_token` | synapse-rust 调用独立 verifier 的 Bearer Token | synapse-rust、attestation verifier | 共享只读 secret 文件，`0600` | 禁止 | 90 天，verifier 双 token 接收 |
| `federation.signing_key` / `megolm.key` | 联邦事件签名、Megolm 静态密钥 | synapse-rust 数据卷 | 数据目录 `0600`，独立备份加密 | 禁止 | 按既有协议流程，不与客户端认证复用 |
| `infra.postgres_password` / `infra.redis_password` | 数据库、Redis 口令 | 对应服务与客户端 | secret 文件；按服务拆分账号，禁止跨服务复用 | 禁止 | 180 天，双账号/在线改密 |
| `ci.*` / 发布签名密钥 | GitHub Actions、代码签名、更新包签名 | 发布流水线/密钥库 | GitHub Environment secrets 或 OIDC/KMS，不进普通 PR | 禁止 | 90–365 天 |
| `client.device_proof_private_key` | 桌面端设备 Proof P-256 私钥 | 每安装实例 | 系统钥匙串（macOS Keychain / Windows DPAPI / Linux Secret Service）；服务端只存公钥 | 私钥禁止；公钥与 `key_id` 可公开 | 换机/吊销/重置时重新登记；不设共享固定值 |

### 3.2 凭证分级与使用原则

1. **公开级（Public）**：地址、开关、公钥、`key_id`、证书指纹、包名。可入仓、可构建进产物。
2. **共享配置级（Shared Config Secret）**：TURN、SMTP、管理员、token 签名/HMAC、数据库口令、mTLS 客户端证书。固定预置、仓库零明文、启动 fail-closed。
3. **实例身份级（Instance Identity）**：设备 Proof 私钥、E2EE 密钥、运行时 access/refresh token。一实例一份，持久化、可吊销、不可跨端固定共享。
4. **凭证禁止项**：不得把一个共享密钥拆成“前端内置一份 + 后端内置一份”来追求无网络配置；WebView 前端资源内置即公开，不属于密钥。

---

## 四、WebView 前端资源、桌面端与后端的存储与使用规范

### 4.1 Tauri WebView 前端资源（不支持 Web 客户端）

项目不提供浏览器 Web 客户端，也不发布独立的 Web 构建产物。Vue 前端只作为 Tauri 应用的 WebView 资源存在；生产与联调构建都通过 Tauri 原生层完成 mTLS 与 Proof 签名，浏览器不能作为业务客户端访问后端。

允许进入前端构建产物的只有以下公开配置：

```dotenv
# .env.production —— 仅公开配置，禁止出现任何密码、私钥、共享密钥
VITE_HOMESERVER_URL=https://matrix.test
VITE_IDENTITY_SERVER_URL=https://matrix.test
VITE_CLIENT_PROOF_MODE=enforce
```

规范：

- 命名只允许白名单：`VITE_HOMESERVER_URL`、`VITE_IDENTITY_SERVER_URL`、`VITE_CLIENT_PROOF_MODE`、日志级别等；新增变量需安全评审。
- 禁止任何 `VITE_*_SECRET`、`VITE_*_KEY`、`VITE_*_PASSWORD`、`VITE_*_TOKEN` 变量进入构建；CI 在构建前做变量名校验，构建后扫描 `dist` 与安装包资源。
- 连接后端的构建固定 `VITE_CLIENT_PROOF_MODE=enforce`；`off/audit` 只能存在于不连后端的单元测试或纯 mock 环境，禁止作为本地联调或“临时绕过”的手段。
- `Tjg/dist` 只是 Tauri 的嵌入资源，不得发布为可被浏览器访问的站点或复制到公网静态服务器；发布流水线只产出桌面/移动端安装包。
- 前端代码、source map、静态资源、`localStorage`/`IndexedDB` 中不得保存 mTLS 私钥、TURN 共享密钥、SMTP 口令、管理员共享密钥；JS 只能调用 Rust 原生层的 Proof 签名与 HTTP 能力。
- 后端 `client_access.allowed_client_origins` 只允许 Tauri 来源（如 `tauri://localhost`、`http://tauri.localhost`、`https://tauri.localhost`），不加入任意 `http(s)://localhost:*` 浏览器来源；无有效 mTLS 与 Proof 的浏览器请求一律拒绝。
- `pnpm dev`（浏览器 Vite）仅用于纯 UI/视觉/组件 mock 调试：不得配置真实 homeserver、不得携带凭证或访问后端；需要登录与业务联调时必须改用 `pnpm td` / `pnpm tauri:dev`。
- 前端只持有用户会话 token；token 的刷新、吊销、设备绑定由后端负责，不写入仓库或日志。

### 4.2 桌面端/移动端 Tauri 程序（macOS/Windows/Linux，iOS/Android 同源）

#### 4.2.1 配置分层

桌面端分两层，均不含明文私钥：

1. **构建期公开配置**（可入仓，随包发布）：

```json
{
  "schemaVersion": 1,
  "environment": "prod",
  "homeserverUrl": "https://matrix.test",
  "identityServerUrl": "https://matrix.test",
  "clientProofMode": "enforce",
  "mtls": {
    "credentialId": "desktop.prod.macos",
    "certSha256": "<64-char-hex-cert-sha256>",
    "allowedHosts": ["matrix.test"],
    "keychainService": "com.tjg.pc.client-mtls",
    "keychainAccount": "desktop.prod.macos"
  }
}
```

2. **运行期固定凭证**（只存在于系统安全存储，不进入安装包静态资源、WebView、`localStorage`）：

- mTLS 客户端证书与私钥：由部署/发布流程按 `credentialId` 预置，首次运行通过原生导入命令写入系统钥匙串；
- 导入后删除临时 PEM 文件；Rust 侧统一从钥匙串加载 `reqwest::Identity`，仅在 `allowedHosts` 命中时附带；
- 证书 SHA-256 必须与公开配置中的指纹一致，不一致拒绝启动 mTLS 而不是静默降级；
- 钥匙串条目 ACL 绑定应用签名/包名，减少其他进程读取风险。

#### 4.2.2 过渡期与落地要求

- 当前 `<app_data_dir>/client-mtls/client-tjg.{pem,key}` 文件方案只能作为迁移过渡：目录 `0700`、私钥 `0600`、禁止日志/崩溃上报包含内容；生产版应迁移到钥匙串后删除明文文件。
- 禁止通过环境变量传入 mTLS 私钥内容；`TJG_CLIENT_MTLS_*` 仅允许开发/测试定位开发证书路径，生产包默认禁用路径覆盖。
- 设备 Proof 私钥只存系统钥匙串/安全芯片，JS 层只能请求 Rust 签名结果，不能导出私钥；重置身份必须走显式用户操作并通知服务端吊销旧 `key_id`。
- 安装包、`resources`、`asar`、`dist`、Tauri 配置、webview 缓存均不得出现 `BEGIN PRIVATE KEY`、`client-tjg.key` 内容或共享密钥。

#### 4.2.3 开发便利性：固定开发凭证包 + Tauri 运行时

为方便前端开发，日常联调不应让开发者反复生成证书、修改后端模式或手工同步密钥：

1. **一次导入，长期复用**：开发者从团队密钥库/受控分发获取 `dev-local` 固定凭证包，放入本机 `~/.config/tjg/dev-secrets/dev-local/`（`0700`，文件 `0600`，不入 Git）。客户端侧包内只含 dev CA 公钥、dev 客户端证书/私钥、`credential_id` 与公开配置；TURN/SMTP/管理员等后端凭证只放后端 dev 密钥目录，由本地 dev compose 挂载，前端永远不接触。
2. **显式准备命令**：提供 `pnpm dev:prepare`（或等价脚本）完成校验与导入钥匙串/开发配置；它只导入和校验，不随机生成，已存在且证书指纹与清单一致时幂等跳过并提示可直接启动。
3. **一条命令联调**：日常使用 `pnpm td` / `pnpm tauri:dev` 启动 Tauri 运行时，由原生层使用固定 dev mTLS 证书与设备 Proof 访问本地 `app_only` 后端；不再依赖浏览器代理或关闭 Proof。
4. **开发与部署同构**：本地 dev-local 后端默认同样开启 `app_only + mTLS required`（仅绑定 `127.0.0.1` 的显式 dev-local 例外可将 mTLS 设为 `optional`），使联调阶段即可暴露证书、Proof、TURN 配置问题，避免上线才发现不兼容。
5. **浏览器只做 mock**：`pnpm dev` 仅用于无后端的 UI/组件/样式调试；一旦需要登录、邮件、通话或任何 Matrix API，必须切回 `pnpm td`。不得把 `dist` 作为 Web 站点对外提供。
6. **固定不随机**：dev 凭证包损坏、换机或新同事加入时，从团队密钥库重新导入同一 `credential_id` 版本的固定值，不允许开发者运行生成脚本得到与本地后端不匹配的新证书。dev CA 与 dev 证书必须独立于 staging/prod，生产后端不信任 dev 凭证。
7. **移动端与真机**：iOS/Android 开发同样使用 Tauri 运行时与固定 dev 凭证包联调；不提供浏览器调试后门。

### 4.3 后端服务（synapse-rust、nginx、coturn、辅助服务）

#### 4.3.1 统一 SecretRef

后端配置只写引用，不写值。目标形态：

```yaml
# homeserver.yaml（目标示例；实施时由统一 SecretRef 解析器加载）
voip:
  turn_uris:
    - "turn:10.168.1.231:3478?transport=udp"
    - "turns:10.168.1.231:5349?transport=tcp"
  turn_shared_secret: "file:/run/secrets/turn_shared_secret"

smtp:
  password: "file:/run/secrets/smtp_password"
  # 其余主机/端口/发件人属于非敏感配置，可留在普通配置

client_access:
  mode: app_only
  require_mtls: true
  mtls_client_cert_header: "x-forwarded-client-cert"
  mtls_trusted_proxies: ["192.168.97.254/32"]
  mtls_allowed_cert_sha256:
    - "<64-char-hex-cert-sha256>"

auth_secrets:
  token_signing:
    active_kid: "2026-12"
    keys:
      - kid: "2026-12"
        algorithm: "ES256"
        key: "file:/run/secrets/auth_token_signing_2026_12.pem"
  email_token_hmac:
    active_kid: "2026-12"
    keys:
      - kid: "2026-12"
        key: "file:/run/secrets/auth_email_token_hmac_2026_12"
  password_pepper:
    enabled: false
    active_kid: "2026-12"
    keys:
      - kid: "2026-12"
        key: "file:/run/secrets/auth_password_pepper_2026_12"
  smtp_password: "file:/run/secrets/smtp_password"
```

> 实施说明：`auth_secrets` 已具备 `env:`/`file:` 路径，需把同一解析器扩展到 `voip.turn_shared_secret`、`smtp.password`、管理员密钥等所有敏感字段；解析器只输出日志安全的来源类型，不输出内容。若某字段暂不支持 `file:`，必须补齐后再切换，禁止用“把值写回 `.env`”绕过。

#### 4.3.2 注入与权限

- 生产优先使用 Docker secrets / Kubernetes Secret 只读挂载到 `/run/secrets/<id>`；目录仅 root/服务用户可读，文件 `0400`/`0440`，不能 group/world-readable。
- 高敏感根密钥（客户端 CA 私钥、发布签名密钥）放离线机、HSM 或 KMS，不放在公网应用主机；应用主机只拿签好的证书与公开 CA/CRL。
- 只有无法用 secret 文件的非敏感配置才放环境变量；禁止把真实密钥作为 `docker run -e`、Compose `environment:` 或提交到 `.env.example`。
- coturn 不直接把共享密钥写死在镜像或仓库：容器启动时从只读 `/run/secrets/turn_shared_secret` 渲染到 tmpfs 配置文件（`0600`）再启动；或使用等效的密钥文件注入能力。
- nginx 只持有 `server.key`、客户端 CA 公钥与 CRL；客户端 CA 私钥只用于离线签发，不挂载到 nginx。
- 每个容器只挂载自身需要的 secret；禁止图省事挂载整目录。

#### 4.3.3 启动校验（fail-closed）

后端和 coturn 启动时必须完成：

1. 必需的 secret 文件存在、非空、无占位符（`CHANGE_ME`、`__REQUIRED__`、`__PROVISIONED__` 等直接拒绝启动）；
2. 对称密钥长度、Base64/Hex 编码、私钥格式、`active_kid` 引用合法性校验；
3. mTLS 模式下 `mtls_trusted_proxies`、证书指纹/链校验开关、代理跳数满足校验规则；
4. TURN 共享密钥在 synapse-rust 与 coturn 两侧做**不落日志的一致性比对**，不一致拒绝启动或至少使活跃实例摘除；
5. 证书到期时间、CRL `nextUpdate` 临近阈值时启动告警，过期时拒绝提供服务；
6. 所有校验错误的日志只包含 secret ID、来源类型和原因，不包含内容或可逆片段。

#### 4.3.4 部署强制 `app_only + mTLS required` 门禁

任何对外监听或共享的后端部署（`dev-shared`/`test`/`staging`/`prod`）必须同时满足以下条件，否则拒绝部署/启动：

```yaml
client_access:
  mode: app_only
  allowed_client_origins:
    - "tauri://localhost"
    - "http://tauri.localhost"
    - "https://tauri.localhost"
  proof_version: 1
  proof_max_clock_skew_seconds: 60
  proof_nonce_ttl_seconds: 120
  require_mtls: true
  mtls_client_cert_header: "x-forwarded-client-cert"
  mtls_trusted_proxies: ["192.168.97.254/32"]
  mtls_allowed_cert_sha256: ["<64-char-hex-cert-sha256>"]
  mtls_trusted_proxy_hops: 1
  mtls_proxy_chain_header: "x-forwarded-for"
  # 生产 attestation verifier 使用 production 模式；staging/test 若尚未接入真实 verifier，
  # 必须显式标记为非生产部署，不得对公网开放，不得复用生产 token/包名配置。
```

门禁要求：

1. `deploy.sh` 在加载 `.env` 后、启动容器前静态检查渲染后的 `homeserver.yaml` 与 Compose 渲染结果：`mode` 必须为 `app_only`，`mtls_mode`/`require_mtls` 必须为 `required`/`true`；发现 `matrix_open`、`audit`、`optional`、`off` 或 `allowed_client_origins` 含浏览器源直接失败。
2. 容器 entrypoint 与后端运行时校验再次检查，防止绕过 `deploy.sh` 直接 `docker compose up` 或修改环境变量；不提供运行时 API/信号把模式切回开放。
3. `CLIENT_ACCESS_MODE`、`CLIENT_ACCESS_MTLS_MODE` 仅作为“必须等于最严格值”的显式配置项，不再作为降级旋钮；非 `dev-local` 部署不读取 `allow_development_verifier` 等开发放宽项。
4. 回滚只能回滚上一版应用镜像/配置，且回滚目标同样必须满足 `app_only + required`；禁止以“恢复服务”为由切到 `matrix_open` 或关闭 mTLS。
5. 本地 `dev-local` 例外必须同时满足：显式环境标记 `dev-local`、监听 `127.0.0.1`、使用独立 dev CA/凭证、启动日志打印“非部署环境”告警；仍保持 `app_only`，不得被 `staging/prod` 配置继承。

---

## 五、全环境配置管理

| 环境 | 凭证来源 | 存放位置 | mTLS / 证明策略 | 配置生成方式 | 隔离规则 |
|---|---|---|---|---|---|
| 开发（dev-local） | 团队固定开发凭证包（客户端侧）与固定 dev 后端密钥目录；可辅以本机被忽略的 `.env.local` | 本机 `~/.config/tjg/dev-secrets/dev-local/`（`0700`）；后端 dev secret 目录（仓库外或已忽略目录） | 默认与部署一致：`app_only` + `mtls required` + `enforce`；仅绑定 `127.0.0.1` 的显式 dev-local 例外允许 mTLS `optional`；禁止生产证书/密钥 | `pnpm dev:prepare` 一次导入固定开发凭证包；后端挂载固定 dev secret；日常 `pnpm td` 直接启动；严禁启动/部署脚本随机生成 | 与测试/生产网络、域名、CA、证书、TURN/SMTP 密钥完全独立；生产后端不信任 dev CA |
| 测试/CI（test） | GitHub Environment secrets（test）或 CI 受保护变量；测试夹具仅使用 `TEST_ONLY_` 假值 | GitHub Environment / CI runner 临时文件（`0600`，任务结束删除） | 对外部署实例同样 `app_only` + mTLS `required` + `enforce`；仅纯进程内单测/mock 可不启中间件，且不得监听网络；不接触生产 | CI 从 Environment 读取固定值写入临时文件；测试环境通过显式 provision 预置；禁止 fork PR 使用 secrets | 与生产凭证完全隔离；测试夹具不得复制真实密钥 |
| 预发/灰度（staging） | 与生产相同结构的独立密钥库命名空间，独立域名/CA/证书 | 预发权威密钥库 -> 预发主机 secret 目录 | `app_only` + mTLS `required` + `enforce`；attestation 使用独立非生产配置时必须限制为非公网并显式标记，禁止复用生产 verifier/token | 仅部署时校验/挂载；不自动生成；无 `matrix_open`/`audit`/`optional` 回退旋钮 | 与生产凭证、数据库、SMTP、TURN 均不复用 |
| 生产（prod） | Vault/KMS/HSM 为权威源；单机部署可用加密的本机密钥库 + 严格权限与备份 | 主机 `/etc/tjg/secrets/prod/`（root:root `0700`，文件 `0600`）-> Docker secrets `/run/secrets/` | `app_only` + mTLS `required` + `enforce` + 生产 attestation verifier；禁止 development stub；拒绝任何浏览器来源 | 只有显式 `provision`/轮换流程能写入；日常部署只校验和挂载 | 每环境每用途独立凭证；生产写入需双人复核/环境审批；变更留审计 |

> 部署硬门禁：`dev-shared`/`test`/`staging`/`prod` 任何部署实例若渲染结果不是 `app_only + mTLS required`，`deploy.sh`、entrypoint 与运行时校验三层均必须拒绝启动。`dev-local` 只能通过独立环境标记、`127.0.0.1` 监听和独立 dev CA 识别，不能作为绕过门禁的变量值传入部署环境。

### 5.1 单一事实来源与目录布局

仓库之外建议布局（真实值永远不进 Git）：

```text
# 本机固定开发凭证包（仅 dev-local，不进仓库）
~/.config/tjg/dev-secrets/dev-local/
  client-ca.pem              # dev CA 公钥，仅本地 Caddy/nginx/dev 后端信任
  client-tjg.pem             # 固定 dev 客户端证书
  client-tjg.key             # 固定 dev 客户端私钥，导入钥匙串后可删除
  public-config.json         # 含 credential_id、certSha256、dev homeserver 地址

# 主机密钥根目录（不在仓库内）
/etc/tjg/secrets/
  dev/        # 可选，仅开发机
  test/
  staging/
  prod/
    turn/shared_secret
    smtp/password
    auth/auth_token_signing_2026_12.pem
    auth/auth_email_token_hmac_2026_12
    auth/auth_password_pepper_2026_12
    security/admin_shared_secret
    security/registration_shared_secret
    security/admin_mfa_shared_secret
    security/token_hash_secret
    attestation/verifier_token
    pki/server.key
    pki/client-ca.pem
    pki/client-ca.crl
    pki/clients/desktop.prod.macos.pem
    pki/clients/desktop.prod.macos.key
```

- 权威源是密钥库（Vault/KMS/离线 CA）；`/etc/tjg/secrets/<env>/` 是从权威源物化出的运行时副本。
- 仓库只保留 `.env.example` 占位模板、YAML 引用模板和**非敏感清单**。
- 生产环境禁止把密钥库副本提交到任何仓库、备份制品或镜像层；备份密钥库必须加密并独立权限控制。

### 5.2 配置模板示例

`.env.example` 只保留占位符，且占位符必须被启动校验拒绝：

```dotenv
# 仅示例模板，复制为 .env 后由密钥库物化；禁止提交真实值
POSTGRES_PASSWORD=__REQUIRED_FROM_SECRET_STORE__
REDIS_PASSWORD=__REQUIRED_FROM_SECRET_STORE__
TOKEN_HASH_SECRET=__REQUIRED_FROM_SECRET_STORE__
ADMIN_SHARED_SECRET=__REQUIRED_FROM_SECRET_STORE__
REGISTRATION_SHARED_SECRET=__REQUIRED_FROM_SECRET_STORE__
ADMIN_MFA_SHARED_SECRET=__REQUIRED_FROM_SECRET_STORE__
TURN_SHARED_SECRET=__REQUIRED_FROM_SECRET_STORE__
SMTP_PASSWORD=__REQUIRED_FROM_SECRET_STORE__
```

Docker Compose（目标示例）：

```yaml
services:
  synapse:
    secrets:
      - source: turn_shared_secret
        target: turn_shared_secret
        mode: 0400
      - source: smtp_password
        target: smtp_password
        mode: 0400
      - source: admin_shared_secret
        target: admin_shared_secret
        mode: 0400

  coturn:
    secrets:
      - source: turn_shared_secret
        target: turn_shared_secret
        mode: 0400

secrets:
  turn_shared_secret:
    file: ${TJG_SECRETS_DIR:?TJG_SECRETS_DIR must point outside the repo}/turn/shared_secret
  smtp_password:
    file: ${TJG_SECRETS_DIR}/smtp/password
  admin_shared_secret:
    file: ${TJG_SECRETS_DIR}/security/admin_shared_secret
```

> 若所用 Compose/运行时不支持 `mode` 字段，应将 secret 以只读方式挂载到临时目录，由 entrypoint 复制到 tmpfs 并 `chmod 0400` 后以非 root 用户运行；不要让权限退化为 `0644`。

非敏感清单示例（可以入仓；不包含密钥值）：

```yaml
version: 1
environment: prod
credentials:
  - id: turn.shared_secret
    version: "2026-12"
    source: file:/run/secrets/turn_shared_secret
    consumers: [synapse, coturn]
    owner: platform-security
    rotate_every_days: 90
  - id: pki.client_cert.prod.macos
    credential_id: desktop.prod.macos
    cert_sha256: "<64-char-hex-cert-sha256>"
    consumers: [desktop]
    owner: client-security
    rotate_every_days: 365
```

> 清单不存共享密钥哈希。共享密钥一致性由检查脚本在内存中直接比对并只输出 `match/mismatch`；证书 SHA-256 属于公开指纹，可以写入清单用于客户端校验。

### 5.3 一次性预置与部署分离（兼顾部署便利性）

- `provision`（显式、受控、通常离线或由管理员执行）：从密钥库或固定密钥包导入目标环境；首次建立全新环境时，允许由离线工具生成一次密钥材料并立即固化到权威密钥库，之后永久固定复用，工具不打印值、不写入日志。推荐提供一条幂等命令（如 `scripts/ops/provision_secrets.sh --env <env> --source <vault|dir>`）完成导入、权限设置、清单登记与一致性校验。
- `deploy`（日常部署/重建/扩缩容）：一条部署命令即可完成“检查 secret 是否存在/权限/版本是否符合清单 + 检查部署模式是否为 `app_only + required` + 挂载启动”；缺失或不匹配立即失败，不需要运维手工复制或临时生成密钥。
- 删除或禁用部署过程中一切“缺省自动 `openssl rand` / `generate-secrets.sh` 自动补值 / 缺失自动签发 mTLS 证书 / 缺失自动生成 attestation token”的生产路径；这些行为只能存在于显式的开发引导命令中，并通过环境校验禁止用于 staging/prod。
- 前端开发便利性由 4.2.3 的固定开发凭证包保证：一次导入后 `pnpm td` 直接联调；后端部署便利性由本节的一条 `provision` + `deploy` 校验保证。两者都不以关闭 `app_only`、省略 mTLS 或省略 Proof 为代价。
- 固定值提供方（凭证版本号）必须在镜像标签/发布记录中可追溯；重建使用同一版本时，所有消费端拿到的值保持不变。

---

## 六、轮换、最小权限与异常审计

### 6.1 轮换策略

| 凭证 | 周期 | 兼容切换方式 | 验证 |
|---|---|---|---|
| 客户端 mTLS 证书/私钥 | 365 天（可按风险缩短至 180 天） | 签发新证书并登记新指纹；客户端同时信任/可加载新旧证书；切换 `active` 后旧证书在宽限期后从白名单/CRL 移除 | 新证书请求成功；吊销旧证书后立即失败 |
| 客户端 CA | 3–5 年 | 新 CA 与旧 CA 并行信任；重签全部客户端；确认无旧链流量后移除旧 CA | 新旧链均可用；吊销列表生效 |
| TURN 共享密钥 | 90 天 | 后端与 coturn 同步切换到新版本；在最大 TURN 凭据 TTL 内完成旧分配自然过期，必要时安排维护窗口重启分配；若支持多密钥则先双接受 | `/voip/turnServer` 返回新凭据后 TURN Allocate 成功；旧密钥失败 |
| SMTP 授权码 | 180 天或服务商要求 | 邮件服务商生成新授权码 → 更新 secret → 滚动重启邮件发送服务；旧码在服务商侧吊销 | 发送验证码邮件成功，失败告警恢复 |
| 管理员/注册共享密钥 | 90 天 | 服务端同时接受 old/new（按 key id 或双 secret 校验）→ 管理工具切新 → 过渡期结束移除旧值 | 旧工具在宽限期通过，新工具正常，旧值最终失败 |
| token signing / email HMAC / password pepper | 90–180 天 | `kid` 双版本：新增 `kid` 设为 active，旧 `kid` 保留验证；等待票据/哈希过期后下架旧 `kid`；pepper 登录成功时按旧值校验并升级 | 新签发使用新 `kid`，旧票据在宽限期可验，过期后拒绝 |
| token hash secret | 180 天 | 服务端支持旧/新双哈希验证或明确强制重新登录窗口；清理旧 token 绑定后再移除旧 secret | 旧 token 按策略可迁移或重新登录，审计可见 |
| attestation verifier token | 90 天 | verifier 支持双 token 接收；synapse 先切换新 token，过期后移除旧 token | 校验成功；旧 token 在过渡后拒绝 |
| 数据库/Redis 口令 | 180 天 | 新建账号/口令或支持双用户切换，更新 secret 并滚动重连 | 健康检查、读写正常 |
| 实例设备 Proof/E2EE 密钥 | 换机、吊销、疑似泄露时 | 服务端吊销旧 `key_id`/设备绑定，客户端重新登记新公钥 | 旧 `key_id` 请求被拒；新设备正常登录 |
| 发布/CI 签名密钥 | 90–365 天 | 密钥库生成新版本，旧版本保留验签窗口 | 发布验签通过，旧版本按计划失效 |

轮换流程必须遵守：

1. 先登记新版本到清单，指定 `active`/`verify-only` 状态与生效时间；
2. 消费端按兼容顺序读取并接受新旧版本，确认健康；
3. 切换新签发/新配置，观察错误率与审计事件；
4. 宽限期结束后移除旧版本并清理旧文件；
5. 应急轮换（疑似泄露）可跳过宽限期：立即启用新版本、吊销旧版本签发的 token/绑定/证书、必要时强制重新登录，并保留事件记录。
6. 无论正常轮换还是应急处理，**不得通过关闭 mTLS、切回 `matrix_open`/`audit` 或开启浏览器入口来恢复连通性**；应切换至预置的新版本凭证并验证客户端分发，保持 `app_only + required` 不变。

### 6.2 最小权限

- **按环境隔离**：dev/test/staging/prod 的密钥库路径、凭证值、CA、证书、TURN/SMTP 账号全部独立；禁止把生产密钥复制到测试验证。
- **按用途拆分**：TURN、SMTP、管理员、token 签名/HMAC、数据库、verifier token 各自独立；任意一项泄露不能横向扩散。禁止“一把主密钥走天下”。
- **按服务最小读取**：每个容器只挂载自身需要的 secret；nginx 不读应用共享密钥；coturn 不读 SMTP/管理员密钥；WebView 前端资源不读任何共享密钥。
- **按人最小权限**：生产密钥读取默认不授予个人；管理工具通过服务身份/短期令牌访问；紧急访问需工单、双人审批、限时授权并审计。
- **桌面端最小权限**：钥匙串条目按应用签名/包名限制；mTLS 私钥仅由 Rust 原生层加载，禁止 JS API 导出；只对配置的 homeserver host 发送证书，避免证书泄露给第三方域名。
- **CI 最小权限**：流水线默认 `contents: read`；生产凭据只放在受保护 Environment，要求人工审批且限定分支/标签；优先使用 OIDC 换取短期云凭证，不把长期云密钥塞进仓库 secret；fork/未审核 PR 不注入任何生产 secret。

### 6.3 异常审计与可观测性

审计事件至少包括：

- 启动时 secret 缺失、占位符、权限异常、TURN 两端不一致、证书/CRL 过期告警；
- 部署模式校验失败或尝试将部署环境改为 `matrix_open`/`audit`/`mtls=optional/off`、向 `allowed_client_origins` 添加浏览器来源的操作；
- mTLS 证书校验失败、被 CRL 吊销、Proof 校验失败、nonce 重放、attestation 校验失败；
- 设备注册、吊销、密钥重置、管理员建号、管理密钥轮换；
- 部署/轮换时的版本切换、旧版本移除、配置一致性校验结果；
- CI 密钥扫描命中、构建产物扫描命中、GitHub secret scanning/push protection 拦截；
- 个人紧急读取生产密钥、绕过高风险权限的尝试。

日志规范：

- 只记录 `secret_id`/`kid`/`credential_id`、来源类型（`file`/`env`/`kms`）、证书指纹、`request_id`、`user_id`、`install_id`；**绝不记录密钥值、Token 字符串、SMTP 授权码、私钥内容或可还原片段**；
- 错误响应不返回内部路径/文件内容；配置转储与 Debug 输出必须脱敏；
- 审计日志集中保存并限制修改权限，至少保留 180 天（按合规要求可延长）；
- 告警阈值建议：证书剩余有效期 < 30 天（CRL < 7 天）、secret 轮换逾期、mTLS/Proof 连续失败激增、TURN 一致性检查失败、非发布窗口的密钥读取、出现新的 secret 文件来源、密钥扫描/产物扫描失败。

---

## 七、仓库防护规则与落地实施步骤

### 7.1 仓库与供应链防护

#### 7.1.1 `.gitignore` 强化

在现有规则基础上补充并保持 `.env.example` 可提交：

```gitignore
# 真实环境与密钥材料
.env
.env.*
!.env.example
!**/.env.example
*.key
*.pem
*.p12
*.pfx
*.p8
*.jks
*.keystore
*.mobileprovision
*.provisionprofile

# 部署/运行时密钥目录
docker/deploy/.env
docker/deploy/ssl/
docker/deploy/nginx/certs/
docker/deploy/synapse-data/*
docker/nginx/ssl/
certs/
```

> `.pem` 是否需要被跟踪的公钥证书，应由明确白名单（例如测试用公开 CA 证书目录）单独放行；真实客户端/服务器证书和所有私钥默认不入仓。`*.key`、`*.pem` 规则会覆盖根目录与深层目录。

#### 7.1.2 本地 pre-commit + CI 门禁

- 提交前运行 `gitleaks protect --staged --redact`；命中即阻断提交，不提供跳过生产检查的便捷开关。
- CI 保留现有 `secrets-scan.yml` 的变更区间扫描，同时增加：
  - 构建产物扫描：对 `Tjg/dist`、桌面安装包资源、`docker` 镜像构建上下文扫描 `BEGIN PRIVATE KEY`、真实密钥变量赋值、`VITE_*SECRET`；
  - 仓库模板检查：`.env.example` 只允许占位符，禁止出现长随机值；
  - 全树定时扫描棘轮：先将测试夹具中的真实形态密钥替换为带 `TEST_ONLY_` 前缀的假值，再开启全树扫描；白名单只允许精确路径和明确测试哨兵，禁止通配整个 `tests/`、`scripts/` 或 `docs/`。
- `.gitleaks.toml` 示例（落地后用 `gitleaks detect` 自测；正则需按当前 gitleaks 版本验证）：

```toml
title = "TJG secrets policy"

[extend]
useDefault = true

[[rules]]
id = "tjg-env-credential-assignment"
description = "Hardcoded TJG credential assignment"
regex = '''(?i)\b(TURN_SHARED_SECRET|SMTP_PASSWORD|POSTGRES_PASSWORD|REDIS_PASSWORD|ADMIN_SHARED_SECRET|REGISTRATION_SHARED_SECRET|ADMIN_MFA_SHARED_SECRET|TOKEN_HASH_SECRET|ATTESTATION_VERIFIER_TOKEN)\b\s*[:=]\s*["']?([A-Za-z0-9+/=._-]{12,})'''
secretGroup = 2

[rules.allowlist]
description = "Only templates and explicit docs examples may contain placeholder-like assignments"
paths = [
  '''(^|/)\.env\.example$''',
  '''(^|/)docs/''',
]
```

交付前需另行验证：真实生产 `.env` 因被 gitignore 不会进入暂存区；若误 `git add -f`，pre-commit 与 CI 必须命中；`CHANGE_ME`/`__REQUIRED_FROM_SECRET_STORE__` 只在模板/文档中放行，启动校验仍拒绝。

#### 7.1.3 GitHub 仓库设置

- 开启 **Secret scanning** 与 **Push protection**；对生产仓库启用阻止推送而非仅告警。
- 仓库 Ruleset 保护 `main`：禁止直接 push 与强推、禁止删除分支；要求 PR、至少 1 名代码所有者/安全评审、必需状态检查（含 secrets-scan、构建、测试）通过；必要时要求签名提交。
- 使用 GitHub **Environments** 区分 `test`/`staging`/`production`：生产部署 secrets 仅绑定 production Environment，设置 required reviewers、限制 deployment branches/tags；禁止生产 secret 在普通 PR/push 构建中可用。
- Actions 默认权限设为 `contents: read`；每个 workflow 显式声明最小权限；不向不可信 PR 暴露 secrets；不要在 `pull_request_target` 中检出并执行 PR 代码后再使用 secrets。
- 所有 action 固定到明确版本（长期建议固定 commit SHA）；发布流水线尽量使用 OIDC/短期令牌替代长期云密钥。
- 禁止在日志、PR 评论、构建产物、Artifact、缓存、JUnit 报告中输出密钥；CI 命令避免 `set -x` 打印包含 secret 环境变量的命令。
- 仓库历史中一旦发现真实密钥：**先轮换/吊销**，再评估用 `git filter-repo` 清理历史并协调强推；仅删除最新提交不算修复，已泄露值永久视为不可信。

#### 7.1.4 PR/发布检查清单

- 新增配置是否只含引用/占位符，没有真实密钥？
- 是否新增了 `VITE_*` 变量，是否仅为公开白名单？
- 是否改动部署访问模式？必须保持 `client_access.mode=app_only` 与 `mtls_mode=required`，并拒绝 `matrix_open`/`audit`/`optional`/`off` 或浏览器来源。
- 是否引入浏览器访问后端入口、Web 发布产物或 `pnpm dev` 直连后端引导？必须拒绝，联调引导应指向 `pnpm td` + 固定开发凭证包。
- 是否引入部署期自动生成密钥路径？若有，是否仅限显式开发引导且生产拒绝？
- 文档/测试夹具是否使用 `TEST_ONLY_` 假值，而不是真实形态密钥？
- 是否同步更新非敏感凭证清单、轮换策略与验证记录？

### 7.2 分阶段落地步骤

| 阶段 | 工作内容 | 关键交付物 | 完成判据 |
|---|---|---|---|
| 0. 冻结与盘点 | 盘点所有密钥来源；标记并阻止部署期自动生成路径（`deploy.sh` 的 token signing、attestation token、mTLS 自动签发、`generate-secrets.sh` 自动补齐）；**增加部署模式硬门禁，锁定 `app_only + mTLS required`**；建立非敏感清单 | 凭证清单 + 负责人/周期 + 现状差距确认 + 模式门禁设计 | 部署环境缺失凭证或模式非 `app_only + required` 时失败，不生成新值 |
| 1. 密钥源与模板 | 建立权威密钥库/主机密钥目录与固定开发凭证包；补充 `.env.example` 占位、Compose secrets、统一 SecretRef；实现启动校验与 `provision` 幂等导入命令；按目录权限收紧 | 密钥目录规范、清单文件、校验脚本、模板、开发凭证包导入脚本 | 所有必填 secret 可从仓库外物化；缺失/占位符/权限错误启动失败；`pnpm dev:prepare` 一次导入后可复用 |
| 2. 后端迁移 | 把 TURN、SMTP、管理员、数据库、Redis、token 签名/HMAC、verifier token 迁移到只读 secret 文件；统一 `file:`/`env:` 解析；coturn 启动渲染 tmpfs 配置；校验 TURN 一致性；关闭生产自动生成；`deploy.sh`、entrypoint、运行时三层加入 `app_only + required` 硬校验 | 后端/nginx/coturn 新配置与启动校验 | 删除全部生产自动生成分支；`CLIENT_ACCESS_MODE=audit` 或 `MTLS_MODE=optional/off` 部署被拒绝；重建/重部署后凭据版本不变；`/voip/turnServer` 与 TURN 正常 |
| 3. 客户端与桌面端 | 固定构建公开配置；桌面/移动端 mTLS 证书按环境/平台预置；实现/验证钥匙串导入与读取，删除临时私钥；公开配置校验证书指纹；JS 禁止读取私钥；设备 Proof 纳入吊销审计；落地 `pnpm dev:prepare` + `pnpm td` 开发流程；确认不发布 Web 客户端/浏览器直连入口 | 桌面/移动公开配置模板、开发凭证包说明、钥匙串存储路径、证书预置说明 | 安装包/dist 扫描零密钥；无证书 403，正确固定证书 200；浏览器请求 403；新环境一次导入 dev 包后 `pnpm td` 可直接联调；钥匙串可读、WebView 不可读 |
| 4. CI 与仓库防护 | 加 pre-commit gitleaks；完善 `.gitignore`；构建产物扫描；清理测试夹具真实形态密钥并配置精确白名单；开启 GitHub secret scanning/push protection、ruleset、Environment 审批；CI 检查文档/脚本不提供浏览器访问后端的降级路径 | `.gitleaks.toml`、pre-commit 钩子、扫描脚本、仓库设置记录 | 故意加入测试密钥在提交/CI/产物扫描均被阻断；正常构建通过；发布物仅桌面/移动安装包 |
| 5. 最小权限与轮换演练 | 拆分服务/环境凭证；配置权限、审计日志与告警；至少完成一次 mTLS 证书和 TURN 共享密钥轮换演练；完成一次应急吊销演练 | 权限矩阵、轮换 Runbook、审计事件验证记录 | 轮换期间业务可用；旧凭据按计划失效；审计只含元数据不含明文 |
| 6. 验收与固化 | 执行 7.3 全套验证；将检查脚本接入 CI/发布；定期复核清单与到期告警 | 验收记录、门禁配置、到期提醒 | 所有验证标准通过；后续发布自动遵守门禁 |

### 7.3 验证标准（可直接执行）

以下验证均不得打印密钥内容；涉及比对时使用脚本内存比对或布尔输出。

| 编号 | 验证项 | 方法 | 通过标准 |
|---|---|---|---|
| V1 | 仓库零明文 | `gitleaks protect --staged --redact`、CI `secrets-scan.yml`、全树定时扫描 | 真实密钥命中 0；测试夹具仅 `TEST_ONLY_` 假值并命中精确白名单 |
| V2 | 占位符/缺失 fail-closed | 在临时目录删除一个必填 secret 或写入 `CHANGE_ME` 启动后端 | 启动失败并输出 secret ID/原因，不输出值、不生成替代值 |
| V3 | 部署不换密 | 记录凭证版本/证书指纹 → 清缓存/重建镜像/重部署 → 再次核对 | 所有环境凭证版本与指纹不变；跨端仍可通信 |
| V4 | TURN 两端一致 | 使用不落日志的比对脚本校验 synapse 与 coturn 的共享密钥；请求 `/voip/turnServer` 并用返回凭据做 TURN Allocate | 比对为 match；动态凭据可分配 relay；故意不一致时启动校验失败 |
| V5 | mTLS 正确性 | 无客户端证书请求 `https://matrix.test`；携带预置证书请求；错误证书/已吊销证书请求 | 无证书与吊销证书 403；正确固定证书 200；证书只发送给 `allowedHosts` |
| V6 | WebView 前端资源无密钥 | 检查构建环境变量白名单；扫描 `dist`/source map/安装包资源；确认发布物不含独立 Web 站点 | 无 `VITE_*SECRET`；无 `BEGIN PRIVATE KEY`/共享密钥赋值；仅公开配置；未发布 `dist` 为对外站点 |
| V7 | 桌面端存储边界 | 检查钥匙串条目存在且应用可加载；在 WebView 控制台/JS API 尝试读取私钥；检查应用数据目录 | JS 无法获取私钥；迁移后无明文 PEM 残留；目录权限符合要求 |
| V8 | 最小权限 | 检查 secret 目录/文件权限、容器挂载清单、文件所有权、CI 权限与 Environment 审批 | 非消费服务无挂载；文件非 world-readable；生产环境需审批；PR 不使用生产 secret |
| V9 | 轮换可用 | 按 Runbook 完成一次客户端 mTLS 证书与 TURN 密钥轮换；检查活跃/旧版本行为 | 新版本生效、旧版本在宽限期后失败、无业务中断、版本记录完整 |
| V10 | 应急吊销 | 吊销一张客户端证书并刷新 CRL；重置一个设备 Proof 身份 | 旧证书/旧 `key_id` 立即失败；新凭据正常；告警与审计记录完整 |
| V11 | 审计与日志脱敏 | 触发校验失败、轮换、管理访问，检查应用/容器/CI 日志 | 只出现 `secret_id`/`kid`/指纹/请求 ID；无密钥、无 Token 明文 |
| V12 | 异常检测 | 模拟连续 mTLS/Proof 失败、secret 读取异常、过期证书 | 在约定时间内产生告警并记录可追溯事件 |
| V13 | 部署强制 `app_only` | 在测试环境分别用 `CLIENT_ACCESS_MODE=audit`、`matrix_open` 和 `CLIENT_ACCESS_MTLS_MODE=optional/off` 触发 `deploy.sh`/`docker compose up`；再用正确 `app_only + required` 启动；用普通浏览器来源访问 API | 所有放宽组合在部署前一阶段或启动时直接失败；正确配置可启动；浏览器/无 mTLS/无 Proof 请求返回 403 或连接层拒绝；回滚后仍保持 `app_only + required` |
| V14 | 开发便利性与无 Web 入口 | 新开发机仅导入固定 dev 凭证包后执行 `pnpm dev:prepare` 与 `pnpm td`，检查登录与业务请求；检查 `pnpm dev` 引导、发布流水线与站点配置 | 不手工生成/配置证书即可完成联调；重复导入不改变指纹；`pnpm dev` 仅能 mock、不能连后端或读取凭证；线上无 Web 发布入口，浏览器请求被拒 |

### 7.4 明确禁止的做法

- 把密钥、私钥、证书私钥、SMTP 授权码、TURN 共享密钥写入源码、YAML、Dockerfile、镜像层、WebView 前端资源、安装包、日志、测试夹具或 Git 历史；
- 用 `VITE_*` 承载任何共享密钥或后端凭证；
- 部署/启动时发现密钥缺失就自动 `openssl rand` 或自动签发新证书；
- 在重建、清缓存、重装客户端时重新生成共享凭证导致前后端失配；
- **在任何后端部署环境中将 `client_access.mode` 设为 `matrix_open`/`audit`，或将 `mtls_mode`/`require_mtls` 设为 `optional`/`off`/`false`；或为排查故障临时放宽 `app_only + required`**；
- 在生产继续使用 development attestation stub，或把测试环境放宽配置带入预发/生产；
- **支持、发布或引导使用浏览器 Web 客户端访问后端（包括为 `localhost` 浏览器来源放行、为 `pnpm dev` 配真实凭据或把 `dist` 部署为站点）**；
- 把客户端 CA 私钥或管理员密钥放到 nginx/WebView 前端资源/桌面端；
- 把 mTLS 私钥放进安装包、asar、`dist`、`localStorage` 或通过 JS 可调用的明文接口暴露；
- 给 gitleaks 配置宽泛的目录白名单或通过 `--no-verify` 常态跳过安全检查；
- 将生产 secret 放入普通 GitHub Actions 变量、日志、PR 评论或 fork 可触发的 workflow。
