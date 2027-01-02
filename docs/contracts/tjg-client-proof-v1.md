# TJG-Client-Proof v1 协议契约

- 状态：生效（`client_access.proof_version = 1`）
- 适用范围：`synapse-rust` 服务端中间件与 `Tjg` 客户端（含 Tauri Rust 侧 `device_identity`）
- 设计背景：`docs/CLIENT_ACCESS_SECURITY_OPTIMIZATION_2026-12-27.md` §3.3
- 固定测试向量：`docs/contracts/fixtures/tjg-client-proof-v1-vectors.json`
- 匿名路由共享清单：`docs/contracts/fixtures/tjg-client-proof-v1-routes.json`
- 契约单源：`docs/contracts/client-access-contract.json`

本文是前后端唯一权威的字节级契约。机读单源为 `docs/contracts/client-access-contract.json`，其中 `anonymous_paths`/`non_anonymous_examples` 生成并校验 `tjg-client-proof-v1-routes.json`，`exempt_path_prefixes`、`proof_retryable_codes`、`reauth_required_codes`、`headers`、`error_codes`、`attestation`、`mtls`、`media` 固化跨端约束；校验脚本 `python3 scripts/contract/check_client_access_contract.py` 同步校验 Rust 常量与路由（`synapse-services/src/client_access/proof.rs`、`synapse-web/src/middleware/client_access/{binding,proof}.rs`）、SDK `src/@types/errors.ts` 与三端镜像（后端 routes/vectors fixture、SDK `docs/contracts/client-access-contract.json` 及 vectors fixture、Tjg `clientProofRoutes.json` 与 vectors fixture），差异会逐项列出。`--write` 由单源重生成后端 routes fixture、SDK 契约镜像并同步 Tjg/SDK fixture；契约变更后的唯一更新流程是先运行 `--write` 再运行无参数校验。实现与本契约不一致时，以固定 fixture 与单源校验结果为准。

## 1. 协议版本与请求头

当前唯一支持的版本为 `1`（`X-Tjg-Proof-Version: 1`）。`client_access.proof_version` 配置必须为 `1`，其它值在启动期拒绝。

| 请求头 | 必需场景 | 语义 |
|---|---|---|
| `X-Tjg-Proof-Version` | 所有受保护请求 | 固定字符串 `1` |
| `X-Tjg-Install-Id` | 所有受保护请求 | 每次安装生成的安装 ID，1..=128 字节 |
| `X-Tjg-Key-Id` | 所有受保护请求 | 设备 P-256 公钥指纹（见 §4），1..=128 字节 |
| `X-Tjg-Timestamp` | 所有受保护请求 | Unix 毫秒时间戳（十进制整数） |
| `X-Tjg-Nonce` | 所有受保护请求 | base64url 随机值，长度 16..=64，字符集 `[A-Za-z0-9_-]` |
| `X-Tjg-Token-Hash` | 所有受保护请求（必需） | `anonymous` 或 64 位小写十六进制 SHA-256 |
| `X-Tjg-Public-Key` | 匿名路由（登录/注册/匿名探测，见 §2.4） | `base64url(规范化 JWK JSON)`，无填充；匿名请求可携带用于本次验签，但服务端仅在登录/注册等会话签发成功时持久化安装绑定，匿名探测不提前绑定账号 |
| `X-Tjg-Proof` | 所有受保护请求 | `v1.<payload>.<signature>`（见 §3） |
| `X-Tjg-Attestation` | 平台策略为 `required` 时必需；`optional` 时可选 | 应用证明凭证，摘要纳入签名原文第 9 行；由配置的验证服务校验 |
| `X-Tjg-Platform` | 建议所有请求 | 客户端平台（`windows`/`macos`/`linux`/`android`/`ios` 等），用于应用证明平台策略分组；缺失按 `unknown` |
| `X-Tjg-Key-Backing` | 可选（匿名与刷新请求，尤其是登录/注册/访客注册/刷新） | 设备私钥托管方式，服务端归一化为 `hardware`/`software`/`unknown` 用于指标与审计 |

所有请求头值两侧均做首尾空白 trim；空值视为缺失。每次发送（包括重试）都必须重新生成 `X-Tjg-Timestamp` 与 `X-Tjg-Nonce`，不得复用旧 Proof。

