# 下一代端到端加密、去中心化 IM 演进方案（2027-01-01）

> 基线：`main` 截至 `5916020e6`（2027-01-01）；进度同步：2027-01-02（见 §6 状态列与
> §6.1 本轮执行记录）。本文是面向下一阶段的战略与技术方案，不替代
> [综合审计](./audit/COMPREHENSIVE_AUDIT_2026-10-22.md) 与 [后端遗留问题](./audit/BACKEND_REMAINING_ISSUES_2026-12-02.md)
> 的逐条缺陷追踪；两者分别回答“现在有没有 bug”和“下一代平台怎么建”。

---

## 0. 执行摘要

`synapse-rust` 已经完成“可用、兼容、过门禁”的第一阶段：协议面对齐 Matrix v1.17，
综合审计 2026-12-16 复审为 **0 P0 / 0 P1**，E2EE 主流程（设备密钥、OTK、cross-signing、
SSSS、key backup、Megolm）已按规范落地，客户端访问面已进入 mTLS required + Proof 强制阶段，
并且拥有较完整的路由契约、变异测试、归档、限流与可观测性门禁。

但“没有已知高危漏洞”不等于“已经具备下一代 IM 的安全与性能上限”。项目仍存在五类结构性差距：

1. **隐私边界仍停留在内容层**：E2EE 保护消息正文，但服务器和联邦参与方仍能看到成员关系、
   收发时间、设备、IP、媒体元数据等社交图谱信息。
2. **密码学代际需要升级**：Megolm/Olm 是成熟的第一代群组与会话方案，但没有 MLS 的树形群组
   前向/后向安全，也没有抗量子混合密钥交换与可验证密钥透明日志；notary 查询入口已实现，
   但缺少透明日志、STH gossip 与仲裁锚点。
3. **去中心化深度不足**：当前是“联邦 homeserver”模型，不是“不可信网络上的可验证通信网格”。
   身份、发现、媒体、推送、RTC 与可用性仍高度依赖中心节点。
4. **AI 时代缺少原生安全协议**：没有面向 AI Agent 的设备身份、能力授权、端到端上下文与
   可验证输出机制；若把 AI 简单放进服务端，会直接破坏 E2EE 的核心承诺。
5. **性能与可靠性缺少生产规模证据**：现有性能基线主要来自小规模 smoke，200/500 并发仍是
   目标值；大房间 fanout、跨地域同步、长轮询连接、联邦积压与故障恢复尚未形成可复现的
   生产级 SLO 与压测闭环。

下一阶段的目标应是：**把 `synapse-rust` 从“兼容 Synapse 的 Rust 聊天后端”演进为
“客户端持钥、服务器不可读、元数据最小化、可验证联邦、端侧 AI 原生的可信通信网格（Trusted
Communication Mesh）”**。演进必须坚持两条底线：**不破坏现有 Matrix 互操作面**，以及
**任何 AI 能力都不得引入服务端明文可见性**。

---

## 1. 现状基线：已经做对了什么

| 维度 | 当前事实 | 证据 / 口径 |
|---|---|---|
| 协议兼容 | Matrix v1.17 声明与上游 v1.165.0 差距已清零；Room v12、Sliding Sync、线程、RTC 控制面、MSC4195 等已落地 | [对照报告](./synapse-rust-vs-synapse-comparison.md) §1、§4 |
| 安全审计 | 2026-12-16 复审：P0=0、P1=0；剩余 2 项 P3 为明确不做项 | [综合审计](./audit/COMPREHENSIVE_AUDIT_2026-10-22.md) §0 |
| 端到端加密 | 客户端设备私钥不上行；设备密钥/OTK/cross-signing/SSSS/key backup 均已实现；服务端不持有可解密用户消息的材料 | [E2EE 规范核查](./synapse-rust/E2EE_SPEC_COMPLIANCE.md) §0 |
| 客户端访问安全 | 参考部署 mTLS required；设备 Proof、nonce 防重放、Origin/平台策略与告警已落地；真实应用证明生产凭据待接入 | [客户端访问安全方案](./CLIENT_ACCESS_SECURITY_OPTIMIZATION_2026-12-27.md) §4.4 |
| 联邦能力 | 服务端签名、事件授权、状态解析、联邦媒体流式下载、A5 互操作测试与出站队列已具备 | `synapse-federation`、[A5 互操作](./audit/A5_LIVE_FEDERATION_INTEROP_TESTING.md) |
| 存储与容量 | `events`/`room_memberships` 已 HASH 分区；冷归档 S1–S7 与 S3/MinIO 后端已实现；HASH→RANGE 迁移有度量设计但暂缓 | [冷归档最终报告](./audit/ARCH04_EVENTS_ARCHIVE_FINAL_REPORT_2026-12-15.md) |
| 工程质量 | 路由契约、文档度量、格式/重复率/静默吞错/依赖分裂/权限错误码等门禁体系化；变更附带变异验证 | `scripts/ci/`、[TESTING.md](../TESTING.md) |

这些成果意味着项目已经越过“基础功能补课”阶段，可以开始投资长期架构，而不是继续在局部
打补丁。

---

## 2. 仍存在的问题：按“结构性风险”而非“已修 bug”重排

> 说明：以下列为仍存在的架构或能力缺口，不等同于当前有未修复的 P0/P1 代码缺陷。
> 其中任何一项进入实施，都必须先形成 ADR、威胁模型、回滚方案与验收用例。

### 2.1 风险一：元数据暴露（最高战略优先级）

**现状**：E2EE 保护的是事件内容。服务器仍可观察：

- 谁在什么时间向哪个房间/用户发消息，房间成员列表与加入/离开轨迹；
- 客户端 IP、请求时序、设备标识、推送 token 与在线状态；
- 媒体文件大小、类型、上传/下载时间与访问关系；
- 联邦间事件路由所暴露的服务器关系图。

**危害**：对于记者、维权者、企业内部沟通与 AI 时代的大规模社交图谱分析，元数据往往比正文
更有价值。即使正文不可读，服务器被攻破、内部人员滥用或AI关联分析仍可还原组织关系与行为
模式。

**目标**：

