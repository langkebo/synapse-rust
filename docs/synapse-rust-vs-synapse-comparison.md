# Synapse-Rust 与 Synapse (Python) 对比分析报告

> **状态（2026-11-21）**：本文是**当前状态报告**，不是审计日志。已确认解决的历史问题**不再逐条保留**
> （原文见 git 历史与 §8 归档表），只保留"仍需处理"与"别再重查"两类结论。
>
> - **本仓基线**：`main` @ `5bde6111`，版本 `6.3.0`
> - **上游基线**：Synapse **v1.165.0**（2026-11-10），并覆盖 `v1.164.0`/`v1.164.1`/`v1.164.2`
>   与 `v1.166.0rc1`（2026-11-17，未发布）
> - **结论口径**：§4 是与上游的同级对照，§5 是仍需处理的问题，§6 是上一版遗留待验证项的核查结果，
>   §10 是可执行待办。文中每个结论都带 `路径:行号` 或可复现命令；取不到证的写"未取证"，不写缺陷。

---

## 目录

| 章节 | 内容 |
| --- | --- |
| §1 | 结论摘要（现状矩阵 + 差距计数） |
| §2 | 基线与判定规则 |
| §3 | 架构与实现对比（含路由契约、SQL 静态化） |
| §4 | 上游对齐现状（v1.164 → v1.166.0rc1） |
| §5 | **仍存在的问题（P1 / P2 / P3）** |
| §6 | 上一版待验证项的核查结论 |
| §7 | 性能与容量 |
| §8 | 历史轮次归档 |
| §9 | 验证与门禁 |
| §10 | 待办与外部依赖 |

---

## 1. 结论摘要

**一句话**：协议面已与上游 v1.165.0 同级（宣告 Matrix v1.17），差距集中在**边缘语义与配置面兼容**，
不再有"整块功能缺失"级别的问题；最需要先修的是**房间升级不复制可转移状态**（用户可见的功能回归）。

| 维度 | 结论 | 依据 |
| --- | --- | --- |
| 协议版本与核心语义 | ✅ 同级（v1.17；MSC4222 已稳定化） | §3.4、§4.1 |
| 上游变更跟进 | 🟡 14 项待处理，其中 **1 项 P1** | §5 |
| 资源效率 | ✅ 结构性优势（无 GIL / 无 GC）；⚠️ 缺生产规模实测 | §7 |
| 安全基线 | ✅ 依赖无待处理公告；⚠️ 非合规 user id 的过滤面偏窄 | §5 P2-4 |
| 可运维性 | ✅ worker 拓扑校验、备份恢复演练、WAL 归档不变式均有门禁 | §9 |
| 配置面兼容 | ❌ 与上游配置不互通（`listeners:` / `media:` 段在本仓不可用） | §5 P2-1、P2-2 |
| 代码质量门禁 | ✅ 68 个 `check_*` 脚本全部可达（`check_gate_reachability.py`）；🟡 SQL 动态调用点占 41.2%（生产侧 7.3%） | §3.3 |

**差距计数**：P1 × 1、P2 × 8、P3 × 5。P2 中有 3 条属"实现存在但形态过时"（滑同步 sticky、`/rtc/transports`、MSC4388），
其余是配置与 API 语义差异。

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
| 代码规模 | 未在本轮测量 | **1,311 个 `.rs` / 537,335 行**（`git ls-files`） |
| 数据库 | PostgreSQL / SQLite | PostgreSQL 单栈（sqlx） |
| 缓存 / 队列 | Redis（tx-redis） | Redis（deadpool-redis） |
| 运行时 | Twisted reactor（单线程事件循环） | Tokio（多线程 work-stealing） |
| 编译单元 | Python 包层级 | Cargo Workspace：**8 个成员 crate + 根 crate** |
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

实测（`bash scripts/ci/check_sqlx_dynamic_ratio.sh`，2026-11-21）：

```
dynamic=961 static=1374 total=2335 ratio=0.4116 query_builder=17
分区 production=108 test=853
```

- **生产侧动态占 7.3%**（108 / 1,482），是真实风险面；
- 全量 41.2% 的分子主要是**测试基础设施**（853 处，逐条登记在棘轮基线的说明里）；
- 引用这个数字时必须写明口径，两个比例不可互换。