## 2. 载荷与签名原文

### 2.1 Proof 载荷（payload JSON）

`X-Tjg-Proof` 的第二段为载荷 JSON 的 base64url（无填充）编码，字段固定为：

```json
{
  "install_id": "install-7f3a9c2e5b1d4a60",
  "key_id": "Ha6FR6D_fNdqGQdonJ4kpA",
  "ts": 1790000000000,
  "nonce": "anon-login-nonce-0001",
  "method": "POST",
  "path": "/_matrix/client/v3/login",
  "token_hash": "anonymous"
}
```

- `ts` 为毫秒整数，必须与 `X-Tjg-Timestamp` 一致；
- `method` 必须为请求方法的大写形式（服务端按大小写不敏感比较，但签名原文使用大写）；
- `path` 必须与请求的 `path_and_query` 完全一致（含 query，不含 scheme/host）；
- 载荷字段必须与对应请求头逐项一致，任何不一致均拒绝；
- 服务端只接受上述字段，载荷中出现未知字段不构成扩展点（v1 不扩展）。

### 2.2 签名原文（signing input）

签名原文为 UTF-8 字符串，默认固定 8 行、以单个 `\n` 连接，**末尾没有换行符**。
启用应用证明并携带 `X-Tjg-Attestation` 时，在上述 8 行之后追加第 9 行 `sha256_hex(attestation.trim())`（小写十六进制），把凭证绑定到设备 Proof；未携带该头时保持原 8 行契约兼容：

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

等价模板：`v1\n{install_id}\n{key_id}\n{ts}\n{nonce}\n{METHOD}\n{path}\n{token_hash}`。

### 2.3 `token_hash` 语义

| 路由语义 | 值 |
|---|---|
| 匿名（登录 / 注册 / 访客探测 / 密码重置等匿名入口，见 §2.4） | 字面量 `anonymous` |
| 普通已认证请求 | `lowercase_hex(sha256(access_token 原始字符串 UTF-8))` |
| 刷新（`POST .../refresh`） | `lowercase_hex(sha256(refresh_token 原始字符串 UTF-8))` |

`token_hash` 只对 Token 原文做 SHA-256，不包含 `Bearer` 前缀，不做二次编码。所有受保护请求都必须携带非空的 `X-Tjg-Token-Hash`（包括匿名首次绑定与匿名后续请求），且请求头值与载荷 `token_hash`、服务端按路由语义计算的预期值三者一致；请求头缺失或为空按缺少必需头拒绝，返回 `M_CLIENT_PROOF_REQUIRED`。刷新请求的 Handler 还会校验请求体中的 refresh token 哈希与上述值一致。

### 2.4 匿名路由分类

以下路径（精确匹配，r0 与 v3 双前缀）按匿名语义校验 `token_hash = anonymous`：

- `/_matrix/client/{v3,r0}/login`
- `/_matrix/client/{v3,r0}/register`
- `/_matrix/client/{v3,r0}/register/available`
- `/_matrix/client/{v3,r0}/register/email/{requestToken,submitToken}`
- `/_matrix/client/{v3,r0}/account/guest`（访客能力探测/访客信息，未鉴权 `GET` 期望 401/403）
- `/_matrix/client/{v3,r0}/account/password`
- `/_matrix/client/{v3,r0}/account/password/email/{requestToken,submitToken}`
- `/_synapse/admin/v1/register`、`/_synapse/admin/v1/register/nonce`

`POST` 且路径以 `/refresh` 结尾按刷新语义校验；其余路径按已认证语义校验，例如 `/_matrix/client/v3/account/deactivate`、`/_matrix/client/v3/account/guest/upgrade` 等必须携带 access token 并按已认证语义签名（`X-Tjg-Token-Hash = sha256(access_token)`，不附带 `X-Tjg-Public-Key`）。

上述清单的唯一来源为 `docs/contracts/client-access-contract.json` 的 `anonymous_paths`/`non_anonymous_examples`（由脚本生成 `docs/contracts/fixtures/tjg-client-proof-v1-routes.json`）；修改匿名路径时必须同步服务端 `proof_route_kind`、客户端 `clientProofRoutes.json` 与本契约，并运行 `python3 scripts/contract/check_client_access_contract.py`。

### 2.5 豁免路径（不校验 Proof）

