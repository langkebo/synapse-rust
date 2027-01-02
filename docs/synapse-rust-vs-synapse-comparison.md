# Synapse-Rust 与 Synapse (Python) 对比分析报告

> **状态（2026-11-22）**：本文是**当前状态报告**，不是审计日志。已确认解决的历史问题**不再逐条保留**
> （原文见 git 历史与 §8 归档表），只保留"仍需处理"与"别再重查"两类结论。
>
> - **本仓基线**：`main` @ `e4214d29`，版本 `6.3.0`
> - **上游基线**：Synapse **v1.165.0**（2026-11-10），并覆盖 `v1.164.0`/`v1.164.1`/`v1.164.2`
>   与 `v1.166.0rc1`（2026-11-17，未发布）。**2026-11-21 复核**：rc1 之后 `develop` 只有
>   #20529（amd64 镜像混入 arm64 依赖，约 31 MB）与 #20540（JSON 对象签名校验脚本）两笔
>   工程改动，**协议面无新增** ⇒ 本文的上游对齐结论仍然有效，无需重跑 §4.1 的对账。
> - **结论口径**：§4 是与上游的同级对照，§5 是仍需处理的问题，§6 是上一版遗留待验证项的核查结果，
>   §10 是可执行待办。文中每个结论都带 `路径:行号` 或可复现命令；取不到证的写"未取证"，不写缺陷。

---

## 目录

| 章节 | 内容 |
| --- | --- |
| §1 | 结论摘要（现状矩阵 + 差距计数） |
| §2 | 基线与判定规则 |
| §3 | 架构与实现对比（含路由契约、SQL 静态化） |
| §4 | 上游对齐现状（v1.164 → v1.166.0rc1）与上游优化思路 |
| §5 | **仍存在的问题（P1 / P2 / P3 / P4）** |
| §6 | 上一版待验证项的核查结论 |
| §7 | 性能与容量 |
| §8 | 历史轮次归档 |
| §9 | 验证与门禁 |
| §10 | 待办与外部依赖 |

---

## 1. 结论摘要

**一句话**：协议面已与上游 v1.165.0 同级（宣告 Matrix v1.17），差距集中在**边缘语义与配置面兼容**。
**✅ 2026-12-15 复核**：产品决策把 MSC4195（LiveKit 直连）与 MSC4536（profiles 批量查询）
从「按需不做」改为**真实完整实现**；其中 `get_token` 4 条端点（client stable/unstable +
federation stable/unstable，含 `CreateRoom` 缓存、联邦 4 项防御与限流）、成员离开摘除 SFU
连接、`delegate_delayed_leave` 对齐上游默认实现，以及 MSC4536 profile query（受
`experimental.msc4536_enabled` 默认关闭控制）均已实现 —— 见 §4.4。**代码待办重新清零**。
本轮新增的一条结论：**冗余的主要形态是"历史遗留的死源码"，不是"重复造功能"** ——
`synapse-common/src/config/mod.rs` 里 14 段注释块、25 个永不参与编译的配置结构体是最大单笔债务，
已于 2026-11-21 删除（删除当时 1404 → 494 行，−910；后续 P2-1 等新增校验、以及 2026-12-12 新增 `matrix_rtc` / `rendezvous` / `self_destruct` 配置段后当前 583 行）；这类债务只需减法，不需要新写代码（§5.4）。

| 维度 | 结论 | 依据 |
| --- | --- | --- |
| 协议版本与核心语义 | ✅ 同级（v1.17；MSC4222 已稳定化） | §3.4、§4.1 |
| 上游变更跟进 | ✅ P1 / P2 / P3 / P4 全部完成（P3-4 的线程 CPU 指标已落地，其余三项标注为按需不做） | §5 |
| 资源效率 | ✅ 结构性优势（无 GIL / 无 GC）；⚠️ 缺生产规模实测 | §7 |
| 安全基线 | ✅ 依赖无待处理公告；非合规 user id 的过滤已下沉到联邦入站与 `/sync`（P2-4） | §5 P2-4 |
| 可运维性 | ✅ worker 拓扑校验、备份恢复演练、WAL 归档不变式均有门禁 | §9 |
| 配置面兼容 | 🟡 `media.url_preview_enabled` 已接（P2-2）；`listeners:` / `media_store:` / `sentry:` 改为定向报错（P2-1） | §5 P2-1、P2-2 |
| 代码质量门禁 | ✅ 70 个 `check_*` 脚本全部可达（`scripts/ci/check_gate_reachability.py`）；🟡 SQL 动态调用点占 41.1%（生产侧 7.3%） | §3.3 |
| 冗余与过度开发 | ✅ 配置面 867 行死源码已删（−910 行）；✅ 契约面 9 个门禁已收成单一入口，pre-commit 快 / 慢分档（P4-6） | §5.4、§4.5 |
| **RTC / 身份面（本轮新增）** | ✅ **已完成**：MSC4143 多源化、`matrix_rtc` 配置面、LiveKit 派生+JWT 核心、`get_token` 4 条端点（含联邦与限流）、成员离开摘除 SFU；✅ MSC4536 批查（2026-12-13，`experimental.msc4536_enabled` 默认关闭，对齐上游） | §4.4 |

**差距计数**：P1 × 0（P1-1 已完成）、P2 × 8（全部完成）、P3 × 5（全部完成：P3-1 / P3-2 / P3-3，P3-4 的线程 CPU 指标已落地，P3-5 媒体上传已改为流式）、P4 × 6（全部完成：P4-1 / P4-2 / P4-3 / P4-4 / P4-5 / P4-6）。

**代码待办（2026-12-15 复核）**：无。原 IMP-01（阅后即焚）、IMP-02（MSC4195 全部子步）、
IMP-03（MSC4536）、IMP-04（MSC4388 限流/可配 TTL）均已实现并完成契约链同步，不再列为待办。

> 另：§10.2 的 3 项仍只等外部条件（备份异地副本、生产规模性能对照、MSC4242 重估），不计入代码待办。
> 服务端公告房仍为**按需不做**（不在上述任何决策内）。

---

## 2. 基线与判定规则

**上游取证**：取 `v1.164.0`、`v1.164.1`、`v1.164.2`、`v1.165.0`、`v1.166.0rc1` 的 `CHANGES.md`
全文逐条，再对每条到本仓源码找落点。

**判定记号**：

| 记号 | 含义 |
| --- | --- |
| ✅ | 已对齐（源码里能指出落点） |
| ⚠️ | 部分对齐或口径不同（写明差异，不当作缺陷） |
| ❌ | 缺失或形态过时（进 §5） |
| ⚪ | 结构性不适用（写明本仓为何没有该对象） |
| ❓ | 本轮未取证（进 §6 或明确标注） |

**三条硬规则**（本文自身的方法约束）：

1. **不按"看起来应该有"下结论**：取证不到就写"未取证"，不写"缺失"。
2. **不重复记已修项**：历史轮次里已关闭的条目只在 §8 归档表留一行去处。
3. **数字必须可复现**：路由 / 测试 / SQL 调用点数都带命令，且与机器抽取的契约文件对账（§9）。

---

## 3. 架构与实现对比

### 3.1 基础信息

| 维度 | Synapse (Python) | synapse-rust |
| --- | --- | --- |
| 主要语言 | Python 3.11+（v1.165.0 起不再支持 3.10） | Rust 2021，MSRV **1.93.0**（`Cargo.toml:8`） |
| 当前版本 | v1.165.0 | **6.3.0** |
| 代码规模 | 未在本轮测量 | **1,790 个 `.rs` / 580,558 行**（暂存区快照：`python3 scripts/ci/check_doc_metrics.py --print` 的 `RS_FILES` / `RS_LINES`） |
| 数据库 | PostgreSQL / SQLite | PostgreSQL 单栈（sqlx） |
| 缓存 / 队列 | Redis（tx-redis） | Redis（deadpool-redis） |
| 运行时 | Twisted reactor（单线程事件循环） | Tokio（多线程 work-stealing） |
| 编译单元 | Python 包层级 | Cargo Workspace：**9 个成员 crate + 根 crate** |
| 许可证 | AGPL-3.0 | AGPL-3.0-only |

### 3.2 进程模型与扩展

| 维度 | Synapse | synapse-rust |
| --- | --- | --- |
| Worker | 多进程（generic_worker / federation_sender / synchrotron 等） | 单进程多模块；可启用 Worker 拓扑（`stream_writers` 八路 + 只读实例） |
| 拓扑安全 | 靠部署约定 | 静态校验（`topology.strict` 可拒绝启动）+ 运行时对账（`--validate-topology`） |
| 路由准入 | 按 Worker 类型分流 | `worker.surface_gate` 窄授权（默认关，master 不受限） |
| 负载均衡 | 手动配置 | `load_balancer` 已装配、**默认关闭**（`worker.load_balancing.enabled: false`） |

> 结论：拓扑能力已成型，但参考部署里 worker 仍只开 `/metrics`，**真分流要以根二进制按角色起实例**。
> 这是部署脚本层面的取舍，不是代码缺口。

### 3.3 数据访问与 SQL 静态化

| 维度 | Synapse | synapse-rust |
| --- | --- | --- |
| 驱动 / 池 | psycopg2 + Twisted DBACP | sqlx 内置池 + deadpool-redis |
| 迁移 | 增量迁移文件 | **1 个统一基线** `migrations/00000000_unified_schema_v12.sql` + 扩展迁移 |
| SQL 校验 | 运行时 | 编译期 `query!` / `query_as!`（棘轮单向收紧） |

实测（`bash scripts/ci/check_sqlx_dynamic_ratio.sh`，2026-11-22）：

```
dynamic=961 static=1375 total=2336 ratio=0.4114 query_builder=17
分区 production=108 test=853
```

- **生产侧动态占 7.3%**（108 / 1,482），是真实风险面；
- 全量 41.1% 的分子主要是**测试基础设施**（853 处，逐条登记在棘轮基线的说明里）；
- 引用这个数字时必须写明口径，两个比例不可互换。

### 3.4 路由契约

以机器抽取的 `docs/synapse-rust/ROUTE_CONTRACT.md` 为准（2027-01-01 生成）。**当前为 956 条注册路由**
（唯一 `(method, absolute_path)`，已解析 `.nest()` 前缀）、762 条唯一路径、743 个逻辑端点，
分布在 **67 个模块**中；另有 11 条受 profile 门控（worker 11），默认构建不注册。
其中 **956 条是出货组合**（`sdk` lane × `all` profile，即 `tests/unit/fixtures/ledger_export_sdk/all.json`），
源码可见面与出货面一致；OIDC/SAML/CAS/SSO 路由已随认证收敛删除，不再存在对应 feature 门控路由。
路由面差分由 `check_route_surface_reconciliation.py` 守护。