### 3.4 路由契约

以机器抽取的 `docs/synapse-rust/ROUTE_CONTRACT.md` 为准（2026-11-21 生成）。**当前为 978 条注册路由**
（唯一 `(method, absolute_path)`，已解析 `.nest()` 前缀）、777 条唯一路径、758 个逻辑端点，
分布在 **67 个模块**中；另有 19 条受 profile 门控（worker 11 + oidc 8），默认构建不注册。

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
| notary 密钥过期合并（1.165 #20406） | 未实现 notary 查询（`/_matrix/key/v2/query` 只回本地密钥） |
| 3PID 邀请时身份服务器错误变 500（1.165 #20401） | 无身份服务器的 3PID 邀请调用面 |
| 初始同步并发竞态（1.165 #20433、1.166 #20435） | `SyncService` 无按设备的 in-flight 响应快照，成员每次从存储读（见 §6 V-6） |
| 超限上传遗留孤儿文件（1.164 #20006） | 请求体整体缓冲 + 路由级 body limit，落盘前就拒绝（代价见 P3-5） |
| 远端媒体下载失败遗留空文件（1.166 #20282/#20429） | 远端媒体是流式转发，不写临时文件 |
| `event_edges.is_state` 停读（1.164 #20069） | 本仓无该列 |
| MSC4354 传统 sync 对 sticky 发送者做 lazy-load（1.164 #20362） | 本仓 sticky 载荷只含 `event_type`/`event_id`/`is_sticky`，不含发送者字段（`sync_service/response.rs:281`） |
| `statistics/database/rooms` 在无统计时 500（1.166 #20390） | 本仓无该 Admin 端点 |

### 4.4 上游已实现、本仓未实现的新面（按需，不是缺陷）

| 面 | 上游 | 本仓现状 | 建议 |
| --- | --- | --- | --- |
| 服务端公告房 | 1.165 #20372 系列（实验） | 无 | 自建部署价值中等，暂不做 |
| MSC4536 profiles 查询端点 | 1.166 #20332（实验） | 只有 `/_matrix/client/v3/user_directory/profiles/{user_id}`（语义不同，不能顶替） | 跟随 MSC 状态 |
| `/rtc/livekit/*` + 访客 | 1.166 #20299 | 无 | 与是否支持 livekit 传输绑定 |
| `synapse_thread_cpu_seconds_total` | 1.166 #20405 | 无 | 观测增强，可选 |

---

## 5. 仍存在的问题

> 每条都按「现象 → 证据 → 影响 → 改法 → 验收」写。**验收必须是可失败的判据**，
> 不接受"看起来改好了"。编号 `P{n}-{m}`；括号里是上一版（v1.12 §20）的 `UG-` 编号，便于对照 git 历史。

### 5.1 P1（用户可见的功能回归，优先修）

#### P1-1 房间升级不复制可转移状态（UG-15）

**现象**：`upgrade_room` 只按 `CreateRoomConfig` 重填 `visibility` / `name` / `topic` / `preset` /
`encryption` / `history_visibility` 六个字段，旧房间的其余状态一概不复制。

**证据**：`synapse-services/src/room/service.rs:471` 的 `make_config`（字段清单见同处）；
`CreateRoomConfig` 本身有 `initial_state`（`synapse-services/src/room/service.rs:76`）却未被使用。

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

### 5.2 P2（语义/互通/配置面，按批处理）

#### P2-1 `listeners:` 与三个 TLS 键是孤儿配置（UG-13）

**现象**：`ListenersConfig` / `ListenerConfig`（含 `tls`、`tls_certificate_path`、`tls_private_key_path`）
已定义，但**没有接入 `Config`**；同时这三个键没有任何读取方。

**证据**：`synapse-common/src/config/mod.rs:508` 定义、`:1364-1372` 的注释块把"取消注释并加进 `Config`"
写成待办；`Config` 带 `deny_unknown_fields`（`:126`）；绑定只用 `server.host` + `server.port` 与
`federation.federation_port`（`src/server/mod.rs:360`）。加载路径是 `config.try_deserialize()`（`synapse-common/src/config/loader.rs:22`）。

