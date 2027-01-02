# 客户端访问限制与认证收敛方案优化说明（2026-12-27）

> 阶段一更新（2027-01-02）：部署锁定环境（`SYNAPSE_DEPLOYMENT_LOCKDOWN=1`）强制 `CLIENT_ACCESS_ATTESTATION_VERIFIER_MODE=production`，reference deploy compose/`.env.example` 默认切到 production + 独立 verifier；开发 compose `homeserver.yaml` 的 development 默认仅保留给本地非锁定开发栈。

> 文档性质：方案优化说明与实施蓝图。
> 适用范围：`synapse-rust` 后端与 `Tjg` 桌面端/移动端客户端。
> 实施状态：2026-12-27 已按本方案完成 `synapse-rust` 后端改造（认证方式收敛、`client_access` 门禁、`auth_secrets` 与安装管理面）与 `Tjg` 客户端改造（删除 OIDC/SAML/CAS/SSO、设备身份/Proof 注入与启动门禁）；落地记录与验证见 4.4。下述 4.1/4.2 为方案文档阶段的历史验证记录。
> 后端阶段状态（2026-12-28，Phase 1 收口 + 客户端证书交付）：**后端能力完成，mTLS 已切 required，真实 attestation 生产凭据待接入**。后端已具备契约单源与三端生成/校验脚本、真实 attestation 生产适配器（Google Play Integrity / Apple DeviceCheck；App Attest 待接入）与平台包名映射、`app_only` 下拒绝未显式放行的 development stub、mTLS `off/optional/required` 灰度与证书/CRL 脚本、完整分层密钥与轮换演练、告警转发能力；参考部署 mTLS 已切 `required`（`CLIENT_ACCESS_MTLS_MODE=required`），真实客户端证书与契约文件已分发到 `/Users/ljf/Desktop/hu_ts/Tjg/certs/client-mtls/`（`client-tjg.pem`/`client-tjg.key`/`client-ca.pem`、`client-access-contract.json`、`tjg-client-proof-v1.md`、`HANDOFF.md`、`handoff-manifest.json`）；应用证明 production 切换门禁已落地（production 必须 `ATTESTATION_VERIFIER_EMBEDDED=false`、`CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER=false`、非回环 HTTPS 独立 verifier URL 与非空共享 Bearer Token，`deploy.sh` 与 `entrypoint.sh` 双重 fail-fast；独立 verifier 配置示例 `docker/deploy/attestation-verifier.production.env.example`）；参考部署验证器仍保持 development 契约 stub（`allow_development_verifier=true`），真实 Android/iOS 凭证与客户端采集、真实外部 webhook 通知待后续客户端接入阶段完成。复审问题清单与分阶段优化方案见第六章。
> B-01 ~ B-05 修复状态（2026-12-27，工作树待合入）：`client_access.mode` 占位符在枚举反序列化阶段解析；参考部署已启用 `auth_secrets.token_signing`（ES256，`/app/data/auth_token_signing_2026_12.pem`，默认 `allow_legacy_hs256=false` 严格拒绝 HS256）；`X-Tjg-Token-Hash` 在全路由统一强制；绑定生命周期覆盖自助改密/停用、管理员批量停用/删除/evict/设备吊销/`login_as_user`、Guest 注册/升级、单设备登出，绑定失败补偿撤销孤儿 Token，清理任务不再受模式门控；`install_id` 支持多账号映射并按 `(user_id, device_id)` 精确清理，已吊销安装不可复活。
> B-06 ~ B-07 修复状态（2026-12-27，工作树待合入）：刷新轮换在同一事务内显式吊销旧 access token（保留行 `is_revoked=TRUE` + 黑名单）、清理 token/撤销/绑定缓存并解绑旧 access/refresh 绑定，旧 access 在缓存失效后仍返回 401；`token_signing` 启动对账改为按密钥环集合差异清理，移除 active kid 走应急全量吊销（不再 DELETE `access_tokens` 行，保留并置 revoked + 黑名单）、仅移除非 active 旧 kid 时定向吊销该 kid 绑定及关联 token；`user:logout_all` 标记与 `iat_ms` 升级为毫秒级；`token_signing`/HS256/`validate_token` 统一使用 `JWT_LEEWAY_SECS=5`；配置、运行时与 JWT header 统一校验 `kid` 为 `[A-Za-z0-9._-]{1,64}`；配置 `email_token_hmac` 时强制要求 `legacy_email_hash_valid_until` 迁移期限，过期后拒绝旧无前缀哈希；旧 kid 移除后的 refresh 语义已写入 `docs/runbook/AUTH_SECRETS_RUNBOOK.md`。
> 客户端接入交付记录（2026-12-28）：参考部署 `CLIENT_ACCESS_MTLS_MODE=required`，证书与契约交付包位于 `Tjg/certs/client-mtls/`（`client-tjg.key` 权限 0600、目录通过 Tjg `.git/info/exclude` 排除、内含 `.gitignore` 防误提交）；交付包仅包含客户端证书/私钥/CA、测试环境服务端证书/mkcert 根 CA（公开）与契约文档，后端 `client-ca.key`/`key.pem`/`rootCA-key.pem`/`attestation_verifier_token`/token 签名私钥/email HMAC/password pepper/`.env`/Google/Apple 凭据均未交付。`attestation_verifier_mode=production` 切换门禁已加入 `docker/scripts/check_client_access_runtime_env.sh`（`deploy.sh check_env_file` 与容器 `entrypoint.sh` 共用），要求 `ATTESTATION_VERIFIER_EMBEDDED=false`、`CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER=false`、非回环 HTTPS `ATTESTATION_VERIFICATION_URL` 与非空共享 Token 文件；参考部署仍默认 development 契约 stub。
> B-08 ~ B-10 与灰度启用状态（2026-12-28，Phase 1 后端收口）：`homeserver.yaml` 参考配置启用 `attestation_platform_policy`（android/ios=required、desktop=exempt、unknown=optional）、`require_attestation=true`、`require_mtls=false` 且 `mtls_mode=${CLIENT_ACCESS_MTLS_MODE:-optional}`、`require_origin=true` 与 `mode=${CLIENT_ACCESS_MODE:-app_only}`。`attestation_verifier_mode` 默认 `development`，仅在显式 `allow_development_verifier=true`（本地/测试）时允许 `app_only` 使用回环 stub，生产必须切 `production` 真实 verifier；内嵌 verifier 的 production 适配器支持 Google Play Integrity 与 Apple DeviceCheck（App Attest 待接入）。nginx 启用客户端 CA + CRL 校验并透传 `$ssl_client_escaped_cert`，`deploy.sh` 通过 `scripts/ops/client_mtls_cert.sh` 管理 CA/证书/CRL（不入库）；多实例 Redis nonce `SET NX PX`、Redis 故障 fail-closed、B-10 告警规则重载与本地 mock 转发验证见交付记录，真实钉钉/企微外部通知按 Phase 1 暂缓。
> Phase 4 状态（2026-12-28，最终切换审计 + Phase 3 收尾）：**强部署验收项已通过，生产 attestation verifier 与外部告警通知仍待外部凭据**。Tjg 已完成客户端 mTLS 证书装载（vendored `tauri-plugin-http` 按主机白名单注入 reqwest identity + Rust 自建 client 注入）与证书供应脚本（Tjg 仓库 `provision-client-mtls.mjs`，`pnpm mtls:provision|mtls:status`），威胁模型见 `Tjg/docs/security/client-access-threat-model.md`；Phase 3 前端改造与 `client-proof.spec.ts` E2E 已提交推送。三端契约单源校验脚本已接入后端 `ci.yml` repo-sanity，参考部署已 `CLIENT_ACCESS_MTLS_MODE=required`，`scripts/ops/client_access_gray_acceptance.py` 强制部署 smoke 通过。受外部条件阻塞：无 Google Play Integrity / Apple DeviceCheck 真实凭据及独立生产 verifier HTTPS 地址 + 共享 Token，参考部署已临时切换为 mTLS + Proof 强制、应用证明非强制（`require_attestation=false`，android/ios `optional`），development 契约 stub 保留；`.env` 未配置 `ALERT_FORWARD_URL`/`ALERT_WEBHOOK_SECRET`，真实钉钉/企微外部通知尚未到达。详见 6.10。
> 项目定位：独立项目，不考虑上游 Matrix 生态兼容；联邦通信仅限本项目体系内部模块互联。
> 本次补充重点：收敛认证方式（删除未真正落地的 OIDC/SAML/CAS/SSO），保留本地注册登录、邮箱认证与超级管理员建号设密，并设计后端专用密钥体系，确保前端被逆向也无法获取后端密钥；同时补充前后端与 SDK 侧的问题清单、优先级、优化路线和验收口径，作为后续实施与评审的统一基线。

---

## 一、优化背景

### 1.1 原方案回顾

上一版方案的目标是：服务端只允许官方桌面端与移动端访问，禁止普通浏览器页面调用业务 API。原方案包括：

- CORS / Origin 白名单；
- 客户端设备密钥与请求签名；
- Token 与设备公钥绑定；
- 可选的 mTLS、Play Integrity、App Attest；
- 客户端启动门禁与浏览器 fallback 关闭；
- 分阶段灰度。

该方案方向正确，但存在以下可优化空间：

1. **兼容性包袱过重**：原方案按标准 Matrix 生态设计，保留了 Element Web、标准 Web 客户端、浏览器 SSO/CAS/OIDC、外部联邦发现、浏览器媒体访问等约束，导致分支多、文档与测试负担大。
2. **协议偏重**：原方案引入 DPoP/JWT 风格载荷与请求体全量哈希，需要中间件处理 body，容易影响大文件上传性能，也增加跨语言一致性维护成本。
3. **默认路径开销不明确**：若每个请求都经过新中间件、数据库或 Redis 查询，即使未启用限制，也可能改变原有延迟与吞吐表现。
4. **默认行为未显式隔离**：需要在配置、中间件、客户端、存储四层都明确“默认不启用时与原行为完全一致”，避免引入回归风险。
5. **模块落点偏粗**：部分设计容易把新逻辑塞入已有大文件，触发仓库文件体积棘轮、文档度量、路由契约等门禁维护成本。
6. **认证方式冗余且部分未真正落地**：当前仓库仍保留 OIDC、SAML、CAS、SSO 的代码、配置、编译特性、路由契约与浏览器回退页，但它们并非产品实际使用的登录路径，成为额外的攻击面、依赖负担与文档/测试维护成本。
7. **后端密钥边界未明确**：若把“客户端共享密钥”或管理密钥写进前端，逆向即可提取；需要明确“后端持有私钥/主密钥、客户端只持有每安装实例密钥、服务端只存公钥并验签”的边界。

### 1.2 当前认证方式现状盘点

基于当前代码与配置（默认构建 + `all-extensions` 参考部署口径）盘点如下：

| 认证/登录能力 | 现有入口/实现 | 实际可用条件 | 处置建议 |
|---|---|---|---|
| 本地注册 | `POST /_matrix/client/v3/register`（UIA）、`GET /_matrix/client/v3/register/flows`，`synapse-web/src/routes/auth_compat.rs` | `server.enable_registration` 开启；UIA 阶段由 `enable_registration_without_verification`、验证码、注册 token 决定 | **保留**，作为项目自有注册主路径 |
| 本地密码登录 | `GET /_matrix/client/v3/login` 的 `m.login.password`、`POST /_matrix/client/v3/login`，`synapse-web/src/routes/auth_compat/login.rs:9-49` | `password_config.enabled`（默认 `true`） | **保留**，作为项目自有登录主路径 |
| 邮箱验证/认证 | `POST /_matrix/client/v3/register/email/requestToken` / `submitToken`、`/account/password/email/requestToken` / `submitToken`、`/account/3pid/email/requestToken` / `submitToken`，`synapse-web/src/routes/assembly.rs:389-437`；UIA `m.login.email.identity`（`synapse-web/src/routes/account_compat.rs:392`） | `smtp.enabled` + Redis 队列 + `synapse_worker` 消费 `SendEmail`（`docker/config/homeserver.yaml:158-213`） | **保留**，用于注册验证、找回密码、绑定邮箱 |
| 超级管理员建号/设密 | `GET /_synapse/admin/v1/register/nonce` + `POST /_synapse/admin/v1/register`（nonce + HMAC-SHA256，`synapse-web/src/routes/admin/register.rs:50-55`、`synapse-common/src/config/security.rs:385-453`）；`PUT /_synapse/admin/v2/users/{user_id}`（带 `password` 字段，`synapse-web/src/routes/admin/user.rs:847-875`）；`POST /_synapse/admin/v1/users/{user_id}/password`；`POST /_synapse/admin/v1/users/batch` | 本地回环/白名单守卫、`admin_registration.enabled` + `shared_secret`；管理端鉴权 + 特权变更 super admin 校验 | **保留**，明确为管理员建号与初始密码的标准入口 |
| 注册 token / 验证码 UIA | `m.login.dummy`、`m.login.registration_token`、captcha 阶段，`synapse-web/src/routes/auth_compat.rs:196-262` | 由 `enable_registration_without_verification`、`enable_registration_captcha`、`registration_requires_token` 控制 | **保留**，作为本地注册防滥用开关 |
| 访客注册 | `POST /_matrix/client/v3/register/guest`，`server.allow_guest_registration`（默认 `false`，`synapse-common/src/config/server.rs:146-152`） | 需显式开启 | **保留代码、默认关闭**；`app_only` 下强制禁用 |
| 应用服务登录 | `m.login.application_service`，`synapse-web/src/routes/auth_compat/login.rs:65,144-171` | 需要应用服务 token 与内部模块使用场景 | **评估后处置**：仅内部模块使用则保留并禁止公网/客户端暴露；无实际依赖则随 SSO 一并删除 |
| QR 扫码登录令牌 | `POST /_matrix/client/v1/login/get_token` + `m.login.token` | 默认构建可用，`GET /login` 始终公布 `m.login.token` | **保留为项目自身辅助登录**，纳入设备 Proof 绑定；若 Tjg 确认不使用则可在后续下线 |
| OIDC | `synapse-web/src/routes/oidc/{mod,builtin,provider,sso}.rs`、`handlers/auth_discovery.rs`、`config.oidc`/`config.builtin_oidc`、feature `builtin-oidc` | 需编译 `builtin-oidc` 或配置外部 OIDC providers | **删除**（未真正落地使用） |
| SAML | `synapse-web/src/routes/saml.rs`、`saml_admin.rs`、`config.saml`、feature `saml-sso` | feature + 运行时启用；未启用时返回 403 | **删除**（未真正落地使用） |
| CAS | `synapse-web/src/routes/cas/{mod,login,protocol,admin}.rs`、`/_synapse/cas/*`、feature `cas-sso` | 需显式编译 `cas-sso`（`all-extensions` 已不包含） | **删除**（未真正落地使用） |
| SSO 聚合与浏览器回退页 | `sso_provider_brands`（`synapse-services/src/capability_governance.rs:263-276`）、`GET /capabilities` 的 `m.sso.providers`、`GET /login` 的 `m.login.sso`/`m.login.cas`、`synapse-web/src/routes/auth_compat/fallback_pages.rs:40,54` | 由上述 OIDC/SAML/CAS 条件驱动 | **删除**，并移除 `m.login.sso`/`m.login.cas`/`m.login.oidc` 的声明与 HTML 回退页 |
| Refresh / Logout | `POST /_matrix/client/v3/refresh`、`POST /_matrix/client/v3/logout` | 默认可用 | **保留**，纳入设备绑定与吊销 |