| 口径 | 定义 | 用途 |
| --- | --- | --- |
| 注册路由条目 | 唯一 `(method, absolute_path)` | 与 SDK / 契约 fixture 对账 |
| 唯一路径 | 去掉方法后的 `absolute_path` | 看"对外暴露多少个地址" |
| 逻辑端点 | 再折叠 `v1`/`v3`/`r0`/`unstable/<seg>` | 看"实现了多少个规范端点" |

三个口径互不可加、也不可互相替代；改动任何一个都必须重跑 `python3 scripts/contract/route_metrics.py --check`。

### 3.5 加密与凭据

| 维度 | Synapse | synapse-rust |
| --- | --- | --- |
| Olm/Megolm | libolm（C，Python binding） | vodozemac（纯 Rust） |
| 事件签名 | PyNaCl | ed25519-dalek |
| 密码存储 | bcrypt | Argon2（可配 OWASP 参数） |
| 媒体加密 | MSC2285 附件加密 | 同左（上传/下载对称处理） |

---

## 4. 上游对齐现状（v1.164.0 → v1.166.0rc1）

### 4.1 已对齐（这张表的作用是"别再重查"）

| 上游变更 | 版本/PR | 本仓落点 |
| --- | --- | --- |
| 宣告 Matrix v1.16 / v1.17 | 1.164 #20333/#20334 | `synapse-services/src/capability_governance.rs:102`、`:104` |
| MSC4222 稳定化（`use_state_after` / `state_after`，删 `msc4222_enabled`） | 1.164 #20170 | `synapse-services/src/sync_service/response.rs:235`；配置层已无该开关 |
| MSC4140 专用调度端点 | 1.164 #19354 | `synapse-web/src/routes/assembly.rs:255` |
| MSC4140 管理端点鉴权、仅限本人事件 | 1.164 #20257 | `synapse-services/src/delayed_event_service.rs`（`manage(delay_id, action, user_id)` fail-closed） |
| MSC4140 拒绝"发送者当时发不出"的排期 | 1.164 #20266 | `synapse-web/src/routes/delayed_events.rs:28`（复用消息/状态写权限） |
| MSC4354 新成员定向补发 | 1.164 #20337 | `synapse-services/src/room/sticky_catch_up.rs` |
| MSC4354 撤回即取消置顶 | 1.164 #20322/#20323 | `synapse-storage/src/event/redaction.rs:175` |
| MSC4354 过期口径与服务端一致 | 1.164 #20324 | `synapse-storage/src/sticky_event.rs:83`（同一 `now_ms` 算 duration 与 expires_at） |
| MSC4354 时长必须为正 | 1.164 #20350 | `synapse-web/src/routes/sticky_event.rs:65` |
| MSC4354 读取时过滤已过期置顶 | 1.165 #20349 | `synapse-storage/src/sticky_event.rs:276` |
| MSC4210 默认移除 legacy mention 规则 | 1.164 #20220 | `synapse-common/src/push_rules.rs:258`（默认 `true`，见 `config/experimental.rs:120`） |
| 默认启用 `request_token_inhibit_3pid_errors` | 1.164 #20243 | `synapse-common/src/config/server.rs:449`；读取点 `routes/auth_compat/tokens.rs:159` |
| AS `url: null` 不再入队 | 1.164 #20273 | `synapse-services/src/application_service/mod.rs:313`、`transaction.rs:255` |
| `users` 的 `LOWER(username)` 索引 | 1.165 #20369 | `migrations/00000000_unified_schema_v12.sql:3378` |
| 空 `m.invite_permission_config` 不抢先于 MSC4155 规则 | 1.166 #20476 | `synapse-services/src/invite_blocklist_service.rs:208`（仅 `default_action == block` 才拒） |
| MSRV 1.85 | 1.164 #19996 | 本仓 1.93.0（超前） |

### 4.2 口径差异（不是缺陷，但会影响互通细节）

| 项 | 上游 | 本仓 | 影响 |
| --- | --- | --- | --- |
| MSC4075 推送规则条件形态 | `event_property_is`（1.165 #20366） | `event_match` + `event_property_contains`（`synapse-common/src/push_rules.rs:87`） | 语义等价；规则文本不同，客户端若按文本比对会看到差异 |
| 迁移与 feature 的关系 | 迁移按依赖顺序增量执行 | 恒为完整统一基线（`ENABLED_EXTENSIONS` 不参与裁剪） | `--core-only` 只减能力、不减 schema；`deploy.sh` 头注释已改为事实描述 |

### 4.3 结构性不适用（本仓没有对应对象，故不算缺口）

| 上游项 | 理由 |
| --- | --- |
| Python/GIL/Twisted/poetry 类内部改动（#20246、#20252、#20267、#20354） | 语言与运行时不同 |
| TLS 监听只提供 P-256（1.165 #20374） | 本仓不内建 TLS 监听（TLS 由反代终止；见 P2-1 的配置面结论） |
| notary 密钥过期合并（1.165 #20406） | notary 单查询/批量远端查询已实现（`/_matrix/key/v2/query`，含校验与限流）；1.165 的过期密钥合并策略仍待对齐 |
| 3PID 邀请时身份服务器错误变 500（1.165 #20401） | 无身份服务器的 3PID 邀请调用面 |
| 初始同步并发竞态（1.165 #20433、1.166 #20435） | `SyncService` 无按设备的 in-flight 响应快照，成员每次从存储读（见 §6 V-6） |
| 超限上传遗留孤儿文件（1.164 #20006） | 请求体边读边计数落盘，超限立即删临时文件（P3-5），不留孤儿 |
| 远端媒体下载失败遗留空文件（1.166 #20282/#20429） | 远端媒体是流式转发，不写临时文件 |
| `event_edges.is_state` 停读（1.164 #20069） | 本仓无该列 |
| MSC4354 传统 sync 对 sticky 发送者做 lazy-load（1.164 #20362） | 本仓 sticky 载荷只含 `event_type`/`event_id`/`is_sticky`，不含发送者字段（`sync_service/response.rs:281`） |
| `statistics/database/rooms` 在无统计时 500（1.166 #20390） | 本仓无该 Admin 端点 |

### 4.4 上游已实现的 RTC / 身份面：本仓现状

> **本节已于 2026-12-12 改判。** 原先把 MSC4195 / MSC4536 一律记为「按需不做」，
> 产品决策已改为**真实完整实现**（见 `UPSTREAM_ALIGNMENT_v1.167_PLAN.md` §5）。
> 下表按落地进度如实标注，**不要**再把已实现项当成缺口重查。

| 面 | 上游 | 本仓现状 | 状态 |
| --- | --- | --- | --- |
| MSC4143 `rtc/transports` | 1.163 稳定 | `handlers/rtc_transports.rs`，**多源拼接**（livekit + ICE server） | ✅ 已对齐（2026-12-12 解除对 `voip` 的单源依赖） |
| MSC4195 `matrix_rtc.transports` 配置面 | 1.167 #20569 | `config/matrix_rtc.rs`（236 行）：`transports[]` + `advertise_msc4195_stable`，启动期 `validate()` fail-closed | ✅ 已对齐 |
| MSC4195 room/identity 派生 + JWT | 1.167 #20569 | `livekit_jwt.rs`（347 行）：`SHA256(Canonicalize([..]))` → unpadded base64；HS256 签发 | ✅ 核心已完成（规范测试向量逐字节通过） |
| MSC4195 `org.matrix.msc4195.stable` 宣告 | 1.167 #20569 | `capability_governance/versions.rs`，**双重门禁**（配置开关 + 路由存在性） | ✅ 已实现（受 `matrix_rtc.advertise_msc4195_stable` 控制，默认 `false`，对齐上游） |
| MSC4195 `POST /rtc/livekit/get_token`（client 2 条 + federation 2 条） | 1.167 #20569 | `handlers/rtc_livekit.rs`，路由见 `assembly.rs` 与 `federation/mod.rs`；含 `CreateRoom` 缓存、联邦 4 项防御、每 origin 限流 | ✅ 已实现 |
| MSC4195 成员离开时从 SFU 移除（SHOULD）/ `delegate_delayed_leave` | 1.167 | `synapse-services/src/rtc/livekit_tracking.rs` 在成员 `leave`/`ban` 时触发；`delegate_delayed_leave` 与上游默认实现一致（无本机 SFU 时返回 400 `M_INVALID_PARAM`） | ✅ 已实现 |
| MSC4536 profiles 查询端点 | 1.166 #20332（实验） | `handlers/profile_query.rs` 的 `post_profile_query`，受 `experimental.msc4536_enabled`（默认 `false`，关闭时 404 `M_UNRECOGNIZED`，对齐上游）控制 | ✅ 已实现 |
| 服务端公告房 | 1.165 #20372 系列（实验） | 无 | **按需不做**：自建部署价值中等，且需要服务端房间生命周期与客户端协议联动 |
| `/rtc/livekit/*` 访客访问 | 1.166 #20299 | 无 | **随 MSC4195 端点提供标准鉴权**，未单独实现 guest / call guest 分支 |
| `synapse_thread_cpu_seconds_total` | 1.166 #20405 | ✅ 2026-11-22 落地：`synapse-common/src/thread_cpu_metrics.rs` 的 `thread_cpu_prometheus()`，读 Linux `/proc/self/task/<tid>/{stat,comm}`，按线程名聚合后挂在 `/metrics` | ✅ 已完成（非 Linux 平台不输出，避免用整进程 CPU 冒充线程级语义） |

#### 4.4.1 MSC4195：实现现状

MSC4195 的配置面、派生与 JWT 核心、`rtc/transports` 多源化、`get_token` 4 条端点、
成员离开摘除 SFU 连接，以及 stable 能力宣告均已落地（2026-12-15 复核）：

1. **配置面** `matrix_rtc.transports`（`synapse-common/src/config/matrix_rtc.rs`）。
   启动期 `validate()` 拒绝四类错误：`type != "livekit"`（含 `m.livekit` 这个会被
   客户端静默忽略的常见拼写）、缺 `url`、`livekit_api_key`/`secret` 半配置、
   两个签发 token 的 transport 共用同一 `url`。
2. **纯计算核心**（`synapse-common/src/livekit_jwt.rs`）：
   `livekit_room_name` / `livekit_participant_identity` / `sign_livekit_jwt`。
   两组规范测试向量逐字节通过；另补了含引号/反斜杠/换行的注入测试
   （规范向量本身用的是干净字符串，无法区分正解与「手拼字符串」）。
3. **`rtc/transports` 多源化**：从「`voip` 未启用就整体返回空数组」改为逐源收集。
   原有耦合的后果是：按上游建议删掉 coturn 配置后，客户端连 livekit transport 都拿不到。