- 默认最小化事件信封与日志中的身份/时间/设备关联；
- 提供可选的 **sealed sender / relay token** 投递，使接收方服务器无法直接确认发送者身份；
- 固定大小填充、批量投递与时间混淆作为可选隐私档位；
- 媒体元数据脱敏与短 TTL；日志与 APM 默认不记录正文、token、精确设备指纹；
- 明确数据保留策略与用户可见的隐私仪表盘。

### 2.2 风险二：密码学代际差距

**现状**：Megolm 提供消息级前向保密，但群组会话的**后妥协安全**依赖定期轮换；加密套件是
Curve25519/Ed25519 体系，没有 MLS（RFC 9420）的 TreeKEM 群组状态机，也没有混合后量子
密钥交换与签名。另据 [对照报告](./synapse-rust-vs-synapse-comparison.md) §5，
`/_matrix/key/v2/query` 的本地/远端查询与批量 notary 查询已经实现（含响应校验与限流，见
`synapse-web/src/routes/federation/keys.rs` 与 `keys/notary.rs`），但上游 1.165 的过期密钥
合并策略仍待对齐，且跨服务器密钥轮换与撤销仍缺少可验证的透明日志锚点。

**危害**：

- “先收集密文、后破解”的 harvest-now-decrypt-later 风险；
- 大群成员变更时重密钥成本高、后妥协恢复窗口大；
- 缺少密钥透明日志与 notary 时，恶意/被控 homeserver 可以实施 equivocation（对不同用户
  展示不同设备密钥）而难以被独立发现。

**目标**：

- 新房间默认使用 **MLS-over-Matrix** 封装：保留 Matrix 事件/房间互操作面，在事件载荷内
  承载 MLS 密文与成员变更；旧房间保留 Megolm 兼容并有明确迁移路径；
- 混合后量子套件：设备会话采用 `X25519 + ML-KEM-768`（PQXDH 思路），签名采用
  `Ed25519 + ML-DSA` 双签双验，禁止静默降级；
- 引入 **Key Transparency**：append-only Merkle 日志、签名树头（STH）gossip、notary 仲裁
  与客户端审计告警；
- 所有密码学使用审计过的实现（vodozemac/OpenMLS/libcrux/RustCrypto），不自研原语，配套
  测试向量、fuzzing、属性测试与形式化分析（ProVerif/Tamarin）。

### 2.3 风险三：联邦不等于去中心化，中心依赖仍存在

**现状**：Matrix 联邦解决的是“不同 homeserver 之间交换事件”，但：

- 身份与房间归属绑定 homeserver；用户迁移、导出、恢复依赖服务器配合；
- 端到端可达依赖对端服务器在线且可被 DNS/443/8448 访问，没有 relay/P2P 兜底；
- notary 查询已具备，但缺少透明日志/仲裁等第三方可验证锚点；
- 媒体对象存储、推送网关、RTC SFU/TURN 仍是中心化资源；
- 数据层以单 PostgreSQL 写库为核心，跨单元水平扩展尚未形成参考拓扑。

**目标**：明确“**去中心化是分层能力而非单一开关**”：

- **身份可移植**：把设备密钥作为身份根，MXID 作为人类可读别名；支持加密身份导出、
  社交恢复、迁移到新 homeserver，身份连续性由密钥透明度日志而非服务器背书；
- **联邦可验证**：notary/quorum 证明、服务器密钥透明日志、事件签名与可审计收据；
- **多路径可达**：homeserver 联邦为主，Relay / store-and-forward 为中继兜底，局域网/离线
  场景可选 P2P（QUIC/WebRTC）作为传输补充；状态一致性仍由房间所在 homeserver 与事件 DAG
  保障，不虚构“无服务器共识”；
- **资源去中心除**：媒体采用客户端加密分块 + 可配置对象存储；推送支持用户自选网关与
  匿名化推送；RTC 支持自托管 SFU/TURN 与可插拔供应商。

### 2.4 风险四：AI 原生能力与 E2EE 的冲突尚未建模

**现状**：仓库与文档中已有“应用服务/AI 回复由服务端构造 content”的内部路径，但缺少面向
AI Agent 的一等身份、授权与证明协议。若直接把模型放在服务端读取房间事件，等于把 E2EE
降级为“传输加密”；而让 Agent 持有用户长期密钥，又会扩大密钥泄露面。

**目标**：

- **端侧优先**：摘要、翻译、回复建议、本地检索默认在设备端模型运行；
- **Agent 独立身份**：每个 Agent 是独立 E2EE 设备/会话，拥有独立密钥与设备级吊销；
- **能力令牌**：用户以房间/时间/动作粒度授予 Agent 读取、发送、工具调用权限，令牌可撤销、
  可审计，并绑定客户端 Proof/attestation；
- **可信执行可选**：需要更大模型时，使用带远程证明的 TEE/机密容器，明文离开设备前必须
  得到用户显式授权，服务端普通路径永远不可读；
- **可验证输出**：AI 生成内容携带模型、提示、工具调用的签名来源声明（provenance），
  防止伪造与提示注入驱动的越权外泄；
- **防注入与出网治理**：工具调用白名单、外发内容审批、上下文隔离、敏感信息防泄漏策略。

### 2.5 风险五：性能与可靠性缺少生产规模证据

**现状**：

- [性能基线](./PERFORMANCE_BASELINE.md) 主要记录 10 并发 smoke；200/500 并发为“预期目标”，
  没有可复现的正式压测报告；
- `events`/`room_memberships` 已 HASH 分区，冷归档已实现但默认关闭；HASH→RANGE 迁移暂缓；
- Worker 拓扑校验与运行态对账已具备，但参考部署仍以单实例为主，未形成“真实多实例读写
  分离 + 压测”的参考拓扑；
- 大房间 fanout、跨地域同步、长轮询连接数与联邦积压缺少容量模型；
- 生产静默吞错仍有数百处存量（受棘轮只降不升管理），大规模测试套件反馈周期长。

**目标**：

- 先定义 SLO 与容量模型，再谈优化：例如发送 P95、增量同步 P95、联邦投递 P95、长轮询
  并发、错误率、DB CPU/连接池利用率、恢复时间/恢复点目标；
- 建立可复现压测矩阵：10/1,000/10,000 在线连接、1k 成员大房间、联邦队列积压、Redis/DB
  故障注入、跨地域延迟；
- 前端不等待后端大重构：先做查询计划预算、连接池与慢查询治理、批量查询、缓存失效一致性、
  背压与优先级队列；