- `/health`、`/_matrix/client/versions`、`/_matrix/client/v3/versions`
- `/.well-known/*`
- `/_matrix/federation/*`、`/_matrix/key/*`
- `/_synapse/worker/*`
- 应用服务内部通道：`/_matrix/client/v3/appservice/*`、`/_matrix/client/v1/appservice/*`、
  `/_matrix/client/unstable/io.element.msc4512/appservice/*`、`/_matrix/app/v1/*`、
  `/_matrix/client/v1/user/*/appservice`

`app_only` 模式下，浏览器回退页（`/_matrix/static/client/login*` 与 `/_matrix/client/*/fallback/web`）直接拒绝。

`/_matrix/client/versions` 响应包含 `X-Tjg-Server-Time`（Unix 毫秒）并在 CORS 中暴露，供客户端在登录前主动校准 Proof 时间戳偏移；Proof 相关错误响应同样附带该头，供重试前校准。客户端在响应头不可读时仍可按本地时钟继续并依赖服务端时间窗校验。

## 3. 线格式与签名编码

```text
X-Tjg-Proof = "v1." + base64url_nopad(payload_json_utf8) + "." + base64url_nopad(signature_r||s)
```

- base64url 一律使用无填充（RFC 4648 §5）字母表；服务端解码时容忍尾部的 `=` 填充，但编码端必须无填充；
- 签名算法固定 `ES256`（P-256 / secp256r1 ECDSA + SHA-256）；
- 签名为固定 64 字节 `r || s`（各 32 字节大端），不是 DER 编码；客户端从 DER 转换时必须严格校验 DER 结构。

## 4. 公钥 JWK 与 `key_id`

- 公钥为 P-256 JWK，字段固定为 `{"crv":"P-256","kty":"EC","x":"<base64url(32字节)>","y":"<base64url(32字节)>"}`，禁止携带 `d`（私钥材料不得上行）。
- 规范化 JSON：对象键按字典序排列、无多余空白，即 `{"crv":"P-256","kty":"EC","x":"...","y":"..."}`。
- `key_id = base64url_nopad(sha256(规范化 JWK UTF-8 的前 16 字节))`（22 个字符）。
- `X-Tjg-Public-Key` 的值为 `base64url_nopad(规范化 JWK UTF-8)`；也可以直接传原始 JWK JSON（服务端对解码失败的输入不做宽容）。客户端统一按 base64url 传递。
- 服务端由公钥重算 `key_id`，必须与 `X-Tjg-Key-Id` 一致；注册绑定后以 `key_id` 为主键索引设备安装。

## 5. 校验流程与时序约束

1. 检查 `X-Tjg-Proof-Version == "1"` 与各必需头；
2. 校验时间戳：`|now_ms - ts| <= proof_max_clock_skew_seconds * 1000`（默认 60 秒，允许范围 10..=600）；
3. 校验 nonce 字符/长度，并在验签通过后通过 Redis 单命令 `SET NX PX` 占用 `client:proof:nonce:{key_id}:{nonce}`，TTL 为 `proof_nonce_ttl_seconds`（默认 120 秒，必须 ≥ 时钟偏差）；`app_only`/enforce 模式下 Redis 不可用时 fail-closed（返回 500 `M_UNKNOWN`，不退回单进程内存表），`audit` 模式才允许本地回退并记录告警；
4. 按路由语义取得设备公钥：匿名路由若携带 `X-Tjg-Public-Key` 则用该次公钥验签（不立即持久化安装绑定，匿名探测不产生账号绑定；安装记录仅在登录/注册/访客注册等成功签发会话时写入）；匿名路由省略公钥与已认证/刷新请求取 `client_installations` 记录（缓存未命中回源数据库）；设备不存在或已吊销即拒绝；
5. 重算 `key_id`、核对载荷与请求头、核对 `token_hash`，最后执行 ES256 验签；
6. 非匿名请求同时校验 access/refresh token 的 `token_client_bindings` 绑定与 `install_id`/`key_id`/`user_id`/`device_id` 一致性。

时间窗校验失败、字段不一致、缺少 `X-Tjg-Token-Hash`、未知设备或验签失败均映射为 `M_CLIENT_PROOF_REQUIRED`（HTTP 401）；Token 绑定不一致映射为 `M_CLIENT_BINDING_MISMATCH`（HTTP 403）。

