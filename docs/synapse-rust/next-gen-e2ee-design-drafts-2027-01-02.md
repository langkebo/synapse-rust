# 下一代 E2EE 设计草案：#6–#10（ADR 汇总）

> 日期：2027-01-02
> 对应方案：[下一代端到端加密、去中心化 IM 演进方案](../next-gen-e2ee-im-plan-2027-01-01.md) §6
> 范围：PQ 混合密钥交换与双签名（#6）、MLS-over-Matrix（#7）、sealed sender / relay token
> 与元数据最小化（#8）、Worker 多实例参考拓扑与 Cell 化（#9）、AI Agent E2EE 能力模型与
> 端侧助手（#10）。本文只给设计决策、边界与验收口径，不引入未经审计的密码学实现。

## 0. 通用约束

- 不破坏现有 Matrix 客户端互操作面：新能力默认由能力协商/房间版本门控，旧客户端走兼容路径；
- 密码学原语只使用审计过的库（vodozemac、OpenMLS、libcrux/RustCrypto 等），禁止自研；
- 服务端不得成为明文可见性或密钥托管的绕过点；新增端点必须登记路由契约与错误语义；
- 任何降级（PQ 到经典、MLS 到 Megolm、sealed sender 到普通投递）必须可观测且不得静默；
- 每项落地都必须带威胁模型、回归测试、变异验证与回滚开关。

## 1. ADR-006：PQ 混合密钥交换与双签名（Top 10 #6）

**决策**：设备会话采用 `X25519 + ML-KEM-768` 混合 KEM（PQXDH 方向），身份签名采用
`Ed25519 + ML-DSA` 双签双验；协商结果写入密钥能力字段并在签名中绑定，禁止仅经典算法
静默通过。

**边界**：

- 复用已审计库的 ML-KEM/ML-DSA 实现，不自研封装原语；依赖未通过审计与体积/性能门禁前，
  不进入生产默认路径；
- 服务端只转发/验证声明与签名，不产生或托管长期私钥；
- 混合协商必须验证两条共享秘密都参与密钥派生（用 HKDF 绑定 transcript），任一算法缺失即
  拒绝而非降级；
- key upload、设备验证与 key backup 的签名格式需同步扩展，兼容只支持 Ed25519 的旧设备。

**实现状态（2027-01-02）**：`synapse-e2ee/src/pq_hybrid.rs`（9 个单测通过）已落库 PoC：
- KEM：`X25519 + ML-KEM-768`，共享秘密经 HKDF-SHA256 绑定完整 transcript，拒绝全零/非贡献秘密；
- 签名：`Ed25519 + ML-DSA-65` 双签双验（`ml-dsa 0.1.3`）；公钥/签名线格式要求两半同时存在，
  `from_bytes` 拒绝经典-only 截断，`negotiate_hybrid_suite` 缺失任一 PQ 算法返回
  `DowngradeNotPermitted`（无静默降级）；
- **上传/HTTP 接线（2027-01-02）**：`pq_key_upload_message` 以域分离 + 长度前缀绑定
  `user_id`、`device_id`、`algorithms` 与双公钥；`HybridVerifyKey::from_bytes` 收紧为 1984
  字节定长。`synapse-e2ee/src/pq_hybrid_service.rs`（+6 单测）校验双签、强制两个 PQ 算法
  同时出现、要求签名公钥的 Ed25519 半段等于设备已上传的 `ed25519` 身份键（仅持有 access
  token 无法注入新 PQ 身份），仅存公钥。`synapse-web/src/routes/pq_hybrid.rs` 提供
  `PUT /_matrix/vendor/v1/pq_hybrid/keys`（要求 token 设备与 body `device_id` 一致）与
  `GET /_matrix/vendor/v1/pq_hybrid/keys/{user_id}/{device_id}`；配置
  `synapse-common/src/config/pq_hybrid.rs` 的 `enabled` 默认 false（关闭时全部 404）。
  缺任一 PQ 算法返回 400 并累加 `pq_hybrid_downgrade_rejections_total`，失败上传不落存储，
  错误/告警日志不含密钥材料。`tests/integration/api_pq_hybrid_tests.rs` 3 用例通过。