- 冷热分层自动化：热数据 PostgreSQL、温数据分区表、冷数据对象存储按策略自动迁移，
  支持审计与按需回源；
- 把压测、混沌与恢复演练纳入发布门禁，而不是一次性手工报告。

### 2.6 工程与运维残留风险

| 领域 | 残留风险 | 后续动作 |
|---|---|---|
| 密钥与凭据 | KMS/HSM 未成为强制信任根；部分密钥仍以文件/env 形式部署；异地备份当前是显式接受风险 | 引入信封加密与 KMS/HSM；短生命周期凭据；异地加密备份与定期恢复演练 |
| 客户端证明 | 参考部署仍使用 development 契约 stub；App Attest 尚未接入 | 接入真实 Play Integrity / App Attest / DeviceCheck；生产配置 fail-closed |
| 文档可信度 | E2EE 规范核查基线停留在 v6.2.0，v6.3.0 变更未复核 | 重新取证明并补齐可执行的符合性测试 |
| 依赖与供应链 | 仍存在多版本依赖分裂；RustCrypto 新旧代并存 | 用棘轮持续压降；SBOM、可复现构建、cargo-vet/audit 纳入发布 |
| 代码质量 | 生产静默吞错存量仍高；测试反馈慢 | 按热路径优先下降；拆分慢测试与引入增量/分层测试车道 |
| 运维容灾 | 多实例参考拓扑、跨地域故障切换未验证 | 建 staging 多单元环境，做断网/断 Redis/断 S3/断联邦演练 |

---

## 3. 目标蓝图：Trusted Communication Mesh

### 3.1 分层架构

```text
+----------------------------------------------------------------------+
|  Client (Tjg/Hula)                                                    |
|  Hardware Keystore | Local AI/Agent | MLS + PQ Hybrid | Sealed Envelope|
+----------------------------------+-----------------------------------+
                                   |  E2EE payload + minimal metadata
+----------------------------------v-----------------------------------+
|  Access Edge: mTLS + Device Proof + Attestation + Rate Limit + WAF   |
+----------------------------------+-----------------------------------+
                                   |
+----------------------------------v-----------------------------------+
|  Homeserver Cell (stateless API / sync / federation / worker pools)  |
|  Identity & Key Service | Room/Event Log | AI Capability Broker       |
+----------+-----------------------+-------------------------+---------+
           |                       |                         |
   +-------v-------+       +-------v-------+         +-------v-------+
   | PostgreSQL    |       | Redis         |         | Object Store  |
   | hot + warm    |       | cache/queue   |         | media + cold  |
   +-------+-------+       +-------+-------+         +-------+-------+
           |                       |                         |
   +-------v-------+       +-------v-------+         +-------v-------+
   | Federation    |<----->| Relay / P2P   |<------->| Notary / Key  |
   | (server S2S)  |       | fallback      |         | Transparency  |
   +---------------+       +---------------+         +---------------+
```

核心原则：

- **控制面与数据面分离**：身份/密钥/目录/notary 是控制面；房间事件、同步、媒体、联邦转发
  是数据面，可独立扩缩容。
- **Cell 化**：按租户/房间哈希把用户与房间分配到独立 Cell（各自 PostgreSQL/Redis/对象存储），
  避免单库无界增长；Cell 间通过联邦协议互通。
- **端侧持钥**：服务器只做密文中继、顺序与可用性保障；任何 AI、搜索、翻译能力都不得要求
  服务器获得群组密钥。
- **可验证而非可信任**：密钥、成员变更、审计摘要通过透明日志与签名收据验证，降低对单台
  homeserver 的信任假设。

### 3.2 安全架构要点

1. **密码学**：MLS-over-Matrix + PQ 混合 + Key Transparency + notary quorum；老房间
   Megolm 双栈过渡；算法/协议版本通过 `/versions` 与房间事件显式协商，降级即告警。
2. **身份**：设备密钥为根，MXID 为别名；提供加密身份导出/导入、社交恢复、迁移；服务端
   不持有可恢复用户私钥的备份明文。
3. **元数据隐私**：sealed sender/relay token、固定大小填充与批量投递、匿名推送、日志脱敏、
   数据最小化与保留期；媒体客户端加密分块上传，服务器只存不透明块。
4. **访问控制**：mTLS + Proof + 真实 attestation 三层，fail-closed；内部联邦/Worker 使用
   独立短生命周期身份；管理员操作强制 MFA 与可审计审批；密钥轮换与吊销自动化。
5. **AI 安全**：端侧推理默认；Agent 独立身份与能力令牌；TEE 远程证明可选；输出签名来源；
   工具调用最小权限与外发审批；模型/提示/上下文隔离，避免提示注入跨房间提权。

### 3.3 性能架构要点

- **写入路径**：事件先追加到房间日志，事务内更新房间当前状态与 stream 位置；通知异步扇出；
  联邦/推送/搜索均为可重试的后台工作。
- **读取路径**：同步响应以“每用户/设备增量投影”为主，减少每请求全量扫描；大房间采用
  批量时间线/成员查询与缓存；Redis 负责热数据与跨实例唤醒（已有 Notify + Redis Pub/Sub
  基础）。
- **存储分层**：PostgreSQL 保存热/温数据；对象存储保存冷事件、媒体与备份；冷热迁移按
  容量阈值自动触发，保留可查询索引与回源能力。
- **背压与隔离**：按租户/房间/联邦 origin 做限流与优先级；慢客户端与坏对端隔离；联邦队列
  持久化、退避、死信与人工回放。
- **可观测性**：OpenTelemetry trace 贯穿入口、事件写入、fanout、联邦；SLO 仪表盘与查询
  plan 回归测试；所有容量阈值由真实压测校准。

---

## 4. 端到端实现路线（按依赖门禁，不按拍脑袋工期）

### 阶段一：Trust & Measure（先让安全与性能可证明）

**目标**：补齐“现在到底有多安全、多快、多稳”的证据闭环。

- 复核 E2EE v6.3 规范并补符合性测试；更新过期的 E2EE 核查结论。
- 切换真实应用证明（Play Integrity/App Attest/DeviceCheck），production fail-closed；
  mTLS 证书轮换与吊销自动化。
- 引入 KMS/HSM 信封加密、短生命周期服务凭据、异地加密备份与恢复演练；消除“仅接受风险”。
- 建立可复现压测/混沌框架：10k 长轮询、大房间、联邦队列、Redis/DB/S3 故障、跨地域延迟；
  输出首份生产级 SLO 报告。