### 5.1 绑定生命周期与多账号

- 同一设备安装（`install_id`）可以关联多个账号：`client_installation_users` 保存安装与账号的映射，`token_client_bindings` 保存 Token 的 `user_id`/`device_id` 归属；列表与清理均按账号和设备维度精确执行，不因同设备上存在其他账号而误删。
- 自助改密、账号停用/删除、管理员批量停用、管理员驱逐、设备吊销、单设备登出与 Guest 注册/升级都会同步清理对应绑定；`logout_devices=true` 清理该账号全部设备的绑定，`logout_devices=false` 仅保留当前设备绑定。
- 签发新会话时绑定写入失败会在 `app_only` 下撤销已签发的 access/refresh token，避免返回未绑定的孤儿 Token；清理任务不再受 `client_access.mode` 门控，回滚到 `matrix_open` 后仍按 TTL 回收过期绑定与孤儿安装关联。
- 已吊销的设备安装（`status = 'revoked'`）不能被后续请求重新激活；客户端必须生成新的安装身份重新绑定。
- 刷新轮换（`POST /refresh`）在同一事务内显式吊销旧 access token（保留行并置 `is_revoked=TRUE`、写黑名单兜底）、解绑旧 access/refresh 绑定并清理 token/撤销/绑定缓存；旧 access token 即使缓存失效后仍固定返回 401。旧 refresh token 以 CAS 标记 `Rotated`，再次使用会触发该设备会话链的重放吊销。
- 运维移除 `token_signing` 的非 active 旧 `kid` 时，该 `kid` 对应的已绑定会话（access/refresh）被定向吊销，客户端刷新失败后需重新登录；当前 `active_kid` 的会话不受影响。旧 `active_kid` 被移除时触发应急轮换，吊销全部会话与绑定。

## 6. 错误码

| `errcode` | HTTP | 触发条件 |
|---|---|---|
| `M_CLIENT_PROOF_REQUIRED` | 401 | 缺少/无效 Proof、缺少 `X-Tjg-Token-Hash`、版本不支持、时间戳超窗、nonce 格式非法、公钥/`key_id` 不符、载荷与头/请求不匹配、验签失败、首次绑定冲突 |
| `M_CLIENT_PROOF_REPLAY` | 403 | nonce 在 TTL 内已被使用 |
| `M_CLIENT_FORBIDDEN` | 403 | Origin 不在允许列表、`require_origin=true` 时缺少/非法 `Origin`、`app_only` 访问浏览器回退页、`mtls_mode=required` 缺少可信 mTLS 客户端证书（`mtls_required`）或 `optional`/`required` 下证书无效（`mtls_invalid`） |
| `M_CLIENT_REVOKED` | 403 | 设备安装已吊销 |
| `M_CLIENT_ATTESTATION_REQUIRED` | 403 | 当前平台策略为 `required` 时缺少凭证、验证服务返回 `valid`/`integrity_ok` 为 false 或缺失、nonce/challenge 不匹配、包名不匹配、凭证过期；客户端应升级或重新采集证明，不得绕过 |
| `M_CLIENT_ATTESTATION_UNAVAILABLE` | 503 | 应用证明验证服务临时不可用（网络错误、超时、非 2xx、响应超限/非法 JSON）；客户端应退避重试，不应提示升级客户端 |
| `M_CLIENT_BINDING_MISMATCH` | 403 | Token 未绑定、绑定类型不符（access/refresh）、`install_id`/`key_id` 与绑定不一致、`token_hash` 不匹配 |

## 7. 应用证明与 mTLS（可选增强）