4. **`get_token` 4 条端点**（client stable/unstable + federation stable/unstable），
   含 LiveKit `RoomService/CreateRoom` 1 分钟缓存与联邦侧 4 项防御（本机在房间 /
   `user_id` 属 origin 且已 join / 房间 ACL 允许 origin / `url` 是本机 SFU），
   并有每 origin 5 rps 限流。
5. **成员离开时从 SFU 移除**：成员 `m.room.member` 变为 `leave`/`ban` 时触发
   `livekit_tracking` 的摘除逻辑；`delegate_delayed_leave` 与上游默认实现一致
   （无本机 SFU 时返回 400 `M_INVALID_PARAM`）。
6. **`org.matrix.msc4195.stable` 宣告闸门**：仍是**双重门禁**：

  ```rust
  config.matrix_rtc.advertise_msc4195_stable
    && manifest_has_route("POST", "/_matrix/client/v1/rtc/livekit/get_token")
  ```

  端点已存在，因此第二条件可满足；是否宣告仍由 `advertise_msc4195_stable`
  控制，默认 `false`（对齐上游实验开关的保守默认）。

**口径差异（易被误判为缺陷）**：上游能「删掉 coturn 只留 livekit transports」，
是因为它的 `matrix_rtc.transports` 与 `voip` 是两个独立配置源；本仓此前把
`rtc/transports` 绑在 `voip` 上，已按同一模型解耦。但 `voip` 段本身仍保留 ——
**只有确认客户端不再发 1:1 通话时才能删**，且严格网络（对称 NAT / 全封 UDP）
下的 TURN 归属 LiveKit 内建（`rtc.turn`），与 Synapse 无关。

> **端口冲突提醒**：若同时运行 coturn 与 LiveKit 内建 TURN，两者 relay 端口范围
> 必须错开（如 coturn `49152-49200`、LiveKit `52200-52299`）。重叠会导致后者
> 绑定失败或部分端口静默不可用，表现为「部分用户能连、部分不能」，极难排查。

#### 4.4.2 MSC4536：已实现（默认关闭）

上游 1.166 #20332 的 `POST /_matrix/client/unstable/org.matrix.msc4536/profile/query`
已实现：路由见 `synapse-web/src/routes/assembly.rs`，处理器见
`synapse-web/src/routes/handlers/profile_query.rs`，由 `experimental.msc4536_enabled`
控制（默认 `false`；关闭时返回 404 `M_UNRECOGNIZED`，对齐上游实验开关行为）。
语义与现有端点不同：

- 现有 `user_directory/profiles/{user_id}` 是**按目录搜索**，返回结构与可见性口径都不同；
- MSC4536 是**批量取已知用户**的 profile（`users` 1..100 个，可选 `fields` 白名单
  1..30 个），**仅本地、不发联邦**，无资料的用户**从结果中省略**而非返回 `{}`。

### 4.5 上游近三版的"优化思路"：几乎全是减法

把 v1.164 → v1.166.0rc1 里不属于新功能的改动抽出来看，上游的优化手法高度一致：

| 上游手法 | 取证（版本 / PR） | 本仓对应动作 |
| --- | --- | --- |
| 功能稳定后**删掉开关**，不留兼容档 | MSC4222 稳定化即删 `msc4222_enabled`（1.164 #20170） | P4-4：可选 feature 里已稳定的应默认化 |
| 停读的列**直接删**，不保留空列 | `event_edges.is_state` 停读（1.164 #20069） | 本仓无该列；同类减法见 P4-1 |
| 默认值随规范**收紧** | 默认移除 legacy mention 规则（1.164 #20220）、默认开 `request_token_inhibit_3pid_errors`（#20243） | 已对齐（§4.1） |
| 依赖与镜像**体积收敛** | #20529 修 amd64 镜像混入 arm64 依赖（约 31 MB） | 镜像体积尚未设门禁，列为 §10.3 备选 |
| 运行时基线**前移** | v1.165 起不再支持 Python 3.10；MSRV 1.85（#19996） | 本仓 MSRV 1.93，已超前，无需动作 |

> 结论：上游没有靠"多写模块"变快，而是靠**删开关、删死列、收紧默认值**。
> 本仓最大的一笔同类债务——配置面 867 行注释死源码——已按同一思路删除（P4-1）。

---

## 5. 仍存在的问题

> 每条都按「现象 → 证据 → 影响 → 改法 → 验收」写。**验收必须是可失败的判据**，
> 不接受"看起来改好了"。编号 `P{n}-{m}`；括号里是上一版（v1.12 §20）的 `UG-` 编号，便于对照 git 历史。

### 5.1 P1（用户可见的功能回归，优先修）

#### P1-1 ✅ 房间升级已复制可转移状态（UG-15，2026-11-21 完成）

**现象**：`upgrade_room` 只按 `CreateRoomConfig` 重填 `visibility` / `name` / `topic` / `preset` /
`encryption` / `history_visibility` 六个字段，旧房间的其余状态一概不复制。

**证据**：`synapse-services/src/room/service.rs:443` 的 `upgrade_room` 按 `UPGRADE_MIGRATED_STATE_TYPES`
（`synapse-services/src/room/mod.rs:56`）过滤旧房状态，写入 `CreateRoomConfig.initial_state`；
`CreateRoomConfig.initial_state` 定义见 `synapse-services/src/room/service.rs:79`。

**影响**（按严重度）：

1. **`preset: private_chat` 把 join_rules 钉成仅邀请** —— 公开房间升级后**变成只能被邀请加入**；
2. `m.room.avatar` / `m.room.canonical_alias` 丢失 ⇒ 别名与头像失效；
3. `m.room.guest_access` / `m.room.server_acl` / `m.room.retention` 丢失 ⇒ 互通策略静默变化；
4. `m.rtc.slot` 丢失 ⇒ 升级后来电失效（上游正是为此补的 #20425）。

上游的对照实现是显式复制清单（`clone_existing_room`：`m.room.avatar`、`m.room.join_rules`、
`m.room.guest_access`、`m.room.canonical_alias`、`m.room.server_acl`、`m.room.power_levels`、
`m.room.encryption`、`m.rtc.slot` 等），v1.165 又追加了 `m.rtc.slot`。

**改法**：升级改为"读旧房当前状态 → 按清单经 `initial_state` 灌进新房"；`preset` 只在清单缺失时兜底，
**不得覆盖**旧房的 join_rules。`m.space.parent` / `m.space.child` 一并纳入清单。

**验收**：① 公开房升级后 `m.room.join_rules.join_rule` 仍为 `public`；
② 新建用例断言 avatar / canonical_alias / `m.rtc.slot` 三条状态在新房存在；
③ 既有房间升级用例（tombstone / predecessor）不回归。

**落地（2026-11-21）**：`upgrade_room` 先读旧房当前状态，把
`join_rules` / `power_levels` / `canonical_alias` / `server_acl` / `avatar` / `guest_access` /
`retention` / `history_visibility` / `encryption` / `m.space.child` / `m.space.parent` / `m.rtc.slot`
经 `initial_state` 灌进新房（`create.rs` 的 `initial_join_rule` 会同步更新 `rooms.join_rule`），
`room_type` 从旧房 `m.room.create.content.type` 继承（空间升级后仍是空间）。
回归用例：`tests/integration/room_service_tests_migrated.rs` 的
`test_upgrade_room_inherits_join_rules_and_state`（公开房升级后 join_rules=public、avatar、guest_access 均在）。

**防回归（2026-11-22）**：清单已抽成单一真相源 `synapse_services::room::UPGRADE_MIGRATED_STATE_TYPES`，
并由 `test_upgrade_transfers_every_listed_state_type` 逐条断言——它遍历清单本身，因此新增一条
类型而 `upgrade_room` 没复制它时用例直接红（验收 ② 的常驻化版本）。
`m.room.retention` 由通用清单覆盖，无独立逻辑。

### 5.2 P2（语义/互通/配置面，按批处理）

#### P2-1 ✅ `listeners:` 与三个 TLS 键已删除（UG-13）

**现象（已解决）**：`ListenersConfig` / `ListenerConfig`（含 `tls`、`tls_certificate_path`、
`tls_private_key_path`）原本定义了却未接入 `Config`、也没有读取方；2026-11-21 随 P4-1 整段删除。

**剩余的一小步**：`Config` 带 `deny_unknown_fields`（`synapse-common/src/config/mod.rs:126`），
照搬上游的 `listeners:` 段仍会在启动时报 `unknown field listeners`。绑定只用
`server.host` + `server.port` 与 `federation.federation_port`（`src/server/mod.rs:360`），加载路径是
`config.try_deserialize()`（`synapse-common/src/config/loader.rs:22`）。

**改法**：在加载失败处对 `listeners` / `media_store` / `sentry` 等已知上游键做一次映射，
把"本仓不支持 `listeners:`，请用 `server.host`/`server.port`；TLS 由反代终止"作为定向错误信息
（`deny_unknown_fields` 的原始报错保留为兜底）。

**验收**：homeserver.yaml 加一段 `listeners:` 时，报错直接说明替代方案而不是裸 `unknown field`。

**落地（2026-11-21）**：`loader.rs` 增加 `explain_upstream_only_section`，在 `try_deserialize` 失败后检查
`listeners` / `media_store` / `sentry` 三段，命中时返回带替代方案的定向错误（`server.host`+`server.port`、
`media.url_preview_enabled`、`logging.*`+`telemetry.*`），未命中时原样返回 serde 报错。
单测 `upstream_only_config_sections_explain_the_replacement` 覆盖两段命中与 `media:` 放行。

#### P2-2 ✅ `m.preview_url` 的开关与上游配置面不兼容（UG-16，2026-11-21 完成）

**现象**：能力位与端点门控都取自 `experimental.msc4452_enabled`，因为上游的 `media.url_preview_enabled`
在本仓没有对应配置面（`MediaStoreConfig` 只是一段注释 stub，已随 P4-1 删除）。

**证据**：`synapse-services/src/capability_governance/capabilities.rs:349`（能力位）、
`synapse-web/src/routes/media/preview.rs:72`（端点 403）。

**影响**：上游写 `media: url_preview_enabled: true` 的配置在本仓无法生效（且因 `deny_unknown_fields` 直接启动失败）；
能力位与上游无法互换。

**改法**：把 `media_store`（至少 `url_preview_enabled` 一个键）接入 `Config`，能力位改读它；
`experimental.msc4452_enabled` 保留为覆盖项，两者不一致时打一条 `log_warning`。

**验收**：`media.url_preview_enabled: false` + `experimental.msc4452_enabled: true` 时，
能力位为 `false` 且 `/preview_url` 返回 403（能力位与端点必须同源）。