- 完成 Worker 多实例参考拓扑与读写分离部署演练；验证跨实例同步唤醒与连接池容量。
- 持续压降静默吞错与依赖分裂；给巨型集成测试建立分层快跑车道。

**出口判据**：E2EE/客户端访问合规复核通过；真实 attestation 上线；KMS/HSM 生效；首份
压测与故障演练报告可复现；关键路径无明文/凭据日志泄露。

### 阶段二：Privacy & Crypto Modernization

**目标**：从“内容 E2EE”升级为“内容 + 元数据 + 密钥透明”的隐私通信。

- 设计并实现 **PQ 混合密钥交换/双签名**，在设备会话与 key upload 中灰度；禁止降级。
- 实现 **Key Transparency + notary 查询**：Merkle 日志、STH gossip、notary quorum、
  客户端告警与冲突检测（仓库侧 HTTP/存储/gossip/指标/外部 notary 上报已落，见 §6 #5；
  真实客户端接入与第三方 witness/notary 运营待续）。
- 设计并 PoC **MLS-over-Matrix**：新房间双栈协商、群组重密钥、成员变更与旧客户端兼容边界；
  完成形式化分析与第三方密码学评审。
- 试点 **sealed sender / relay token / 固定填充与批量投递**；建立元数据保留与脱敏策略。
- 身份可移植：加密身份导出/导入、社交恢复、迁移到另一 homeserver 的端到端演练。

**出口判据**：PQ 混合握手互操作通过；密钥透明日志能检测 equivocation；MLS 新房间完成
互通与迁移演练；sealed sender 在不破坏滥用治理的前提下可用。

### 阶段三：Decentralized Mesh & Scale

**目标**：从单区域联邦服务升级为可弹性扩展、抗故障、可验证的通信网格。

- Cell 化多租户架构：按房间/租户分片；控制面全局目录与 Cell 路由；灰度迁移工具。
- 联邦可靠性：notary 仲裁、持久化重试/死信/背压、联邦故障降级、跨 Cell 事件一致性测试。
- 多路径可达：Relay / store-and-forward 兜底；可选局域网 P2P 传输；移动端离线补投。
- 自动冷热分层：冷归档阈值化启用、HASH→RANGE 迁移按度量触发；媒体对象存储与流式下载
  规模化。
- 生产级多区域部署与 chaos 演练；容量模型与成本模型公开可复现。

**出口判据**：单 Cell 故障不影响其他 Cell；联邦分区恢复后无丢失/重复；大房间 fanout 与
跨地域同步达到 SLO；冷热迁移可回滚。

### 阶段四：AI-native Platform

**目标**：让 AI 成为 E2EE 通信平台的一等能力，而不是明文后门。

- 端侧小模型 SDK：本地摘要、翻译、回复建议、离线索引与检索；默认不上传明文。
- E2EE Agent 协议：独立 Agent 身份、房间级/时间级能力令牌、工具调用审批、可撤销授权、
  审计记录。
- 可选机密计算：TEE 远程证明 + 用户显式授权的高能力模型；普通服务端路径保持不可读。
- AI 内容来源签名（模型/提示/工具调用 provenance）、提示注入防护、防外泄 DLP。
- 开放 SDK/插件生态、第三方安全审计、bug bounty 与透明度报告。

**出口判据**：端侧 AI 默认路径零服务器明文；Agent 越权测试全部被拒；TEE 方案通过远程证明
与渗透测试；生态接入文档与公开审计报告发布。

---

## 5. 建议 KPI 与验收口径

> 以下为建议目标，最终数值必须由阶段一的基准测试校准，不以拍脑袋数字作为对外承诺。

| 类别 | 指标 | 建议口径 |
|---|---|---|
| 安全 | 高危漏洞 | 外部审计与综合审计持续 0 P0/P1；所有修复带回归与变异验证 |
| 安全 | 客户端证明 | 移动正式发布 100% 强制真实 attestation；mTLS/Proof 全覆盖 |
| 安全 | 密钥密钥透明 | 客户端可验证 STH；检测 equivocation/未授权密钥变更的时间窗口可度量 |
| 安全 | 备份恢复 | 异地加密备份可读；定期恢复演练达到约定 RTO/RPO |
| 隐私 | 元数据 | 日志/APM 无正文、token、精确设备/IP 关联；可选 sealed sender 覆盖率可度量 |
| 性能 | 发送/同步 | 在约定并发与大房间场景下达到目标 P95/P99 与错误率；每版回归 |
| 性能 | 扩展性 | 单 Cell 压测达到目标在线连接与事件吞吐；连接池/CPU/DB 不越过安全阈值 |
| 可靠性 | 故障恢复 | Redis/DB/对象存储/联邦故障注入演练通过；无静默丢消息 |
| 质量 | 工程债务 | 静默吞错存量持续下降；依赖多版本分裂归零或受控；文档真值零漂移 |
| 质量 | 测试反馈 | 变更定向测试与门禁在可接受时间内完成；慢测按层隔离 |

---

## 6. 立即可执行的 Top 10 动作

