# 上游对齐方案：Synapse v1.166.0 / v1.167.0

> **编写日期**：2026-12-12
> **上游取证**：`element-hq/synapse` 的 `release-v1.167/CHANGES.md`
> - `v1.167.0`（2026-12-08）、`v1.167.0rc1`（2026-12-01）
> - `v1.166.0`（2026-11-24）、`v1.166.0rc1`（2026-11-17）
> - 说明：1.166 系列**无**补丁版本（无 1.166.1/1.166.2）
> **本地基线**：`docs/synapse-rust-vs-synapse-comparison.md` 已覆盖至 v1.165.0 + v1.166.0rc1；
> 本文补 **v1.166.0 正式发布版** 与 **v1.167.0**（新增区间）的对齐分析。
> **本地版本**：workspace 6.3.0，MSRV 1.93.0（`Cargo.toml`），工具链 `1.100.1`（`rust-toolchain.toml`）
> **核查方式**：逐条对照本地源码，结论均带 `路径:行号`。**未取证的条目明确标注为「未取证」**，不写推测性缺陷。

---

## 0. 结论摘要

| 维度 | 结论 |
|---|---|
| **协议面** | 与上游 v1.167.0 **同级**，无整块功能缺失 |
| **需动手项** | **2 项**：`/get_missing_events` 递归未按房间收窄（正确性 + 性能放大）、MSC4195 配置面缺失（新特性） |
| **需补测试项** | **3 项**：未在房间时的房间读取语义、`device_lists` 邀请后加入、appservice 恢复器竞态 |
| **已确证未实现** | **1 项**：sticky event 的 sender 懒加载成员 + per-room limit（§2.4） |
| **本地天然免疫** | 7 项（Rust 重写导致的架构差异，附理由） |
| **不适用** | 6 项（本地未实现该特性，或本地不用该技术栈） |
| **建议不跟进** | MSC2228 自毁事件（需产品决策，见 §5） |

**一句话**：v1.166/v1.167 的上游变更中，绝大多数要么本地架构天然免疫，要么本地未实现对应特性；真正需要写代码的只有 2 项，其中 1 项是**正确性缺陷**（不只是性能）。

---

## 1. 需动手项

### 1.1 FED-DAG-01 · `/get_missing_events` 递归 CTE 未按房间收窄

**优先级：P2（正确性 + 可被利用的性能放大）**

#### 上游依据

- **#20436**（v1.166.0rc1，Bugfix）：
  > *Ignore events from other rooms in `latest_events` when handling experimental MSC4242 state DAG `/get_missing_events` requests.*

上游把「请求体里的 `latest_events` 含其它房间事件」当作必须显式处理的输入，而不是依赖下游过滤。

#### 本地现状

`synapse-storage/src/event/dag.rs:45` 的函数签名**已经接收** `room_id`：

```rust
pub async fn get_missing_events_between(
    &self,
    room_id: &str,          // ← 参数存在，但未用于 DAG 遍历
    earliest_events: &[String],
    latest_events: &[String],
    limit: i64,
) -> Result<Vec<serde_json::Value>, sqlx::Error> {
```

但递归 CTE 的**起始项**只按事件 id 过滤（`dag.rs:81`）：

```sql
WITH RECURSIVE dag_walk AS (
    SELECT p.prev_id AS event_id, 0 AS depth
    FROM events e
    CROSS JOIN LATERAL jsonb_array_elements_text(...) AS p(prev_id)
    WHERE e.event_id = ANY($1)      -- ← 无 room_id 约束
      AND p.prev_id <> ALL($2)
    UNION
    SELECT p.prev_id, dw.depth + 1
    FROM dag_walk dw
    INNER JOIN events e ON e.event_id = dw.event_id   -- ← 同样无 room_id 约束
    ...
    WHERE p.prev_id <> ALL($2)
      AND dw.depth < $4              -- ← 深度上限
)
```

`room_id` 只在**最外层取 JSON 时**才用上（`dag.rs:104-119`，`WHERE room_id = $1 AND event_id = ANY($2)`）。

`latest_events` 直接来自联邦请求体，是**远端可控输入**（`synapse-web/src/routes/federation/events.rs:53-59`），且该处只做了 `validate_federation_origin_can_observe_room`（origin 是否可观察该房），**没有校验 `latest_events` 里的每个 event_id 是否属于该房**。

> **⚠️ 注释与实现不符**：`dag.rs:112` 写着 *"the DAG walk should already be room-scoped, but this prevents any cross-room leakage"* —— 实际上 DAG walk **并未** room-scoped（CTE 的 `:81` / `:88` 都无 `room_id` 约束）。这条注释会误导后续维护者认为已有防护。