- 应用证明平台策略：`X-Tjg-Platform` 按 `android`、`ios`（含 `iphone`/`ipad`）、`desktop`（其它非空值）与 `unknown` 分组。`client_access.attestation_platform_policy` 可为各分组配置 `exempt`/`optional`/`required`（默认：`desktop` 恒为 `optional` 且禁止配置为 `required`；`android`/`ios`/`unknown` 由 `require_attestation` 决定，`true` 为 `required`、`false` 为 `exempt`）。`require_attestation=true` 且显式 policy 未对任何 `android`/`ios`/`unknown` 生效为 `required` 时启动校验拒绝。未配置 `attestation_verification_url` 且存在 `required` 策略时启动校验拒绝。
- 凭证校验：`require_attestation=true` 或平台策略为 `required` 时，客户端必须在 `X-Tjg-Attestation` 提供凭证，并按 §2.2 将凭证摘要纳入签名原文；`optional` 平台未提供凭证时放行，提供凭证时照常校验；`exempt` 平台不调用验证服务。平台期望包名优先取 `client_access.attestation_expected_package_names`（`android`/`ios`，默认 `com.tjg.app`/`com.tjg.ios`），兼容回退 `attestation_expected_package_name`。服务端在 Proof 验签与 nonce 防重放通过后 POST `attestation_verification_url`，请求体 `{"attestation": "...", "install_id": "...", "key_id": "...", "nonce": "...", "challenge": "...", "platform": "...", "expected_package_name": null | "...", "timestamp_ms": ..., "method": "...", "path": "..."}`（身份、`nonce`/`challenge` 与请求上下文取自已验签 Proof，`expected_package_name` 按平台解析）。响应需 2xx 且 JSON `{"valid": true}` 或 `{"integrity_ok": true}`（任一项显式为 `false` 视为无效）；`nonce`/`challenge` 在不要求严格绑定的模式可省略，但出现时必须与请求 nonce 一致；`attestation_verifier_mode=production` 时强制要求 `nonce` 与 `challenge` 均存在且等于请求 nonce，`package_name` 必须等于平台期望包名否则返回 403 `M_CLIENT_ATTESTATION_REQUIRED`；可选返回 `expires_at_ms`（服务端时间校验）与 `expires_in_seconds`（限制缓存 TTL）。验证服务调用可配置 `attestation_verifier_auth_token`（`env:`/`file:`/`kms:`/`hsm:` SecretRef，以 `Authorization: Bearer` 发送）；结果缓存键包含 `install_id`、`key_id`、本次 Proof `nonce` 与 attestation 摘要（`attestation_cache_ttl_seconds`，默认 60 秒，0 禁用），不同请求 nonce 不复用验证结果。凭证无效/过期/包名或 nonce 不匹配返回 403 `M_CLIENT_ATTESTATION_REQUIRED`；网络错误、超时、非 2xx、响应超限或非法 JSON 返回 503 `M_CLIENT_ATTESTATION_UNAVAILABLE`（fail-closed，响应体上限 64 KiB）。
  - `attestation_verifier_mode`：默认 `production`（配置层）；`production` 启动要求 HTTPS 且非回环 `attestation_verification_url`、非空 `attestation_verifier_auth_token`、且所有 `required` 平台已配置包名；`development`（别名 `dev`、`dev_stub`）仅用于本地/测试契约验证器，启动打印告警；`mode=app_only` 且仍为 `development` 时必须显式设置 `client_access.allow_development_verifier=true`（仅测试环境），否则启动校验直接拒绝。部署侧切换 `CLIENT_ACCESS_ATTESTATION_VERIFIER_MODE=production` 时必须同时设置 `ATTESTATION_VERIFIER_EMBEDDED=false`、`CLIENT_ACCESS_ALLOW_DEVELOPMENT_VERIFIER=false`、`ATTESTATION_VERIFICATION_URL=https://<独立 verifier 主机>/v1/client-attestation`（非回环）并提供非空共享 Bearer Token 文件；`deploy.sh` 与容器 `entrypoint.sh` 通过共用脚本 `docker/scripts/check_client_access_runtime_env.sh` 在启动前 fail-fast，独立 production verifier 配置占位示例见 `docker/deploy/attestation-verifier.production.env.example`。部署锁定环境（`SYNAPSE_DEPLOYMENT_LOCKDOWN=1`）强制 `production`；development 契约 stub 仅允许本地非锁定开发栈显式启用。
  - 内嵌验证器 `src/bin/attestation_verifier.rs`（`ATTESTATION_VERIFIER_MODE=development|production`，`ATTESTATION_VERIFIER_EXPECTED_PACKAGE_NAMES=android=...,ios=...`）：`development` 为契约 stub；`production` 支持 Google Play Integrity（service account OAuth2 + `decodeIntegrityToken`，校验 nonce/package/timestamp/verdict）与 Apple DeviceCheck（ES256 JWT + `validate_device_token`；DeviceCheck 不内嵌 nonce，防重放由 Proof 的 nonce/timestamp 保证）；App Attest 适配器尚未实现，列为真实客户端接入阶段待办项。