| 序号 | 动作 | 交付物 / 验收 | 负责面 | 状态（2027-01-02） |
|---|---|---|---|---|
| 1 | 生产 attestation 与 App Attest 接入，移除 development stub 依赖 | production 配置 fail-closed；移动端实机验收 | 安全/客户端/运维 | 仓库实现完成：`9e497db1d` 接入 App Attest，`src/bin/attestation_verifier/providers.rs` 覆盖 Play Integrity/DeviceCheck/App Attest 且生产 fail-closed；阶段一加固：部署锁定（`SYNAPSE_DEPLOYMENT_LOCKDOWN=1`）强制 `attestation_verifier_mode=production`，deploy compose / `.env.example` 默认切 production + 独立 verifier，缺真实 URL 直接 fail-fast；真实凭据、独立 verifier 与移动端实机验收待做 |
| 2 | KMS/HSM 信封加密与异地加密备份恢复演练 | 密钥不落文件/env 明文；演练报告与 RTO/RPO | 平台/运维 | 仓库实现与演练脚本完成：`9e497db1d` 加密备份信封 + `kms:`/`hsm:` 引用解析；阶段一加固：生产默认拒绝 `env:`/`file:` 密钥引用（`allow_local_secret_refs` 默认 false，仅显式迁移窗口放开并告警），密钥引用支持 `${VAR:-default}` 覆盖；`backup_restore_drill.sh` 新增模拟异地副本（sha256 校验、删除本地后仅从 offsite 副本解密恢复、记录 RTO）及 `DRILL_OFFSITE_REMOTE` rclone 入口；真实 KMS/HSM 凭据、异地铁桶与生产 RTO/RPO 实测待做 |
| 3 | 建立生产级压测与 chaos 框架并产出第一份 SLO 报告 | 可复现脚本 + 报告：长轮询、大房间、联邦积压、故障注入 | 性能/基础设施 | 已完成：`05d40e1cf`，[`SLO_REPORT_2027-01-02.md`](./SLO_REPORT_2027-01-02.md) |
| 4 | 复核 E2EE v6.3 并补齐符合性测试 | 更新核查文档与门禁用例 | 安全/E2EE | 已完成：[`E2EE_SPEC_COMPLIANCE.md`](./synapse-rust/E2EE_SPEC_COMPLIANCE.md) 与 `tests/integration/api_e2ee_compliance_tests.rs` |
| 5 | Key Transparency + notary 查询设计与原型 | Merkle 日志/STH/仲裁 PoC；客户端告警路径 | 密码学/后端 | 仓库实现完成：存储三表 + 设备上传 fail-closed append + 6 个 `/_matrix/vendor/v1/key_transparency/*` 只读端点（新增 `gossip/status` 供客户端轮询）+ witness STH gossip + witness quorum 仲裁服务（按冲突根去重来源、达到阈值输出 confirmed 告警）；**可观测与外部上报（2027-01-02）**：Prometheus 6 项指标（gossip poll 失败、split-view 观察/确认、notary 上报成功/失败、tree size gauge）接入 gossip worker，`key_transparency_notary.rs` 按配置 HTTPS URL 节流上报 split-view 证据 JSON 并脱敏日志；客户端告警 UI 原型 [`key-transparency-alert-ui-prototype.html`](./synapse-rust/key-transparency-alert-ui-prototype.html) 覆盖正常/首次接触/split-view 确认/回滚四态；文档见 [`key-transparency-prototype.md`](./synapse-rust/key-transparency-prototype.md)；真实客户端接入与第三方 witness/notary 运营待做 |
| 6 | PQ 混合密钥交换与双签名 PoC | 互操作测试向量；无降级协商 | 密码学/客户端 | 仓库实现完成：`synapse-e2ee/src/pq_hybrid.rs` 实现 X25519+ML-KEM-768 混合 KEM 与 Ed25519+ML-DSA-65 双签双验、HKDF transcript 绑定、缺失 PQ 半段/全零 DH/经典-only 签名一律拒绝（`DowngradeNotPermitted`）；**上传/HTTP 接线（2027-01-02）**：`pq_hybrid_service.rs` + 2 个 vendor 路由（`PUT/GET /_matrix/vendor/v1/pq_hybrid/keys...`，`pq_hybrid.enabled` 默认关闭），上传须双签绑定 user/device/algorithms/双公钥、签名公钥 Ed25519 半段须等于设备已上传 Ed25519 身份，缺任一 PQ 算法 400 并计入 `pq_hybrid_downgrade_rejections_total`；`cargo deny` licenses/bans/sources/advisories（本地 DB）全过，但 `ml-dsa 0.1.3` 仍自述未独立审计，生产默认关闭；当前为单进程内存态；**互操作测试向量已补（2027-01-02）**：[`pq-hybrid-test-vectors.json`](./synapse-rust/pq-hybrid-test-vectors.json) + KAT 单测覆盖混合正例、篡改密文/双签半段拒绝、经典-only 与 PQ-only 截断拒绝，并新增测试专用确定性封装 helper；key backup/设备验证签名扩展待做 |
| 7 | MLS-over-Matrix 设计草案与双栈迁移方案 | ADR + 互通测试计划 + 旧客户端兼容边界 | 协议/后端 | Matrix 层实现完成：`synapse-e2ee/src/mls_over_matrix.rs` 落地信封/能力门控、Megolm→MLS 迁移状态机（阻断/回滚保护/重新公告）、epoch 乱序与重放拒绝、离线 Welcome/GroupInfo 投递、旧客户端 fail-closed 拒绝，6 个单测通过；RFC 9420 密码学互通（OpenMLS 接入）依赖阻塞待做 |
| 8 | sealed sender / relay token / 元数据最小化 PoC | 可选隐私档位；滥用治理与审计不退化 | 隐私/后端 | 仓库实现完成：`synapse-e2ee/src/sealed_sender.rs` 落地哈希存储的短期/单次/作用域绑定 relay token（撤销/过期/限流）、X25519+ChaCha20Poly1305 密封信封、256 字节桶对齐填充、最小化投递日志（不含发送者/token 明文）；已接入 `synapse-e2ee/src/sealed_sender_service.rs` 与 `synapse-web/src/routes/sealed_sender.rs` 的 7 个 vendor 路由（key 发布/查询、token 签发/撤销、`deliver` 公开 relay-token 投递、`inbox/claim` 拉取、`report` 滥用举报），配置 `sealed_sender.enabled` 默认关闭（关闭时全 404）、token/信封作用域与重放/撤销/过期全 fail-closed、投递打点仅记 token_id/长度且失败计入 token 校验指标；当前为单进程内存 PoC 状态（重启/多 worker 不共享）；**滥用举报端点已接入（2027-01-02）**：`POST /_matrix/vendor/v1/sealed_sender/report` 仅接收者本人可对已存在的投递日志（`token_id`+`room_id`）举报，可选 `event_id`/长度受限 `reason`，未知/越权一律 404，报告不含发送者身份/IP/设备且按 `sealed_sender.max_abuse_reports`（默认 1024）有界；生产前仍需持久化/Redis 与客户端隐私档位开关 |
| 9 | Worker 多实例参考拓扑与 Cell 化设计 | staging 多实例读写分离演练；Cell 路由与迁移设计 | 架构/运维 | staging 多实例演练交付物已落：`docker/docker-compose.staging.yml`（第二 sync 实例 + nginx ingress + 8 进程连接池覆写）、`docker/nginx/staging-multi-instance.conf`、`scripts/test/staging_multi_instance_drill.sh` 与 [`STAGING_MULTI_INSTANCE_DRILL.md`](./runbook/STAGING_MULTI_INSTANCE_DRILL.md)；**2027-01-02 本机 Docker 8 容器实机演练 4 项验收全部通过（exit 0）**：双向/故障切换唤醒均 1s、当前库连接 71/250（静态预算 180≤250）、停 `sync_worker` 后 ingress `/sync` 返 401 且事件落库、回滚后 3 个演练事件全部可读回；**Cell 路由与双写迁移设计稿已落**：[`cell-routing-migration-design-2027-01-02.md`](./synapse-rust/cell-routing-migration-design-2027-01-02.md) 覆盖全局目录路由、epoch fencing、双写迁移/回滚状态机、单 Cell 故障隔离与跨 Cell 一致性测试计划（待评审，代码未实现） |
| 10 | AI Agent E2EE 能力模型与端侧助手原型 | 独立 Agent 身份、能力令牌、端侧推理与来源签名 | AI/客户端/安全 | 仓库实现完成：`agent_capability.rs`（能力令牌/次数追踪/来源签名）+ `end_side_assistant.rs`（本地模型 trait/离线模板模型、能力令牌授权、provenance 验证、secret/URL 出口拦截、工具白名单、最小化审计、审批中心 approve/reject/revoke），5 个单测通过；审批 UI 原型见 [`agent-approval-ui-prototype.html`](./synapse-rust/agent-approval-ui-prototype.html)（内联 CSS/JS/SVG，未在浏览器实测）；**服务端存储/传输（2027-01-02）**：`agent_service.rs` + 6 个 vendor 路由（能力令牌注册/查询/撤销/授权使用计数、摘要-only provenance 写入/按 output_digest 查询，`agent.enabled` 默认关闭全 404），插件/服务装配与 `DeviceKeyService` 设备身份键绑定，失败一律 fail-closed 不落库；当前为单进程内存态，持久化/多 worker 共享与真实端侧模型待做 |