#### 差距影响

1. **结果被静默削减（最严重的后果）**
   `MISSING_EVENTS_MAX_DEPTH = 1000` 的深度预算会被跨房间节点**提前吃掉**。远端只要在 `latest_events` 里混入一个来自长链房间的 event_id，本机就会沿那条无关 DAG 走掉大量深度，导致**本房间合法的缺失事件取不到**——而 HTTP 状态码仍是 200，响应看起来正常。

2. **可被利用的性能放大**
   跨房遍历消耗的数据库工作量与攻击者提供的 `latest_events` 内容成正比，且发生在单个请求内。`limit` 只截断最终结果，不限制遍历规模。

3. **当前有部分缓解，但不构成修复**
   最外层的 `WHERE room_id = $1` 保证不会**泄漏**其它房间的事件内容（所以这不是数据泄露漏洞），但它发生在遍历**之后**——限制不了上面的 (1)(2)。

#### 建议优化

把 `room_id` 下推进 CTE 的两个分支：

```sql
WITH RECURSIVE dag_walk AS (
    SELECT p.prev_id AS event_id, 0 AS depth
    FROM events e
    CROSS JOIN LATERAL jsonb_array_elements_text(
        CASE WHEN jsonb_typeof(e.prev_events) = 'array' THEN e.prev_events ELSE '[]'::jsonb END
    ) AS p(prev_id)
    WHERE e.event_id = ANY($1)
      AND e.room_id = $5              -- 新增
      AND p.prev_id <> ALL($2)

    UNION

    SELECT p.prev_id, dw.depth + 1
    FROM dag_walk dw
    INNER JOIN events e ON e.event_id = dw.event_id AND e.room_id = $5   -- 新增
    CROSS JOIN LATERAL jsonb_array_elements_text(
        CASE WHEN jsonb_typeof(e.prev_events) = 'array' THEN e.prev_events ELSE '[]'::jsonb END
    ) AS p(prev_id)
    WHERE p.prev_id <> ALL($2)
      AND dw.depth < $4
)
```

同时**修正 `dag.rs:112` 那条失实注释**。

> **备选方案（更早失败，推荐叠加）**：在路由层先查一次
> `SELECT COUNT(*) FROM events WHERE event_id = ANY($1) AND room_id = $2`，
> 与 `latest_events.len()` 比对，不一致则直接 `400 M_BAD_JSON`。
> 好处是**不进入 DAG 遍历**就拒绝畸形请求；代价是多一次查询。
> 建议 SQL 层（必做）+ 路由层（可选），二者不冲突。

#### 涉及模块

| 文件 | 改动 |
|---|---|
| `synapse-storage/src/event/dag.rs` | CTE 加 `room_id` 约束（`:81`、`:88`）；补参数绑定；修正 `:112` 注释 |
| `.sqlx/` | 该查询是 `query_scalar!(...)` 宏，**改 SQL 必须重跑 `scripts/ci/sqlx_prepare.sh`** |
| `synapse-web/src/routes/federation/events.rs` | （可选）入口前置校验 |

#### 实施步骤

1. 改 `dag.rs` 的 CTE，绑定 `$5 = room_id`（注意参数顺序：现有 `$1` latest / `$2` earliest / `$3` limit / `$4` max_depth，新增 `$5`）。
2. `bash scripts/ci/sqlx_prepare.sh`（**唯一生成入口**，禁 `--full`、禁裸 `cargo sqlx prepare`）。
3. 新增回归测试（见下）。
4. `SQLX_OFFLINE=true cargo check -p synapse-storage --lib --all-features`。

#### 验证方式

**新增单测**（放在 `synapse-storage/src/event/db_tests/part3.rs`，与既有 `test_get_missing_events_between_walks_dag` 同处）：

```
test_get_missing_events_ignores_cross_room_latest_events
├─ 建房间 A：e1 ← e2 ← e3（线性）
├─ 建房间 B：另一条独立链
├─ 调用 get_missing_events_between(A, [e1], [e3, <B 的某事件>], 10)
└─ 断言：结果与只传 [e3] 时**逐元素相等**，且不含任何 B 房间事件
```

**变异自证**：把 CTE 的 `e.room_id = $5` 去掉，上述测试必须变红。

**执行命令**：

```bash
TEST_DATABASE_URL="postgresql://synapse:$(bash scripts/lib/db_credentials.sh password)@localhost:5432/synapse_test" \
  SQLX_OFFLINE=true \
  cargo nextest run -p synapse-storage --lib --all-features -E 'test(/missing_events/)'
```