> 说明：当前参考部署中 OIDC/SAML/CAS 多数并未启用，但源码、依赖、feature、配置、文档与测试仍完整存在；删除的主要收益是缩小攻击面、去掉半成品实现的维护负担，并让认证入口与产品要求一致。

### 1.3 认证方式收敛决策

本次明确将认证能力收敛为三条主路径：

1. **项目自身注册与登录**：本地用户名 + 密码；注册流程可通过 UIA、邮箱验证、注册 token/captcha 防滥用。
2. **邮箱认证**：注册邮箱验证、找回密码、绑定邮箱统一走现有邮箱 `requestToken` / `submitToken` 链路与 `smtp` 配置。
3. **超级管理员添加用户与密码**：沿用现有管理员注册（nonce + HMAC）与管理员用户接口（`PUT /_synapse/admin/v2/users/{user_id}`、重置密码、批量创建），不重复新增接口。

同时：

- **删除** OIDC、SAML、CAS、SSO 的认证实现、配置、编译特性、路由、回退页、发现字段、文档与测试。
- **保留但默认关闭/隔离**：访客注册（默认 `false`，`app_only` 禁用）；应用服务登录仅在确认有内部模块依赖时保留为内部通道；QR 扫码登录保留为项目自身辅助能力（需评估 Tjg 是否使用）。
- **不再新增任何第三方身份提供商**；所有登录凭据与用户身份均由本项目数据库与邮箱体系闭环。

### 1.4 独立项目带来的简化条件

本项目是独立项目，不要求与上游 Matrix 实现或第三方客户端互通，因此本次优化明确：

- 不需要兼容 Element Web 或任何第三方 Web 客户端；
- 不需要兼容标准 DPoP、标准 OIDC/SAML 浏览器登录或外部 SSO 流程；
- 不需要对外提供浏览器可用的登录页、注册页、密码找回页或静态 Web UI；
- 联邦通信只在本项目体系内部模块之间进行，不需要适配外部 homeserver 或外部发现协议；
- 客户端协议、请求头、错误码可按本项目需要定制，但必须保持版本化与向后可维护。

### 1.5 优化目标

1. **代码结构**：模块边界清晰、职责单一、认证入口收敛，删除无实际产品价值的外部 SSO 实现；符合仓库分层与门禁约束，便于独立测试和回滚。
2. **性能效率**：默认关闭时对现有请求路径零额外开销；启用限制时避免读 body、避免每请求查库、避免重复访问系统密钥库。
3. **可维护性**：单一配置开关、单一协议版本、统一错误码与审计字段、清晰的灰度与回滚路径；密钥配置单一入口、支持 `kid` 轮换与日志脱敏。
4. **行为不变性**：默认配置下保留的现有功能行为、输入输出、性能表现保持一致；仅在显式启用限制模式时改变客户端访问策略。
5. **安全目标**：
   - 启用 `app_only` 后，普通浏览器、未授权脚本、复制 Token 的页面无法通过认证；
   - 后端专用密钥只存在于服务器（环境变量/挂载密钥文件/HSM/KMS），不进入前端包、镜像或仓库；前端逆向只能得到协议与公开信息，无法获得后端密钥或伪造令牌；
   - 删除 OIDC/SAML/CAS/SSO 后，减少回调、重定向、票据校验等外部认证攻击面。

### 1.6 非目标

- 本次文档阶段不实现代码改动、不新增数据库迁移、不改动现有路由响应。
- 不改变现有 E2EE、消息、房间、资料、媒体、管理功能的具体业务逻辑。
- 不引入新的外部服务依赖；沿用现有 PostgreSQL 与 Redis。
- 不强制引入移动端应用证明或 mTLS，作为可选增强项保留。
- 不改变默认构建下 `matrix_open` 模式的行为与性能。

---

## 二、总体优化原则

### 2.1 四层隔离模型

```text
客户端 Tjg
  ├─ 启动门禁：仅生产模式检查 Tauri 运行时
  ├─ Rust 侧设备身份：生成/读取本地私钥
  └─ runtimeFetch：按开关决定是否附加 Proof
          │
          ▼
网关 Nginx
  ├─ 默认保持现有配置不变
  └─ app_only 时只允许受控来源；可选客户端证书
          │
          ▼
synapse-rust
  ├─ matrix_open：新中间件不挂载，原路由栈完全不变
  ├─ audit：记录“若启用会被拒绝”的信号，不拦截
  └─ app_only：挂载客户端访问门禁，校验 Proof 与 Token 绑定
          │
          ▼
存储层
  ├─ 现有表不改结构
  ├─ 新增 client_installations
  └─ 新增 token_client_bindings
```

### 2.2 模式设计

| 模式 | 默认 | 行为 | 性能影响 | 用途 |
|---|---|---|---|---|
| `matrix_open` | 是 | 完全保持现有行为；不挂载客户端访问中间件 | 0 | 默认运行、回滚、开发调试 |
| `audit` | 否 | 校验并记录拒绝原因，但不拦截请求 | 仅启用时存在 | 灰度观察、评估客户端覆盖率 |
| `app_only` | 否 | 强制校验客户端 Proof、Token 绑定与允许来源 | 仅启用时存在 | 生产最终态 |

模式在进程启动时读取，不支持热切换；切换模式需要重启服务，以保证中间件挂载与路由栈结构确定、行为可预测。

### 2.3 不变性保障原则

1. **默认不挂载**：`matrix_open` 下不向路由挂载新中间件，不新增请求头处理、不读 body、不访问新表。
2. **只做增量**：数据库只新增表，不修改现有 token 表字段；不改变现有响应结构。
3. **显式开关**：客户端 Proof 默认关闭；开启后才附加新请求头，关闭时请求与现状一致。
4. **业务 Handler 最小触碰**：仅登录、刷新、登出、管理吊销等必须写入绑定的入口增加少量调用；其余 Handler 不改。
5. **可逆配置**：回滚只需把后端切回 `matrix_open`、客户端关闭开关；新增表保留不删，避免数据不可逆。

### 2.4 威胁模型与密钥边界

“前端项目被逆向，也不能拿到后端密钥”不能靠混淆前端代码实现，必须靠密码学边界与密钥不出服务器实现：

| 威胁 | 攻击者能拿到什么 | 设计对策 | 剩余风险 |
|---|---|---|---|
| 逆向 JS bundle / Tauri 包 | 协议格式、API 地址、公开头、客户端自己的设备公钥；**拿不到任何后端私钥/主密钥** | 后端密钥只存在于服务器环境变量、挂载密钥文件或 HSM/KMS；禁止写入前端、镜像与仓库 | 可模仿协议发起注册/登录，但受注册开关、邮箱验证、限流与 `app_only` 约束 |
| 复制 Token 到浏览器/脚本 | access/refresh token 字符串 | `app_only` 下校验设备公钥 Proof 与 token 绑定；无设备私钥无法签名 | Token 若被本机恶意软件连同设备私钥一起窃取，需靠系统密钥库、应用证明/设备吊销兜底 |
| 重放截获请求 | 一次已签名的 Proof 与请求 | `ts` 时间窗 + Redis `SET NX PX` nonce 防重放 + HTTPS | 时钟严重漂移会被拒，需要客户端校时 |
| 拖库/日志泄露 | 数据库内容、日志 | 密码 Argon2；Token 存哈希；邮箱验证 token 存哈希/HMAC；日志脱敏；后端私钥不落库 | 数据库读权限本身仍需最小化 |
| 前端配置误放密钥 | `VITE_*` 变量会被打进前端产物 | 前端只允许公开配置（API 地址、开关）；CI 增加构建产物密钥扫描 | 人为在源码中硬编码密钥需靠评审与扫描拦截 |
| 官方客户端被复制/重打包 | 客户端二进制与协议 | 代码签名/公证、应用证明（Play Integrity / App Attest）、可选 mTLS 设备证书、私有网络 | 纯客户端加固只能提高门槛，不能替代服务端校验 |

**不可协商的约束**：

1. 前端代码、前端产物、`VITE_*` 环境变量中**不得出现**任何后端私钥、共享管理密钥、SMTP 明文口令或 `admin_registration.shared_secret`。
2. 客户端只使用**每个安装实例独立生成的非对称密钥对**：私钥保存在系统安全存储（桌面 keyring、Android Keystore、iOS Keychain），服务端只保存公钥与 `install_id`/`key_id`，用于验签。
3. 服务端签发/验签所需的专用密钥只在服务器侧使用；客户端协议中只需公开信息（如 `key_id`、公钥、协议版本），公开这些信息不构成风险。
4. 若确实需要“官方客户端才可访问”，必须叠加应用证明、mTLS 或网络隔离等**服务端可验证**手段，而不是依赖前端内嵌静态共享密钥。

---

## 三、具体优化项

### 3.1 代码结构优化

| 编号 | 调整点 | 优化理由 | 预期收益 |
|---|---|---|---|
| CS-01 | 新增独立配置模块 `synapse-common/src/config/client_access.rs`，并通过 `config/mod.rs` 聚合；不继续向 `security.rs` 堆字段 | 避免已有配置文件继续膨胀，符合仓库配置分段与文件体积棘轮要求 | 配置职责清晰、启动校验集中、便于单测 |
| CS-02 | 新增 `synapse-web/src/middleware/client_access/` 子模块，按 `mod.rs`、`proof.rs`、`origin.rs`、`nonce.rs`、`binding.rs`、`tests.rs` 拆分 | 单文件控制在合理行数内，避免触发 `file_size_ratchet`；签名、来源、防重放可分别测试 | 可读性、可测性提升，降低合并冲突 |
| CS-03 | 在 `routes/assembly.rs` 通过条件挂载接入门禁：`matrix_open` 不执行 `.layer(...)`；仅 `audit` / `app_only` 挂载 | 保证默认路径路由栈与中间件顺序和现状完全一致；避免 `cors`、`security_headers`、`request_id` 顺序回归 | 默认零行为变化，层顺序回归风险最低 |
| CS-04 | 新增独立存储模型：`client_installations`、`token_client_bindings` 两张表；新建 repository 与迁移文件；不修改现有 token 表 | 减少对既有 token 存储与 SQLx 查询的影响；表可独立清理、独立索引 | 改动面小、迁移可回滚、查询路径可控 |
| CS-05 | 新增 `ClientAccessError` 与统一错误码常量映射，禁止在 handler 内散落字符串错误 | 错误码、HTTP 状态、审计字段统一维护；避免同类拒绝原因漂移 | 客户端处理稳定，排障一致 |
| CS-06 | 管理面新增独立路由模块 `routes/admin/client_installations.rs`，同步登记 route ledger 与 manifest | 遵循仓库路由契约纪律，把设备管理从普通用户接口中隔离 | 管理操作可审计、可测试、契约完整 |
| CS-07 | 后端仅修改认证相关最小入口：登录、注册、刷新、登出、设备吊销；其余业务 handler 保持不动 | 控制改动面，防止业务响应或权限逻辑被意外修改 | 业务回归风险最小，评审范围清晰 |
| CS-08 | 前端新增 Rust 侧 `device_identity` 模块与 Tauri command，JS 侧新增独立 Proof 适配模块；`runtimeFetch` 只保留一个接入点 | 密钥逻辑集中在 Rust，JS 不接触私钥；避免多处业务代码直接拼装签名头 | 安全边界清晰、后续升级协议只改一处 |
| CS-09 | 前端 Proof 采用独立开关，默认关闭；关闭时 `runtimeFetch` 的参数、请求头、重试路径保持原样 | 确保不启用时行为与性能完全一致；支持分阶段推送客户端 | 默认零影响，可灰度开启 |
| CS-10 | 内部联邦、Worker、健康检查使用独立通道与独立豁免标记，不复用客户端 Proof 逻辑 | 联邦只与本项目模块互联，不应被客户端门禁误伤；避免把内部认证耦合进客户端认证 | 边界清晰，内部互联稳定性不受影响 |
| CS-11 | 测试按层拆分：Proof 单测、中间件单测、Token 绑定集成测试、前端 Proof 单测、桌面/移动 E2E | 小粒度测试定位快；同时满足仓库测试覆盖与变更行覆盖率门禁 | 回归定位时间缩短，门禁通过率提高 |
| CS-12 | 新增认证方式单一真源模块：`GET /login`、`GET /register/flows`、`GET /capabilities` 的认证能力声明集中在同一处，删除 `sso_provider_brands` 分支 | 防止“声明了但不可用”的 flows 漂移；认证收敛后只保留本地密码、邮箱、注册与项目内辅助登录 | 认证面可预测，减少测试分叉 |
| CS-13 | 删除 OIDC/SAML/CAS/SSO 模块、配置段、feature 与路由注册；对应存储表先停写、后续版本下线迁移 | 去除未真正落地的外部认证路径、依赖与回调攻击面；避免默认构建携带无用代码 | 代码量与依赖下降，路由契约简化 |
| CS-14 | 后端专用密钥配置独立为 `auth_secrets`（或复用现有配置引用机制），新建密钥解析与校验模块；密钥只从环境变量/挂载文件/HSM/KMS 读取 | 统一密钥来源、`kid` 轮换、启动校验与日志脱敏；与客户端协议模块解耦 | 密钥不落前端、不入库、可轮换、可审计 |
| CS-15 | 超级管理员建号设密能力收口：复用现有 `/_synapse/admin/v1/register`、`PUT /_synapse/admin/v2/users/{user_id}`、`POST /_synapse/admin/v1/users/{user_id}/password`、批量创建接口，不新增重复接口 | 现有接口已覆盖“管理员添加用户和密码”，只需补齐审计与特权校验说明 | 避免接口膨胀与行为不一致 |
| CS-16 | 邮箱认证链路收口：保留 `register`/`account/password`/`account/3pid` 三组邮箱 token 端点与 `smtp` 异步发送链路 | 邮箱是项目唯一外部验证渠道，集中维护 token 生成、HMAC/哈希存储、过期与限流 | 邮箱认证边界清晰、可测试 |

### 3.2 认证方式收敛与删除清单

#### 3.2.1 保留范围

- 本地注册/登录：`POST /_matrix/client/v3/register`、`GET /_matrix/client/v3/register/flows`、`GET/POST /_matrix/client/v3/login`（`m.login.password`）。
- 邮箱认证：`POST /_matrix/client/v3/register/email/requestToken|submitToken`、`POST /_matrix/client/v3/account/password/email/requestToken|submitToken`、`POST /_matrix/client/v3/account/3pid/email/requestToken|submitToken`、UIA `m.login.email.identity`。
- 超级管理员添加用户与密码：`/_synapse/admin/v1/register*`、`PUT /_synapse/admin/v2/users/{user_id}`、`POST /_synapse/admin/v1/users/{user_id}/password`、`POST /_synapse/admin/v1/users/batch`。
- 会话与安全：refresh、logout、管理端吊销设备/安装实例、密码策略、登录失败锁定、管理员 MFA 既有能力。
- 默认关闭/内部能力：访客注册（`allow_guest_registration=false`）、应用服务登录（仅在确认内部模块依赖后保留）、QR 扫码登录令牌（作为项目自身辅助登录，若 Tjg 不使用则后续下线）。

#### 3.2.2 删除范围