**影响**：① 照搬上游的 `listeners:` 段会在启动时报 `unknown field`（**报错而非静默**，这点比静默降级好）；
② 源码里留着 TLS 字段，容易被误认为"本仓支持自建 TLS"。

**改法（推荐 ①）**：① 删掉 `ListenersConfig` / `ListenerConfig` 与两个证书路径字段，把"TLS 由反代终止"
写进部署文档，并在加载处对 `listeners` 给**定向**错误信息；② 或真正接入并按 `tls` 起 rustls listener。

**验收**：homeserver.yaml 加一段 `listeners:` 时，报错信息指出"本仓不支持 `listeners:`，请用 `server.host`/`server.port`"；
删除字段后 `cargo clippy --workspace --all-targets` 仍绿。

#### P2-2 `m.preview_url` 的开关与上游配置面不兼容（UG-16）

**现象**：能力位与端点门控都取自 `experimental.msc4452_enabled`，因为承载上游开关的
`MediaStoreConfig` 同样**未接入 `Config`**。

**证据**：`synapse-services/src/capability_governance/capabilities.rs:350`（能力位）、
`synapse-web/src/routes/media/preview.rs:72`（端点 403）；`MediaStoreConfig` 定义在
`synapse-common/src/config/mod.rs:404`，接入位置在 `:1369` 的注释块里。

**影响**：上游写 `media: url_preview_enabled: true` 的配置在本仓无法生效（且因 `deny_unknown_fields` 直接启动失败）；
能力位与上游无法互换。

**改法**：把 `media_store`（至少 `url_preview_enabled` 一个键）接入 `Config`，能力位改读它；
`experimental.msc4452_enabled` 保留为覆盖项，两者不一致时打一条 `log_warning`。

**验收**：`media.url_preview_enabled: false` + `experimental.msc4452_enabled: true` 时，
能力位为 `false` 且 `/preview_url` 返回 403（能力位与端点必须同源）。

#### P2-3 成员加入不写 device list 变更 ⇒ 新成员的消息可能解不开（UG-23）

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

#### P2-4 非合规历史 user id 的过滤只覆盖联邦 device_list（UG-12）

**现象**：只有 `device_list_update` EDU 会丢弃"祖父级"非法 localpart 的用户；presence、typing、
read receipt、to-device、签名密钥更新都不过滤，`/sync` 的 device list 变更与新加入成员 presence 也不过滤。

**证据**：`is_compliant_user_id_localpart`（`synapse-common/src/validation.rs:73`）的唯一调用点是
`synapse-web/src/federation/edu.rs:137`。

**影响**：规范要求这类用户 id 不得出现在事件之外；放行后客户端解析会出错，且与上游行为不一致。

**改法**：把谓词下沉到联邦入站公共解析层（receipt / typing / presence / to_device / keys 五类 handler 共用），
并在 `/sync` 组装 device list 变更与新加入成员 presence 时按同一谓词剔除。

**验收**：构造 `@bad user:remote` 的 typing + receipt + to-device 三条 EDU，三条都不得进入客户端视图。

#### P2-5 滑同步的 sticky 扩展形态过时（UG-14）

**现象**：`sticky_events` 是房间对象里的内联数组，每次全量返回；没有扩展级 `pos`，也没有 MSC4508 的
`lists` / `room_subscriptions` 作用域。

**证据**：`synapse-services/src/sliding_sync_service/filters.rs:236`（在房间循环里逐房查询并写入 `room_json`）。

**影响**：客户端拿不到增量位点；房间多时是"每房一次查询"；无法按订阅范围裁剪。

**改法**：新增 `extensions.sticky_events = { pos, rooms }`，`pos` 用 `room_sticky_events.revision`
（该列已存在，正是 #20165 catch-up 的位点），按 MSC4508 的订阅集合过滤；保留旧内联字段一版做兼容。

**验收**：同一 `pos` 连发两次，第二次只回增量；未订阅房间不出现。

#### P2-6 缺稳定版 `/_matrix/client/v1/rtc/transports`（UG-15b）