**落地（2026-11-21）**：`Config` 新增 `media: MediaConfig { url_preview_enabled: Option<bool> }`
（`deny_unknown_fields`，只建模这一个键）；`Config::url_preview_enabled()` 成为唯一解析点
（`media.*` 优先，未配置回退 `experimental.msc4452_enabled`），能力位
（`capability_governance/capabilities.rs`）与端点 403（`routes/media/preview.rs`）都改读它。
`Config::validate()` 在两者不一致时打一条 `warn`。单测覆盖反序列化、优先级与告警路径。

#### P2-3 ✅ 成员加入补写 device list 变更（UG-23，2026-11-21 完成）

**现象**：`record_device_list_change` 只在设备密钥上传、交叉签名、联邦 EDU 三类路径被调用；
**成员加入房间不写**。而 `/sync` 的 `device_lists.changed` 正是从这张表按共享房间过滤出来的。

**证据**：写入方 `synapse-e2ee/src/device_keys/service.rs:537`、`synapse-e2ee/src/cross_signing/service.rs:46`、
`synapse-web/src/federation/edu.rs:426`；读取方 `synapse-services/src/sync_service/data_fetch.rs:462`
（`get_device_lists_since_with_shared_rooms`）。`synapse-services/src/room/membership/` 下无任何
`device_list` 写入（全目录检索为空）。

**影响**：老成员在"该用户入房之前"形成的"无设备/无密钥"结论不会失效。若用户**先上传密钥、后入房**，
老成员不会重新拉取他的设备，导致无法解密其消息（E2EE 正确性问题）。上游 #20487 修的正是
"邀请后加入"这一路径。

**改法**：在 `m.room.member` 变为 `join` 的同一事务内，为该用户写一条 `record_device_list_change(user_id, None, "changed")`
（本地加入与"受邀后加入"都要走）；远程用户入房时按其在房内的状态同样写一条。

**验收**：A 邀请 B → B 上传密钥 → B 加入 → A 的 `/sync` 中 `device_lists.changed` 含 B；
且 `device_lists.left` 语义不变（离开仍报在 `left`）。

**落地（2026-11-21）**：`MembershipService` / `MembershipServiceConfig` 与 `RoomServiceConfig` 新增
`device_list_storage: Option<Arc<dyn DeviceListStoreApi>>`（生产由 `wiring/rooms.rs` 注入
`DeviceStorage`），`join_room_with_reason` 在 membership 行提交、状态投影之后写
`record_device_list_change(user_id, None, "changed")`；写入失败只记 `error!`（join 已提交，不能让请求失败）。
单测 `test_join_records_device_list_change_for_new_member` 断言 join 后该用户 device-list 位点前移
且 `get_device_list_changed_users(.., alice)` 含 B。远程成员入房的等效写入尚无单一入口，未覆盖。

#### P2-4 ✅ 非合规历史 user id 的过滤下沉到公共解析层（UG-12，2026-11-21 完成）

**现象**：只有 `device_list_update` EDU 会丢弃"祖父级"非法 localpart 的用户；presence、typing、
read receipt、to-device、签名密钥更新都不过滤，`/sync` 的 device list 变更与新加入成员 presence 也不过滤。

**证据**：`is_compliant_user_id_localpart`（`synapse-common/src/validation.rs:73`）的唯一调用点是
`synapse-web/src/federation/edu.rs:137`。

**影响**：规范要求这类用户 id 不得出现在事件之外；放行后客户端解析会出错，且与上游行为不一致。

**改法**：把谓词下沉到联邦入站公共解析层（receipt / typing / presence / to_device / keys 五类 handler 共用），
并在 `/sync` 组装 device list 变更与新加入成员 presence 时按同一谓词剔除。

**验收**：构造 `@bad user:remote` 的 typing + receipt + to-device 三条 EDU，三条都不得进入客户端视图。

**落地（2026-11-21）**：`synapse-common::validation::is_compliant_user_id`（整 id 版谓词）+
`synapse-federation::edu::user_is_acceptable_from_origin`（origin + 合规）成为公共入口；
`synapse-web/src/federation/edu.rs` 的 presence / typing / device_list / to-device / receipt /
签名密钥 / profile / delayed-event 全部改走它（typing 的**清理**仍用纯 origin 判定，避免历史脏数据清不掉）。
`/sync` 侧：`device_lists.changed`、`device_lists.left` 与 `presence_fanout_targets` 输出都按同一谓词过滤。
单测 `test_non_compliant_user_id_dropped_across_edu_handlers` 覆盖三类 handler + 共享谓词。

#### P2-5 ✅ 滑同步的 sticky 扩展改为 MSC4508 通用格式（UG-14，2026-11-21 完成）

**现象**：`sticky_events` 是房间对象里的内联数组，每次全量返回；没有扩展级 `pos`，也没有 MSC4508 的
`lists` / `room_subscriptions` 作用域。

**证据**：`synapse-services/src/sliding_sync_service/filters.rs:236`（在房间循环里逐房查询并写入 `room_json`）。

**影响**：客户端拿不到增量位点；房间多时是"每房一次查询"；无法按订阅范围裁剪。

**改法**：新增 `extensions.sticky_events = { pos, rooms }`，`pos` 用 `room_sticky_events.revision`
（该列已存在，正是 #20165 catch-up 的位点），按 MSC4508 的订阅集合过滤；保留旧内联字段一版做兼容。

**验收**：同一 `pos` 连发两次，第二次只回增量；未订阅房间不出现。

**落地（2026-11-21）**：`extensions_sticky.rs:32` 新增 `apply_sticky_events_extension`，在
`sync.rs:332` / `sync.rs:454` 两处 rooms 响应装配完成后调用；`sticky_scope_rooms`（`extensions_sticky.rs:152`）
把扩展配置的 `lists`（逐 range 走成员校验的 `get_rooms_for_list`）与 `rooms` 命名订阅同本次
`rooms_response` 的键取交集，未配置时作用域即整份可见集合；`build_sticky_events_payload`
（`extensions_sticky.rs:80`）按连接去重（载荷含 pos，完全相同则省略，避免 `is_idle` 失效），
初始同步剔除 `is_sticky=false` 墓碑、增量保留。存储侧新增
`get_sticky_events_since`（`synapse-storage/src/sticky_event.rs:299`）与 `StickyEventDelta`
（`:405`），单条静态 `query_as!`，按 `DISTINCT ON (room_id, event_type)` 保证本人行优先于房级行。
定向用例 `test_p2_5_sticky_events_extension_is_scoped_deduplicated_and_incremental` 覆盖
"同 pos 第二次省略 / 不可见房间不出现 / 变更只回增量 / 初始同步剔除墓碑"。

#### P2-6 ✅ 已补稳定版 `/_matrix/client/v1/rtc/transports`（UG-15b，2026-11-21 完成）

**现象**：只挂了 `/_matrix/client/unstable/org.matrix.msc4143/rtc/transports`。

**证据**：`synapse-web/src/routes/assembly.rs:219`。上游 v1.165 起稳定路径为
`/_matrix/client/v1/rtc/transports`，不稳定路径改为实验开关控制（#20425），v1.166 允许访客访问（#20299）。

**影响**：按稳定路径调用的客户端拿到 404；访客场景同样不可用。

**改法**：同一 handler 同时挂稳定路径；访客策略与鉴权层对齐（读允许、写仍需登录）。

**注意**：新增路由字面量要整条链同步（注解 → 3 张派生表 → 6 份 fixture → `docs/synapse-rust/ROUTE_CONTRACT.md`
→ `docs/openapi/route-table.json`），只做一半是最高频的红。

**验收**：契约门禁绿；稳定路径返回 200。

**落地（2026-11-21）**：`assembly.rs` 同一 handler 双挂；契约链整条重生成——3 张派生表
（`gen_derived_routes.py --bootstrap` → 6 份 fixture → `--check` 认证）、`ROUTE_CONTRACT.md`、
`ROUTE_HANDLERS.json`、`route_metrics` 计数块、`v1_surface_baseline`（44 条 / 32 路径）。
`tests/integration/rtc_transports_tests.rs` 改为对两条路径各断言一次（含未认证 401）。

#### P2-7 ✅ 已拒绝扩展 profile 的 `null` 字段值（UG-17，2026-11-21 完成）

**现象**：`PUT /profile/{user_id}/{key_name}` 把请求体原样写入，`null` 也被当作合法值存下来。

**证据**：`synapse-web/src/routes/handlers/extended_profile.rs:180`。

**影响**：与"未设置"无法区分，客户端可能把 `null` 当字符串处理；上游 #20153 默认拒绝（400），
只在 `include_profile_updates_in_sync` 打开时保留兼容期（v1.164.1 #20422）。

**改法**：`null` 一律 400 `M_BAD_JSON`；"清空字段"走 `DELETE`（已有该路由）。

**验收**：带 `null` 的 PUT 返回 400；`DELETE` 后 `GET` 不含该键。

**落地（2026-11-21）**：新增纯函数 `reject_null_profile_value`，在序列化与长度校验之前拦截，
返回 400 `M_BAD_JSON`；`mod tests` 补 `null_value_is_bad_json`（含嵌套 `null` 仍允许的边界）。

#### ✅ P2-8 MSC4388（2025 版 QR 登录）缺失，只有 2024 版 MSC4108（UG-21）— 已落地（2026-11-21）

**现象（2026-11-21 前）**：`/versions` 宣告 `org.matrix.msc4108`，路由侧有 `POST /login/qr_token` 与
`/_matrix/client/unstable/org.matrix.msc4108/rendezvous`；没有 `io.element.msc4388/rendezvous` 命名空间。

**证据（修复前）**：`synapse-services/src/capability_governance/versions.rs:54`（宣告）；
`synapse-web/src/routes/assembly.rs:369`（qr_token）；当时全仓检索 `msc4388` 零命中。

**影响**：MSC4108 的现行文本已把会话搬到 MSC4388（`/_matrix/client/unstable/io.element.msc4388/rendezvous`），
上游同时支持两版（`msc4388_mode`）。新版客户端按 MSC4388 探测时会发现本仓不支持，QR 登录不可用；
2024 版仍可用，所以属"新旧并存缺失"而非完全不可用。

**改法**：按 MSC4388 增加 `GET /rendezvous`（返回 `create_available`）、`POST/GET/PUT/DELETE /rendezvous[/{id}[/{txnId}]]`，
含 `sequence_token` 的 CAS 语义（冲突 409）、浏览器导航 403、payload 4 KiB 上限；`msc4388_mode`
对齐上游的三档 `off` / `open` / `authenticated`。

**验收**：`GET /rendezvous` 能返回 `create_available`；两个模拟设备能完成一次 rendezvous 握手；
并发写同一 txn 得到 409 而非覆盖。