| 层面 | 删除对象 | 说明 |
|---|---|---|
| 路由/处理器 | `synapse-web/src/routes/oidc/`、`synapse-web/src/routes/cas/`、`synapse-web/src/routes/saml.rs`、`synapse-web/src/routes/saml_admin.rs`、OIDC discovery 对应分支 | 删除后对应 `/_matrix/client/v3/login/sso/*`、`/_matrix/client/v3/login/saml/*`、`/_matrix/client/v3/logout/saml*`、`/_synapse/cas/*`、OIDC provider/discovery 路由不再注册 |
| 登录声明与回退页 | `GET /login` 中 `m.login.sso`、`m.login.cas`、`m.login.oidc`；`GET /capabilities` 中 `m.sso.providers`；`fallback_pages.rs` 的 SSO/CAS 页面分支 | 登录页只展示本地密码与项目内辅助登录；`app_only` 下不回退到任何浏览器 SSO 页面 |
| 服务/依赖 | `oidc_service`、`oidc_session_service`、`cas_service`、`saml_service` 及其依赖特性（`xml-sec`、`flate2`、`x509-cert`、`rsa` 等按实际引用清理） | 先确认无其他模块复用后删除；依赖变更按仓库依赖策略与 `deny.toml` 门禁执行 |
| 配置 | `oidc`、`builtin_oidc`、`saml`、`cas` 配置段与模板示例 | 检测到旧段时启动明确报错并提示已移除，不静默忽略 |
| 编译特性 | `saml-sso`、`cas-sso`、`builtin-oidc` 及其在 `all-extensions`、部署脚本、CI、覆盖率脚本中的引用 | 同步更新 `Cargo.toml`、`docker/deploy/deploy.sh`、`.github/workflows/*`、`scripts/ci/*` |
| 路由契约/文档 | `ROUTE_CONTRACT.md`、route ledger/golden/sidecar、`derived_route_table*`、`docs/sdk/authentication.md`、`docs/sdk/discovery.md` | 通过仓库生成脚本重新生成并跑契约链校验，不手改生成物 |
| 测试/夹具 | SAML/CAS/OIDC 单测、集成测试（含 `api_saml_routes_tests`）、仅在旧特性下运行的车道与 fixture | 删除或迁移为“旧端点不存在/不公布”的负向回归测试 |

#### 3.2.3 删除后的安全收益

- 去掉外部 IdP 回调、SAML 断言解析、CAS 票据校验、OIDC token 交换等未经产品实际使用的高风险面；
- 去掉浏览器重定向与 HTML 回退页，减少开放重定向、钓鱼落脚点与跨站会话风险；
- 去掉较少使用的依赖（XML 签名、证书解析、RSA 等），降低供应链与编译体积；
- 登录方式唯一且可控，便于统一实施 Proof 绑定、限流、审计与强制邮箱验证。

### 3.3 协议与存储优化

#### 3.3.1 简化请求 Proof 协议

为独立项目设计版本化精简协议 `TJG-Client-Proof v1`，不再引入标准 DPoP/JWT 规范负担：

请求头：

```http
Authorization: Bearer <access_token>
X-Tjg-Proof-Version: 1
X-Tjg-Install-Id: <install_id>
X-Tjg-Key-Id: <key_id>
X-Tjg-Timestamp: <unix_ms>
X-Tjg-Nonce: <base64url 16 bytes random>
X-Tjg-Token-Hash: <sha256 hex，refresh 请求必填>
X-Tjg-Public-Key: <base64url JSON JWK，仅登录/注册首次绑定必填>
X-Tjg-Proof: <v1.<payload>.<signature>>
```

Proof 载荷字段：

```json
{
  "install_id": "设备安装 ID",
  "key_id": "公钥指纹",
  "ts": 1790000000000,
  "nonce": "base64url 随机值",
  "method": "POST",
  "path": "/_matrix/client/v3/sync?timeout=30000",
  "token_hash": "sha256 hex 或 anonymous"
}
```

签名原文（UTF-8，换行分隔）：

```text
v1
<install_id>
<key_id>
<ts>
<nonce>
<METHOD>
<PATH_WITH_QUERY>
<TOKEN_HASH>
```

- 签名算法：默认 `ES256`（P-256 ECDSA，签名编码为固定 64 字节 `r || s`，即 JWS 风格固定长度编码）；兼容平台可使用 `EdDSA`，但首版客户端统一使用 P-256，便于接入 Android Keystore / iOS Secure Enclave。
- 公钥指纹 `key_id`：对公钥 JWK 的规范化 JSON 计算 SHA-256，取前 16 字节的 base64url。
- 普通已认证请求：`TOKEN_HASH = sha256(access_token 原始字符串)` 的小写十六进制。
- 登录/注册：`TOKEN_HASH = anonymous`，首次登录通过 `X-Tjg-Public-Key` 提交公钥。
- 刷新：`TOKEN_HASH = sha256(refresh_token 原始字符串)`，同时放在 `X-Tjg-Token-Hash` 头；刷新 Handler 校验请求体中的 refresh token 哈希与之一致。
- 不绑定请求体哈希：大文件上传与流式接口无需读取或缓存 body，避免性能与内存退化；传输完整性由 HTTPS 保证，重复请求由 nonce + 时间窗拦截。后续如有个别高风险接口需要 body 绑定，再以协议版本升级形式单独扩展。

#### 3.3.2 服务端校验流程

1. `matrix_open`：不进入本流程。
2. `audit` / `app_only`：
   - 检查 `Origin`（存在时）是否在允许列表；
   - 检查协议版本与必需请求头；
   - 检查 `ts` 在允许时钟偏差内（默认 60 秒）；
   - 检查 `nonce` 未使用：Redis `SET client_proof:{key_id}:{nonce} 1 NX PX <ttl>`，单条命令完成防重放；
   - 查询设备公钥与状态：先查进程内缓存，未命中再查 `client_installations`；不存在或已吊销即拒绝；
   - 校验 `key_id` 与公钥一致、签名正确；
   - 有 access token 时，校验 token 哈希在 `token_client_bindings` 中且 `key_id`、`install_id` 一致；
   - `app_only` 拒绝，`audit` 只记录拒绝原因与统计指标并继续放行；
   - 校验成功后把轻量上下文放入 request extensions，供后续认证中间件复用，避免重复校验。

#### 3.3.3 Token 绑定写入时机

| 场景 | 写入/校验动作 |
|---|---|
| 注册成功 | 绑定新签发 access/refresh token 与 `install_id`、`key_id` |
| 登录成功 | upsert `client_installations`，写入 token 绑定 |
| 刷新成功 | 新 access/refresh token 延续原 `install_id`、`key_id` 绑定；旧 token 照旧失效 |
| 登出 | 沿用现有 token 清理逻辑，同时清理对应绑定记录 |
| 设备吊销 | 标记 `client_installations.status = revoked`，删除该 install 的绑定；后续请求拒绝 |
| 旧 Token 迁移 | `audit` 阶段只记录未绑定；切 `app_only` 前要求重新登录或允许一次绑定过渡期 |

#### 3.3.4 存储表设计

```sql
CREATE TABLE client_installations (
    install_id      TEXT PRIMARY KEY,
    user_id         TEXT NOT NULL,
    platform        TEXT NOT NULL,
    app_version     TEXT NOT NULL,
    key_id          TEXT NOT NULL UNIQUE,
    public_key_jwk  TEXT NOT NULL,
    algorithm       TEXT NOT NULL DEFAULT 'ES256',
    status          TEXT NOT NULL DEFAULT 'active',
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_seen_at    TIMESTAMPTZ NULL,
    revoked_at      TIMESTAMPTZ NULL,
    revoke_reason   TEXT NULL
);

CREATE TABLE token_client_bindings (
    token_hash  TEXT PRIMARY KEY,
    install_id  TEXT NOT NULL,
    key_id      TEXT NOT NULL,
    token_kind  TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_client_installations_user_id ON client_installations(user_id);
CREATE INDEX idx_client_installations_status ON client_installations(status);
CREATE INDEX idx_token_client_bindings_install_id ON token_client_bindings(install_id);
```

优化说明：

- 不修改现有 token 表，避免触碰现有查询与 SQLx 缓存行为；
- `token_hash` 主键查询是 O(1)，配合进程内短缓存减少数据库压力；
- `install_id` 索引支持快速吊销并批量清理绑定；
- 失效 token 的绑定由后台清理任务异步清扫，不阻塞主请求路径。

### 3.4 后端专用密钥与密钥生命周期设计

#### 3.4.1 密钥清单

| 密钥 | 用途 | 存放位置 | 是否可下发前端 | 轮换策略 |
|---|---|---|---|---|
| `auth_secrets.token_signing.<kid>` | 服务端签发/校验项目内短期会话或设备绑定票据的私钥（ES256/EdDSA） | 环境变量、`/run/secrets/*` 挂载文件或 HSM/KMS | **禁止**；公钥也无需下发 | 双 key 过渡：新 `kid` 启用 → 旧 token 过期 → 移除旧 key |
| `auth_secrets.email_token_hmac.<kid>` | 对邮箱验证 token 计算 HMAC 后再入库/校验 | 仅服务器侧 | **禁止** | 同上；轮换后旧未过期 token 允许在宽限期内用旧 key 校验 |
| `auth_secrets.password_pepper.<kid>`（可选） | 密码 Argon2 前的服务端 pepper，防止仅凭数据库哈希离线破解 | 仅服务器侧 | **禁止** | 默认不启用；启用时记录 `pepper_kid`，登录成功时按旧 key 校验并平滑升级 |
| `admin_registration.shared_secret` | 现有 `/_synapse/admin/v1/register` 的 HMAC-SHA256 共享密钥（`synapse-common/src/config/security.rs:385-453`） | secret 文件/环境变量，仅服务器侧 | **禁止** | 双 secret 宽限期校验后切换；禁用本地默认值 |
| `security.admin_mfa_shared_secret` | 现有管理员 MFA 共享密钥 | 仅服务器侧 | **禁止** | 与上同 |
| `smtp.password` | 邮件发送凭据（`docker/config/homeserver.yaml:198-213`） | 仅服务器侧 `.env`/secret 文件 | **禁止** | 在邮件服务商侧轮换并同步部署 |
| `federation.signing_key` | 联邦事件签名密钥（现有 `server.signing_key_path`） | 服务器文件/密钥管理 | **禁止** | 既有联邦密钥轮换流程，**不复用**于客户端认证 |
| 客户端每安装实例密钥对 | `Tjg` 设备 Proof 的签名私钥 | 客户端系统安全存储；服务端只存公钥 | 私钥不离开设备；公钥可上传 | 每次安装独立；丢失/换机重新生成并重新登录 |

> 关键原则：**客户端永不持有“后端密钥”**。客户端只持有每安装实例自己的非对称私钥；服务端验证其公钥签名，并用自己的私钥签发/校验会话票据。即使前端被完全逆向，攻击者最多拿到协议与公开信息，不能伪造后端签名、不能生成有效管理员共享密钥、不能直接解密邮箱/密码相关密钥。

#### 3.4.2 密钥来源与启动校验

- 统一支持 `env:`、`file:` 与现有 `${VAR}` 插值；生产环境推荐 `file:/run/secrets/<name>`（权限 `0600`，属主为服务用户），更高安全等级使用 HSM/KMS。
- 启动时校验：必填项缺失、长度不足（对称密钥至少 32 字节）、私钥格式非法、`active_kid` 不存在、重复 `kid` 时**拒绝启动**并给出明确错误；生产环境拒绝示例默认值。
- 进程内只保存解析后的密钥句柄，按 `kid` 缓存；热路径不读磁盘、不访问 KMS（密钥加载一次，轮换通过重启或显式重载）。
- `Debug`/配置转储/日志一律脱敏：只打印 `kid`、算法与来源（`file`/`env`/`HSM`），绝不打印密钥内容、SMTP 口令或共享密钥；`/metrics` 不暴露密钥信息。
- 配置文件模板与仓库只保留占位符（如 `${AUTH_EMAIL_TOKEN_HMAC_2026_12}`、`file:/run/secrets/...`），禁止真实值进入 Git、镜像层、测试夹具或 CI 日志。

#### 3.4.3 密钥使用与轮换流程

1. **正常轮换**：为同一用途新增 `kid` 并设为 `active_kid`，旧 key 保留为验证 key → 重启/重载生效 → 等待旧票据/邮箱 token 过期 → 移除旧 key。整个过程中旧会话不被误伤，且可随时回退 `active_kid`。
2. **应急轮换**：怀疑密钥泄露时立即生成新 `kid`，吊销旧 `kid` 签发的会话与绑定（删除对应 token 绑定、清空设备缓存、必要时全局强制重新登录），并保留审计记录。
3. **密钥隔离**：令牌签名、邮箱 HMAC、密码 pepper、管理员共享密钥、SMTP、联邦签名分别独立，禁止一处泄露扩散到全部能力。
4. **审计**：登录、刷新、管理建号、设备吊销、密钥 `kid` 变更记录结构化审计日志，日志字段包含 `request_id`、`user_id`、`install_id`、`kid`，不包含密钥明文与明文 Token。

#### 3.4.4 客户端侧边界

- `Tjg` 只保存每安装实例私钥与公开的 `install_id`/`key_id`；JS 层拿不到私钥，只调用 Rust 命令获取签名结果。
- 前端只允许公开配置：API 基址、`VITE_CLIENT_PROOF_MODE`；禁止任何 `VITE_*_SECRET`、固定共享密钥或管理员密钥。
- 正式包开启代码签名/公证；高风险场景叠加 Play Integrity / App Attest 或 mTLS 客户端证书，实现对“被复制/重打包的官方客户端”的服务端识别。
- 前端构建流水线增加产物检查：扫描构建目录中是否出现私钥头、`shared_secret`、`password` 等敏感模式，发现即阻断发布。

### 3.5 性能效率优化