- 依赖：新增 `ml-kem 0.3`（0.3.7）、`ml-dsa 0.1`（0.1.3）、`x25519-dalek 3.0`。ML-KEM 私钥
  导出采用 FIPS 203 的 64 字节 seed 形态（`ML_KEM_768_DK_LEN=64`），随机数复用工作区
  `rand` 的 `OsRng`（`try_fill_bytes` fail-closed），因此依赖分裂门禁保持 10 组不上升。

**依赖门控说明**：`ml-dsa` 0.1.3 的 README 自述尚未完成独立第三方审计，`ml-kem 0.3.7` 属
RustCrypto 生态；二者当前仅用于 PoC，生产默认关闭，需通过维护状态/体积/各平台性能基线及
独立审计后再灰度。**本轮审计结果（2027-01-02）**：
- `cargo deny check licenses bans sources` 通过；
- `cargo deny check -d advisories`（本地 advisory DB）通过；
- `ml-dsa 0.1.3` 与 `ml-kem 0.3.7` 许可证均为 `Apache-2.0 OR MIT`，来源为
  `github.com/RustCrypto/signatures` / `github.com/RustCrypto/KEMs`；
- `ml-dsa` README 明确标注“从未独立审计，USE AT YOUR OWN RISK”，故仍不进入生产默认路径。

**互操作测试向量（2027-01-02）**：新增 [`pq-hybrid-test-vectors.json`](./pq-hybrid-test-vectors.json)
与 `pq_hybrid_interop_vectors_known_answer` KAT 单测：固定种子覆盖混合 KEM 公钥/密文/共享密钥与
双签验证密钥/签名的确定性向量，正例校验解封装与验签、篡改密文/消息/双签任一或两半段拒绝，并
显式拒绝经典-only（X25519/Ed25519 截断）与 PQ-only（ML-KEM/ML-DSA 截断）输入；确定性封装仅以
`#[cfg(test)]` helper 暴露供向量复核，生产路径仍强制 OS 随机数。

**当前限制**：`PqHybridService` 的 key 存储为单进程内存态（重启/多 worker 不共享，后续
需持久化/Redis）；key backup、设备验证的混合签名扩展与旧设备零回归验收尚未完成。

**落地与验收**：

1. 互操作测试向量（经典仅 / PQ 仅 / 混合三组，正反例）——**已补 2027-01-02**；
2. 协商降级探测用例（服务端或对端裁剪算法时握手失败且指标记录原因）；
3. 依赖门控：许可证、维护状态、体积与各平台性能基线复核通过后再灰度；
4. 回滚：能力字段关闭后回到现有 Curve25519/Ed25519 流程，不改变已存密文可读性。

## 2. ADR-007：MLS-over-Matrix 与双栈迁移（Top 10 #7）

**决策**：新房间通过房间版本/能力协商启用 `MLS-over-Matrix` 封装——Matrix 事件仍承担房间
时间线、签名与联邦分发，事件内容承载 MLS 密文与成员变更提交；旧房间继续使用 Megolm，
提供显式迁移，不做静默协议切换。

**兼容边界**：

- 旧客户端无法解密 MLS 房间时必须明确显示“不支持该加密房间”，不得展示乱码或误判为空房；
- 成员变更/重密钥在 MLS 层完成，Matrix `m.room.member` 仍作为联邦可见的房间成员事实；
- 迁移采用逐房间开关与双栈过渡期（可读旧历史、新消息走 MLS 或先只读观察），禁止回写
  已发送的 Megolm 消息；
- 服务端不解析明文群组状态，只做路由、持久化与投递。

**实现状态（2027-01-02）**：`synapse-e2ee/src/mls_over_matrix.rs`（+tests，6 个单测通过）
已落 **Matrix 层互通测试骨架**：`m.mls.v1` 信封校验（算法钉死/base64/epoch）、设备能力门控、
`LegacyMegolm → Announcing → Active → RolledBack` 迁移状态机（存在旧设备时阻断激活、
`RollbackUnsafe` 保护、回滚后可重新公告）、epoch 乱序/重放拒绝、离线 `ToDeviceQueue`
按序投递 Welcome/GroupInfo、旧客户端遇 `m.mls.v1` fail-closed 拒绝。