#### 风险注意事项

- **纯收紧**，正常调用（`latest_events` 本就在本房）行为不变，无 API 变更。
- 需同步 `.sqlx` 缓存，否则 `SQLX_OFFLINE=true` 编译会报 `no cached data`。
- 若叠加路由层前置校验，注意**错误码语义**：畸形输入用 `400 M_BAD_JSON`，不要用 403（会与「无权限」混淆）。

---

### 1.2 RTC-MSC4195-01 · MSC4195 LiveKit 端点与配置面缺失

**优先级：P3（新特性，非缺陷；且取决于产品是否需要）**

#### 上游依据

- **#20569**（v1.167.0rc1，Feature，**v1.167 头号变更**）：
  > *Serve the LiveKit endpoints from MSC4195 by default when no application service proxies them and add the `matrix_rtc.advertise_msc4195_stable` (defaults to `false`) config option for advertising `org.matrix.msc4195.stable`.*

- **#20299**（v1.166.0rc1，Feature）：
  > *Allow guest user access for application service proxying to `/rtc/transports` and `/rtc/livekit/*`.*

#### 本地现状

本地已有 **MSC4143**，无 **MSC4195**：

| 项 | 本地 |
|---|---|
| `/_matrix/client/unstable/org.matrix.msc4143/rtc/transports` | ✅ `synapse-web/src/routes/derived_route_table_always.inc.rs:306` |
| `/_matrix/client/v1/rtc/transports` | ✅ 同上 `:614` |
| `synapse-web/src/routes/handlers/rtc_transports.rs` | ✅ 存在 |
| `/_matrix/client/v1/rtc/livekit/*` | ❌ **无** |
| `matrix_rtc` 配置段 | ❌ **无** |
| `org.matrix.msc4195.stable` 宣告 | ❌ **无** |

#### 差距影响

- 使用 **TURN 中转**的通话（本地现有 `voip.turn_uris` + coturn）**不受影响**。
- 客户端若按 MSC4195 走 **LiveKit 直连**，会拿到 404。Element Call 新版本会尝试该路径。
- 属于「新特性未跟进」，**不是缺陷**。

#### 建议优化（分两阶段，阶段 1 可独立落地）

**阶段 1（推荐先做，零行为变更）**：只加**配置面与宣告**

```yaml
# homeserver.yaml
matrix_rtc:
  advertise_msc4195_stable: false   # 默认 false，与上游一致
```

- 新增 `MatrixRtcConfig`（`synapse-common/src/config/`），`#[serde(default)]`
- 在 `GET /_matrix/client/versions` 的 `unstable_features` 中，**仅当开关为 true 时**输出 `org.matrix.msc4195.stable`
- 不实现端点 ⇒ 无新路由 ⇒ **不触碰路由契约链**（这是关键优势）

**阶段 2（需明确需求后再做）**：实现 `/_matrix/client/v1/rtc/livekit/*`

- ⚠️ **这一步会改路由字面量**，必须走完整契约链：
  `routes/**` → `extract_registered.py` → 3 张派生表 → 6 个 fixtures → 2 个 ledger 快照 → `ROUTE_CONTRACT.md` → `route-table.json` → 文档计数
- 只做一半是本仓**最高频的既有红灯**来源。

#### 涉及模块

| 阶段 | 文件 |
|---|---|
| 1 | `synapse-common/src/config/mod.rs`、新增 `config/matrix_rtc.rs`、`synapse-web/src/routes/versions.rs`（宣告处） |
| 2 | `synapse-web/src/routes/handlers/rtc_livekit.rs`、`routes/assembly.rs`、**整条契约链** |

#### 实施步骤（阶段 1）

1. 新增 `MatrixRtcConfig { advertise_msc4195_stable: bool }`，在 `Config` 中挂 `pub matrix_rtc: MatrixRtcConfig`。
2. `loader.rs` 的 `resolve_env_variables` 无需处理（纯 bool）。
3. 在 versions 路由按开关输出 unstable feature。
4. 补配置反序列化单测 + versions 输出单测。

#### 验证方式

```bash
# 配置默认值
cargo nextest run -p synapse-common --lib -E 'test(/matrix_rtc/)'

# 宣告开关（开/关两种断言）
cargo nextest run --test unit -E 'test(/versions.*msc4195/)'
```

手动核对：

```bash
curl -s http://127.0.0.1:8008/_matrix/client/versions | grep msc4195   # 默认应无输出
SYNAPSE__MATRIX_RTC__ADVERTISE_MSC4195_STABLE=true <restart> && 再查  # 应出现
```