| 编号 | 调整点 | 优化理由 | 预期收益 |
|---|---|---|---|
| PE-01 | `matrix_open` 不挂载中间件 | 完全避免默认模式下额外的 Header 解析、分配与异步调用 | 默认请求延迟、吞吐与原行为一致 |
| PE-02 | 启用模式下不读取请求 body，协议 v1 不计算 body 哈希 | 避免为大文件上传、流式响应引入缓冲和内存峰值 | 大请求性能稳定，无 OOM 风险 |
| PE-03 | 非对称验签采用 P-256 固定长度签名，验签路径轻量；使用已有 `ring` 生态能力，避免引入重量级运行时 | 降低依赖体积和验签 CPU 开销 | 启动更快、单请求开销更低 |
| PE-04 | 设备公钥与状态使用进程内 LRU 缓存 + 短 TTL，吊销时通过版本号或 Redis 广播失效 | 避免每请求访问 PostgreSQL；吊销后仍能及时拒绝 | 热路径无数据库查询 |
| PE-05 | nonce 防重放用 Redis 单条 `SET NX PX` | 将“读-判断-写”合并为一次网络往返，避免并发竞争 | 降低延迟与异常重试 |
| PE-06 | `last_seen_at` 异步节流更新，例如每 5 分钟或每 N 次请求批量更新 | 避免每个请求都写数据库；写入不阻塞响应 | 写放大显著降低 |
| PE-07 | access token 绑定校验结果缓存到现有 token 校验缓存旁，带短 TTL 与吊销失效 | 避免同一请求重复查询 token 与绑定关系 | 每次请求查询次数固定且最小 |
| PE-08 | 前端 Rust 侧常驻设备身份句柄与已加载签名密钥，不每次请求访问系统钥匙库；JS 不重复读取身份 | 系统密钥库读取延迟高；每请求读取会成为 UI 卡顿源 | 请求签名开销稳定且低 |
| PE-09 | 前端 Proof 适配层默认关闭；开启时只附加一次 Header，不改变原有重试、超时、TLS 校验与请求序列化 | 避免额外链路改动；保持现有重试语义 | 不启用时零开销；启用后行为可控 |
| PE-10 | 客户端重试必须重新生成 `nonce` 与 `ts`；仅增加必要的一次错误分类处理，不改变成功路径 | 防止重试触发服务端防重放；避免重试风暴 | 提升可靠性同时不放大流量 |
| PE-11 | 审计日志按事件采样/汇总，拒绝统计走指标而非每请求写库 | 避免审计写库成为热路径瓶颈 | 可观测性与性能兼顾 |
| PE-12 | 删除 OIDC/SAML/CAS/SSO 路由与服务后，默认构建不再携带对应依赖与中间件（CAS 配置检查中间件等） | 减少编译单元、路由匹配分支与无谓中间件层 | 启动更快、默认请求路径更短 |
| PE-13 | 后端专用密钥启动时一次性加载并按 `kid` 缓存，请求路径只做内存查找；密钥文件不在热路径读取 | 避免每请求磁盘/KMS 访问；轮换与吊销通过重启或显式重载生效 | 请求延迟稳定，密钥轮换可控 |
| PE-14 | 邮箱验证 token 采用 HMAC/哈希校验，避免额外 CPU 重哈希与明文回落；沿用现有异步 `SendEmail` 队列 | 邮箱链路不阻塞请求线程；数据库泄露不可直接兑换 token | 邮箱认证延迟稳定、存储更安全 |

### 3.6 可维护性优化

| 编号 | 调整点 | 优化理由 | 预期收益 |
|---|---|---|---|
| MT-01 | 单一配置入口 `client_access.mode`，校验非法组合（如 `app_only` 未开启 proof、允许来源含通配符等） | 避免配置分散、错误组合运行到线上才暴露 | 配置可预测、启动即失败 |
| MT-02 | 协议版本化 `v1`，签名原文与测试向量写成独立契约文档与固定 fixture | 避免前后端对换行、字段顺序、哈希编码理解不一致 | 协议可验证、升级可控 |
| MT-03 | 统一错误码与响应结构，登记到 SDK 错误契约文档 | 客户端可按错误码做重试、清理 Token、提示升级 | 跨端排障一致 |
| MT-04 | 新增指标：拒绝原因计数、验签耗时、活跃安装数；日志统一带 `request_id`、`install_id`、`reason` | 无日志时无法定位“这是浏览器还是老客户端” | 可观测、可审计、可灰度判断 |
| MT-05 | 移除不再需要的上游兼容设计：Element Web、第三方 Web 客户端、浏览器 SSO/CAS/OIDC 流程、外部发现协议适配等不再纳入目标范围 | 独立项目无需为外部生态维护兼容分支 | 减少代码路径、测试矩阵与文档负担 |
| MT-06 | 内部联邦与 Worker 认证保持独立配置，不依赖客户端 Proof；文档明确内部模块白名单 | 避免把内部通信与用户客户端认证绑定，防止误拦截 | 维护边界清晰，联邦稳定 |
| MT-07 | 实施阶段同步更新 `ROUTE_CONTRACT.md`、route ledger、SDK 错误文档、接口契约与测试清单 | 仓库存在路由契约、文档度量与行号引用门禁 | 避免实现阶段被门禁阻断 |
| MT-08 | 默认模式与启用模式分别维护验收用例：默认模式验证“原行为不变”，启用模式验证“拒绝策略生效” | 防止“安全功能上线导致原功能回归” | 回归与安全目标可同时证明 |
| MT-09 | 配置与协议不依赖上游版本号与外部规范更新；本项目内部可独立演进 | 降低外部变更带来的维护成本 | 长期维护成本可控 |
| MT-10 | 认证方式清单写入本文档与 `docs/sdk/authentication.md`，删除 OIDC/SAML/CAS/SSO 同步更新 `ROUTE_CONTRACT.md`、route ledger、feature matrix、部署脚本与 CI | 避免文档/契约宣传已删除能力，触发门禁漂移 | 文档与代码一致，认证面可追溯 |
| MT-11 | 新增密钥运维手册：密钥生成、存放、`kid` 轮换、应急吊销、日志脱敏与审计字段 | 密钥管理是长期运维动作，不能靠口头约定 | 轮换可执行、泄露可止损 |
| MT-12 | CI 增加前端产物密钥扫描与配置检查（禁止 `VITE_*SECRET*`、私钥头、共享密钥进入构建产物） | 防止未来改动把后端密钥误放进前端 | 防逆向边界可持续保持 |
| MT-13 | 认证能力统一声明、统一错误码、统一限流与审计；默认构建验证“行为不变”，收敛后验证“旧认证端点不存在且不公布” | 既有行为不回归，同时证明删除动作生效 | 认证面长期稳定、可回归验证 |

### 3.7 前端 `Tjg` 侧具体优化

| 项目 | 优化后做法 | 说明 |
|---|---|---|
| 设备身份 | `src-tauri/src/utils/device_identity.rs` 负责生成/加载 P-256 密钥、`install_id`、`key_id`；`command/device_identity_command.rs` 暴露查询与签名命令 | 私钥只存在 Rust 侧与系统安全存储，不返回给 JS |
| 密钥存储 | 复用现有安全存储能力：桌面 `keyring`，移动沿用 Android Keystore / iOS Keychain 实现；失败时仅在 `app_only` 模式拒绝启动 | 不新建明文存储方案，不降级到 localStorage |
| 请求签名 | 新增 `src/services/matrix/network/clientAuthProof.ts`，由 `runtimeFetch` 单一位置调用 Rust 命令并注入 Proof 头 | 业务层无感知；关闭开关时不注入、不调用 |
| 开关控制 | 配置 `VITE_CLIENT_PROOF_MODE=off/audit/enforce`，默认 `off`；`off` 时完全沿用现有代码路径 | 与后端 `matrix_open` 对齐，支持分阶段发布 |
| 登录绑定 | 登录、注册请求附带公钥与 Proof；成功后服务端返回绑定 token | 不改变登录接口 JSON 响应结构，仅增加可选请求头 |
| 刷新/登出 | 刷新带 refresh token 哈希 Proof；登出沿用现有请求并验证绑定 | 不改变客户端会话状态机 |
| 启动门禁 | `src/bootstrap/clientProofGate.ts` 在生产 `enforce` 且 `!hasTauriRuntime()` 时渲染不支持页面并停止初始化 | 阻止误把 Web 构建产物当正式客户端使用 |
| 浏览器 fallback | 生产构建 `enforce` 下禁止回退到浏览器 `fetch`；开发/E2E 仅在显式测试模式允许 | 保持调试能力，同时收紧正式包 |
| E2E 隔离 | 浏览器 Playwright 的 Tauri shim 仅在测试环境注入，生产构建不引入 | 防止测试后门进入正式包 |
| 前端密钥边界 | 前端只使用公开配置与公开标识；不包含任何后端密钥/共享密钥；构建产物接入敏感模式扫描 | 保证逆向只能得到公开信息 |
| 最小侵入 | 不改现有 Token 存储、SQLite 会话、请求重试与日志逻辑；只增加 Proof 头与错误分支 | 保障原功能行为一致 |

### 3.8 后端 `synapse-rust` 侧具体优化

| 项目 | 优化后做法 | 说明 |
|---|---|---|
| 配置 | 新增 `client_access` 配置段（默认 `mode: matrix_open`）与 `auth_secrets` 密钥引用段 | 不改动现有 `cors.allowed_origins` 默认语义 |
| 路由挂载 | `assembly.rs` 仅在 `mode != matrix_open` 时挂载 `client_access_middleware` | 默认不增加任何中间件层 |
| 中间件 | 新增独立模块，校验来源、Proof、nonce、设备状态、Token 绑定 | 与现有 `auth`、`csrf`、`rate_limit` 解耦 |
| 存储 | 新增迁移与 repository；不改现有 token 表 | SQLx 离线查询缓存只新增查询，不替换旧查询 |
| 登录/刷新 | 在认证服务签发 token 后写入绑定；刷新沿用原 `install_id` / `key_id` | 不改现有 token 内容与返回 JSON |
| 管理接口 | 新增安装列表、吊销接口；沿用现有管理员鉴权与审计 | 不使用普通用户 API 挂载 |
| 认证方式 | 删除 OIDC/SAML/CAS/SSO 路由、配置、feature、flows 与回退页；仅保留本地注册/登录、邮箱认证、管理员建号设密与项目内辅助登录 | 默认构建与 `all-extensions` 的登录声明收敛 |
| 管理员建号 | 复用 `/_synapse/admin/v1/register`、`PUT /_synapse/admin/v2/users/{user_id}`、`POST /_synapse/admin/v1/users/{user_id}/password`、批量创建接口 | 不新增重复接口；保留 super admin 特权校验与审计 |
| 密钥管理 | 启动加载 `auth_secrets`（`env:`/`file:`/HSM/KMS），按 `kid` 缓存、脱敏日志、生产拒绝默认值、支持轮换 | 后端私钥不落库、不入镜像、不下发前端 |
| Web 入口 | `app_only` 时关闭登录/注册 HTML 回退页、任何浏览器 SSO 跳转与根静态入口；删除 SSO/CAS 回退页模板 | `matrix_open` 下仅保持已保留能力 |
| 内部联邦 | `/_matrix/federation/*`、`/_matrix/key/*`、内部 Worker 路径按白名单豁免客户端 Proof | 仅本项目内部模块使用；外部访问由网络策略阻断 |

### 3.9 优化项汇总（按维度）

| 维度 | 主要编号 | 核心变化 |
|---|---|---|
| 代码结构 | CS-01 ~ CS-16 | 配置、中间件、存储、错误、管理面、认证收敛、密钥模块、测试全部模块化；默认不挂载；删除 OIDC/SAML/CAS/SSO |
| 性能效率 | PE-01 ~ PE-14 | 默认零开销；不读 body；缓存与单命令防重放；异步节流写库；密钥启动加载缓存；删除冗余认证链路 |
| 可维护性 | MT-01 ~ MT-13 | 单配置入口、版本化协议、错误码/指标统一、去上游兼容负担、密钥运维手册、契约同步、产物密钥扫描 |

---

## 四、功能验证结果

### 4.1 本次文档变更的影响范围确认

本节记录的是方案文档阶段的原始验证结果；2026-12-27 实施阶段已按本方案落地后端与客户端改造（详见 4.4）。默认 `matrix_open` 模式不挂载新中间件、不改变现有请求路径与响应，认证方式删除、`auth_secrets` 配置校验与管理员建号收口均已执行。

### 4.2 实际执行的回归验证

| 验证项 | 命令 | 结果 |
|---|---|---|
| 仓库主门禁 | `bash scripts/quality/preflight.sh` | 通过（退出码 0）；文档拼写、Markdown 规范、文档行号引用、路由契约、clippy（受影响 crate）等快档检查全部通过 |
| CORS 与来源安全单元测试 | `cargo test -p synapse-web --lib cors` | 通过：11 passed，0 failed |
| 认证与安全相关集成测试 | 定向执行 8 条用例，覆盖 `api_auth_routes_tests`、`api_security_headers_tests`、`api_profile_tests`、`api_security_vuln_fix_tests` | 最终通过：8 passed，0 failed；首次并发运行时 5 条因测试模板 schema 克隆缺少 `event_search` 触发基础设施失败，串行 `-j 1` 重跑全部通过 |
| 前端运行时适配专项测试 | `pnpm vitest run src/services/matrix/network/__tests__/runtimeFetch.test.ts src/utils/__tests__/AppHarness.test.ts` | 通过：2 个测试文件，42 passed |
| 工作区变更核对 | `git diff --stat` / `git status -sb` | 方案文档阶段仅本说明文档与 `.aspell.ignore.txt` 变更；实施阶段业务代码、配置与客户端改动见 4.4 |

说明：上述结果属于方案文档阶段的基线验证（按“主门禁 + 相关专项测试”范围执行，TESTING.md 中约 90 分钟的全量集成套件当时未运行）。实施阶段已另行完成客户端访问中间件、认证收敛与客户端 Proof 的代码落地和专项验证，记录见 4.4。

集成测试定向执行的用例：

- `api_auth_routes_tests::test_register_and_login_routes_work_across_r0_and_v3`
- `api_auth_routes_tests::test_auth_router_preserves_qr_and_refresh_boundaries`
- `api_security_headers_tests::test_security_header_full_set`
- `api_security_headers_tests::test_security_header_referrer_policy`
- `api_security_headers_tests::test_security_header_x_content_type_options_nosniff`
- `api_profile_tests::test_private_profile_subfields_follow_profile_visibility`
- `api_security_vuln_fix_tests::regression_protected_route_still_requires_auth`
- `api_security_vuln_fix_tests::regression_public_route_still_accessible`

### 4.3 后续实施阶段的功能验证矩阵

| 场景 | 预期结果 |
|---|---|
| `matrix_open` 下所有现有 API 请求 | 请求头、响应 JSON、状态码、CORS 行为与当前一致；不新增数据库访问 |
| `matrix_open` 下 Element Web / 浏览器开发模式 | 保持现有可用行为，不被新逻辑拦截 |
| `audit` 下无 Proof 请求 | 正常通过，同时记录拒绝原因指标与日志 |
| `app_only` 下无 Proof 请求 | 返回 `M_CLIENT_PROOF_REQUIRED` 或统一 403/401 |
| `app_only` 下普通浏览器 Origin 请求 | 返回 `M_CLIENT_FORBIDDEN`，不返回允许跨域头 |
| `app_only` 下复制 Token 的脚本请求 | 签名校验失败，返回 403 |
| 错误 method/path/token 的 Proof | 签名校验失败 |
| 过期时间戳 / 过期 nonce | 校验失败 |
| 相同 nonce 重放 | 第二次请求被拒绝 |
| 已吊销 `install_id` | 后续请求全部拒绝 |
| refresh token 绑定 | 刷新后继续绑定原设备，不丢失 |
| 官方桌面端与移动端 | 登录、刷新、同步、消息、资料、媒体、管理功能正常 |
| 大文件上传 | 不因 Proof 校验引入 body 缓冲，成功且性能无明显退化 |
| 内部联邦 / Worker 通信 | 不受客户端 Proof 影响，内部链路正常 |
| 本地注册与登录 | 用户名 + 密码注册（含邮箱验证）与登录正常；默认 `matrix_open` 行为不变 |
| 邮箱认证 | 注册验证、找回密码、绑定邮箱的 `requestToken` / `submitToken` 正常；未启用 SMTP 时明确报错，不静默成功 |
| 超级管理员建号设密 | 管理员通过 `PUT /_synapse/admin/v2/users/{user_id}` 或管理员注册接口创建用户并设置密码后，新用户可正常登录；非管理员/super admin 校验生效 |
| OIDC/SAML/CAS/SSO 删除后 | `/login` flows 不含 `m.login.sso`/`m.login.cas`/`m.login.oidc`；`/capabilities` 不含 `m.sso.providers`；旧路由返回 404（而非 403/500） |
| 前端逆向与密钥边界 | 前端产物与 `VITE_*` 中无后端私钥、共享管理密钥、SMTP 口令；仅含公开配置与客户端公钥标识 |
| 密钥启动校验 | 缺失/过短/默认密钥在生产环境启动失败；日志与配置转储不出现密钥明文 |
| 密钥轮换 | 新增 `kid` 并切换 `active_kid` 后新会话使用新密钥，旧会话在过期前仍可校验；应急轮换后旧会话失效 |