**依赖阻塞（未完成）**：RFC 9420 协议级密码学互通需要接入 OpenMLS（`openmls` +
`openmls_rust_crypto`），当前依赖门控尚未通过（体积/编译时间/审计状态评审），因此
两成员建组/加入/更新密钥/移除、commit 冲突解决、跨 homeserver 互通等**尚未实现**，
不得视为已完成；上述骨架只锁定 Matrix 传输/迁移/拒绝语义。

**互通测试计划**：

1. 两客户端/两 homeserver 下创建 MLS 房间、加入、更新密钥、移除成员；
2. 成员并发变更（commit 冲突）与离线成员拉取补投；
3. 旧客户端加入 MLS 房间的拒绝/降级提示；
4. 迁移演练：Megolm 房间启用 MLS 后，旧历史可读、新消息互通、回滚房间能力后行为可预期；
5. 形式化/第三方密码学评审作为生产启用前门禁。

## 3. ADR-008：sealed sender / relay token / 元数据最小化（Top 10 #8）

**决策**：提供可选“隐私档位”，在保留 Matrix 事件与滥用治理的前提下，将发送方身份从
传输面解耦：客户端用发送者密封凭证换取短期 relay token，由 relay 做固定填充批量投递；
普通档位保持现有投递路径。

**威胁模型与约束**：

- 服务端最小化可见元数据：不记录精确发送者-接收者-时间三元组，日志仅保留聚合计数与
  token 使用次数；调试日志不得打印 token 或密封凭证；
- relay token 单次/短期有效、与房间/收件人范围绑定，支持撤销与速率限制；
- 滥用治理：保留举报与审计能力，但审计数据最小化并设定保留期；不能以隐私为由关闭
  防骚扰与反垃圾；
- 固定填充批量投递需评估延迟、带宽与移动端耗电，明确最大等待窗口与退避。

**实现状态（2027-01-02）**：`synapse-e2ee/src/sealed_sender.rs`（+tests，5 个单测通过）
已落库 PoC：
- `RelayTokenStore`：32 字节随机 token 仅存 SHA-256 哈希，绑定收件人 + 房间作用域，
  支持 TTL、`max_uses`、撤销、每房间窗口限流；`retains_plaintext_token` 可断言不存明文；
- `SealedEnvelope`：X25519 临时密钥 + HKDF-SHA256（transcript 绑定收件人/临时公钥/token
  哈希）+ ChaCha20Poly1305，256 字节桶对齐填充，`open_envelope` 校验 `expected_room_id`；
- `SealedDeliveryLog`：仅记录 `token_id`、收件人、房间、填充桶、密文长度与接收时间，
  不含发送者/明文 token/正文；解密后 payload 可定位 sender（供滥用举报）；
- **投递路由接线（2027-01-02）**：`SealedSenderService`（`synapse-e2ee`）持有哈希 token 存储、
  收件人 X25519 公钥、按收件人限界的有界 inbox 与有界投递日志；`synapse-web` 新增 7 个 vendor 路由：
  `PUT /_matrix/vendor/v1/sealed_sender/key`、`GET .../key/{user_id}`、
  `POST .../token`、`POST .../token/{token_id}/revoke`、`POST .../deliver`（不要求 access token，
  凭信封内 relay token）、`POST .../inbox/claim`。`POST .../token` 校验 room id 与调用者房间成员身份；
  `deliver` 仅校验信封线格式（X25519 公钥、256 字节桶密文长度）后按 token 存储的权威作用域
  redeem 并入队，先查 inbox 容量再 consume，失败不消耗 token；重放/撤销/过期/未知 token 统一
  401 `M_UNKNOWN_TOKEN`；错误与成功均计入 token 校验指标，日志只含 token_id/密文长度/填充桶。
  `sealed_sender.enabled` 默认 false（关闭时全部 404）；零值边界启动失败。