**落地（2026-11-21）**：新增 5 条 `/_matrix/client/unstable/io.element.msc4388/rendezvous`
路由（`synapse-web/src/routes/msc4388_rendezvous.rs`），语义由
`synapse-services/src/msc4388_rendezvous.rs` 的内存会话表承担：`sequence_token` 严格 CAS
（冲突返回 `409 IO_ELEMENT_MSC4388_CONCURRENT_WRITE`，未稳定前带 MSC4388 前缀）、
`{txnId}` 重放返回已记录响应而不重写、payload 超 4 KiB 返回 `413 M_TOO_LARGE`、
`Sec-Fetch-Mode: navigate` 的顶层导航返回 `403 M_FORBIDDEN`。配置为
`experimental.msc4388_mode: off|open|authenticated`（默认 `off`，与上游一致；`open` 供未登录扫描端使用，
`authenticated` 下 `GET /rendezvous` 对匿名调用方返回 `create_available: false`）。
集成用例覆盖 `off` 时 404、`open` 双设备握手、CAS 冲突、txn 重放、导航 403、4 KiB 上限与
`authenticated` 门控（`tests/integration/msc4388_rendezvous_route_tests.rs`）。

### 5.3 P3（性能/口径/按需）

#### P3-1 ✅ `HEAD` 媒体请求不再读盘（UG-18，2026-11-21 完成）

**现象**：下载 handler 不区分 HTTP 方法，`HEAD` 也会打开文件并构造流式 body。

**证据**：`synapse-web/src/routes/media/download.rs:268`（不区分方法，直接 `File::open` + `ReaderStream`；
axum 的 `get()` 同时匹配 `HEAD`）。

**影响**：批量 HEAD 探测（客户端预取、爬虫、CDN 预热）把磁盘 IO 打满，而响应体本来会被丢弃。
上游 #20368 已改为不读盘。

**改法**：在流式下载的公共入口按方法短路 —— `Content-Length` / `Content-Type` 从媒体元数据取，
body 用空值，不打开文件。

**验收**：对同一媒体发 `HEAD` 时，媒体目录无 `open`（`fs_usage` / 审计日志）。

**落地（2026-11-21）**：新增 `MediaDomainService::download_media_headers`
（`synapse-services/src/media/mod.rs`）——只做 `tokio::fs::metadata`（stat）与一次媒体元数据查询，
**不 `open` 文件**；`Content-Type` 取存储元数据，缺失时按文件名猜测（不做魔数嗅探，因为嗅探必须读盘）。
`synapse-web/src/routes/media/download.rs` 的 8 个下载 handler 均提取 `Method` 并在 `HEAD` 时走该路径、
`Body::empty()`；联邦远端流转发同样在构造 headers 后短路为空 body。结构保证（stat 路径 + 无 `File::open`）
取代 `fs_usage` 人工采样，并由用例 `head_download_headers_match_get_without_opening_the_file`
（`synapse-services/src/media/tests.rs`）锁定 `HEAD` 与 `GET` 的 `Content-Type` / `Content-Length` /
`Content-Disposition` 一致、且未知 media 仍返回 404。

#### P3-2 ✅ 滑同步 `initial` 语义（UG-24，2026-11-21 完成）

**现象**：`initial` 只由 `request.pos.is_none() || subscriptions_changed` 决定，因此**增量响应里新出现
的房间**（新邀请、新加入）拿到的是 `initial: false`。

**证据**：`synapse-services/src/sliding_sync_service/filters.rs:155-158`（订阅分支的 `initial` 实参）、
`synapse-services/src/sliding_sync_service/filters.rs:199`（列表分支）。

**影响**：规范里 `initial` 表示"该房间首次出现在本滑同步会话"，客户端据此决定是否重置本地房间状态；
恒为 `false` 会让新房间走增量路径。`required_state` 仍会返回，故不是致命问题。

**改法**：按连接记录房间的首次出现位置（`materialize_room_from_activity` 已有落点），
`initial = 首次出现位置 > since`。

**验收**：`pos` 之后新加入的房间，其 `initial` 为 `true`；同一房间第二次出现为 `false`。

**落地（2026-11-21）**：`reconcile_materialized_rooms`（`synapse-services/src/sliding_sync_service/connections.rs`）
改为返回**本次同步新物化**的房间集合（`current.difference(&materialized)` 的成功项），
`sync.rs` 把它透传给 `build_rooms_response`。`initial` 判定变为
`pos.is_none() || force_initial || 本批首次物化 || 订阅批次里缺行后即物化`，
无需 schema 变更，也不靠缓存猜"首次出现"。
用例 `test_b6_incremental_sync_materialises_newly_joined_room`
（`tests/integration/sliding_sync_service_tests_migrated.rs`）扩展断言：`pos` 之后新加入的房间
`initial == true`，既有房间为 `false`。

#### P3-3 ✅ MSC4242 口径已降级为「暂缓」（UG-19，2026-11-21 复核完成）

**现象**：上游 v1.164 起支持**经联邦加入 MSC4242 房间**（#20194），v1.166 还在修 `get_missing_events`（#20436）；
本仓在 2026-10-17 的 L-1 里按"上游 PR 关闭未合并"的旧前提删掉了 MSC4242 专用存储面
（`events.prev_state_events` 死列 + 2 个 partial index；`synapse-storage/src/event/dag.rs` 现只剩通用 DAG 遍历
`find_missing_event_ids`，不是 MSC4242 状态 DAG 存储）。

**处置（2026-11-21）**：**不改代码，只降级口径** —— 从"永久删除"改为"**暂缓，等上游把 MSC4242 绑到某个房间版本**"。
依据：MSC4242 仍是 *proposals*（Open / In Review），带 `requires-room-version` 且**尚无房间版本指派**；
本仓 `SUPPORTED_ROOM_VERSIONS` 仅至 v12，现有代码没有可接线落点。

**重估触发条件**（已登记于 `docs/synapse-rust/MSC_SEMANTICS.md` 的 MSC4242 行与 §10.2）：
① 上游把 MSC4242 指派到某个具体 room version（`requires-room-version` 解除）；
② 上游给出该 room version 之外的稳定开关；③ 本仓跟进该 room version。三条任一成立即重估。

**验收**：`MSC_SEMANTICS.md` 的 MSC4242 行为「🟡 PARTIAL（观察项）」、`docs/synapse-rust/API_COVERAGE_REPORT.md`
的 MSC4242 行为「MISSING（受阻）」；两处均不再声称本仓保留 `prev_state_events` 存储面。

#### P3-4 ✅ 上游新增面已收口（UG-20，2026-11-22）

见 §4.4。线程 CPU 指标已落地。

**✅ 2026-12-15 收口**：原来把「服务端公告房 / MSC4536 / livekit」三项统一记为按需不做，
按产品决策拆分后的状态：

- **服务端公告房** —— 仍**按需不做**（实验态、自建部署价值中等、需服务端房间生命周期联动）。
- **MSC4536** —— ✅ 已实现（IMP-03，受 `experimental.msc4536_enabled` 默认关闭控制）。
- **MSC4195 livekit** —— ✅ 已实现（IMP-02 全部子步：配置面、派生+JWT 核心、
  `rtc/transports` 多源化、`get_token` 4 条端点、成员离开摘除 SFU、stable 能力宣告门禁）。

详见 §4.4 与 `UPSTREAM_ALIGNMENT_v1.167_PLAN.md` §5。

**落地**：`synapse_common::thread_cpu_metrics::thread_cpu_prometheus()` 读 Linux `/proc/self/task/<tid>/{stat,comm}`，
按线程名聚合累计 CPU 秒数，输出 `synapse_thread_cpu_seconds_total{thread="..."}`（counter），
由 `src/server/mod.rs` 的 `/metrics` 渲染追加；非 Linux 平台返回空串（不拿整进程 CPU 冒充）。
判据自证：`thread_cpu_metrics::tests` 覆盖 `comm` 含空格/右括号的解析、截断行拒绝、空样本与标签渲染。

#### P3-5 ✅ 上传改为流式落盘（UG-22，2026-11-22）

此前 `synapse-web/src/routes/media/upload.rs` 的 handler 用 `Bytes` 收全量请求体，单请求峰值内存
≈ `server.max_upload_size`（默认 50 MB）× 并发数。

**落地**：三个上传 handler（v3 / v1 / 带 media_id）改为接收 `axum::body::Body`：
① `spool_upload_body` 边读分块边累加计数，写入 `<media_path>/.upload-<random>.tmp`；
② 超 `max_upload_size` 立即 `413 M_TOO_LARGE` 并删临时文件，空体 `400`；
③ 只保留前 8 KiB 做内容嗅探（`SNIFF_PREFIX_BYTES`），不再把整个文件读进内存；
④ 服务层新增 `upload_media_from_file` / `upload_media_with_id_from_file` 与
`content_hash_file`（64 KiB 分块 Sha256），落盘 + 计费 + 配额检查不变。
失败路径统一 `discard_spooled` 清理，不留孤儿文件。

### 5.4 P4（冗余与过度开发：全部是可删/可并的减法）

> 本节回答"哪里写多了"。判定标准只有一条：**这段代码/这个开关是否改变了运行时行为**。
> 不改变、又占着维护成本的，就是冗余；能删就不"接个线让它活过来"。

#### P4-1 ✅ 已清理：`config/mod.rs` 里 25 个注释掉的配置结构体（867 行死源码）

**清理前**：`synapse-common/src/config/mod.rs` 的 378–1355 行有 **14 段 `/* … */`**，覆盖
**25 个不参与编译的 `pub struct`**（`MediaStoreConfig`、`ThumbnailConfig`、`StorageProviderConfig`、
`ListenersConfig`/`ListenerConfig`/`ListenerResource`、`LimitsConfig`、`FederationLimitsConfig`、
`PasswordConfig`、`AccountValidityConfig`、`CasConfig`、`Saml2Config`/`SamlSpConfig`/`SamlIdpMetadata`/
`SamlAttributeMapping`、`UiAuthConfig`、`RoomsConfig`、`UserDirectoryConfig`、`MetricsConfig`、
`ClientConfig`、`WellKnownConfig`、`ServerNoticesConfig`、`SentryConfig` 等）。

**为什么必须删（不是风格问题）**：

1. **同域「活体 + 注释副本」并存**，读者无法判断哪个是真的：SAML 的活体配置类型
   `SamlConfig` 与注释里的 `Saml2Config` 曾是旧副本关系（SAML 的配置、实现与路由已在
   2026-12-27 认证收敛中整体删除）；
2. **活代码的注释指向死结构体**：`synapse-services/src/capability_governance/capabilities.rs`
   把 `url_preview_enabled` 的承载者指成注释里的 `MediaStoreConfig`；
3. **诱导「假接线」**：把 `media_store` / `listeners` / `sentry` 接进 `Config` 能编译通过，
   但全仓没有任何读取这些键的代码 ⇒ 得到"配置写了、行为不变"的假功能，比键不存在更难排查；
4. 867 行死文本随上游 schema 持续过期，并占用 diff 与搜索视野。