### 4.4 实施阶段落地记录（2026-12-27）

| 范围 | 已落地内容 |
|---|---|
| 后端配置与密钥 | 新增 `client_access`（默认 `mode: matrix_open`，`audit`/`app_only` 显式开启）与 `auth_secrets`（`env:`/`file:` 引用、`active_kid`/`keys`、启动校验、Debug 脱敏）；旧 `oidc`/`saml`/`cas`/`mas` 配置检测后明确报错；`require_mtls=true` 由可信网关（`mtls_trusted_proxies`）透传客户端证书头实现（启动校验要求代理列表非空，且 `mtls_allowed_cert_sha256` 白名单非空或显式 `mtls_trust_gateway_chain_validation=true`），`require_attestation=true` 支持可插拔 HTTP 验证服务 |
| 密钥运行时接入 | `synapse_common::auth_secrets_runtime` 启动时由服务容器解析并发布密钥环：`email_token_hmac` 生成 `v1:<kid>:` 标签哈希、校验兼容旧无前缀哈希并按候选 kid 查询；`password_pepper` 启用后哈希带 `$tjg-pepper-v1$<kid>$` 前缀，登录按 kid 验证、未知 kid fail-closed、旧哈希在登录成功后自动 rehash 迁移；`auth_secrets.smtp_password` 加载时解析并覆盖 `smtp.password`，主进程与邮件 worker 共用同一口令来源 |
| 可观测性 | 新增 `client_access_rejections_total{mode,reason}`、`client_access_proof_verification_duration_ms`、`client_access_active_installations`（仅在访问控制启用时周期性刷新，默认 `matrix_open` 不查询新表）；拒绝日志统一携带 `request_id`、`mode`、`install_id`、`reason`、`method`、`path` |
| P0 修复（token_signing / 应急轮换 / 绑定清理） | 接入 `auth_secrets.token_signing` 运行时：配置后 access token 由 `active_kid` 私钥以 ES256/EdDSA 签发 JWT（未配置沿用 HS256），校验接受密钥环内任意 `kid`（正常轮换旧会话不失效，移除旧 `kid` 后立即校验失败），`db_metadata` 记录并核对 `auth_secrets.token_signing.active_kid`；启动时若发现记录的旧 `active_kid` 已从密钥环移除，判定为应急轮换并在事务内删除全部 `token_client_bindings`、`access_tokens` 并吊销全部 `refresh_tokens`（`revoked_reason='token_signing_emergency_rotation'`），提交后清理绑定/安装/吊销缓存、写入 `user:logout_all:*` 标记并记录 `security_audit` 审计事件；`token_client_bindings` 新增 `signing_kid` 与 `token_store_hash`，仅 `client_access` 非 `matrix_open` 时每小时清理已过期/已吊销/不存在 token 的绑定（历史空哈希行按 7 天宽限）；新增存储层集成测试覆盖首次记录、正常/应急轮换、幂等与绑定清理 |
| 后端门禁 | 仅 `mode != matrix_open` 时挂载客户端访问中间件；`app_only` 校验 Origin 白名单、TJG-Client-Proof v1 ES256 验签、时间窗、Redis nonce 防重放、设备吊销状态与 Token 绑定，并关闭浏览器回退页/静态登录入口；`matrix_open` 不挂载中间件 |
| 复审加固（2026-12-27） | 应用证明摘要纳入 Proof 签名原文第 9 行（未携带保持 8 行 v1 兼容）；验证移到 Proof 验签与 nonce 防重放之后并使用已验签身份；验证器支持 Bearer Token SecretRef、64 KiB 响应上限、过期字段校验、短期结果缓存与上下文（nonce/timestamp/method/path）绑定；`attestation_verification_url` 校验合法 URL、非 loopback 强制 HTTPS、禁止凭据；mTLS 白名单为空时必须显式确认网关链校验，并新增多级代理链校验（`mtls_trusted_proxy_hops` / `mtls_proxy_chain_header` / 可选 XFCC `By` 白名单）；清理 `auth_metadata` 遗留测试期望；拆分接近上限的测试文件；新增轮换/清理/证明验证指标与告警；补充登录失败审计与集成测试覆盖验签顺序、重放与缓存命中；Tjg 客户端 attestation 采集已补齐（Android Play Integrity / iOS DeviceCheck，桌面端降级 8 行兼容） |
| 后端存储与管理 | 迁移新增 `client_installations` 与 `token_client_bindings`；登录/注册/刷新写入绑定，刷新沿用原设备身份；新增 `GET /_synapse/admin/v1/client_installations` 与 `DELETE /_synapse/admin/v1/client_installations/{install_id}`（管理员鉴权 + 审计） |
| 认证方式收敛 | 删除 OIDC/SAML/CAS/SSO 路由、服务、配置、编译特性、发现字段、HTML 回退页、测试与文档引用；保留本地注册/登录、邮箱认证、管理员建号设密、QR 登录、应用服务内部通道；访客注册默认关闭 |
| 客户端（Tjg） | Rust 侧 `utils/device_identity.rs` + `command/device_identity_command.rs` 生成/持久化每安装 P-256 私钥并提供 `get_client_device_identity` / `sign_client_proof`（私钥不返回 JS）；前端 `services/matrix/network/clientAuthProof.ts` 在 `runtimeFetch` 单点注入 Proof 与平台/版本头，`VITE_CLIENT_PROOF_MODE=off/audit/enforce` 默认 `off`（`build/validateEnv.mjs` 校验取值），生产 `enforce` 禁止浏览器回退与非 Tauri 启动（`bootstrap/clientProofGate.ts`）；`M_CLIENT_*` 错误码已接入 `matrixErrorTranslator` / `errorCodeMaps` / `sessionInvalidNotifier`（重签重试一次、吊销或绑定不匹配触发统一登出）与中英文 i18n；构建产物密钥扫描（Tjg `build/buildSecretScan.mjs` + `check-build-secrets.mjs` CLI）接入 Vite `closeBundle` 与 CI（quality-gate / release），`validateEnv` 与扫描脚本共享禁用的 `VITE_*` 敏感键集合，产物扫描私钥头、后端密钥字段与高置信 `password` 字面量 |
| 本地验证 | 快档与慢档门禁通过；客户端访问集成测试共 11 条全部通过：基础 `tests/integration/api_client_access_tests.rs` 4 条 + 加固 `tests/integration/api_client_access_hardening_tests.rs` 7 条。基础 4 条覆盖 `matrix_open` 历史路由不变、`audit` 无 Proof 放行且保留浏览器回退页、`app_only` 全流程（注册/登录写入绑定、刷新沿用原设备并重绑、管理员吊销/列表）、`app_only` 拒绝过期时间戳、`token_hash` 不匹配、错误绑定、未知安装、未知 refresh token 与非管理员调用管理接口。加固 7 条覆盖：① appservice 内部路径豁免；② mTLS 证书必须由可信代理透传；③ mTLS 证书 SHA-256 指纹白名单（大小写不敏感命中、非白名单拒绝）；④ attestation 验证服务接受/拒绝（缺失头不调用验证器、无效 Proof 先于 attestation 拒绝、坏证明拒绝、同一 nonce 重放先于 attestation 拒绝、相同 attestation + 新 nonce 命中 60s 缓存不重复调用）；⑤ attestation 验证服务鉴权失败 fail-closed；⑥ 吊销与全局登出后绑定/安装/吊销缓存即时失效；⑦ 多级 mTLS 可信代理链与 XFCC `By` 转发者身份校验。另有 `synapse-web/src/middleware/client_access/tests.rs` 中间件单测与 `synapse-common` 配置校验单测通过；`auth_secrets_runtime` 单测、配置加载 SMTP 覆盖测试与独立进程冒烟通过（邮箱 HMAC 多 kid 轮换、密码 pepper 哈希与验证、旧 Argon2 触发 rehash、`smtp_password` 覆盖）；Tjg 侧 `vue-tsc --noEmit`、Rust 设备身份/应用证明单测与前端 Proof/门禁单测通过（含重试重新签名、attestation 第 9 行摘要与头透传、拒绝提示事件、fail-closed 禁止浏览器回退、生产启动门禁）；`pnpm build` 触发产物扫描通过，`pnpm audit:build-secrets` / `pnpm verify:env` 通过，`src/__tests__/buildSecretScan.test.ts` 覆盖敏感模式、误报排除与 `VITE_*` 敏感键拒绝 |

---

## 五、使用说明

> 以下为已落地的目标使用方式；默认值保证未配置时不改变现有运行行为。

### 5.1 后端配置

在 `homeserver.yaml` 增加：

```yaml
client_access:
  mode: matrix_open
  allowed_client_origins:
    - "tauri://localhost"
    - "http://tauri.localhost"
    - "https://tauri.localhost"
  proof_version: 1
  proof_max_clock_skew_seconds: 60
  proof_nonce_ttl_seconds: 120
  require_attestation: false
  # attestation_verification_url: "https://verifier.internal/v1/client-attestation"
  attestation_timeout_seconds: 5
  # attestation_verifier_auth_token: "env:ATTESTATION_VERIFIER_TOKEN"
  attestation_cache_ttl_seconds: 60
  require_mtls: false
  mtls_client_cert_header: "x-forwarded-client-cert"
  mtls_trusted_proxies: []                # require_mtls=true 时必须非空（允许注入证书头的网关 IP/CIDR）
  mtls_allowed_cert_sha256: []            # 可选：客户端证书 DER 的 64 位十六进制 SHA-256 白名单
  mtls_trust_gateway_chain_validation: false  # 白名单为空时必须显式设为 true，才允许仅信任网关的证书链校验结果
  mtls_trusted_proxy_hops: 1              # 可信代理链总层数（包含直连 peer）；多级代理按实际可信网关层数设置
  mtls_proxy_chain_header: "x-forwarded-for"  # 用于校验中间代理均命中 mtls_trusted_proxies
  mtls_allowed_forwarder_identities: []   # 可选：XFCC By 转发者身份白名单；非空时要求 By 命中
  binding_cleanup_interval_seconds: 3600
  binding_cleanup_legacy_grace_seconds: 604800

# 后端专用密钥：只从环境变量/挂载密钥文件/HSM/KMS 读取，禁止写入仓库或前端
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
        key: "env:AUTH_EMAIL_TOKEN_HMAC_2026_12"
  password_pepper:
    enabled: false
    active_kid: "2026-12"
    keys:
      - kid: "2026-12"
        key: "env:AUTH_PASSWORD_PEPPER_2026_12"
  smtp_password: "env:SMTP_PASSWORD"
```

启用 mTLS（`require_mtls: true`）时，启动校验要求同时满足：

1. `mtls_trusted_proxies` 非空（仅接受这些网关 IP/CIDR 注入的 `mtls_client_cert_header`）；
2. `mtls_allowed_cert_sha256` 非空（每项为 64 位十六进制 SHA-256 指纹），或显式设置 `mtls_trust_gateway_chain_validation: true`（仅信任可信网关已完成的证书链校验）；
3. 多级代理按实际层数设置 `mtls_trusted_proxy_hops`，并保证 `mtls_proxy_chain_header` 中每一跳均命中 `mtls_trusted_proxies`；如网关在 XFCC 中写入 `By`，建议配置 `mtls_allowed_forwarder_identities` 限定转发者身份。

不满足上述条件时服务启动失败并给出明确配置错误；运行期网关未透传可校验证书头时按 mTLS 校验失败拒绝请求。最小示例：

```yaml
client_access:
  mode: app_only
  require_mtls: true
  mtls_client_cert_header: "x-forwarded-client-cert"
  mtls_trusted_proxies: ["10.0.0.0/8"]
  mtls_allowed_cert_sha256: ["<64位hex客户端证书DER SHA-256>"]
  # 或改为仅信任网关链校验：
  # mtls_trust_gateway_chain_validation: true
  mtls_trusted_proxy_hops: 1
```

同时清理已删除认证方式的配置：

- 从 `homeserver.yaml`、环境变量与部署模板中移除 `oidc`、`builtin_oidc`、`saml`、`cas` 配置段；
- 启动时如检测到上述旧配置段，明确报错提示已移除，不静默忽略；
- 构建与部署参数中移除 `saml-sso`、`cas-sso`、`builtin-oidc` 特性。

推荐切换步骤：

1. 部署新版本，保持 `mode: matrix_open`，确认原功能、性能与测试不回归。
2. 切换 `mode: audit`，观察日志与指标：
   - 哪些客户端未携带 Proof；
   - 是否存在不应拦截的内部路径；
   - 浏览器来源请求比例。
3. 发布开启 Proof 的 `Tjg` 新版本，等待旧版本升级或完成重新登录迁移。
4. 切换 `mode: app_only`，重启服务。
5. 验证失败时立即改回 `mode: matrix_open` 并重启，不删除新增表。

### 5.2 前端配置

在 `Tjg` 构建或运行环境中设置：

```bash
VITE_CLIENT_PROOF_MODE=off      # 默认，完全沿用现状
VITE_CLIENT_PROOF_MODE=audit    # 只上报/附加，不强制
VITE_CLIENT_PROOF_MODE=enforce  # 生产强制
```

生产发布要求：

- `enforce` 模式下仅允许 Tauri 运行时启动；
- 浏览器 E2E shim 仅允许测试构建注入；
- 发布包确认不存在降级到 localStorage 的密钥存储路径；
- 前端环境中禁止出现任何后端密钥（私钥、共享密钥、SMTP 口令、管理员密钥）；`VITE_*` 只能放公开配置。

### 5.3 用户认证与管理员建号流程

**自助注册与登录**：

1. 管理端开启 `server.enable_registration: true`，按需配置 `enable_registration_captcha` / `registration_requires_token`；保持 `allow_guest_registration: false`。
2. 客户端发起 `POST /_matrix/client/v3/register/email/requestToken` 获取邮箱验证码，用户提交验证码后完成注册 UIA（`m.login.email.identity` 或项目内等价流程）。
3. 用户通过 `POST /_matrix/client/v3/login`（`type: m.login.password`）登录；`GET /login` 只公布本地密码与项目内辅助登录。

**找回密码**：

1. `POST /_matrix/client/v3/account/password/email/requestToken` 发起邮箱验证；
2. `POST /_matrix/client/v3/account/password/email/submitToken` 完成验证并进入 `m.login.email.identity` 改密。

**超级管理员添加用户与密码**：

方式一（推荐，创建或更新用户并设置密码）：

```http
PUT /_synapse/admin/v2/users/@alice:example.org
Authorization: Bearer <admin_access_token>
Content-Type: application/json

{"password": "<初始密码>", "displayname": "Alice"}
```

方式二（仅改已有用户密码）：

```http
POST /_synapse/admin/v1/users/@alice:example.org/password
Authorization: Bearer <admin_access_token>
Content-Type: application/json

{"new_password": "<新密码>"}
```