- **滥用举报端点（2027-01-02）**：新增 `POST /_matrix/vendor/v1/sealed_sender/report`，仅接受
  通过 access token 认证的收件人本人对已存在投递日志（`token_id` + `room_id`）的举报；校验
  投递日志必须匹配 reporter/recipient 与房间，否则统一 404 `M_NOT_FOUND`（fail-closed、不泄露
  token 是否存在）；可选 `event_id`（`$` 前缀、≤512、无空白）与 `reason`（trim 后非空、≤512），
  非法 400；报告记录 `report_id`（16 字节随机 base64url）、`token_id`、收件人、`room_id`、
  可选 `event_id` 与 `reason`，**不含**发送者身份/IP/设备/原始 relay token，按
  `sealed_sender.max_abuse_reports`（默认 1024，零值启动失败）FIFO 有界；审计日志只记录
  `token_id` 与“报告已记录”。相关单测 10 个 + 集成用例断言越权 404、成功 200 与响应/日志脱敏。
- **当前限制**：token/inbox/公钥/日志/举报报告仍为单进程内存态，重启或多 worker 不共享；客户端
  隐私档位开关与持久化（Redis/Postgres）尚未接入。

**验收**：

1. 发送者身份在 relay 日志不可见（字段存在性测试与日志白名单检查）；
2. token 重放、越权房间/收件人、过期 token 全部被拒并打点；
3. 投递延迟与批量开销在 SLO 内，关闭隐私档位可即时回退；
4. 滥用治理测试：举报链路仍可定位消息事件（非发送者 IP/设备）——**HTTP 端点与审计已补
   2027-01-02**。

## 4. ADR-009：Worker 多实例参考拓扑与 Cell 化（Top 10 #9）

**决策**：先验证无状态 Worker 多实例 + 共享 Redis/PostgreSQL 的水平扩展拓扑，再演进到按
房间/租户分片的 Cell：全局目录负责 Cell 路由，Cell 内自治，跨 Cell 事件通过联邦/内部
路由协议投递。

**参考拓扑**：

- 接入层（Nginx/Ingress）→ 多 Worker 实例 → Postgres 主从/读写分离候选 + Redis 集群；
- 同步长连接按实例分布，跨实例唤醒走 Redis 广播；联邦出站队列持久化并支持背压；
- Cell 路由表包含房间归属、灰度比例与回退 Cell；迁移使用双写校验/只读窗口与可回滚切换。

**实现状态（2027-01-02）**：
- `docker/docker-compose.staging.yml`：叠加在 base + workers 上，新增第二 sync 实例
  `sync_worker_b` 与 nginx `staging-ingress`，并把 8 个进程的
  `SYNAPSE__DATABASE__MAX_SIZE` 覆写为 20（8×20+20=180 ≤ 250）；
- `docker/nginx/staging-multi-instance.conf`：`/_matrix/client/*/sync` 与房间级 sync
  轮询到 `sync_worker` + `sync_worker_b`，其余与 `/_synapse/` 回 master；
- `scripts/test/staging_multi_instance_drill.sh`：自动起栈并断言跨实例同步唤醒（双向，
  唤醒 <20s）、连接池静态/运行态预算、停 `sync_worker` 后 ingress 仍可达且事件落库、
  停 staging 覆盖层后 master 仍可读回全部事件；
- `docs/runbook/STAGING_MULTI_INSTANCE_DRILL.md`：拓扑、前置条件、判据、容量模型与回滚；
- 验证：`docker compose ... config -q` exit 0、`bash -n` 通过；**2027-01-02 本机 Docker 8 容器
  实机演练 4 项验收全部通过（exit 0）**：双向/failover 唤醒均 1s、当前库连接 71/250、停
  `sync_worker` 后 ingress `/sync` 返 401 且事件落库、回滚后 3 个事件全部读回；实机修复见
  [`STAGING_MULTI_INSTANCE_DRILL.md`](../runbook/STAGING_MULTI_INSTANCE_DRILL.md) §8。
- **Cell 路由与双写迁移设计稿（2027-01-02 续）**：
  [`cell-routing-migration-design-2027-01-02.md`](./cell-routing-migration-design-2027-01-02.md)
  定义全局目录路由表、房间 epoch/fencing、`steady→planned→backfilling→dual_write→verifying→cutover→cleanup`
  迁移状态机、幂等双写与冲突 fail-closed、回滚规则、单 Cell 故障隔离、跨 Cell 一致性测试计划、
  指标与评审清单；待设计评审，Cell 代码与迁移工具尚未实现。