#### 风险注意事项

- 阶段 1 是**纯增量**，默认 false ⇒ 对现有部署零影响。
- 阶段 2 涉及契约链，**必须**在改完后跑 `bash scripts/contract/check_route_contract.sh` **并提交**（跨午夜时该文档头部日期会变，需把那一行一并提交，否则后续每次提交都会命中契约 gate 的 SKIP）。
- 若新增 admin 写路由，还需登记 `test-support/admin_rbac_write_allowlist.txt` 并重生成 decision matrix。

---

## 2. 需补测试项（代码可能已正确，缺证据）

### 2.1 ROOM-SEM-01 · 「未在房间时」的房间读取语义

**优先级：P2（用测试确认真实行为）**

#### 上游依据

| 条目 | 内容 |
|---|---|
| **#20500** | 已拒绝邀请 / 撤回 knock 后：`GET /rooms/{id}/state`、`/state/{type}/{key}`、`/members`、`/rooms/{id}/initialSync` 应返回 **403**；`/rooms/{id}/context/{eventId}` 对**本人 membership 事件**返回 **404**（此前 500） |
| **#20501** | 服务器不在房间时，用户可对**仍有 pending invite/knock** 的房间执行 forget（应拒绝） |
| **#20499** | `/leave`、`/invite`、`/ban`、`/kick` 在「服务器不在房间」的部分场景返回 500 |

#### 本地现状（已核查）

错误码路径是**正确的**：

- `state/read.rs`（6 处调用：`:38`/`:75`/`:107`/`:137`/`:163`/`:184`）调 `ensure_room_view_access`
- `room/mod.rs:98` → `ensure_room_member_strict_ctx`
- `room_access.rs:59-70`：非成员直接 `ApiError::forbidden(...)` ⇒ **403**
- `room_access_route_tests.rs:78-82` 断言 `is_member_via` 只认 `join`，`invite`/`leave`/`ban`/`knock` 都不算成员

**但**：`tests/unit/room_access_route_tests.rs` 全部是**纯函数测试**，没有一条打到真实路由。也就是说「路由最终返回 403 而非 500」**未经端到端验证**。

#### 差距影响

不是已知缺陷，是**盲区**。若某个 handler 在不同分支上先返回了别的错误（比如房间不存在时的 404、或服务层的 `sqlx::Error` 冒泡成 500），需要靠测试发现。

#### 建议优化

补齐 4 条集成测试，**先测后改**：

| 用例 | 期望 |
|---|---|
| 拒绝邀请后 `GET /rooms/{id}/state` | 403 |
| 撤回 knock 后 `GET /rooms/{id}/members` | 403 |
| `GET /rooms/{id}/context/{本人 membership eventId}` | 404 |
| 服务器不在房间 + 有 pending invite 时调用 forget | 拒绝（非 200） |

#### 涉及模块

- `tests/integration/`（新建 `api_room_access_semantics_tests.rs`）
- 若发现不一致：`synapse-web/src/routes/handlers/room/{state/read.rs, members.rs, management/metadata.rs}`

#### 实施步骤

1. 写测试，记录**实际**返回码（不预设）。
2. 与上游期望比对。
3. 不一致的才改 `ApiError` 分支。

#### 验证方式

```bash
cargo nextest run --profile ci --all-features --test integration \
  -E 'test(/room_access_semantics/)' --test-threads 1
```

> ⚠️ 集成测试**必须**带 `--all-features`（CI 端口），否则 feature-gated 用例会假失败。
> ⚠️ 若单条用例 **0.04s 就完成 = 根本没跑**（`setup_fresh_test_app()` 返回 `None` 时测试直接 `return`）。正常应是 15s 量级。

#### 风险注意事项

若实际已是 403，则**只加测试不改代码**，零风险。
若要改，只动错误映射，**不要把真正的 500（内部错误）也压成 403** —— 那会掩盖故障。

---

### 2.2 SYNC-DL-01 · `device_lists.changed` 在「邀请后加入」场景

**优先级：P3**

#### 上游依据

- **#20487**（v1.166.0rc1，Bugfix）：
  > *Fix sliding sync and `/keys/changes` not reporting a user in `device_lists.changed` when they join a room after being invited.*

- **#20376**（v1.167.0rc1，Feature）：
  > *Include sticky event senders in lazy-loaded members for sliding sync, and apply the `limit` of the sticky events extension per room.*

#### 本地现状