方式三（管理员注册 nonce + HMAC，本地回环/白名单限制）：

1. `GET /_synapse/admin/v1/register/nonce` 获取 `nonce`；
2. 按 `synapse-rust/admin-registration-guide.md` 计算 HMAC-SHA256 `mac`，提交 `POST /_synapse/admin/v1/register`；`admin_registration.shared_secret` 只从 secret 文件/环境变量读取。

说明：`PUT /_synapse/admin/v2/users/{user_id}` 设置 `password` 时会校验目标为管理员时仅 super admin 可操作；创建普通用户与设置初始密码无需新增接口。

### 5.4 设备身份与绑定流程

1. 客户端首次启动调用 Rust 命令生成或读取 `install_id`、`key_id` 与 P-256 密钥。
2. 登录/注册请求携带 `X-Tjg-Public-Key` 与 Proof；服务端校验后保存设备并绑定新 Token。
3. 后续请求自动附带 Proof；客户端业务代码无需改动。
4. 刷新请求携带 refresh token 哈希 Proof；新 Token 延续绑定。
5. 登出清理本地 Token 与服务端绑定；设备被吊销后必须清理本地设备身份（`install_id` / `key_id` / 私钥）并重新走首次绑定，不能仅重新登录（见 6.3 的 F-02）。

### 5.5 管理操作

设备管理目标接口：

```http
GET    /_synapse/admin/v1/client_installations?user_id=@alice:example.org
DELETE /_synapse/admin/v1/client_installations/{install_id}
```

- 查询返回 `install_id`、`user_id`、`platform`、`app_version`、`key_id`、`status`、`last_seen_at`。
- 吊销后立即设置 `status=revoked` 并清理该安装的 Token 绑定。
- 管理接口沿用现有管理员认证与审计记录。

用户管理沿用现有接口：`PUT /_synapse/admin/v2/users/{user_id}`（创建/更新、设置密码、设置管理员）、`POST /_synapse/admin/v1/users/{user_id}/password`（重置密码）、`POST /_synapse/admin/v1/users/batch`（批量创建）、`GET /_synapse/admin/v1/register/nonce` + `POST /_synapse/admin/v1/register`（HMAC 管理员注册）。

### 5.6 后端密钥部署与轮换

1. **生成**：使用服务端安全随机源生成密钥（对称密钥至少 32 字节；ES256/EdDSA 私钥用对应工具生成），不在开发机明文长期保存。
2. **部署**：写入 `/run/secrets/<name>`（`chmod 600`，属主为服务用户）或注入环境变量；更高安全要求放 HSM/KMS。仓库、镜像、前端包与 CI 日志均不得出现真实值。
3. **配置**：在 `homeserver.yaml` 用 `file:`/`env:` 引用，启动校验通过后再提供服务。
4. **轮换**：新增 `kid` 并切 `active_kid` → 重启/重载 → 旧会话/旧 token 过期 → 移除旧 key。
5. **应急**：怀疑泄露时立即新增 `kid`、吊销旧 `kid` 相关会话/绑定、清理缓存并审计；必要时强制全部客户端重新登录。
6. **检查**：日志、指标、配置 dump 仅出现 `kid` 与来源，不出现密钥值；前端构建产物扫描无敏感模式。
7. **运行时行为说明**：配置 `email_token_hmac` 后新邮箱 token 落库格式为 `v1:<base64url(kid)>:<base64url(HMAC-SHA256)>`，旧无前缀哈希仅在 `legacy_email_hash_valid_until`（RFC3339，必填）之前可校验/查询，超过截止时间后拒绝；配置 `password_pepper.enabled=true` 后新密码哈希带 `$tjg-pepper-v1$<base64url(kid)>$` 前缀，旧 Argon2 哈希在登录成功后自动升级，未知 `kid` 或未配置对应密钥时校验 fail-closed；轮换期间必须保留旧 key，直到所有邮箱 token 过期且旧密码哈希完成登录迁移。`auth_secrets.smtp_password` 若配置则覆盖 `smtp.password`（空值启动报错），用于统一主进程与邮件 worker 的口令来源。配置 `auth_secrets.token_signing` 后 access token 由 `active_kid` 私钥以 ES256/EdDSA 签发，校验接受密钥环内任意合法 `kid`（`[A-Za-z0-9._-]{1,64}`，配置/运行时/JWT header 三处统一校验）；启动时按 `db_metadata` 中记录的上一 `active_kid` 与完整密钥环集合差异对账：旧 `active_kid` 移除触发应急轮换（显式吊销并保留 `access_tokens` 行、写黑名单、吊销全部 refresh token 与绑定），仅移除非 active 旧 `kid` 时只吊销该 `kid` 对应绑定及关联 access/refresh token（未绑定 refresh token 仍可用新 `active_kid` 换发 access token，详见运维手册）；`token_signing`、HS256 与 `validate_token` 统一使用 5 秒过期 leeway；`user:logout_all` 标记与 Token 的 `iat_ms` 为毫秒级；`token_client_bindings` 中过期或吊销 token 的绑定由后台每小时清理（历史空 `token_store_hash` 行按 7 天宽限）。

### 5.7 错误处理

| 错误码 | 含义 | 客户端处理 |
|---|---|---|
| `M_CLIENT_PROOF_REQUIRED` | 缺少或无效 Proof | 检查本地身份，重新签名重试一次；若由匿名路由分类不一致导致，应修正契约而非无限重试 |
| `M_CLIENT_PROOF_REPLAY` | nonce 已使用 | 重新生成 Proof 后重试，避免复用旧请求 |
| `M_CLIENT_FORBIDDEN` | 来源或客户端被禁止 | 提示仅支持官方桌面端/移动端 |
| `M_CLIENT_REVOKED` | 设备已吊销 | 清理本地 Token，重置设备身份（`install_id` / `key_id` / 私钥）后重新登录绑定；仅重新登录会被服务端继续拒绝 |
| `M_CLIENT_ATTESTATION_REQUIRED` | 需要应用证明或凭证无效/过期/包名或 nonce 不匹配 | 提示需要更新客户端或重新采集证明，不得绕过 |
| `M_CLIENT_ATTESTATION_UNAVAILABLE` | 应用证明验证服务临时不可用（503） | 退避重试，不提示升级客户端 |
| `M_CLIENT_BINDING_MISMATCH` | Token 与设备不匹配 | 清理会话并重新登录；若设备身份已失效则重置设备身份后重新绑定 |

### 5.8 回滚预案

1. 后端：`client_access.mode` 改回 `matrix_open` 并重启服务；路由不挂载新中间件，立即恢复原路径。
2. 认证收敛：OIDC/SAML/CAS/SSO 删除按版本发布；如发布后出现非预期依赖，回退到上一版本镜像，不恢复旧配置段；旧配置错误提示保留，避免静默回退。
3. 前端：将 `VITE_CLIENT_PROOF_MODE` 置为 `off`，重新构建或通过版本回退。
4. 数据：新增表可保留，不删除已有用户 Token、房间、消息等业务数据；被停写的旧 SSO/CAS 表保留到后续迁移版本再下线。
5. 密钥：新 `kid` 可临时切回旧 `active_kid`（在旧 key 未移除前）；密钥文件保留备份并限制访问。
6. 网关：如启用了 mTLS，可关闭客户端证书强制配置，保留普通 HTTPS。

---

## 六、前后端及 SDK 侧一致性问题与优化方案（2026-12-27 复审补充）

### 6.1 复审结论与当前运行现状

**结论**：设备 Proof 的协议细节（规范化 JWK、`key_id`、8/9 行签名原文、base64url、64 字节固定长度 ECDSA 签名、`token_hash` 分类、时间戳/nonce、单次重试）前后端实现高度一致，共享 fixture 字节一致；后端也具备 `token_signing`、`token_client_bindings`、mTLS、应用证明与安装管理能力。但当前运行配置未启用分层体系，且前后端在媒体、吊销重绑、匿名路由、Token 生命周期等方面存在阻断性不一致，不能直接切换 `app_only` / `enforce`。

当前参考部署的真实状态：

| 检查项 | 当前状态 | 证据 |
|---|---|---|
| 后端访问控制模式 | 配置写为 `client_access.mode: "${CLIENT_ACCESS_MODE:-matrix_open}"`；该字段为枚举，占位符在反序列化阶段不会解析，当前配置无法直接启动；目标模式为 `matrix_open`（中间件不挂载），切到 `audit` / `app_only` 才启用 Proof | `docker/config/homeserver.yaml:619-620`、`synapse-common/src/config/client_access.rs:258-260` |
| 后端增强项 | `require_attestation: false`、`require_mtls: false` | `docker/config/homeserver.yaml:631,638` |
| 后端专用密钥 | `auth_secrets` 整段被注释，`token_signing` / `email_token_hmac` / `password_pepper` 均未启用 | `docker/config/homeserver.yaml:654` |
| Token 签发 | 未配置 `token_signing` 时回退 HS256 + `security.secret`；解码仍保留 HS256 兜底路径 | `synapse-services/src/auth/token.rs:280-291,391-410` |
| 前端 Proof | `.env.local` 未设置 `VITE_CLIENT_PROOF_MODE`，默认 `off` | `Tjg/src/services/matrix/network/clientAuthProof.ts:114-125` |
| 实际安全边界 | 当前实际是 TLS + 共享密钥 HS256；分层设备证明/非对称 Token 签名尚未生效 | 上述配置与代码共同决定 |

补充说明：

- `client_access.mode` 当前仍写为 `"${CLIENT_ACCESS_MODE:-matrix_open}"`，而 `client_access.mode` 是枚举字段，配置加载在反序列化阶段不会解析该占位符，直接启动会报 `enum ClientAccessMode does not have variant constructor ...`；启用 Proof 中间件前必须改为字面量 `"matrix_open"`，或在配置加载器中为枚举字段补齐环境变量占位符解析，并同步配置模板与部署检查。
- B-01 中启用 `auth_secrets` 后，后端 `token_signing` 才会从 HS256 回退路径切换到非对称签发；在此之前不应把当前状态描述为“前后端不共享密钥”。
- 复审期间工作区存在未提交并行改动（后端 `admin/register.rs`、`admin/user.rs`、`Tjg` 的 `device_identity.rs`、`clientAuthProof.ts` 等）；本文按当前工作树评估，落地前需统一复核。

### 6.2 后端 `synapse-rust` 侧问题与优化

| 编号 | 优先级 | 问题与现状 | 优化方案 |
|---|---|---|---|
| B-01 | P0 | **分层密钥体系未启用且配置入口有阻塞**：`auth_secrets` 被注释，`token_signing` 未配置，生产仍用 HS256 共享密钥；`client_access.mode` 仍为无法反序列化的占位符配置，Proof 中间件当前无法正常挂载；目标模式 `matrix_open` 下 Proof 不启用 | 修复 `client_access.mode` 占位符（改为字面量或补齐枚举解析）；用 `scripts/ops/auth_secret_rotate.sh` 生成 ES256/EdDSA 私钥并写入 `/run/secrets`（`0600`）或 KMS/HSM，启用 `auth_secrets.token_signing`；按需启用 `email_token_hmac` 与 `password_pepper`；保持 `matrix_open` 直到客户端准备完成，再按 `matrix_open -> audit -> app_only` 灰度 |
| B-02 | P0 | **HS256 降级面**：配置 `token_signing` 后仍会接受 HS256 JWT；解码遇非 ES256/EdDSA 时回退 HS256；`security.secret` 仍为必需配置，分层体系没有真正关闭共享密钥路径 | 增加严格模式开关（如 `allow_legacy_hs256`）：启用非对称密钥环后默认拒绝 HS256 签发与校验；仅保留显式迁移窗口；补充降级/算法混淆/旧 HS256 Token 被拒测试 |
| B-03 | P0 | **`X-Tjg-Token-Hash` 未强制**：后端仅要求 payload 中 `token_hash` 匹配，头字段仅在存在时比对，和契约“受保护请求必须携带”不一致 | 对 Access/Refresh/匿名首次绑定统一强制头存在且与 payload、预期哈希一致，缺失返回 `M_CLIENT_PROOF_REQUIRED`；同步契约测试 |
| B-04 | P1 | **Token 绑定生命周期与原子性不完整**：自助改密/注销未清理绑定（`account_compat.rs:381-388,499,583`）；管理员批量停用/删除/evict 未清理（`admin/user.rs:120,307,991`）；Guest upgrade、管理员 `login_as_user` 等路径未绑定；单设备登出只解绑 access；绑定清理仅在 `mode != matrix_open` 时运行；Token 已签发后绑定失败会留下孤儿 Token（工作树中已有部分管理员路径修复，但尚未提交且未覆盖完成） | 将“Token 签发 + 绑定”纳入事务或准备补偿撤销；逐一列出所有签发/清理入口并补齐自助、管理员、Guest、应用服务内部路径；登出同时解绑 access+refresh；绑定清理任务不要依赖当前模式或提供模式切换清理钩子；增加失败注入测试 |
| B-05 | P1 | **同设备多账号策略冲突**：安装记录 upsert 仅在 `user_id` 相同时更新（`synapse-storage/src/client_access.rs:88-105`），同一 `install_id` 切换不同账号会绑定冲突，`app_only` 下无法使用 | 明确产品策略：若支持多账号，按 `(user_id, install_id)` 维度维护绑定/安装关系；若不支持，返回明确的专用错误码并更新契约与前端提示，避免落入通用 `M_CLIENT_BINDING_MISMATCH` 后反复登出 |
| B-06 | P1 | **刷新后旧 access token 仍有效**（已修复）：刷新只删缓存，旧 access token 未标记 revoked、旧绑定仍保留；`is_token_revoked` 仅检查 `is_revoked=TRUE`，缓存未命中后会重新解码并接受旧 access token 直到过期，与代码注释“轮换后失效”不符 | 刷新轮换时在同一事务中显式吊销旧 access token（保留行 `is_revoked=TRUE` + 黑名单）、清理 token/撤销/绑定缓存并解绑旧 access/refresh 绑定；旧 refresh token 以 CAS 标记 `Rotated`，复用仍按设备作用域触发重放吊销；已补充旧 access 在缓存失效后仍返回 401 的单元与 HTTP 集成测试 |
| B-07 | P1 | **`token_signing` 轮换与声明校验边界**（已修复）：启动对账只比较 `active_kid` 是否变化，移除非 active 旧 kid 不触发清理；应急轮换 `DELETE FROM access_tokens` 不设置 revoked 标记，叠加 `user:logout_all` 秒级 `iat < logout_ts` 与缓存清理边界；`token_signing.rs` 声明 5s leeway 但 `token.rs` 严格按 `exp < now`；服务端未校验 `kid` 字符集；旧无前缀邮箱 HMAC 无截止策略；refresh token 为不透明随机串，不受签名 kid 直接约束 | 对账按密钥环集合差异清理（移除 active kid 走应急全量显式吊销并保留行 + 黑名单，仅移除非 active 旧 kid 定向吊销该 kid 绑定及关联 token，审计 `auth_secrets.token_signing.kid_removed`）；`user:logout_all` 与 `iat_ms` 毫秒级；`token_signing`/HS256/`validate_token` 统一 5s leeway；配置/运行时/JWT header 校验 `kid` 为 `[A-Za-z0-9._-]{1,64}`；`legacy_email_hash_valid_until` 强制迁移期限；旧 kid 移除后 refresh 换新 access 预期行为已写入 runbook |
| B-08 | P1 | **应用证明与平台策略不完整**（已修复）：桌面端采集返回 `None`，全局开启 `require_attestation=true` 会锁死桌面端；客户端 attestation 使用随机 nonce 并缓存约 50s，与本次 Proof 的 nonce/时间戳/路径无密码学绑定，若验证服务严格校验 nonce 会失败；失败负缓存 30s 会被前端提示为“客户端需要升级” | 已实现 `attestation_platform_policy`（`android`/`ios`/`desktop`/`unknown` → `exempt`/`optional`/`required`，`desktop` 禁止 `required`，启动校验拒绝无生效平台的全局强制）；`X-Tjg-Platform` 分组；验证服务契约增加 `nonce`/`challenge`、`platform`、`expected_package_name`，响应接受 `valid`/`integrity_ok` 并校验 nonce/包名/过期；缓存键包含 Proof nonce；新增 503 `M_CLIENT_ATTESTATION_UNAVAILABLE` 区分临时不可用与 403 `M_CLIENT_ATTESTATION_REQUIRED` 升级必需；补充桌面/移动平台策略集成测试 |
| B-09 | P2 | **mTLS / Origin / 防重放降级边界**（已修复）：`require_mtls` 当前关闭，nginx 证书终止与 XFCC 透传尚未配置；Origin 白名单在缺少 `Origin` 头时放行；Redis 不可用时 nonce 退化为单进程内存表，多实例下跨实例重放无法拦截 | 已新增 `require_origin` 配置（`true` 时缺失/非法 `Origin` 拒绝）并明确 Origin 仅作浏览器来源辅助约束；`app_only`/enforce 下 Redis nonce `SET NX PX` 失败返回 `NonceClaim::Unavailable` 并 fail-closed（500 `M_UNKNOWN`），`audit` 才本地回退；nginx 默认清空入站 `X-Forwarded-Client-Cert` 并提供 `docker/deploy/nginx/conf.d/client-mtls.conf.example` mTLS 终止/透传/链头模板与多级代理说明；补充 `require_origin` 集成测试与现有代理链测试 |
| B-10 | P2 | **密钥运维、脱敏与可观测性细节**（已修复）：硬件密钥失败会静默降级为软件密钥且服务端不可见；`SmtpConfig` 派生 `Debug`，解析后的 `smtp_password` 明文有进入配置 dump 的风险（`synapse-common/src/config/smtp.rs:6-22`）；启动时 SecretRef 解析两次且无热重载；轮换/绑定/证明指标尚未形成完整告警闭环 | 已为 `SmtpConfig` 实现脱敏 `Debug`；`AuthSecretsConfig::validate` 解析结果按配置指纹缓存为 prepared runtime，`initialize_from_config` 复用避免启动二次解析；新增 `client_access_key_backing_reports_total{backing}`（`X-Tjg-Key-Backing` 上报/审计/软件降级告警）、`client_access_attestation_failures_total{reason}`、`client_access_binding_conflicts_total{reason}`、`client_access_old_kid_bindings` 指标及 Prometheus 告警；runbook 补充重启检查清单与演练项 |