### 6.1 本轮执行记录（2027-01-02）

- **#5 验证原型**：新增 `synapse-e2ee/src/key_transparency.rs` 与
  `key_transparency_monitor.rs`，实现 RFC 6962 域分离 Merkle 树、Ed25519 STH、
  inclusion/consistency proof、split-view 检测及客户端 STH 监控告警，共 14 个单元测试通过；
  notary 查询现状按代码同步为“批量/远端查询已实现，缺透明日志与仲裁”。
- **#10 能力令牌/来源签名原型**：新增 `synapse-e2ee/src/agent_capability.rs`，实现用户签名
  能力令牌（房间/动作/有效期/次数上限）、本地使用追踪器与 Agent 来源签名，5 个单元测试通过。
- **#6–#10 设计草案**：汇总于
  [`next-gen-e2ee-design-drafts-2027-01-02.md`](./synapse-rust/next-gen-e2ee-design-drafts-2027-01-02.md)，
  每项含决策、兼容边界、验收与回滚门禁，未引入未审计密码学实现。
- **#5 Key Transparency 接线**：新增 `synapse-common/src/config/key_transparency.rs` 配置段（默认
  `enabled=false`，开启时 32 字节 Ed25519 seed 缺失/非法即启动失败）、迁移末尾三张表
  `key_transparency_entries/heads/gossip_observations`、`synapse-storage/src/key_transparency.rs`
  （新增 14 个 `.sqlx` 离线查询）、`synapse-e2ee/src/key_transparency_service.rs` 与
  `key_transparency_device_store.rs`（装饰器在 `create_device_key` 成功后 append，失败
  fail-closed）、`synapse-services/src/key_transparency_gossip.rs`（周期拉取 witness STH，
  split-view 证据落库 + error 日志，4 单测）、`synapse-web/src/routes/key_transparency.rs`
  （5 个公开只读 GET 端点，登记于 `scripts/contract/route_auth_public.txt`）及
  `tests/integration/api_key_transparency_tests.rs`（2 用例通过）；`key_transparency_gossip`
  4 用例通过。清理 gossip 测试的未使用赋值告警。
  变异验证：临时禁用 `KeyTransparencyDeviceStore::create_device_key` 的 append 后，
  `device_key_upload_is_logged_and_queries_return_verifiable_proofs` 失败；恢复后通过。
- **#6 PQ 混合 PoC**：新增 `synapse-e2ee/src/pq_hybrid.rs`（+`pq_hybrid/tests.rs`），
  `synapse-e2ee/Cargo.toml` 新增 `ml-kem 0.3`、`ml-dsa 0.1`、`x25519-dalek 3.0`
  （随机数复用工作区 `rand` 的 `OsRng`，未引入 rand_core 0.6 新旧代分裂；依赖分裂门禁保持 10 组）；
  9 个单元测试通过。设计说明已写明 ML-DSA-65 选型，且 `ml-dsa` 0.1.3
  自述尚未独立审计——生产默认关闭、仅作为 PoC，不进入任何上传/HTTP 路径。
- **#6 PQ 上传与 HTTP 路径接线（2027-01-02）**：`pq_hybrid.rs` 新增
  `pq_key_upload_message`（域分离 + 长度前缀绑定 user_id/device_id/algorithms/双公钥）并将
  `HybridVerifyKey::from_bytes` 收紧为 1984 字节定长；新增
  `synapse-e2ee/src/pq_hybrid_service.rs`（+6 单测：往返、缺任一 PQ 算法拒绝、Ed25519/ML-DSA
  半段篡改各自拒绝、身份不匹配拒绝、经典-only/截断/坏 base64 拒绝、跨用户/设备重放拒绝）。
  `DeviceKeyService::get_device_key` 暴露单键查询；`PqHybridService::upload_keys` 要求混合签名
  公钥的 Ed25519 半段等于该设备已上传的 `ed25519` 身份键，缺身份键直接拒绝。HTTP 接入
  `synapse-web/src/routes/pq_hybrid.rs`：`PUT /_matrix/vendor/v1/pq_hybrid/keys` 与
  `GET /_matrix/vendor/v1/pq_hybrid/keys/{user_id}/{device_id}`，配置
  `synapse-common/src/config/pq_hybrid.rs`（`enabled` 默认 false，关闭全 404）；上传绑定
  token 设备、缺 PQ 算法返回 400 并累加 `pq_hybrid_downgrade_rejections_total` 指标（接入
  `ServerMetrics` 注册与记录器），不存储任何失败上传；日志不含密钥材料。
  `tests/integration/api_pq_hybrid_tests.rs` 3 用例通过（默认关闭 404、上传/查询往返、
  降级/篡改/身份不匹配/设备不匹配/无身份键 fail-closed 且指标 +1）。
  **依赖审计**：`cargo deny check licenses bans sources` 通过；`cargo deny check -d advisories`
  基于本地 advisory DB 通过；`ml-dsa 0.1.3` 与 `ml-kem 0.3.7` 均为
  `Apache-2.0 OR MIT`（RustCrypto 仓库），`ml-dsa` README 明确“从未独立审计”，故生产
  默认关闭、未做体积/跨平台性能基线前不灰度；当前存储为单进程内存态，重启/多 worker
  不共享，key backup/设备验证签名扩展仍待做；互操作测试向量已补（见上表 #6 与 ADR-006）。