**处置（2026-11-21 完成）**：删除上述全部注释块，以及"官方 Synapse 配置模块（未实现）"与
"配置增强说明（取消注释即可启用）"两段引导注释；保留区间内 3 个活体 `ThirdPartyRules*` 类型
（`ThirdPartyRulesConfig` / `ThirdPartyRuleConfig` / `ThirdPartyRuleModification`）。
文件 **1404 → 494 行（−910）**，后续新增校验后当前 **544** 行。

**验证**：`grep -c '^/\*' synapse-common/src/config/mod.rs` = 0；
`cargo check -p synapse-common --all-features` 通过；
`cargo clippy -p synapse-common --all-features --all-targets -- -D warnings` 通过；
`cargo test -p synapse-common --lib config` = 275 passed / 0 failed。

> 已跟进（2026-11-21）：P2-1 / P2-2 的措辞已改为"没有该配置面"；`check_no_commented_structs.py`
> 已落地并接入 `ci.yml` + `preflight.sh`（`--mutation-check` 8/8，对 `HEAD` 的
> `config/mod.rs` 回测命中 26 处）。

#### P4-2 ✅ CAS SSO 降级为实验性并移出 `all-extensions`（2026-11-21 完成，选 ②）

**现象**：`cas-sso` feature 下构造 `CasService` 时只传了存储与服务器名，CAS 的 IdP 地址、
回调地址、属性映射没有任何配置来源；原先那份 `CasConfig` 已在 P4-1 清理时删除，**当前完全没有
CAS 配置面**。

**证据**：当时的 `CasService::new(cas_storage, server_name)` 调用（仅传存储与服务器名，
无 config 入参；相关接线文件已随 CAS/SSO 实现删除）；`synapse-common/src/config/` 下检索不到 CAS 相关配置类型。

**影响**：启用 feature 也指不到真实 CAS IdP ⇒ 该能力事实上不可用；同时它让
`--features all-extensions` 多背一套存储表、服务与路由的构建成本。

**处置（选 ②，不补配置面）**：`cas-sso` 的 `FEATURE_STATUS` 已是 `experimental`，本轮再从
根 `Cargo.toml` 与 `synapse-web/Cargo.toml` 的 `all-extensions` 成员表中移除，并在
`scripts/ci/check_feature_matrix.py` 的 `ALL_EXTENSIONS_EXEMPT` 登记原因（S2 仍然可判）。
生产镜像（`all-extensions`）因此不再包含 CAS 路由，`/versions` 不再宣告 CAS；
`deploy.sh` 的扩展清单同步删除该项。

**验收**：`python3 scripts/ci/check_feature_matrix.py` 的 S2 通过（豁免已登记）；
`cargo check -p synapse-rust --no-default-features --features all-extensions --bins` 通过；
SDK lane fixture（default + `all-extensions`）重生成后条目数下降，`route-table-sdk.json`
与 `TESTING.md` 的 `ROUTE_TABLE_SDK` 同步；`grep -c cas-sso Cargo.toml synapse-web/Cargo.toml`
在 `all-extensions` 块内为 0。CAS 路由代码保留（仍可显式 `--features cas-sso` 编入），
只是不再随生产组合出货。

> 后续（2026-12-27）：按认证收敛方案，CAS/SAML/OIDC/SSO 的代码、配置、feature、路由与
> 回退页已整体删除，上述"仍可显式编入"不再成立。

#### P4-3 ✅ 抽同步共享读取层（2026-11-21 完成）

**现象**：`SyncService`（`synapse-services/src/sync_service/mod.rs:40`）与 `SlidingSyncService`
（`synapse-services/src/sliding_sync_service/mod.rs:61`）各自持有存储句柄、各自组装房间视图；
`MediaDomainService`（`synapse-services/src/media/mod.rs:85`）只持有 `MediaService` + 配额 +
分块上传，除这两条外是纯转发。

**证据**：上述三处定义；`synapse-services/src/media/mod.rs:10` 直接
`pub use crate::media_service::{MediaService, ThumbnailMethod, ThumbnailSettings}`。

**影响**：同一批读取（房间成员、device list、事件窗口）有两份组装逻辑，改一处容易漏另一处；
`MediaDomainService` 多一层，但配额 / 分块上传 / 隔离 / 响应头都是真实的跨切面规则，不构成可合并的冗余。

**改法**：**不合并服务**（两个 sync 的协议面本来就不同，合并会把两份响应模型塞进一个类型）；
把"房间视图 / 事件窗口 / 成员过滤"抽成 sync 共享读取层供两者调用；`MediaDomainService`
只保留配额与分块上传，其余直连 `MediaService`。

**已做**：

- 共享读取层落点 `synapse-services/src/sync_helpers.rs`：新增 `visible_user_ids`（非合规
  user id 过滤，判据 `synapse_common::validation::is_compliant_user_id`）与
  `changed_device_lists_since`（device list 增量读取 + 过滤）；与既有的
  `room_event_to_json` / `state_event_to_json` / `timeline_window` 一起构成两条同步路径共用的
  读取与组装层。
- `/sync` 落点 `synapse-services/src/sync_service/data_fetch.rs` 的 `get_device_lists`：
  `changed` 改为调用共享函数，不再自己"读一次、过滤一次"。
- 滑动同步落点 `synapse-services/src/sliding_sync_service/extensions.rs` 的
  `get_changed_device_lists_since`：委托同一函数。
- **行为修复**：滑动同步此前**不做**非合规 user id 过滤，同一次成员变化在两条路径上给出的
  `device_lists.changed` 会不一致；现在两条路径都走 `visible_user_ids`。
- 媒体门面**复核后不改代码**：`MediaDomainService` 的方法并非纯转发 —— `upload_media` /
  `delete_media_for_user` 带配额记账与归属校验，`download_media*` 带 metadata 驱动的响应头与
  流式文件句柄，`quarantine_*` 带隔离流写入与缓存失效。若让路由直连 `MediaService`，这几条
  规则会下推到 HTTP 层，因此"不合并、保留门面"的结论成立。

**验收**：两个 sync 的既有用例**不改断言**即通过 ——
`cargo nextest run --profile ci --all-features -j 4 -E 'test(/sync_helpers/) or test(/sliding_sync/) or test(/sync_path/) or test(/device_list/)'`
= 138 passed / 0 failed；共享层新增单测覆盖成员过滤与事件窗口边界
（`visible_user_ids_drops_non_compliant_and_preserves_order`、`timeline_window_boundaries_are_exact`），
连同滑动同步既有的 `timeline_window_truncates_newest_and_returns_ascending` 共 3 passed；
`cargo clippy -p synapse-services --all-features --all-targets -- -D warnings` 通过。

#### P4-4 ✅ 出货组合已有独立构建档（2026-11-21 复核完成）

**现象**：根 `Cargo.toml` 声明 12 个扩展 feature（`cas-sso` 于 P4-2 移出 `all-extensions`
后仍可单独开启）、一个 `all-extensions` 元 feature；CI 与本地全量走 `--all-features`，
而生产镜像走 `all-extensions`。

**证据**：`Cargo.toml:29` 起的 `[features]`；`all-extensions` 定义在 `Cargo.toml:57`，
唯一使用者是 `docker/Dockerfile` 的 `ARG CARGO_FEATURE_ARGS`（`--features all-extensions
--no-default-features`）与 `docker/deploy/deploy.sh`。

**影响**：`--all-features` 会顺带打开 `test-utils`，把测试基建依赖带进"全量"构建；于是
"全量测试绿"并不等价于"生产组合可构建"。

**处置**：CI 的 `feature-matrix` job 已含 C5「出货组合」车道
（`cargo check -p synapse-rust --no-default-features --features all-extensions --bins`，
见 `scripts/ci/check_feature_matrix.py::compile_lanes`），并与
`scripts/ci/check_feature_arg_consistency.py` 共同保证各入口 feature 串逐字一致；
`deploy.sh` 的扩展清单与 CLI 帮助已与 `all-extensions` 成员表对齐。

**验收**：`python3 scripts/ci/check_feature_matrix.py --compile` 的 C5 绿；
`python3 scripts/ci/check_feature_arg_consistency.py` 绿；`deploy.sh` 的
`ALL_EXTENSIONS` 与根 `Cargo.toml` 的 `all-extensions` 成员一致（P4-2 已同步移除
`cas-sso`）。

#### P4-5 ✅ 生成物已有新鲜度门禁（2026-11-21 完成；2026-12-14 收敛为一处基线）

**现象**：旧的响应快照 JSON（`api_test/response_schemas.json`，56,444 行，已于 2026-12-14
删除，见下）与
`synapse-web/src/routes/derived_route_table_always.inc.rs`（5,524 行）都在版本库里。后者由
合约门禁守着；前者由 `scripts/api_test/probe_responses.py` 采集写入，**没有任何脚本比对它与
当前路由/响应是否一致**。

**证据**：`scripts/api_test/probe_responses.py`（输出路径常量）、
`scripts/api_test/README.md`（"存档原始采集结果"）；`scripts/ci/` 下检索该文件名零命中。

**影响**：路由或响应体改了而快照没重采，快照就变成"看起来权威"的过期事实；56k 行的 diff 噪音
也会掩盖真实改动。

**处置**：`probe_responses.py` 新增 `--check` 与 `--record-only`：

- `--check` 不写文件，重采存档里的那批路由，逐条比对 `status` 与归一化响应结构
  （`schema_signature()`，忽略随样本浮动的 `required`）；spec 新增可探测路由而存档没跟上
  也算漂移。无活服务器 / 缺 `curl` 或 PyYAML ⇒ 打印 `SKIP` + 原因并退出 0。
- `--record-only` 只刷新基线，不改写 OpenAPI spec。
- 已接入 `scripts/quality/preflight.sh`（每次都跑；成功时打印 OK/SKIP 那两行，失败 `fail=1`）。

**2026-12-14 收敛（问题 13）**：基线不再单独存一个 JSON。`response_schemas.json` 已并入
`scripts/api_test/expectations.yaml` 的 `baseline:` 段 —— 同一个文件里既有**人写的期望**
（`schemas:` / `overrides:`），也有**机器采到的现状**（`baseline:`），`--check` 比对的不再
跨两个文件。采集只重写标记行之后的段落，手写部分原样保留。

同时新增「公开路由 × 期望覆盖门禁」`scripts/api_test/expectation_coverage.py`：
`scripts/contract/route_auth_public.txt` 里每条 `kind=public` 的路由，都必须在
`expectations.yaml` 有可判定的期望（成功体形状，或 `expect_status`，或带原因的 `skip`），
缺一条即退出 1。理由见 §4.1：匿名 2xx 会被自动判 PASS，所以"公开"这件事必须由
人显式声明并附带期望，否则鉴权回归反而让测试更绿。`run_api_tests.py` 发请求前调用同一个
函数，preflight 也跑同一份判据。