### 6.3 前端 `Tjg` 侧问题与优化

| 编号 | 优先级 | 问题与现状 | 优化方案 |
|---|---|---|---|
| F-01 | P0 | **媒体/头像/缩略图绕过 Proof**：`mxcUrlToHttp`、`AvatarUtils`、`Image.vue` 直接生成媒体 URL 由 WebView `<img>` 加载，不携带 `X-Tjg-*` 头；服务端中间件未豁免媒体路径，`app_only` 下图片/头像/缩略图会 401，`matrix_open` 下问题被掩盖 | 所有媒体、头像、缩略图、附件统一经 `runtimeFetch`（带 Proof）获取 Blob/ArrayBuffer 后生成对象 URL；迁移到认证媒体端点；集中管理对象 URL 生命周期与缓存；补充 `enforce` 下媒体全链路 E2E |
| F-02 | P0 | **`M_CLIENT_REVOKED` 后只登出，不重置设备身份**：`clientProofFetchHandler.ts:43-54` 与 `sessionInvalidNotifier.ts:103-108` 只清理会话；Tjg 没有清理/轮换设备身份命令；重新登录仍使用被吊销的 `key_id` / `install_id`，会被服务端持续拒绝，形成永久锁定 | 新增 Tauri 命令重置设备身份：清除桌面 SecureStore、删除 Android Keystore 别名、删除 iOS Secure Enclave/Keychain 项并重新生成 `install_id` / `key_id` / P-256 密钥；`M_CLIENT_REVOKED` 执行“登出 + 重置身份 + 提示重新绑定”；补充吊销后重新绑定的 E2E；服务端评估是否需要显式提示/解除吊销能力 |
| F-03 | P0 | **匿名路由分类缺口**：`/account/guest` 等登录前探测不在匿名列表，前端按 Access 路由以 `token_hash=anonymous` 签名，后端 Access 路由要求已绑定 access token，返回 `M_CLIENT_PROOF_REQUIRED`，`enforce` 下重试一次后抛错，访客能力探测/登录入口异常 | 与后端共用单一匿名路由清单，补齐 `/account/guest` 等匿名/免鉴权路径（或明确豁免）；匿名探测请求不要进入 Proof 重试死循环；补充未登录状态全部探测请求的回归测试 |
| F-04 | P1 | **`X-Tjg-Public-Key` 契约漂移**：前端在所有匿名路径都携带公钥（`clientAuthProof.ts:370`），而契约写“仅首次绑定登录/注册携带”；原因是新安装首次调用 `register/available`、邮箱验证等路径时服务端尚无安装记录，不带公钥会被拒 | 二选一并在契约中固化：推荐允许匿名路径附带公钥但只在登录/注册成功时持久化安装；或新增预绑定/挑战接口解决首次可用性探测；同步契约文档、前后端 fixture 与测试，避免两端各自解释 |
| F-05 | P1 | **URL query `access_token` 兜底**：`Tjg/src/services/matrix/media/mediaDownloadHelpers.ts:191-193` 仍保留 `?access_token=` 最后兜底；`extractBearerToken` 只读 `Authorization` 头（`clientAuthProof.ts:226-234`），服务端也只接受 Bearer 头，导致 token_hash 分类不一致、Token 出现在 URL/日志/浏览器历史中 | 移除 query token 兜底；媒体下载统一走带 Authorization 的 runtimeFetch/原生代理；补充“构建/运行时 URL 不含 access_token”测试；日志与错误上报脱敏保持覆盖 |
| F-06 | P1 | **重试复用请求输入**：`clientProofFetchHandler.ts:83` 直接再次调用 `fetchFn(input, init)`，若调用方传入已消费 body 的 `Request`，或请求包含不可重放流式 body，重试会失败；当前 SDK 多使用 URL + init，风险尚未暴露 | 重试前克隆/重建可重放请求（URL + headers + body 副本），对不可重放流式 body 明确失败或使用请求工厂；确保每次重试重新生成时间戳/nonce；覆盖 `Request`、JSON、表单与上传场景测试 |
| F-07 | P2 | **时钟、证明失败与硬件回退可见性**：设备时间偏移时单次重试无法恢复；应用证明负缓存期间会被提示为“需要升级客户端”；硬件密钥失败静默降级为软件 SecureStore，用户与服务端均不可见；WebView 内 JS 可调用 Rust 对任意 method/path/token 签名 | 通过响应 `Date` 或专用校时接口在登录前校准偏移；区分证明临时不可用/平台不支持/需要升级三类提示；持久化并上报密钥 backing 与降级告警；在威胁模型中明确 WebView 被攻破时签名 oracle 的边界 |
| F-08 | P2 | **模式与测试基线**：默认 Proof `off`，生产校验依赖构建环境变量；复审期间存在未提交的 Proof 头合并/管理员请求签名改动；部分 E2E 只覆盖 JSON API，未覆盖媒体、访客、吊销重绑 | CI 中生产构建强制 `enforce` 并检查缺失配置；将媒体/访客/吊销/刷新/匿名首次绑定纳入自动 E2E；未提交并行改动统一评审后合入并更新 fixture |

### 6.4 SDK 侧问题与优化（`matrix-js-sdk` fork 与打包依赖）

| 编号 | 优先级 | 问题与现状 | 优化方案 |
|---|---|---|---|
| S-01 | P0 | **媒体 URL API 默认使用未认证媒体端点且无 Proof 适配**：fork 的 `getHttpUriForMxc` 支持 `useAuthentication` 参数，但 `MatrixClient.mxcUrlToHttp` / `getHttpUriForMxc` 未透出该参数（`matrix-js-sdk/src/client.ts:4850-4874`），默认走 `/_matrix/media/v3`；返回的 URL 直接交给 `<img>`，无法携带 Proof 头 | 在 fork 中默认启用认证媒体端点并暴露 `useAuthentication` 参数；提供 `fetchMedia` / `downloadContent` 等经由注入 `fetchFn` 的媒体获取 API，返回 Blob/可取消流；同步更新类型声明、契约文档与测试，重新打包 `Tjg/vendor/matrix-js-sdk.tgz` |
| S-02 | P0 | **Query token 兜底与 SDK 契约不一致**：SDK HTTP 层已移除 access_token query fallback（`matrix-js-sdk/src/http-api/fetch.ts:237-246`），但应用侧 `mediaDownloadHelpers` 仍有 query 兜底且绕开 SDK 抓取；下载链路部分测试才验证不含 `access_token=` | SDK 与媒体辅助层统一禁止把 token 放入 URL，只允许 Authorization 头与注入 fetchFn；补齐 `downloadContent`、缩略图、头像、附件、语音/视频等所有媒体下载的 Proof 覆盖测试 |
| S-03 | P1 | **错误码/重试责任边界**：`M_CLIENT_*` 已有映射与单次重试包装，但重试逻辑主要在 Tjg fetch wrapper；SDK 自身刷新/重试/错误转换可能与之叠加，流式/媒体请求未全部走同一链路 | 明确唯一重试责任方为 runtimeFetch（仅 `M_CLIENT_PROOF_REQUIRED` / `REPLAY` 重试一次，且重签新 nonce）；SDK 统一抛出保留 `errcode/status/retry_after_ms` 的结构化错误，不自行吞掉或重复重试；补充 SDK 契约测试 |
| S-04 | P1 | **fetchFn 注入覆盖与请求体重放**：`ConnectionManager` 已注入 runtimeFetch，但需确认 sync、上传、媒体、推送、QR 等模块全部走注入 fetchFn；SDK 若以 `Request` 形式调用，Proof 包装层重试可能遇到已消费 body | 审计 SDK 所有网络出口是否统一使用 `opts.fetchFn`；为 Proof 重试提供可重放请求构造（URL + init 或 body 工厂）；上传/分片/长轮询增加 Proof 重试测试，避免重复上传或 body 丢失 |
| S-05 | P2 | **SDK 会话刷新与设备吊销语义**：`MatrixTokenManager` / 刷新协调器主要按网络/401/404/429 分类，未内置 `M_CLIENT_REVOKED` 后重置设备身份、`M_CLIENT_BINDING_MISMATCH` 后重建绑定流程；刷新后旧 access 失效策略依赖后端修复 | SDK 暴露会话失效原因与设备身份状态回调；多账号场景按后端最终策略处理；刷新成功的 Token 更新、旧 Token 清理和失败回滚纳入契约测试 |
| S-06 | P2 | **SDK 契约同步与发布流程**：SDK 以本地源码仓库开发、`Tjg/vendor/matrix-js-sdk.tgz` 打包消费；匿名路由、错误码、媒体能力、共享 fixture 易出现版本漂移 | 建立单一契约源（路由/头/错误码/fixture）并生成 SDK 常量与校验测试；发版清单固定“SDK 源码改动 -> 单测/契约测试 -> 重新打包 tarball -> Tjg 更新 -> 集成验证”；在 CI 中校验 vendor 包版本与契约哈希 |

### 6.5 跨端协议与配置一致性

| 编号 | 优先级 | 问题 | 优化方案 |
|---|---|---|---|
| X-01 | P0 | 同一份协议在 Rust、TS 前端、SDK 三处各自维护：匿名路径列表、头要求、公钥携带规则、错误码已出现漂移 | 建立单一 `client-access-contract` 源文件（YAML/JSON）生成或校验三端常量与 fixture；CI 检查三端一致；契约变更必须同步更新 `docs/contracts/tjg-client-proof-v1.md`、前端、SDK 与本文件 |
| X-02 | P0 | 文档/对外口径与实际部署状态不一致：文档描述已落地，但实际是 `matrix_open` 目标（且 `mode` 占位符待修复）+ Proof `off` + `auth_secrets` 注释 + HS256 | 在任何环境切换前以配置校验/启动日志明确输出 `mode`、是否启用 `token_signing`、Proof 版本与平台证明策略；发布检查清单禁止把“代码已实现”写成“已启用”，本文件 6.1 作为统一状态口径 |
| X-03 | P1 | 吊销、绑定不匹配、访客探测、多账号的语义在前后端与文档中不统一（5.7 原表述“吊销只清理 Token 后登录”已不成立） | 固定语义矩阵：`REVOKED` = 清理会话并重置设备身份后重绑；`BINDING_MISMATCH` = 清理会话并重新认证/必要时重建绑定；`FORBIDDEN/ATTESTATION_REQUIRED` = 禁止绕过并提示；匿名探测不触发 Proof 死循环；多账号策略单列并测试 |
| X-04 | P1 | 可选增强（mTLS、attestation、桌面端兼容）缺乏统一启用策略：桌面无 attestation、nonce 绑定不明、nginx mTLS 未配置 | 在契约/配置/runbook 中明确“默认关闭、按平台/环境灰度启用、失败 fail-closed、可回滚”；列出桌面/移动/网关分别的启用前置条件与验收用例 |

### 6.6 分阶段实施路线

| 阶段 | 目标 | 任务编号 | 退出条件 |
|---|---|---|---|
| Phase 0：后端密钥体系激活（不改变客户端行为） | 开启非对称签发并堵住共享密钥降级与绑定漏洞 | B-01、B-02、B-03、B-04、B-06、B-07、B-10 | `token_signing` 生效且 HS256 已禁；缺失 `X-Tjg-Token-Hash` 被拒；刷新旧 access 失效；全量绑定清理入口测试通过；工作区改动合入 |
| Phase 1：审计模式打通 | `mode=audit` + `VITE_CLIENT_PROOF_MODE=audit`，修复前后端与 SDK 的媒体/匿名/吊销/契约问题 | B-05、B-08、F-01 ~ F-08、S-01 ~ S-04、X-01、X-03 | 媒体 Blob 加载、访客探测、首次匿名绑定、吊销后重新绑定、SDK 媒体下载无 query token 全部通过；共享契约 CI 通过 |
| Phase 2：强制模式上线 | 切换 `app_only` + `enforce` | X-02、X-04 及 Phase 1 全部阻塞项 | 灰度环境无 `M_CLIENT_PROOF_REQUIRED` 异常尖峰；核心 E2E 与媒体/刷新/吊销/多账号验证通过；保留一键回滚 |
| Phase 3：增强与运维加固 | 按需启用 mTLS / 平台 attestation，完善可观测性与威胁模型 | B-08、B-09、B-10、F-07、S-05、S-06 | 平台策略/验证服务契约明确；多实例重放与代理链测试通过；密钥轮换/应急演练完成；指标告警闭环 |