- `synapse-storage/src/pruning.rs:159` 有 `device_lists_changes` 表及清理逻辑
- `synapse-services/src/sync_service/event_fetch.rs:150` 有 `has_device_lists` 判断
- **未取证**：本地 `device_lists.changed` 的触发条件是否覆盖「invite → join」这条迁移。没有找到对应测试。

#### 建议优化

先写一条集成测试复现该场景：

```
用户 A 邀请用户 B（不同服务器）
B 接受加入
→ 断言：A 的 /sync 响应中 device_lists.changed 包含 B
```

若测试通过 ⇒ 记录为「已覆盖」；若失败 ⇒ 修 `device_lists` 流的事件写入条件。

#### 涉及模块

- `tests/integration/`（新增）
- 可能涉及 `synapse-storage/src/device_lists*` 或 `sync_service/`

#### 风险注意事项

`device_lists` 属于 `stream_writers` 八路之一，且**必须与 `events` 指向同一实例**（`homeserver.yaml` 有明确注释）。若改动涉及写路径，注意不要破坏该约束。

---

### 2.3 AS-RECOVER-01 · appservice 恢复器与调度器的启动竞态

**优先级：P3**

#### 上游依据

- **#20458**（v1.167.0rc1，Bugfix）：
  > *Fix a bug where appservices could stay down indefinitely if a failed send had already started a recoverer for one of them before the scheduler started.*

#### 本地现状

本地有 per-AS 指数退避恢复器（`synapse-services/src/application_service/scheduler/policy.rs:172`），且带 3 个单测（`scheduler/tests.rs:168/183/193`）。

**未取证**：本地是否存在「恢复器先于调度器启动」的时序问题。本地实现与上游逻辑不同，**不能假设免疫**。

#### 建议优化

1. 读 `scheduler/policy.rs` 与调度器启动路径，确认恢复器的启动时机。
2. 若恢复器在调度器之前可能就绪，加显式的启动顺序保证（或用 `OnceCell`/`Notify` 等待）。
3. 补一条「调度器未启动时恢复器被触发」的单测。

#### 风险注意事项

改动涉及启动顺序，需注意优雅关闭路径（`CancellationToken`）配套。

---

### 2.4 SYNC-STICKY-01 · sticky event 在懒加载成员与 per-room limit 上未对齐

**优先级：P3**

#### 上游依据

- **#20376**（v1.167.0rc1，Feature）：
  > *Include sticky event senders in lazy-loaded members for sliding sync, and apply the `limit` of the sticky events extension per room.*

两条独立要求：① sticky 事件的 **sender** 要出现在懒加载成员（`lazy_load_members`）里；② sticky 扩展的 `limit` 要**按房间**生效。

#### 本地现状（已核查）

- 有 sticky 注入机制：`synapse-services/src/sync_service/response.rs:274` 调 `sticky_inject::inject_room_sticky_events(...)`，`response.rs:143-144` 还算了 `sticky_rooms` 集合用来限定范围（这是本地已有的优化，避免全量查）。
- **但** `synapse-services/src/sync_service/sticky_inject.rs` **仅 47 行**，全文无 `sender` / `member` / `lazy` / `limit` 相关处理。

⇒ 上游这两条要求在本地**均未实现**。

#### 差距影响

- 客户端用 `lazy_load_members` 时，sticky 事件的 sender 不在 `state.members` 里 ⇒ 客户端可能**渲染不出 sender 的显示名/头像**，或需要额外请求补成员。
- `limit` 未按房间生效 ⇒ sticky 事件的返回条数走的是全局/默认逻辑，与上游语义不同。**具体差异需实际联调确认**（未做端到端取证）。

#### 建议优化

1. 在 `sticky_inject.rs` 注入 sticky 事件后，同时把其 `sender` 追加进该房间的 `state.members`（若该房间启用了 `lazy_load_members`）。
2. 读 `MSC4354` 的 sticky extension `limit` 语义，确认本地是按什么口径截断的，再对齐到「per room」。

#### 涉及模块

- `synapse-services/src/sync_service/sticky_inject.rs`（主改动）
- `synapse-services/src/sync_service/response.rs`（可能需传 lazy-load 标志）

#### 验证方式

```
集成测试：房间启用 lazy_load_members + 有 sticky 事件
→ 断言 sync 响应的 state.members 含 sticky 事件的 sender
→ 断言 sticky_events 条数 <= 该房间 extension 的 limit
```

#### 风险注意事项

懒加载成员集合是被客户端**缓存**的。如果注入逻辑在「成员集合已下发」之后才追加，客户端可能不刷新——需确认注入发生在组装 `state` 阶段的**同一趟**内。

---