**顺手修掉的真问题**：存档里的路径全是已不存在的 `/r0` 前缀（spec 早已迁到 `/v3`），
`token_manager.py` 的登录 URL 也还写死在 `/r0`。两处都已改到 `/v3`，并用 `--record-only`
重采了基线（`56,444` → `2,150` 行，51 个可探测端点：7 个 2xx / 44 个 4xx）。

**验收**：篡改基线里任一条 `status` 后 `python3 scripts/api_test/probe_responses.py --check`
退出 1（实测：`get /_matrix/client/v1/config/client: status 201 → 200`），复原后退出 0；
无服务器环境下打印 `SKIP`。删掉任一 public 路由的期望后
`python3 scripts/api_test/expectation_coverage.py` 退出 1。

#### P4-6 ✅ 69 个 `check_*` 门禁的维护成本（2026-11-21 完成；当前 70 个）

**现象**：`check_*` 门禁 70 个（`scripts/` 13 + `scripts/ci/` 47 + `scripts/contract/` 9 +
`scripts/quality/` 1；P4-6 完成时是 69 个，§10.3-1 新增 1 个）；pre-commit 跑一次 `preflight.sh` 已是分钟级。

**证据**：`for d in scripts scripts/ci scripts/contract scripts/quality; do find "$d" -maxdepth 1 -type f \( -name 'check_*.py' -o -name 'check_*.sh' \) | wc -l; done` = 70（13 / 47 / 9 / 1）；
慢档三步实测耗时：`scripts/quality/format_check.sh` **204 s**、
`scripts/contract/check_route_contract.sh` **26 s**、`doc_credibility_guard_tests`（含 cargo 编译）。

**已做**（只做归并，不动任何判据）：

1. **契约面单一入口**：新增 `scripts/contract/gates.py`，把 9 个检查收成子命令 ——
   `fast`（8 个只读静态检查，实测 3.8 s）/ `slow`（重生成链）/ `full`。脚本本体仍是唯一实现，
   入口只做调度；旧脚本名 → 子命令的逐条对账写在该文件 docstring，`--list` 可随时打印。
2. **preflight 快 / 慢分档**：`scripts/quality/preflight.sh` 默认跑快档，`--slow` 才跑上面三步
   慢档；`.githooks/pre-commit` 只调快档。慢档每一步都由 CI 同名车道兜底
   （`format-governance.yml` / `route-contract.yml` / `ci.yml` 的 `--test unit`），
   因此移出 pre-commit 不是放宽判据，只是把反馈延迟从分钟级压回秒级。

**验收（实测）**：

- `python3 scripts/ci/check_gate_reachability.py` → `OK 门禁可达性：70 个 check_* 脚本全部可达或已登记（豁免 0 条）`；
- 快档整跑 **49.5 s / exit 0**（44 个 OK，改动集含本仓全部未提交文件；分档前仅慢档三步 ≈ 230 s + cargo 编译）；
- `python3 scripts/contract/gates.py --list` 输出 9 行映射，与 §5.4 上文逐条一致。

---

## 6. 上一版待验证项的核查结论

上一版（v1.12 §20.6）留了 9 条待验证项。本轮逐条核查，结论如下 —— **不再保留"待验证"状态**。

| 编号 | 原待验证点 | 核查手段 | 结论 | 处置 |
| --- | --- | --- | --- | --- |
| V-1 | `listeners:` 是否真被拒 | 读加载路径 `config/loader.rs:22`（`try_deserialize`）+ `Config` 带 `deny_unknown_fields`（`config/mod.rs:126`）+ 无该字段 | **确认被拒**（`unknown field`），不会静默明文 | 转为 P2-1（改报错文案） |
| V-2 | `HEAD` 是否读盘 | 读 `media/download.rs:268`：无方法分支，`get()` 同时匹配 HEAD | **确认读盘**（已由 P3-1 修复） | 转 P3-1 |
| V-3 | `m.preview_url` 默认值 | `config/experimental.rs:117`（`msc4452_enabled: false`）→ 能力位同源 | **默认 `false`**，与上游"默认关"一致 | 并入 P2-2 |
| V-4 | MSC4354 历史可见性豁免（#20295） | 读 `sync_service/response.rs:276-292`：载荷仅 `event_type`/`event_id`/`is_sticky`，注入点在 `apply_history_cut` **之后**，但只对 `rooms_to_include` 内的已加入房间 | **无事件内容泄露**；与上游"逐端点豁免"不可直接类比 | 关闭，不列为差距 |
| V-5 | MSC4140 是否因他人 state 事件取消排期 | 全仓检索 `cancel_delayed_event` 的调用方：仅客户端动作、注销、存储内部 | **无该钩子** ⇒ 与上游 #19495 后的语义一致 | 关闭 |
| V-6 | 初始同步并发竞态（#20433/#20435） | 读 `SyncService` 字段（`sync_service/mod.rs:39`）：只有 LRU 缓存，无按设备的 in-flight 响应快照 | **结构性不适用** | 关闭（§4.3） |
| V-7 | `/leave` 在"服务器不在房间"时是否 500 | 读 `room/membership/actions.rs:301` 状态机门 + `synapse-common/src/membership_transition.rs:181`（`is_legal`，`:172` 映射 `forbidden`） | **403，不是 500** | 关闭 |
| V-8 | `device_lists.changed` 漏"邀请后加入"（#20487） | 检索写入方：仅设备密钥/交叉签名/联邦 EDU；`room/membership/` 零写入 | **差距成立** | 转 P2-3 |
| V-9 | MSC4388 与最新修订的差距 | 对照 MSC4388 现行文本（rendezvous 命名空间 `io.element.msc4388`）与本仓路由 | 原**未实现**，只有 2024 版 MSC4108；2026-11-21 已补 5 条 `io.element.msc4388` 路由 | 转 P2-8（已完成） |

> 两条额外结论（本轮新发现，已进 §5）：P2-3 与 P3-2。前者由 V-8 的核查带出，
> 后者在核对滑同步 `initial` 时发现。

---

## 7. 性能与容量

### 7.1 语言层面（结构性优势，非实测承诺）

| 指标 | Python | Rust | 量级 |
| --- | --- | --- | --- |
| CPU 密集循环（1 亿次） | ~6.7 s | ~0.34 s | ~20× |
| 进程内存基线 | 80–300 MB | 5–15 MB（二进制） | ~15–20× |
| 启动时间 | 2–5 s | 毫秒级 | ~100× |
| GC 停顿 | 有（p99 抖动） | 无 | — |
| 多核利用 | 单核（GIL） | 全部核心 | N 核 |

### 7.2 服务层面（本仓尚未做生产规模实测）

| 指标 | Synapse | synapse-rust | 状态 |
| --- | --- | --- | --- |
| 空闲内存 | 300–500 MB | 预期 50–100 MB | 未做对照实测 |
| 活跃负载内存 | 2–4 GB | 预期 200–500 MB | 未做对照实测 |
| p99 延迟 | 受 GC/GIL 影响 | 预期更平稳 | 只有本仓单机压测，无并行对照 |

> **口径提醒**：7.2 的"预期"不是测量值。要做对外承诺，必须先按同一负载、同一数据规模跑
> Synapse 与 synapse-rust 的对照，并冻结脚本与数据集。

### 7.3 基准设施

`Cargo.toml` 声明 5 个 criterion 套件（API / 联邦 / 滑同步 / 成员状态 / 分页），
`tests/performance/` 另有负载与冒烟测试。基准仅覆盖本仓，不含上游对照。

---

## 8. 历史轮次归档

> **本节替代原文的 §11–§19 全文**。原文是逐轮审计日志（约 1,900 行），其中大量条目已修复，
> 保留会与 §5 冲突。需要追溯时用 `git show 8b167748:docs/synapse-rust-vs-synapse-comparison.md`。
> **本文件不再按轮次追加**，新结论直接改进 §4/§5，并在下表登记一行。

### 8.1 作废清单（原"假缺口"的处置口径）

原 §18.5 汇总的"已修却仍写作缺失"的条目**全部作废**；凡与本文 §4.1 / §5 冲突的旧表述，一律以本文为准。
历史章节 `11.2` / `11.3` / `12.4` / `12.5` / `15.3` 的结论去向如下：

| 原章节 | 原主题 | 现状 |
| --- | --- | --- |
| `11.2` | 业务对齐度（协议覆盖） | 见 §3.4 路由契约与 §4.1 对齐表 |
| `11.3` | 扩展功能覆盖 | 见 §4.4（MSC4195 / MSC4536 已实现；公告房按需不做） |
| `12.4` | 风险提示 | 见 §5（按 P1/P2/P3 重排） |
| `12.5` | 优化建议 | 见 §10（可执行待办） |
| `15.3` | 当时的"仍然存在" | 见 §5；已关闭项不再保留 |

### 8.2 轮次索引（只留结论与去向）

| 轮次 | 日期 | 上游基线 | 结论去向 |
| --- | --- | --- | --- |
| v1.2 初版 | 2026-09-16 | — | 正文已被本文替换；早期"656 端点 / 48 模块"数字无来源，已删除 |
| v1.3–v1.5 | 2026-09-22/23 | — | P0 项全部关闭 |
| v1.6 | 2026-09-25 | — | 关闭项进 §4.1（若仍相关）或直接移除 |
| v1.8 | 2026-09-26 | — | 代码验证结论已并入 §5 |
| v1.10 | 2026-10-01 | v1.162.0 | 差距已修或并入 §5 |
| v1.11 | 2026-10-16 | v1.163.0 | UG-1…UG-11 全部关闭（注销管线、AS 临时数据、lazy-load、preview_url、MSC4075、MSC4354 宣告、profile LEFT_ROOM、sticky catch-up 等） |
| v1.12 | 2026-11-21 | v1.165.0 | 本轮的"已对齐/差距"分别进 §4.1 与 §5 |
| v2.0 | 2026-11-21 | v1.165.0 + v1.166.0rc1 | 重构为报告体：删历史日志，留 14 条待办 |
| **v2.1** | **2026-11-21** | **v1.165.0 + v1.166.0rc1（rc1 后无协议变更）** | **新增 §4.5 上游优化思路与 §5.4 P4 冗余清单；P4-1 清理已落地（−910 行）** |
| v2.2 | 2026-11-21 | 同上 | A3（P2-7 `null` 拒绝）、C1（P2-6 稳定 RTC 路由 + 整条契约链重生成）、D4（注释死源码门禁）落地 |
| **v2.3（本文）** | **2026-11-22** | **同上** | **P3-4 线程 CPU 指标落地（其余三项标注按需不做）、P3-5 媒体上传改流式、新增配置段接线门禁与房间升级复制清单门禁；校正代码规模、SQL 静态度量、`path:line` 引用与基线 commit** |