- `mtls_mode`：`off` / `optional` / `required`（默认 `off`；显式 `mtls_mode` 优先于旧 `require_mtls`，旧 `require_mtls=true` 等价于 `required`）。服务端本身不终结 TLS，由可信网关（`mtls_trusted_proxies` 中的 IP/CIDR）终止 mTLS 并透传已验证客户端证书头（`mtls_client_cert_header`，默认 `x-forwarded-client-cert`，支持纯 PEM、percent-encoded PEM 与 XFCC `Cert="..."`）。`optional` 下未携带证书放行、携带但无效拒绝（`mtls_invalid`）；`required` 下缺失（`mtls_required`）或无效（`mtls_invalid`）均返回 403 `M_CLIENT_FORBIDDEN`。配置 `mtls_allowed_cert_sha256` 时还会校验证书 DER 的 SHA-256 指纹白名单；白名单为空时必须显式设置 `mtls_trust_gateway_chain_validation: true` 才允许启动，确认由网关负责证书链与吊销校验。多级代理通过 `mtls_trusted_proxy_hops`（含直连 peer 的总层数）与 `mtls_proxy_chain_header`（默认 `x-forwarded-for`）校验：链头条目数必须精确等于 hops，首条为未命中可信代理网段的客户端地址，其余每一级中间代理都必须命中 `mtls_trusted_proxies`；可选的 `mtls_allowed_forwarder_identities` 要求 XFCC `By` 命中指定网关身份。非可信 peer 注入的头或链不完整的请求一律拒绝。网关必须覆盖/清理入站 `X-Forwarded-Client-Cert`（示例见 `docker/deploy/nginx/conf.d/client-mtls.conf.example`），否则伪造证书头会穿透到应用。证书生命周期统一由 `scripts/ops/client_mtls_cert.sh` 管理（`init`/`issue`/`revoke`/`crl`/`status`，默认目录 `docker/deploy/ssl`）：CA 数据库 `mtls-ca/`、`client-ca.crl` 由脚本维护；nginx 配置 `ssl_crl /etc/nginx/ssl/client-ca.crl`，吊销后需刷新 CRL 并分发/确保网关加载最新 CRL，CRL 默认 30 天有效期需周期性刷新。deploy.sh 调用脚本签发测试客户端证书 `client-tjg`；参考部署已切 `CLIENT_ACCESS_MTLS_MODE=required`（`docker/deploy/.env` 显式 required，compose 对 synapse/worker 默认 required；`homeserver.yaml` 的 `:-optional` 仅兜底本地/CI 开发栈），真实客户端证书与契约文件已分发到 `Tjg/certs/client-mtls/`（含 `HANDOFF.md` 与 `handoff-manifest.json`；只交付客户端证书/私钥/CA 与契约文件，后端 `client-ca.key`、`key.pem`、`rootCA-key.pem`、`attestation_verifier_token`、token 签名私钥、email HMAC/password pepper、`.env`、Google/Apple 凭据严禁交付前端）。
- `require_origin`：默认 `false` 兼容不发送 `Origin` 的原生客户端；设为 `true` 时缺失/非法 `Origin` 返回 `M_CLIENT_FORBIDDEN`。`Origin` 仅作为浏览器来源辅助约束，不能替代 Proof。
- 设备密钥 backing 上报：客户端需持久化最近一次设备密钥 `backing`/`degraded` 状态；当硬件密钥不可用回退为软件密钥时，记录本地告警、向用户展示降级提示，并在匿名/刷新请求（重点为登录/注册/访客注册/刷新）携带 `X-Tjg-Key-Backing`（`hardware`/`os_keystore`/`secure_enclave`/`android_keystore`/`keychain`/`strongbox` 归一化为 `hardware`；`software`/`memory`/`file` 归一化为 `software`；其它/缺失为 `unknown`）。服务端记录 `client_access_key_backing_reports_total{backing}` 指标，并在登录与 refresh 重绑时写入 `event=client_key_backing` / `client_key_backing_refresh` 的结构化审计日志（含平台、key_id、install_id）；`software` 额外输出 `tracing::warn!`。

## 8. 固定测试向量