**验收**：

1. staging 多实例演练：跨实例同步唤醒、连接池容量、单实例故障无静默丢事件；
2. Cell 路由与迁移设计评审通过，包含单 Cell 故障隔离与跨 Cell 一致性测试计划；
3. 回滚路径明确（路由表切回、双写清理策略），并有容量模型与成本模型。

## 5. ADR-010：AI Agent E2EE 能力模型与端侧助手（Top 10 #10）

**决策**：AI 能力默认在端侧运行；Agent 使用独立身份（设备/密钥对），通过可撤销、可审计的
能力令牌获得房间级/时间级/工具级授权；服务端不引入明文可见性，高能力模型路径必须用户
显式授权并可验证（如 TEE 远程证明）。

**已落原型（2027-01-02）**：
- `synapse-e2ee/src/agent_capability.rs`：用户 Ed25519 签名的能力令牌（`room_id`/动作/有效期/
  `max_uses`）、本地使用次数追踪器与 Agent 签名的来源声明（模型、提示/上下文/工具调用/输出
  摘要），5 个单元测试覆盖过期、越房、越权动作、次数上限、篡改签名与非法声明；
- `synapse-e2ee/src/end_side_assistant.rs`（+`end_side_assistant_tests.rs`，5 个单测通过）：
  `LocalModel` trait 与离线模板模型 `OfflineTemplateModel`（无网络）；`EndSideAssistant`
  生成回复前校验令牌身份/撤销、`ReadContext` + `SendMessage` 授权，校验 prompt/context/output
  中不得出现 PEM/私钥/恢复密钥/access_token 等敏感材料与外部 URL，产出 `SignedProvenance`
  与仅含摘要的最小化审计记录；`invoke_tool` 白名单且始终拒绝 `network.*`；
  `ApprovalCenter` 支持 `submit/pending/approve/reject/revoke` 状态机；
- 审批 UI 原型：`docs/synapse-rust/agent-approval-ui-prototype.html`（自包含，内联 CSS/JS 与
  内联 SVG 图标、无外部资源；覆盖 pending→approved/rejected/revoked 状态、权限明细、风险
  提示、最小化审计记录与详细设计规范折叠区）；
- 服务端存储/传输（2027-01-02 续）：`synapse-e2ee/src/agent_service.rs`（+`agent_service/tests.rs`）
  与 `synapse-web/src/routes/agent.rs` 提供 6 个 `/_matrix/vendor/v1/agent/*` vendor 路由，
  配置 `agent.enabled` 默认关闭（关闭全 404）：能力令牌注册/查询/撤销/授权使用计数
  （`max_uses` 服务端计数）、摘要-only provenance 写入/按 `output_digest` 查询。注册/撤销仅
  issuer 且设备匹配 `issuer_key_id`，授权仅绑定 Agent 用户+设备；签名用设备已上传 Ed25519
  身份键校验，同摘要 provenance 幂等、冲突 409，任何失败均不落库；集成测试
  `tests/integration/api_agent_tests.rs` 4 用例通过。

**待接**：服务端/端侧持久化存储（当前 `AgentService` 为单进程内存态，重启/多 worker 不共享）、
真实端侧模型（含 TEE 远程证明路径）、审批 UI 与客户端网络层联调；HTML 原型尚未在浏览器实测。

**边界**：

- Agent 的上下文读取、消息发送、工具调用均需能力令牌；令牌绑定房间、操作、过期时间与
  用户委托链，用户可随时撤销；
- 来源签名（provenance）：AI 生成内容附带模型/提示/工具调用摘要签名，客户端可验证；
- 防提示注入与防外泄：端侧策略拒绝把 E2EE 上下文发往未授权外部工具，DLP 规则可在端侧
  执行；
- 服务端只转发加密载荷与来源证明，不做法定明文审查的旁路，不存储明文上下文。

**验收**：

1. 越权测试：无令牌、过期令牌、跨房间令牌、工具越界调用全部被拒；
2. 端侧推理路径抓包/日志检查：无正文与密钥离开设备；
3. provenance 签名验证正反例与撤销后令牌失效测试；
4. 用户显式授权与撤回流程可用，审计记录最小化且可导出。