**现象**：只挂了 `/_matrix/client/unstable/org.matrix.msc4143/rtc/transports`。

**证据**：`synapse-web/src/routes/assembly.rs:219`。上游 v1.165 起稳定路径为
`/_matrix/client/v1/rtc/transports`，不稳定路径改为实验开关控制（#20425），v1.166 允许访客访问（#20299）。

**影响**：按稳定路径调用的客户端拿到 404；访客场景同样不可用。

**改法**：同一 handler 同时挂稳定路径；访客策略与鉴权层对齐（读允许、写仍需登录）。

**注意**：新增路由字面量要整条链同步（注解 → 3 张派生表 → 6 份 fixture → `docs/synapse-rust/ROUTE_CONTRACT.md`
→ `docs/openapi/route-table.json`），只做一半是最高频的红。

**验收**：契约门禁绿；稳定路径返回 200。

#### P2-7 扩展 profile 接受 `null` 字段值（UG-17）

**现象**：`PUT /profile/{user_id}/{key_name}` 把请求体原样写入，`null` 也被当作合法值存下来。

**证据**：`synapse-web/src/routes/handlers/extended_profile.rs:164`。

**影响**：与"未设置"无法区分，客户端可能把 `null` 当字符串处理；上游 #20153 默认拒绝（400），
只在 `include_profile_updates_in_sync` 打开时保留兼容期（v1.164.1 #20422）。

**改法**：`null` 一律 400 `M_BAD_JSON`；"清空字段"走 `DELETE`（已有该路由）。

**验收**：带 `null` 的 PUT 返回 400；`DELETE` 后 `GET` 不含该键。

#### P2-8 未实现 MSC4388（2025 版 QR 登录），只有 2024 版 MSC4108（UG-21）

**现象**：`/versions` 宣告 `org.matrix.msc4108`，路由侧有 `POST /login/qr_token` 与
`/_matrix/client/unstable/org.matrix.msc4108/rendezvous`；**没有** `io.element.msc4388/rendezvous` 命名空间。

**证据**：`synapse-services/src/capability_governance/versions.rs:54`（宣告）；
`synapse-web/src/routes/assembly.rs:369`（qr_token）；全仓检索 `msc4388` 零命中。

**影响**：MSC4108 的现行文本已把会话搬到 MSC4388（`/_matrix/client/unstable/io.element.msc4388/rendezvous`），
上游同时支持两版（`msc4388_mode`）。新版客户端按 MSC4388 探测时会发现本仓不支持，QR 登录不可用；
2024 版仍可用，所以属"新旧并存缺失"而非完全不可用。

**改法**：按 MSC4388 增加 `GET /rendezvous`（返回 `create_available`）、`POST/GET/PUT/DELETE /rendezvous[/{id}[/{txnId}]]`，
含 `sequence_token` 的 CAS 语义（冲突 409）、浏览器导航 403、payload 4 KiB 上限；`msc4388_mode`
建议实现 `off` / `authenticated` 两档。

**验收**：`GET /rendezvous` 能返回 `create_available`；两个模拟设备能完成一次 rendezvous 握手；
并发写同一 txn 得到 409 而非覆盖。

### 5.3 P3（性能/口径/按需）

#### P3-1 `HEAD` 媒体请求仍会读盘（UG-18）

**现象**：下载 handler 不区分 HTTP 方法，`HEAD` 也会打开文件并构造流式 body。

**证据**：`synapse-web/src/routes/media/download.rs:268`（不区分方法，直接 `File::open` + `ReaderStream`；
axum 的 `get()` 同时匹配 `HEAD`）。

**影响**：批量 HEAD 探测（客户端预取、爬虫、CDN 预热）把磁盘 IO 打满，而响应体本来会被丢弃。
上游 #20368 已改为不读盘。

**改法**：在流式下载的公共入口按方法短路 —— `Content-Length` / `Content-Type` 从媒体元数据取，
body 用空值，不打开文件。

**验收**：对同一媒体发 `HEAD` 时，媒体目录无 `open`（`fs_usage` / 审计日志）。

#### P3-2 滑同步 `initial` 语义偏简（UG-24）