### 6.7 回归验收补充

| 新增验收场景 | 预期结果 |
|---|---|
| 启用 `token_signing` 后提交 HS256 JWT | 被拒绝，不再通过 `security.secret` 校验 |
| Access/匿名请求缺少 `X-Tjg-Token-Hash` | 返回 `M_CLIENT_PROOF_REQUIRED` 或统一拒绝，不因头缺失放行 |
| 新安装首次调用 `register/available`、邮箱验证、登录/注册 | 匿名公钥规则按统一契约工作，不因未绑定安装被误拒 |
| 未登录访客探测 `/account/guest` | 不进入 Proof 死循环，能正确判定访客能力 |
| `app_only/enforce` 下打开头像、图片、缩略图、附件 | 经 runtimeFetch/原生代理携带 Proof 加载成功，URL 不含 `access_token` |
| 设备被吊销后登录 | 清理本地设备身份并重新生成 `install_id`/`key_id` 后绑定成功，不永久锁定 |
| 刷新 Token 后使用旧 access token（清缓存后） | 返回 401，旧 access 绑定被清理 |
| 同一设备切换第二个账号 | 按明确策略要么支持多用户绑定成功，要么返回专用错误并提示，不得静默进入反复登出 |
| 移除非 active 旧签名 kid / 执行应急轮换 | 对应绑定/Token/缓存被清理，旧 Token 拒绝，无同秒边界绕过 |
| SDK 媒体接口在 `app_only` 下下载与展示 | 使用认证媒体端点与注入 fetchFn，不产生 query token、不绕过 Proof |
| 共享契约清单校验 | Rust、TS 前端、SDK 的匿名路径/头要求/错误码/fixture 完全一致 |
| 桌面端与移动端 attestation 策略 | 按平台策略执行：移动端证明通过，桌面端按配置豁免或明确失败，不出现“全局开启后桌面不可用” |

### 6.8 统一认知约定

1. **状态认知**：当前“代码已实现”不等于“已启用”。在 6.1 配置未改变前，统一表述为“分层密钥能力已实现但处于默认关闭状态，生产仍为 `matrix_open` 目标（`mode` 占位符待修复）+ Proof `off` + HS256 兼容路径”。
2. **密钥边界**：客户端只持有每安装实例的 P-256 私钥（本机安全存储/硬件密钥库），服务端只保存客户端公钥；服务端 `token_signing`、邮箱 HMAC、密码 pepper、SMTP 等密钥只在后端受管密钥存储中，永不下发前端或进入仓库/镜像。
3. **协议唯一源**：Proof v1 的签名原文、头字段、`token_hash` 规则、匿名路径、错误码以共享契约与 fixture 为唯一来源；Rust、Tjg 前端、SDK 不得各自维护第二份“事实标准”。
4. **强制模式定义**：`app_only/enforce` 不仅覆盖 JSON API，还必须覆盖媒体加载、头像、缩略图、附件、访客探测、刷新与设备重绑等完整客户端链路；任何绕过传输层的直连 URL 都视为未完成。
5. **错误语义**：仅 `M_CLIENT_PROOF_REQUIRED` / `M_CLIENT_PROOF_REPLAY` 允许自动重签重试一次；`M_CLIENT_REVOKED` 必须重置设备身份后重新绑定；`M_CLIENT_BINDING_MISMATCH` 清理会话并重新认证；`M_CLIENT_FORBIDDEN` / `M_CLIENT_ATTESTATION_REQUIRED` 不得绕过。
6. **变更纪律**：任何协议/配置/密钥/错误语义变更，必须同步更新本文件对应编号状态、`docs/contracts/tjg-client-proof-v1.md`、前后端测试 fixture、SDK 与部署 runbook，并按 6.7 补充验收用例。

### 6.9 启用交付记录（2026-12-28，参考部署；本节为历史记录，最新状态见顶部“后端阶段状态”与第七章结论）

- **部署配置**：`homeserver.yaml` 已启用 `mode=${CLIENT_ACCESS_MODE:-app_only}`、`require_attestation=true`（android/ios=required、desktop=exempt、unknown=optional）、`require_origin=true`、`require_mtls=true`、`mtls_trusted_proxies=[${SYNAPSE_NGINX_IP:-192.168.97.254}/32]`；nginx 固定 IP `.254`，`ssl_verify_client optional` 并透传 `$ssl_client_escaped_cert`。`client_access` 字符串字段已由配置加载器解析 `${ENV:-default}`。
- **B-08 应用证明**：容器内嵌契约验证器（127.0.0.1:8099，Bearer Token 0600 文件）单测 4 项通过；直接契约验证 `valid/integrity_ok/nonce/challenge/package_name` 正常返回，包名不匹配返回 `valid=false`，无 Token 返回 401。灰度服务链路验证 android 有效证明 200、缺失/无效证明 403 `M_CLIENT_ATTESTATION_REQUIRED`、iOS 有效证明 200；杀掉 verifier 后请求返回 503 `M_CLIENT_ATTESTATION_UNAVAILABLE` 且 `client_access_attestation_failures_total{reason="network"}` 递增，重启 app 后恢复 200。内嵌 verifier 仅用于本地/内网契约验收，生产必须替换真实 Play Integrity / App Attest / DeviceCheck 服务。
- **B-09 mTLS / Origin / 防重放**：`scripts/ops/client_access_gray_acceptance.py` 在 `app_only` 全部 15 项 PASS（mTLS 缺失 403、Origin 缺失/错误 403、平台 attestation、首次 nonce 200、重放 403 `M_CLIENT_PROOF_REPLAY`、注册/登录/刷新/密钥级上报）；第二实例跨实例重放返回 403 且 Redis `client:proof:nonce:<key>:<nonce>` TTL 约 85s。Redis 停止后，在限流豁免的 `/sync` 路由携带有效 token 发起 Proof 请求返回 500 `M_UNKNOWN`，Redis 恢复后回到 200；非豁免路径（如 `/login`）会先被限流中间件 fail-closed 拦截返回 429 `M_LIMIT_EXCEEDED`，验收 nonce fail-closed 应使用 `/sync` 等豁免路径。
- **B-10 可观测性与轮换演练**：Prometheus 已加载全部 11 条 `ClientAccess*` 告警规则；`client_access_key_backing_reports_total{backing="software"}` 有上报，`ClientAccessSoftwareKeyBacking` 进入 pending，测试流量下 `ClientAccessRejectionRateHigh` 持续 firing、`ClientAccessCriticalRejections` pending；`client_access_attestation_failures_total{reason="network"}` 连续递增后 `ClientAccessAttestationUnavailable` 在 2 分钟 `for` 后进入 firing；`client_access_attestation_failures_total` 的 `missing/rejected/network` 与 `client_access_old_kid_bindings=0` 可查。另：启用 `app_only` 后匿名 API 探针全部被 mTLS 拦截为 403，`scripts/api_test/expectations.yaml` 的机器基线已按实际响应刷新（`probe_responses.py --record-only --anonymous`），`expectation_coverage.py` 与 `--check` 均通过。实际执行 `normal-rotate`（新 kid `drill-2027-01`）：重启后 `client_access_key_rotations_total{kind="normal"} 1`（重启计数重置）、审计 `auth_secrets.token_signing.rotate`、旧 token 仍 200、新 token 200；回切 active_kid 后再次正常轮换；定向移除旧 kid 后审计 `kid_removed`（`deleted_bindings=2`、`revoked_access_tokens=1`、`revoked_refresh_tokens=1`），旧 token 仍 200，drill kid token 被拒（401/403），`client_access_old_kid_bindings` 归零，演练后配置与原文件逐字节一致并清理临时密钥/备份。另见 `docs/monitoring/client-access.md`、`docs/runbook/AUTH_SECRETS_RUNBOOK.md`。
- **灰度切换**：通过 `CLIENT_ACCESS_MODE` 环境变量实际依次切换验证：`matrix_open` 无 Proof/mTLS 的 `/login` 返回 200 且无拒绝指标；`audit` 同一请求返回 200，同时记录 `client_access_rejections_total{mode="audit",reason="mtls_required|origin_not_allowed"}` 与审计日志；最终 `app_only` 下缺失头返回 403，且 15 项验收全部通过，当前部署保持 `app_only`。

### 6.10 Phase 4 最终切换与阶段验收状态（2026-12-28）

**已通过验收项**：
- **生产 stub verifier 启动拒绝**：`docker/scripts/check_client_access_runtime_env.sh` 在 `ATTESTATION_VERIFIER_MODE=production` 下拒绝 `ATTESTATION_VERIFIER_EMBEDDED=true`、`CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER=true`、缺失或回环 `ATTESTATION_VERIFICATION_URL`、缺失共享 Token（实测 negative exit=1，`deploy.sh check_env_file` 与容器 `entrypoint.sh` 双重 fail-fast）。
- **平台包名映射**：独立 verifier 由 `ATTESTATION_VERIFIER_EXPECTED_PACKAGE_NAMES=android=com.tjg.app,ios=com.tjg.ios` 按平台映射（示例 `docker/deploy/attestation-verifier.production.env.example`），与契约 `client-access-contract.json` 一致；当前参考部署为兼容无外部凭据已临时设为 `require_attestation: false`、`android/ios: optional`、`desktop: exempt`、`unknown: optional`（凭据就绪后恢复 `android/ios: required`），mTLS + Proof 仍为强制项。
- **mTLS 切换不破坏未接入客户端**：nginx 统一 `ssl_verify_client optional` 透传证书，应用层按 `mtls_mode=off/optional/required` 裁决；灰度验收脚本（`scripts/ops/client_access_gray_acceptance.py`）在 `required` 部署下全部通过（缺失/无效证书 403 `M_CLIENT_FORBIDDEN`、Origin、attestation 契约、Proof 防重放、注册/登录/refresh、key backing），`scripts/ops/client_mtls_cert.sh selftest` 通过（签发/验签/吊销 CRL 拒绝/重签/状态）。
- **契约生成命令与三端校验 CI**：`python3 scripts/contract/check_client_access_contract.py`（`--write` 生成镜像）本仓校验通过；后端 `ci.yml` repo-sanity 已加单仓校验 step；SDK `cross-repo-pin.yml` 在 `release/**` 执行三仓校验。
- **SDK**：生成常量与后端契约一致；认证媒体默认开启且无 query token；流式/上传/刷新/吊销用例通过；tarball 与 pin 校验 CI 已就绪（见 Phase 2 记录）。
- **前端**：真实客户端 mTLS 证书装载 + 证书供应/轮换/状态脚本可用，证据/威胁模型与回归测试一致；强制部署下 `client-proof.spec.ts` 覆盖登录/刷新/媒体/访客/吊销重绑、attestation nonce/Proof 绑定等链路。

**外部条件阻塞项（未伪造通过）**：
1. **真实 attestation verifier 切 production**：需 Android Play Integrity（Google 服务账号 JSON）与 iOS DeviceCheck（Apple `.p8` + Key ID + Team ID）凭据、独立主机/容器的非本机 HTTPS verifier 服务及主栈 `docker/deploy/synapse-data/attestation_verifier_token`；就绪后按 `docker/deploy/attestation-verifier.production.env.example` 设置主栈 `.env`：`ATTESTATION_VERIFIER_MODE=production`、`ATTESTATION_VERIFIER_EMBEDDED=false`、`CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER=false`、`ATTESTATION_VERIFICATION_URL=https://<verifier-host>/v1/client-attestation`，同时将 `homeserver.yaml` 恢复 `require_attestation: true` 与 `android/ios: required`，重启后跑 `client_access_gray_acceptance.py`（默认 `--attestation-policy required`）。缺少凭据期间参考部署为 mTLS + Proof 强制、attestation 非强制（development stub 仅在显式提供无效凭证时按契约拒绝）；2026-12-28 实测 `--attestation-policy optional` 16 项检查全部通过。
2. **告警外部通知**：需运维提供钉钉/企微 webhook 与共享密钥，在 `.env` 配置 `ALERT_FORWARD_URL`、`ALERT_FORWARD_FORMAT`、`ALERT_WEBHOOK_SECRET` 后触发测试告警复验到达；当前仅完成本地 mock 转发链路验证。

---

## 七、结论

本次优化把原方案收敛为“独立项目、认证方式收敛、后端密钥不出服务器、内部联邦、默认零影响、按模式启用”的实施蓝图：

- **认证方式收敛**：保留项目自身注册/登录、邮箱认证、超级管理员添加用户与密码；删除 OIDC/SAML/CAS/SSO 的代码、配置、feature、路由、flows、回退页、文档与测试；访客注册默认关闭，应用服务与 QR 登录按依赖评估保留为内部/辅助能力。
- **后端密钥安全**：后端私钥、HMAC 密钥、可选密码 pepper、管理员共享密钥、SMTP 口令只在服务器侧（env/挂载密钥文件/HSM/KMS）存在并支持 `kid` 轮换与脱敏；客户端只持有每安装实例密钥，前端逆向无法获取后端密钥或伪造令牌。
- **代码结构**：配置、中间件、存储、错误码、管理面、认证收敛、密钥模块与测试分层独立，默认不挂载新链路。
- **性能效率**：`matrix_open` 零额外开销；启用态不读 body、不逐请求查库、不逐请求读系统密钥库，密钥启动加载缓存，防重放与缓存均走轻量路径。
- **可维护性**：单一模式开关、版本化协议、统一错误码与可观测指标，移除外部 Web/上游生态与半成品 SSO 负担，密钥运维与契约同步有章可循，支持灰度与回滚。
- **行为不变性**：默认配置与保留功能的现有行为、输入输出、性能目标保持一致，所有访问策略改变仅在未来显式启用 `app_only` / `enforce` 后生效。
- **当前状态与未关闭项（2026-12-28 后端收口 + Phase 3/4 收尾）**：**三端代码与强部署链路已完成并通过验收；真实 attestation 与外部告警受外部凭据阻塞**。后端已落地契约单源与三端生成/校验脚本（`docs/contracts/client-access-contract.json` 与 `scripts/contract/check_client_access_contract.py`，已接入 `ci.yml` repo-sanity）、真实 attestation 生产适配器（Google Play Integrity / Apple DeviceCheck；App Attest 待接入）与平台包名映射、`app_only` 拒绝未显式放行的 development stub、mTLS `off/optional/required` 灰度与证书签发/吊销/CRL 脚本、完整分层密钥与轮换演练、告警转发能力；参考部署已 `CLIENT_ACCESS_MTLS_MODE=required`，且因缺少平台证明凭据已临时切为 mTLS + Proof 强制、attestation 非强制（`require_attestation=false`，android/ios `optional`，灰度验收 `--attestation-policy optional` 16 项通过），Tjg 已接入客户端 mTLS 证书装载与证书供应/轮换脚本，SDK/前端回归与 `client-proof.spec.ts` E2E 已就绪。尚待外部条件：Google Play Integrity / Apple DeviceCheck 凭据 + 独立生产 verifier HTTPS 地址 + 共享 Token 后切 `ATTESTATION_VERIFIER_MODE=production` 并恢复 attestation required，以及钉钉/企微 webhook 后复验外部告警到达（仅完成本地 mock 验证）。后续实现与评审以 6.7、6.8、6.10 与契约单源为共同验收基线；`app_only` 不能替代真实 attestation、客户端证书与客户端采集接入的验收。