---

## 9. 验证与门禁

```bash
# 路由契约三口径（必须与 ROUTE_CONTRACT.md 一致）
python3 scripts/contract/route_metrics.py --check
# SQL 静态化棘轮（生产侧动态只许降）
bash scripts/ci/check_sqlx_dynamic_ratio.sh
# 文档自身：计数 / 路径 / 过期声明
python3 scripts/ci/check_doc_metrics.py
cargo nextest run --test unit --features test-utils -E 'test(doc_credibility_guard_tests)'
# 拼写
bash scripts/check_doc_spelling.sh docs/synapse-rust-vs-synapse-comparison.md
```

本轮实测结果：

| 门禁 | 结果 |
| --- | --- |
| `check_doc_metrics.py` | OK（测试文件 427 个，其中 `.rs` 340 个；另锚定 `.rs` 总行数、`config/mod.rs` 行数等内联数字） |
| `doc_credibility_guard_tests` | 20/20 通过（路径存在 / 计数一致 / 过期声明已划线） |
| `check_doc_spelling.sh` | 0 未知词 |
| `check_sqlx_dynamic_ratio.sh` | OK（production 108 ≤ 108、test 853 ≤ 853、static 1375 ≥ 1360） |

### 9.1 测试规模

| 维度 | 数值 |
| --- | --- |
| 测试文件数 | 427 个文件（`git ls-files tests \| wc -l`，其中 `.rs` 340 个） |
| 测试分层 | 4 层：`tests/unit`(137 文件) + `tests/integration`(192) + `tests/e2e`(3) + `tests/performance`(5) |

> 这两行的数字由 `scripts/ci/check_doc_metrics.py` 校验，改动测试结构时同步更新。
> 同脚本还锚定了 §3.1 的 `.rs` 总行数与 §10.1 P4-1 的 `config/mod.rs` 行数；
> **`路径:行号` 引用不在门禁覆盖范围内**，重构后需人工抽查（§9.3 的引用曾因 P3-5 / P4-3 拆文件失效）。

---

## 10. 待办与外部依赖

### 10.1 按顺序执行

| 顺序 | 事项 | 为什么先做 | 预计改动面 |
| --- | --- | --- | --- |
| 1 | ✅ **P1-1 房间升级复制清单**（2026-11-21 已完成） | 用户可见的功能回归（公开房升级变仅邀请） | 1 个 service + 1 组用例 |
| 2 | ✅ **P2-1 配置孤儿类型**（2026-11-21 已完成） | 定向报错替代裸 `unknown field` | 1 个 config 文件 + 部署文档 |
| 3 | ✅ **P2-2 `media_store` 接入**（2026-11-21 已完成） | 与 P2-1 同一模式，一起做省一次回归 | config + capabilities + preview 路由 |
| 4 | ✅ **P2-3 加入房间写 device list 变更**（2026-11-21 已完成） | E2EE 正确性 | membership join 路径 + 用例 |
| 5 | ✅ **P2-4 非合规 id 过滤下沉**（2026-11-21 已完成） | 规范要求，改动集中 | 5 类联邦入站 handler |
| 6 | ✅ **P2-5 滑同步 sticky 扩展**（2026-11-21 已完成）；✅ **P2-6 RTC 稳定路由**（2026-11-21 已完成） | P2-6：互通 + 已重生成整条契约链；P2-5：扩展级 `pos` 增量 | 1 个新 extensions 模块 + storage 增量查询 + 用例 |
| 7 | ✅ **P2-7 `null` 拒绝**（2026-11-21 已完成） | 1 处校验：400 `M_BAD_JSON`，清空走 `DELETE` | 1 个 handler |
| 8 | ✅ **P2-8 MSC4388**（2026-11-21 已完成） | 新版客户端 QR 登录 | 5 条不稳定路由 + 内存 CAS 存储 |
| 9 | ✅ **P3-1 / P3-2**（2026-11-21 完成） | 性能与语义打磨：`HEAD` 只 stat 不读盘；滑同步新物化房间 `initial: true` | 各 1 处 + 2 个用例 |
| 10 | ✅ **P3-3 MSC4242 口径降级**（2026-11-21 完成）；✅ **P3-4 / P3-5**（2026-11-22 完成：线程 CPU 指标落地；媒体上传改流式）；✅ P3-4 的「其余三项」已于 2026-12-15 收口（公告房仍不做，MSC4536 / livekit 已在 §10.1.1 完成实施） | P3-3 只改文档；P3-4 / P3-5 见 §4.4 / §5.3 | 文档 + metrics + 上传链路 |
| 11 | ✅ **P4-1 删配置死源码**（2026-11-21 已完成） | 纯减法：−910 行，`config/mod.rs` 1404 → 494（当前 566）；check / clippy / 275 个配置单测全绿 | 1 个 config 文件 |
| 12 | ✅ **P4-2 CAS 降级**（2026-11-21 已完成，选 ②） | 移出 `all-extensions` + S2 豁免登记；不再"开了也指不到 IdP" | `Cargo.toml` ×2 + 部署清单 |
| 13 | ✅ **P4-4 生产组合构建档**（2026-11-21 复核完成） | C5 车道 `cargo check --features all-extensions --bins` 已存在 | 0 代码 |
| 14 | ✅ **P4-3 同步共享读取层**（2026-11-21 完成） | 改动集中、有既有用例兜底 | `sync_helpers` + 两处调用点 + 3 个单测 |
| 15 | ✅ **P4-5 快照门禁**、✅ **P4-6 门禁归并**（2026-11-21 完成） | 降低长期维护成本：契约面 9 个门禁收成一个入口，pre-commit 快档 49.5 s | 1 个入口脚本 + `preflight.sh` 分档 |

> 第 11–15 项与第 1–6 项**改的文件不重叠**，可并行推进。P4-1、P2-1/P2-2 均已于 2026-11-21 落地，
> 配置面描述已统一为"没有该配置面"（不再有"类型已定义、只是没接线"的中间态）。

#### 10.1.1 2026-12-12 新增的实施项（不在上面 P1–P4 编号内）

产品决策把三项能力从「按需不做」改为**真实完整实现**。计划与逐项设计见
`UPSTREAM_ALIGNMENT_v1.167_PLAN.md` §5（IMP-01…IMP-04）。按「是否改路由契约链」排序：

| 顺序 | 事项 | 状态 | 改动面 |
| --- | --- | --- | --- |
| A1 | **IMP-02 前置：释放 `rtc/transports` 对 `voip` 的单源依赖** | ✅ 已完成 | `config/matrix_rtc.rs`（新）+ `RtcInfraService` + handler 重写 |
| A2 | **IMP-02 子步：`org.matrix.msc4195.stable` 宣告** | ✅ 已完成（双重门禁；受 `advertise_msc4195_stable` 控制，默认 `false`） | `capability_governance/{capabilities,versions}.rs` |
| A3 | **IMP-02 子步：LiveKit 派生 + JWT 签发核心** | ✅ 已完成（规范向量逐字节通过） | `livekit_jwt.rs`（新，347 行） |
| A4 | **IMP-02 完成：`get_token` 4 条端点** | ✅ 已完成（含 `CreateRoom` 缓存、联邦 4 项防御、限流、契约链同步） | 4 条路由字面量 + `handlers/rtc_livekit.rs` + 限流 |
| A5 | **IMP-03：MSC4536 profile query** | ✅ 已完成（`experimental.msc4536_enabled` 默认关闭，契约链同步） | 1 条路由字面量 + `handlers/profile_query.rs` |
| A6 | **IMP-01：阅后即焚（MSC2228）** | ✅ 已完成（`config/self_destruct.rs` + 存储/服务接线） | 新表 + 事件字段校验 + 后台执行器（**不改路由**） |
| A7 | **IMP-04：MSC4388 限流 / 可配 TTL** | ✅ 已完成（可配 TTL + 路由限流） | 仅内部改动（**不改路由**） |

> 2026-12-15 复核：A1–A7 全部完成，原 IMP-01…IMP-04 实施清单关闭。MSC4195 成员离开
> 摘除 SFU 与 `delegate_delayed_leave` 对齐上游默认实现亦已补齐（`rtc/livekit_tracking.rs`）。

### 10.2 只等外部条件

| 事项 | 卡点 | 现状 |
| --- | --- | --- |
| 备份异地副本（审计 P1-4 的唯一残余） | 需要一个 rclone remote / S3 目标 | 代码侧就绪：填 `BACKUP_OFFSITE_REMOTE` 即同步；未填时脚本显式 WARNING。2026-12-03 决策：按 R-3 显式例外接受（发布记录写明），具备存储后填 env 即启用 |
| 生产规模性能对照 | 需要同规格机器 + 冻结负载 | 本仓只有单机基准 |
| MSC4242 重估（P3-3） | 上游是否把 MSC4242 绑到某个房间版本 | 只改口径，不动代码 |

### 10.3 已补的门禁（防止本文的问题再长回来）

1. ✅ **`check_config_sections_wired.py`**（2026-11-22 已完成）：`synapse-common/src/config/**` 里的
   `pub struct *Config` 若没有任何结构体字段引用它，判红。覆盖 `Option` / `Vec<Arc<_>>` /
   `HashMap<K, _>` 包裹形态；自带 `--mutation-check`（8 个合成输入）与 `--print`。
   已接入 `preflight.sh` 与 `ci.yml` 的 Repo Sanity。当前 41 个定义全部有字段引用。
2. ✅ **房间升级复制清单门禁**（2026-11-22 已完成）：可转移状态清单抽成单一真相源
   `synapse_services::room::UPGRADE_MIGRATED_STATE_TYPES`；`upgrade_room` 直接迭代它，
   集成用例 `test_upgrade_transfers_every_listed_state_type` 为每个类型在原房间写一条带探针的
   状态，升级后断言新房仍存在且内容就是那一条。新增类型而没被复制 ⇒ 用例红；从清单删一项 ⇒
   覆盖同步缩小，不会静默失效。
3. ✅ **`check_no_commented_structs.py`**（2026-11-21 已完成）：`synapse-*/src/**` 与 `src/**`
   里出现"块注释 / 行注释内含 `pub` 声明"即判红；白名单
   `scripts/ci/no_commented_structs_allowlist.txt` 只接受带理由的条目（当前为空）。
   已接入 `preflight.sh` 与 `ci.yml` 的 Repo Sanity，自带 `--mutation-check`；
   用 P4-1 之前的 `config/mod.rs`（`git show HEAD:...`）回测命中 **26 处**，
   当前源码 0 处。P4-1 那 867 行就是这么长出来的且曾经没有任何东西会红。
4. **生成物新鲜度**：凡入库的生成文件必须配一条 `--check`（P4-5）。判据是"改真源不重生成就变红"，
   不是"文件存在"。