`docs/contracts/fixtures/tjg-client-proof-v1-vectors.json` 是版本化共享 fixture，包含：

- `test_key`：仅用于测试向量的 P-256 密钥对、规范化 JWK 与 `key_id`；
- 9 条 `vectors`：4 条有效向量（匿名首次绑定、匿名省略公钥、带 query 的已认证请求、刷新请求）与 5 条无效向量（时钟偏差越界、`token_hash` 不匹配、路径不匹配、`key_id` 不匹配、签名篡改）；
- 每条向量包含完整请求头、载荷、签名原文、`X-Tjg-Proof`、服务端校验上下文（`verify`）与期望结果（`expected`）。

消费方：

- 服务端：`synapse-services/src/client_access/proof.rs` 的 `shared_fixture_vectors_match_protocol_contract` 测试逐条调用 `verify_proof_headers`；
- 客户端 Rust：`Tjg/src-tauri/src/utils/device_identity.rs` 的 `shared_protocol_fixture_vectors_verify_with_device_identity` 测试重算 `key_id`、签名原文并执行 P-256 验签；
- 客户端 JS：`Tjg/src/services/matrix/network/__tests__/clientAuthProof.test.ts` 用 fixture 校验请求头映射。

`Tjg/src/services/matrix/network/__tests__/fixtures/tjg-client-proof-v1-vectors.json` 必须与本文档 fixture 逐字节一致（新增/修改向量时两侧同步提交）。

### 8.1 匿名路由共享清单

`docs/contracts/client-access-contract.json` 是机读契约单源，其中 `anonymous_paths` / `non_anonymous_examples` 固化 §2.4 的匿名路由分类，`exempt_path_prefixes` / `exempt_suffix_rules` 固化豁免路由，`proof_retryable_codes` / `reauth_required_codes` 固化客户端错误分类，`headers`、`error_codes`、`attestation`、`mtls`、`media` 固化跨端约束；`docs/contracts/fixtures/tjg-client-proof-v1-routes.json` 与 `matrix-js-sdk/docs/contracts/client-access-contract.json` 由脚本从该单源生成，是 Rust、SDK 与 TS 的共享契约：

- 服务端：`synapse-web/src/middleware/client_access/tests.rs` 的 `route_kind_matches_shared_contract_fixture` 测试逐项校验 `proof_route_kind`；`scripts/contract/check_client_access_contract.py` 另行校验 `proof.rs` 头常量/错误码、`binding.rs` 匿名路由与 `middleware/proof.rs` 豁免路由，不一致时列出缺失/多余项；
- SDK：`matrix-js-sdk/docs/contracts/client-access-contract.json` 与 vectors fixture 由脚本生成/校验字节一致，`spec/unit/client-access-contract.spec.ts` 校验 `src/@types/errors.ts` 的头常量、错误码、HTTP 状态、重试/重新认证分类与 vectors 哈希；
- 客户端 JS：`Tjg/src/services/matrix/network/clientProofRoutes.json` 与 vectors fixture 和后端 fixture 逐字节一致，运行时由 `clientAuthProof.ts` 直接导入，测试校验匿名/已认证语义与 fixture 对齐；`--write` 会同步这三端镜像。

## 9. 升级与兼容性要求

- 协议变更必须升版本（`X-Tjg-Proof-Version`），不得在 v1 内改变字段含义或编码规则；签名原文唯一兼容扩展为 §2.2 约定的 attestation 第 9 行（未携带 attestation 时严格保持原 8 行）；
- 服务端在 `client_access.mode=audit` 阶段只记录不拦截，便于客户端灰度；切到 `app_only` 前客户端必须以 `VITE_CLIENT_PROOF_MODE=enforce` 发布并确保设备身份密钥可用；
- 客户端遇到 `M_CLIENT_PROOF_REQUIRED`/`M_CLIENT_PROOF_REPLAY` 应使用新 nonce/timestamp 重签重试一次；遇到 `M_CLIENT_ATTESTATION_UNAVAILABLE` 应退避重试；遇到 `M_CLIENT_REVOKED` 应清理会话并重新走设备绑定；遇到 `M_CLIENT_ATTESTATION_REQUIRED`/`M_CLIENT_FORBIDDEN` 应提示客户端升级或环境不受支持，不得绕过。