## 3. 本地天然免疫项（无需行动，建议在对比文档中登记）

| 上游条目 | 上游的问题 | 本地为何免疫（附证据） |
|---|---|---|
| **#20382** server ACL 缓存内存 | 为非 glob 的 `*` / `*suffix` 条目**预编译正则**，缓存吃内存 | `synapse-federation/src/server_acl.rs:115` 用**手写字节级 `glob_match`**，无正则对象 |
| **#20545** 联邦 Authorization 签名体 | 签名体与实际发送体可能不一致 | `synapse-federation/src/client.rs:440` 用 `canonical_federation_request_bytes` 对**同一份 body** 签名 |
| **#20560** 联邦端口校验 | 端口需 1–5 位 ASCII 数字 ≤ 65535 | `client/requests.rs:20-25` 走 `parse_host_port` + `validate_federation_destination`，后者用 `ALLOWED_FEDERATION_PORTS`（443/8448）白名单；`port=0` 被白名单拒绝。有离线测试 `resolve_server_rejects_non_federation_port_without_network`（`client/tests.rs:720`） |
| **#20477** notary 缺 `minimum_valid_until_ts` 被拒 | Pydantic v2 迁移引入的回归 | `synapse-web/src/routes/federation/keys.rs:104-130` 用 `Value` 宽松解析，该字段**非必填** |
| **#20426** SQLite < 3.40 弃用 | 启动时实校验版本 | 本地**不依赖 SQLite**（`Cargo.toml` 中 sqlite 相关依赖数 = 0，Postgres only） |
| **#20548** `Retry-After` 暴露给跨域 | 被限流时浏览器读不到 | `synapse-web/src/middleware/cors.rs` 的 `Access-Control-Expose-Headers` **已含** `retry-after`，且有守卫测试 `exposed_headers_cover_every_header_the_server_writes` |
| **#20556** `state_groups_state` 可空 event_id | 为未来版本预留写空值 | 本地表结构独立（无该列的可空需求） |

---

## 4. 不适用项（本地未实现对应特性 / 技术栈不同）

| 上游条目 | 本地状态 | 处理 |
|---|---|---|
| **#20493** MSC2228 自毁事件过期 | **完全未实现**（全局搜 `MSC2228` / `self_destruct` 零命中） | 见 §5，需产品决策 |
| **#20282** 联邦媒体 multipart 分块下载 | 未取证本地是否有该路径 | 若本地联邦媒体下载不依赖 multipart，则不适用 |
| **#20429** 媒体下载失败留空文件 | 本地 `media_service` 有独立实现 | 建议单独核查（不属本文范围） |
| **#20495** PG18 `device_lists_changes_in_room` 统计 | 本地表名为 `device_lists_changes`（无 `_in_room` 变体） | 若未来升 PG18 需评估统计抖动 |
| **#20558** 禁止本地用户开 E2EE | 本地无该配置项 | 上游标注为 undocumented option；本地按需 |
| **#20508/#20513/#20576** Rust 侧改进 | 本地本就是纯 Rust，无 PyO3 边界 | 不适用 |
| **#19997/#19998** Rust 数据库池基础 | 本地用 `sqlx::PgPool` | 不适用 |

---

## 5. 需产品决策项

### DEC-01 · MSC2228 自毁事件（self-destructing events）是否实现

- **上游状态**：v1.167 修的是该功能**内部**的缺陷（#20493：被 retention 清掉的事件会阻塞后续所有自毁事件过期）。说明上游已实现该功能。
- **本地状态**：**未实现**。
- **影响**：若产品需要「阅后即焚」语义，这是一整块缺失，不是「对齐落后」。
- **建议**：在 `docs/synapse-rust-vs-synapse-comparison.md` 的 §10 中显式登记为「按需不做」或「待排期」，避免下次审计重复提出。

### DEC-02 · MSC4195 LiveKit 直连是否需要

- 若**只用 TURN 中转**（当前 `voip` 配置指向 coturn）⇒ 只做 §1.2 的阶段 1（配置面），端点不做。
- 若需要 Element Call 的 LiveKit 直连 ⇒ 做阶段 2，并预留契约链改动的工时。

### DEC-03 · MSC4536 profile query（#20332）+ MSC4388 限流/TTL（#20404）

- 本地**均未实现**。
- MSC4388 本地有实现（`synapse-services/src/msc4388_rendezvous.rs`），且已有并发上限与 `constant_time_eq`；上游 #20404 加的是「限流 + 可配 TTL + 正确的 auth 响应」，需逐项比对（**未取证**）。
- **建议**：单独开一轮 MSC4388 语义比对，不并入本方案。