**现象**：`initial` 只由 `request.pos.is_none() || subscriptions_changed` 决定，因此**增量响应里新出现
的房间**（新邀请、新加入）拿到的是 `initial: false`。

**证据**：`synapse-services/src/sliding_sync_service/filters.rs:150`（`build_room_json` 的 `initial` 实参）。

**影响**：规范里 `initial` 表示"该房间首次出现在本滑同步会话"，客户端据此决定是否重置本地房间状态；
恒为 `false` 会让新房间走增量路径。`required_state` 仍会返回，故不是致命问题。

**改法**：按连接记录房间的首次出现位置（`materialize_room_from_activity` 已有落点），
`initial = 首次出现位置 > since`。

**验收**：`pos` 之后新加入的房间，其 `initial` 为 `true`；同一房间第二次出现为 `false`。

#### P3-3 MSC4242 的方向已反转，口径需降级（UG-19）

上游 v1.164 起支持**经联邦加入 MSC4242 房间**（#20194），v1.166 还在修 `get_missing_events`（#20436）；
本仓已按"上游 PR 关闭未合并"的旧前提**整体清空**了 state DAG 存储面。

**处置**：不改代码，改口径 —— 从"永久删除"降级为"**暂缓，等上游把 MSC4242 绑到某个房间版本**"，
并在 living audit 里登记重估触发条件。

#### P3-4 上游新增面未做（UG-20）

见 §4.4（公告房 / MSC4536 / livekit / 线程 CPU 指标）。全部为可选增强，不构成缺陷。

#### P3-5 上传整体缓冲（UG-22）

`synapse-web/src/routes/media/upload.rs:20` 的 handler 用 `Bytes` 收全量请求体，单请求峰值内存 ≈
`server.max_upload_size`（默认 50 MB）× 并发数。它换掉了上游的"孤儿文件"问题（落盘前就拒绝），
但接入对象存储或提高上限前应改为流式写入 + 边写边计数。

---

## 6. 上一版待验证项的核查结论

上一版（v1.12 §20.6）留了 9 条待验证项。本轮逐条核查，结论如下 —— **不再保留"待验证"状态**。

| 编号 | 原待验证点 | 核查手段 | 结论 | 处置 |
| --- | --- | --- | --- | --- |
| V-1 | `listeners:` 是否真被拒 | 读加载路径 `config/loader.rs:22`（`try_deserialize`）+ `Config` 带 `deny_unknown_fields`（`config/mod.rs:126`）+ 无该字段 | **确认被拒**（`unknown field`），不会静默明文 | 转为 P2-1（改报错文案） |
| V-2 | `HEAD` 是否读盘 | 读 `media/download.rs:268`：无方法分支，`get()` 同时匹配 HEAD | **确认读盘** | 转 P3-1 |
| V-3 | `m.preview_url` 默认值 | `config/experimental.rs:117`（`msc4452_enabled: false`）→ 能力位同源 | **默认 `false`**，与上游"默认关"一致 | 并入 P2-2 |
| V-4 | MSC4354 历史可见性豁免（#20295） | 读 `sync_service/response.rs:276-292`：载荷仅 `event_type`/`event_id`/`is_sticky`，注入点在 `apply_history_cut` **之后**，但只对 `rooms_to_include` 内的已加入房间 | **无事件内容泄露**；与上游"逐端点豁免"不可直接类比 | 关闭，不列为差距 |
| V-5 | MSC4140 是否因他人 state 事件取消排期 | 全仓检索 `cancel_delayed_event` 的调用方：仅客户端动作、注销、存储内部 | **无该钩子** ⇒ 与上游 #19495 后的语义一致 | 关闭 |
| V-6 | 初始同步并发竞态（#20433/#20435） | 读 `SyncService` 字段（`sync_service/mod.rs:39`）：只有 LRU 缓存，无按设备的 in-flight 响应快照 | **结构性不适用** | 关闭（§4.3） |
| V-7 | `/leave` 在"服务器不在房间"时是否 500 | 读 `membership/actions.rs:263` 状态机门 + `membership_transition.rs:172`（映射 `forbidden`） | **403，不是 500** | 关闭 |
| V-8 | `device_lists.changed` 漏"邀请后加入"（#20487） | 检索写入方：仅设备密钥/交叉签名/联邦 EDU；`room/membership/` 零写入 | **差距成立** | 转 P2-3 |
| V-9 | MSC4388 与最新修订的差距 | 对照 MSC4388 现行文本（rendezvous 命名空间 `io.element.msc4388`）与本仓路由 | **未实现 2025 版**，只有 2024 版 MSC4108 | 转 P2-8 |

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
| `11.3` | 扩展功能覆盖 | 见 §4.4（未实现的新面） |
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
| **v2.0（本文）** | **2026-11-21** | **v1.165.0 + v1.166.0rc1** | **重构为报告体：删历史日志，留 14 条待办** |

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
| `check_doc_metrics.py` | OK（测试文件 406 个，其中 `.rs` 318 个） |
| `doc_credibility_guard_tests` | 20/20 通过（路径存在 / 计数一致 / 过期声明已划线） |
| `check_doc_spelling.sh` | 0 未知词 |
| `check_sqlx_dynamic_ratio.sh` | OK（production 108 ≤ 108、test 853 ≤ 853、static 1374 ≥ 1360） |