- **#7 MLS-over-Matrix Matrix 层互通**：新增 `synapse-e2ee/src/mls_over_matrix.rs`
  （+`mls_over_matrix/tests.rs`），6 个单测通过：信封与算法钉死、迁移状态机阻断/回滚安全
  边界/重新公告、epoch 乱序与重放拒绝、离线 to-device Welcome/GroupInfo 投递、旧客户端
  遇 `m.mls.v1` fail-closed。**未完成**：RFC 9420 协议级密码学互通（OpenMLS 接入、真实
  两成员建组/加入/更新密钥/移除、commit 冲突、跨 homeserver）因依赖门控阻塞，未做完成宣称。
- **#8 sealed sender PoC**：新增 `synapse-e2ee/src/sealed_sender.rs`（+`sealed_sender/tests.rs`），
  5 个单测通过：token 哈希存储/作用域/单次/过期/撤销/限流、密封信封往返与发送者隐藏、
  256 字节桶填充、最小化投递日志（不含 sender/明文 token/正文）、篡改与跨房/错误收件人拒绝。
  **投递路由接线（2027-01-02）**：新增 `synapse-e2ee/src/sealed_sender_service.rs`
  （+`sealed_sender_service/tests.rs`，5 个单测通过）与 `synapse-web/src/routes/sealed_sender.rs`；
  vendor 路由 6 个：`PUT key`、`GET key/{user_id}`、`POST token`、`POST token/{token_id}/revoke`、
  `POST deliver`（登记为公开 manual relay-token 路由）、`POST inbox/claim`；新增
  `synapse-common/src/config/sealed_sender.rs` 配置（默认 `enabled=false`，零值边界启动即拒绝）。
  服务层在锁内先校验信封线格式与 inbox 容量、再原子 redeem token，失败不消耗 token；
  重放/撤销/过期/未知 token 统一 401 `M_UNKNOWN_TOKEN`，错误/成功均计入
  `record_token_validation` 且只记录 token_id/密文长度/填充桶，不记录 sender/明文 token。
  `tests/integration/api_sealed_sender_tests.rs` 2 个用例通过（默认关闭 404、端到端密钥发布→
  token→deliver→claim→open、wire 无 sender/room、重放 401、撤销后 401）。当前状态仍为单进程
  内存 PoC（重启/多 worker 丢失）；**滥用举报端点已补（2027-01-02）**：
  `POST /_matrix/vendor/v1/sealed_sender/report`（接收者校验投递日志、越权/未知 404、可选 `event_id`、
  `reason` ≤512、审计记录有界且不含发送者/原始 token，配置 `sealed_sender.max_abuse_reports` 默认 1024）；
  客户端隐私档位开关与持久化存储仍属后续项。
- **#9 staging 多实例演练（2027-01-02 实机通过）**：新增 `docker/docker-compose.staging.yml`、
  `docker/nginx/staging-multi-instance.conf`、`scripts/test/staging_multi_instance_drill.sh` 与
  `docs/runbook/STAGING_MULTI_INSTANCE_DRILL.md`；覆盖跨实例同步唤醒（双向）、连接池容量
  （8 进程 × 20 + 20 保留 = 180 ≤ max_connections 250）、单实例故障不静默丢事件、回滚路径。
  **本机 Docker 实机结果（8 容器栈 + 当前工作区构建的 release 镜像，exit 0）**：sync_worker_b
  长轮询与 sync_worker 长轮询均被 master 写入唤醒并带回事件（各 1s < 20s）；`SHOW max_connections=250`、
  当前库连接 71（活动 1），静态 180≤250、运行态 71+20=91≤250；停 `sync_worker` 后 ingress `/sync`
  返回 401、长轮询落 `sync_worker_b` 1s 唤醒且事件落库；停 `staging-ingress` + `sync_worker_b`
  后直连 master `/health` 200，3 个演练事件全部在 `events` 表可读回。实机演练修复了脚本/覆盖层的
  自包含缺陷：临时 `secrets/` 与 `docker/data` 缺失密钥生成、`sync_worker_b` 补
  `SYNAPSE__AUTH_SECRETS__ALLOW_LOCAL_SECRET_REFS`、演练栈临时 `CLIENT_ACCESS_MODE=audit`
  （`SYNAPSE_DEPLOYMENT_LOCKDOWN=0`，不修改仓库 compose）、event_id v4 无域名格式断言、
  `psql` 在 while read 循环中重定向 stdin。Cell 路由/双写迁移仍属设计评审项（Cell 代码未实现）。
- **#10 端侧助手与审批 UI**：新增 `synapse-e2ee/src/end_side_assistant.rs`
  （+`end_side_assistant_tests.rs`），5 个单测通过：审批→生成→provenance 验证/篡改与错 key
  拒绝/审计仅摘要、拒绝/重复/非法声明/撤销后 `TokenRevoked`、跨房/过期/次数/缺动作/身份
  不匹配拒绝、secret 与 URL 出口拦截、工具白名单与 `network.*` 拒绝；审批 UI 原型
  `docs/synapse-rust/agent-approval-ui-prototype.html` 使用内联 CSS/JS 与 SVG 图标、无外部资源。