---

## 6. 建议执行顺序

```
① FED-DAG-01   /get_missing_events 递归收窄           P2  纯收紧，独立可测
② ROOM-SEM-01  房间读取语义集成测试（先测后改）         P2  可能零代码改动
③ AS-RECOVER-01 appservice 恢复器竞态复核             P3  读代码判断
④ SYNC-DL-01   device_lists 邀请后加入回归测试        P3
⑤ SYNC-STICKY-01 sticky sender 懒加载 + per-room limit  P3
⑥ RTC-MSC4195  配置面（默认 false，端点留待需求）      P3
```

**依赖关系**：

- ① 改 SQL ⇒ 需重跑 `sqlx_prepare.sh` ⇒ **建议单独提交**，不与其它的混合，便于回滚。
- ⑤ 阶段 2 依赖契约链，**不要与 ① 同批**（两者都会触发大量门禁，混在一起排障困难）。
- ② 若发现代码需改，改动可能涉及与 ① 相同的路由层文件，建议 ② 在 ① 之后做。

---

## 7. 统一验证清单

每项改动提交前，至少跑：

```bash
# 1. 格式化（CI 同款，整树）
./scripts/check_fmt_ratchet.sh

# 2. 编译 + lint（clippy 三入口之一）
SQLX_OFFLINE=true cargo clippy --workspace --all-targets \
  --features test-utils --all-features --locked -- -D warnings

# 3. 相关单测
cargo nextest run -p <crate> --lib --all-features -E 'test(/<pattern>/)'

# 4. SQLx 棘轮（若改了 SQL）
bash scripts/ci/check_sqlx_dynamic_ratio.sh

# 5. 路由契约（若改了路由字面量）
bash scripts/contract/check_route_contract.sh
```

### 已知的本地环境陷阱（避免误判）

| 陷阱 | 表现 | 规避 |
|---|---|---|
| 测试库连串 | DB 用例静默跳过仍报 ok | 显式设 `TEST_DATABASE_URL`；单条集成测试 **0.04s 完成 = 没跑** |
| `TEST_DB_TEMPLATE_SCHEMA` | 跑 unit 时继承 shell 变量导致异常 | `env -u TEST_DB_TEMPLATE_SCHEMA` |
| feature 集混用 | 缺 mock impl ⇒ 成片 E0282 假红 | lib 车道必须 `--workspace --lib --all-features`；一轮验证别混 feature 集 |
| `SQLX_OFFLINE=true` 但缓存缺失 | `no cached data for this query` | 先跑 `scripts/ci/sqlx_prepare.sh` |
| 契约 gate SKIP | `ROUTE_CONTRACT.md` 头部日期跨午夜变化 ⇒ 之后每次提交都 SKIP（= 链根本没校验） | 把那一行**提交掉**，再在**提交后**跑一次 `check_route_contract.sh` |

---

## 8. 风险与注意事项总览

| 项 | 风险 | 缓解 |
|---|---|---|
| ① 改 CTE | `.sqlx` 缓存必须同步，否则离线编译失败 | 提交 `dag.rs` 与 `.sqlx/` 增量在**同一 commit** |
| ② 改错误码 | 可能把内部 500 误压成 403，掩盖故障 | 只对「明确的成员判定分支」返回 403，`sqlx::Error` 仍走 500 |
| ⑤ 阶段 2 | 契约链只改一半 = 必红 | 按 §7 顺序，改完**提交后**复跑契约 |
| 全部 | 多会话并发编辑本仓，`git add` 不带 pathspec 会带走别人的改动 | **只 `git add` 自己的文件**（显式 pathspec）；提交后必 `git status` |
| 全部 | 文档度量守卫（`check_doc_metrics.py`）会因新增 `.rs` 报漂移 | 新增文件后同步 `docs/synapse-rust-vs-synapse-comparison.md` 的代码规模行 |

---

## 附录 A：上游 v1.167.0 / v1.166.0 变更条目全量映射