### 9.1 测试规模

| 维度 | 数值 |
| --- | --- |
| 测试文件数 | 406 个文件（`git ls-files tests \| wc -l`，其中 `.rs` 318 个） |
| 测试分层 | 4 层：`tests/unit`(137 文件) + `tests/integration`(170) + `tests/e2e`(3) + `tests/performance`(5) |

> 这两行的数字由 `scripts/ci/check_doc_metrics.py` 校验，改动测试结构时同步更新。

---

## 10. 待办与外部依赖

### 10.1 按顺序执行

| 顺序 | 事项 | 为什么先做 | 预计改动面 |
| --- | --- | --- | --- |
| 1 | **P1-1 房间升级复制清单** | 用户可见的功能回归（公开房升级变仅邀请） | 1 个 service + 1 组用例 |
| 2 | **P2-1 配置孤儿类型** | 先补定向报错（10 行），再决定是否删类型 | 1 个 config 文件 + 部署文档 |
| 3 | **P2-2 `media_store` 接入** | 与 P2-1 同一模式，一起做省一次回归 | config + capabilities + preview 路由 |
| 4 | **P2-3 加入房间写 device list 变更** | E2EE 正确性 | membership join 路径 + 用例 |
| 5 | **P2-4 非合规 id 过滤下沉** | 规范要求，改动集中 | 5 类联邦入站 handler |
| 6 | **P2-5 / P2-6 滑同步与 RTC 路由** | 互通；后者需同步契约链 | filters + assembly + 契约重生成 |
| 7 | **P2-7 `null` 拒绝** | 1 处校验 | 1 个 handler |
| 8 | **P2-8 MSC4388** | 新版客户端 QR 登录 | 新路由组 + 存储 |
| 9 | P3-1 / P3-2 | 性能与语义打磨 | 各 1 处 |
| 10 | P3-3 / P3-4 / P3-5 | 口径与按需 | 文档 / 后续 |

### 10.2 只等外部条件

| 事项 | 卡点 | 现状 |
| --- | --- | --- |
| 备份异地副本（审计 P1-4 的唯一残余） | 需要一个 rclone remote / S3 目标 | 代码侧就绪：填 `BACKUP_OFFSITE_REMOTE` 即同步；未填时脚本显式 WARNING |
| 生产规模性能对照 | 需要同规格机器 + 冻结负载 | 本仓只有单机基准 |
| MSC4242 重估（P3-3） | 上游是否把 MSC4242 绑到某个房间版本 | 只改口径，不动代码 |

### 10.3 建议新增的门禁（防止本文的问题再长回来）

1. **`check_config_sections_wired.py`**：`pub struct *Config` 若没有任何字段引用它，判红。
   本轮的 P2-1 / P2-2 是同一模式的两个实例（同类的 `livekit` 段此前已被删除），加这条能防第三例。
2. **房间升级复制清单门禁**：升级用例断言清单里每个事件类型在新房都存在 —— 否则"补了 `m.rtc.slot`
   但漏了 avatar"这类回归会再次发生。