- **#10 服务端存储/传输（2027-01-02 续）**：新增 `synapse-e2ee/src/agent_service.rs`
  （+`agent_service/tests.rs`，6 个单测）、`synapse-web/src/routes/agent.rs` 与配置段
  `synapse-common/src/config/agent.rs`（`agent.enabled` 默认 false，关闭时全部 404）。
  6 个 vendor 路由：`PUT /_matrix/vendor/v1/agent/capabilities`、`GET .../capabilities/{token_id}`、
  `POST .../capabilities/{token_id}/revoke`、`POST .../capabilities/{token_id}/authorize`、
  `PUT /_matrix/vendor/v1/agent/provenance`、`GET .../provenance/{output_digest}`。令牌注册/撤销
  仅允许 issuer 且提交设备须匹配 `issuer_key_id`（格式 `ed25519:<device_id>`），用已上传的
  Ed25519 设备身份键验签；过期令牌注册即拒、不落库。授权端点仅允许令牌绑定的 Agent 用户+设备，
  服务端重验签名/房间/动作/时间窗/撤销状态并维护 `max_uses` 计数；provenance 仅接受摘要字段并由
  Agent 设备键验签，相同摘要重复提交幂等、同 `output_digest` 冲突返回 409、失败不落库；
  查询 provenance 仅需登录、能力令牌仅 issuer/agent 可读。集成测试
  `tests/integration/api_agent_tests.rs` 4 用例通过（默认关闭 404、注册-授权-计数-撤销往返、
  各类篡改/错 key/错设备/越权/过期 fail-closed、provenance 幂等/冲突/跨身份拒绝）。
  当前状态为单进程内存 PoC（重启/多 worker 不共享），持久化存储与真实端侧模型/客户端联调待做。
- **阶段一加固（2027-01-02）**：`auth_secrets` 生产校验默认只接受 `kms:`/`hsm:` 引用（`env:`/`file:` 需显式 `allow_local_secret_refs=true` 并输出 WARNING），补充 `${VAR:-default}` 引用展开与测试；部署锁定环境强制 `attestation_verifier_mode=production`，reference deploy compose/`.env.example` 默认 production + 独立 verifier；备份恢复演练脚本新增模拟异地副本校验/恢复与 RTO 记录。真实 KMS/HSM 凭据、独立 attestation verifier 与异地铁桶仍需部署环境提供并验收。
- **#5 Key Transparency 收尾（2027-01-02 续）**：新增 `key_transparency.witness_quorum` 配置（默认 1；拒绝 0、重复 witness、quorum 超过 witness 数量）；`KeyTransparencyService::arbitrate_witness_quorum` 按冲突根聚合去重 witness 来源并标记 quorum 确认，gossip worker 达到阈值时输出 `SPLIT VIEW CONFIRMED BY WITNESS QUORUM` error 日志，未达到输出 warn；补充配置/服务单测与集成断言（重复观察不叠加 quorum）；新增内联 CSS/JS/SVG 的客户端告警 UI 原型（四态可切换，未接入真实客户端）。
- **#5 Prometheus 指标与外部 notary 上报（2027-01-02 续）**：`ServerMetrics` 新增并注册 `key_transparency_gossip_poll_failures_total`、`key_transparency_split_view_observations_total`、`key_transparency_split_view_confirmed_total`、`key_transparency_notary_reports_total`、`key_transparency_notary_report_errors_total` 与 `key_transparency_tree_size` gauge 及对应记录器；gossip worker `spawn` 接收 `Arc<ServerMetrics>`，每轮刷新 tree size、统计 witness 不可达与 split-view 观察/确认；新增 `synapse-services/src/key_transparency_notary.rs`（+5 单测：冷却去重与 pending/confirmed 独立、节流表裁剪、URL 脱敏、wiremock 2xx/5xx 上报）与配置 `key_transparency.notary_report_urls/notary_timeout_secs/notary_report_cooldown_secs`（`enabled=true` 时校验非空/HTTPS 或 localhost HTTP/无重复/非零超时冷却，fail-closed）；仲裁后按 `(tree_size, conflicting_root, confirmed)` 冷却去重 POST `NotarySplitViewReport` JSON，成功/失败计数并记录脱敏日志。`synapse-common` 2 个配置用例、`synapse-services` 9 个 key_transparency 用例通过。**剩余**：真实客户端（Tauri/移动端）告警与本地 STH 持久化接入、第三方 witness/notary 实网运营。
- **#9 Cell 路由与双写迁移设计（2027-01-02 续）**：新增 [`cell-routing-migration-design-2027-01-02.md`](./synapse-rust/cell-routing-migration-design-2027-01-02.md)，定义全局目录 `cell_room_routing`（`active_cell/epoch/phase/target_cell/fallback_cell`）与缓存失效、`steady→planned→backfilling→dual_write→verifying→cutover→cleanup` 状态机、按 `event_id` 幂等的双写与空洞/冲突 fail-closed、delta 回滚与反向迁移、单 Cell 断路器隔离与降级、跨 Cell 一致性测试矩阵及容量/指标/评审清单。**状态**：staging 多实例实机演练已通过（见上条）；Cell 设计稿待评审，Cell 代码与迁移工具尚未实现。
- **本地开发/测试库清理**：清理开发库历史测试数据（约 1 GB 量级），保留约定基础账号
  `@admin:matrix.test`、`@testuser1:matrix.test`、`@testuser2:matrix.test`；应用 `/health`
  与 `/_matrix/client/versions` 返回 200。同步清理测试集群 24 个孤儿 schema 与 1118 个
  残留 `test_*` 数据库（合计约 31 GB）；清理前已将开发库备份到本机临时目录。

---

## 7. 结论

`synapse-rust` 已经证明了“用 Rust 重写一个高兼容、可测试、可运维的 Matrix homeserver”是
成立的；下一阶段的竞争点不再是补某个端点，而是回答三个更高层的问题：

1. **用户能否真正拥有身份、密钥与数据主权**，而不是把信任全部交给某台服务器；
2. **在 AI 无处不在的时代，能否让智能能力服务于用户而不牺牲端到端隐私**；
3. **在真实规模与真实故障下，能否给出可验证的安全与性能证据**。

建议以本方案的四个阶段为纲，把“安全可证明、隐私可度量、规模可验证、AI 可信任”作为后续
所有架构决策与发布门禁的共同准绳；每完成一个阶段，都把结论沉淀为 ADR、测试、基准报告与
可回滚的部署手册，而不是停留在口头愿景。