| PR | 类型 | 摘要 | 本地映射 |
|---|---|---|---|
| #20569 | Feature | MSC4195 LiveKit 端点 + `advertise_msc4195_stable` | **§1.2 差距** |
| #20376 | Feature | sticky event senders 进 sliding sync 懒加载成员 | **本地未实现**（`sync_service/sticky_inject.rs` 仅 47 行，无 sender 与 per-room limit 处理）→ §2.4 |
| #20453 | Bugfix | initial /sync 不返回被撤回邀请的 leave | **未取证**（`include_leave` 存在，无该场景测试） |
| #20458 | Bugfix | appservice 恢复器早于调度器启动 | **§2.3** |
| #20493 | Bugfix | retention 清掉的事件阻塞后续 MSC2228 过期 | §4 / §5-DEC-01（本地未实现） |
| #20500 | Bugfix | 未在房间时房间读取 500→403/404 | **§2.1**（代码已正确，缺测试） |
| #20501 | Bugfix | forget 未检查 pending invite/knock | **§2.1** |
| #20548 | Bugfix | 暴露 `Retry-After` 给跨域 | §3 本地已免疫 |
| #20560 | Bugfix | 联邦目标端口校验 | §3 本地已免疫 |
| #20581 | Bugfix | OIDC 后通道登出 `kid` 不存在时 500→400 | **未取证**（本地有 `oidc/builtin.rs`，需单独核查） |
| #20529 | Docker | amd64 镜像混入 arm64 库 | 不适用（本地单一架构构建） |
| #19746 | Docs | `thread_subscriptions` stream writer 文档 | 文档项，可选跟进 |
| #20520 | Docs | retention `allowed_lifetime_*` 文档修正 | 文档项 |
| #20426 | Removal | 弃用 SQLite < 3.40 | §3 不适用（本地无 SQLite） |
| #20558 | Internal | 禁止本地用户开 E2EE 的未公开开关 | §4 按需 |
| #19997/#19998 | Internal | Rust 数据库池基础 | §4 不适用 |
| #20260 | Internal | 测试 `assertEqual` 错误渲染 | 不适用（本地无 Python 测试） |
| #20382 | Internal | ACL 缓存内存优化 | §3 本地已免疫 |
| #20508 | Internal | Rust `Clock::sleep` | 不适用 |
| #20512 | Internal | 多 homeserver 同进程缓存重载 | 不适用 |
| #20531–#20572 | Internal | CI / 打包 / 依赖版本 | 不适用（构建体系不同） |
| #20404 | Feature | MSC4388 限流 + 可配 TTL + auth 响应 | §5-DEC-03（需单独比对） |
| #20332 | Feature | MSC4536 profile query | §5-DEC-03（未实现） |
| #20299 | Feature | AS 代理 `/rtc/livekit/*` 允许 guest | 与 §1.2 阶段 2 相关 |
| #20282 | Bugfix | 联邦媒体 multipart 分块下载 | §4 未取证 |
| #20429 | Bugfix | 媒体下载失败留空文件 | §4 需单独核查 |
| #20402 | Bugfix | SIGHUP 后日志中断 | **未取证**（本地 SIGTERM 有 `SIGTERM_QUICK_REFERENCE.md`；SIGHUP 行为未核） |
| #20435 | Bugfix | 旧 token 的 sync 漏 membership | **未取证** |
| #20436 | Bugfix | MSC4242 `/get_missing_events` 跨房事件 | **§1.1 差距** |
| #20476 | Bugfix | 空 `m.invite_permission_config` 抢占 MSC4155 | **未取证** |
| #20477 | Bugfix | notary 缺 `minimum_valid_until_ts` 被拒 | §3 本地已免疫 |
| #20487 | Bugfix | `device_lists.changed` 邀请后加入 | **§2.2** |
| #20499 | Bugfix | `/leave` 等未在房间时 500 | **§2.1** |
| #20389 | Bugfix | `RemoteHandler` 断连 | 不适用 |
| #20390 | Bugfix | admin 统计 API 在无统计时 500 | **未取证** |
| #20491 | Internal | SIGHUP 重建 TLS context | 不适用（TLS 由反代终止） |
| #20495 | Internal | PG18 `device_lists_changes_in_room` 统计 | §4 |

> **「未取证」的 9 项**建议在下一轮对齐中单独核查，本文不把它们写成缺陷，也不把它们算作已对齐。

---

## 附录 B：与既有文档的关系

| 文档 | 关系 |
|---|---|
| `docs/synapse-rust-vs-synapse-comparison.md` | 主对照文档，覆盖至 v1.165.0 + v1.166.0rc1。**本文应作为其 v1.166.0/v1.167.0 增量补丁**，建议在 §1–§10 完成后合并进该文档的 §5 待办表 |
| `docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md` | living audit，与本文无重叠（本文是**上游对齐**维度，审计是**内部缺陷**维度） |
| `docs/audit/INDEX.md` | 若本文结论后续被引用，需在其中登记 |
| `Tjg/docs/superpowers/reviews/2026-12-04-synapse-rust-remediation-tracker.md` | 134 条内部整改清单，与本文正交 |
