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
> **上游源码取证（2026-12-12 第二轮）**：除 `CHANGES.md` 外，另取 `element-hq/synapse@release-v1.167`
> **完整源码副本**（`git clone --depth 1 --branch release-v1.167`）逐文件核对。本文凡标「源码取证」的断言
> 都带上游 `路径:行号`，可离线复核；本轮据此更正了 5 处此前只能靠 release note 转述的错误主张，
> 更正明细见 [附录 C](#附录-c上游取证方法与更正记录2026-12-12-第二轮)。

---

## 0. 结论摘要

| 维度 | 结论 |
|---|---|
| **协议面** | 与上游 v1.167.0 **同级**，无整块功能缺失 |
| **需动手项（缺陷/差距）** | **5 项**：§1.1 `/get_missing_events` 递归未按房间收窄（正确性 + 性能放大）、§1.2 MSC4195 端点缺失（**已补齐 2026-12-12**，含 §5.2.7.4b 跨服务器转发）、§1.3 `type: m.livekit` 被拒收（上游 1.165 起的稳定值，**已修复 2026-12-12**）、§1.4 AS 代理的 LiveKit 端点被内置路由遮蔽（**已修复 2026-12-12**）、§1.5 `/rtc/transports` 未原样返回配置（**已修复 2026-12-12**） |
| **需补测试项** | **3 项**：未在房间时的房间读取语义、`device_lists` 邀请后加入、appservice 恢复器竞态 |
| **已确证未实现** | **1 项**：sticky event 的 sender 懒加载成员 + per-room limit（§2.4） |
| **本地天然免疫** | 7 项（Rust 重写导致的架构差异，附理由） |
| **不适用** | 6 项（本地未实现该特性，或本地不用该技术栈） |
| **已决策实施（新特性）** | **4 项，已全部实现（2026-12-15 复核）**：IMP-01 阅后即焚、IMP-02 MSC4195 LiveKit 直连、IMP-03 MSC4536、IMP-04 MSC4388（详见 §5） |

**一句话**：v1.166/v1.167 的上游变更中，绝大多数要么本地架构天然免疫，要么本地未实现；**缺陷类需动手 5 项**，其中 **3 项涉正确性或互通**（§1.1 递归越界、§1.3 拒收上游稳定配置值、§1.4 AS 被遮蔽），另 2 项是端点/载荷层面的差距。此外**4 项新特性**（§5：IMP-01…IMP-04）已于 2026-12-15 前全部落地，不再属于待办。

---

## 1. 需动手项

### 1.1 FED-DAG-01 · `/get_missing_events` 递归 CTE 未按房间收窄

**优先级：P2（正确性 + 可被利用的性能放大）**

#### 上游依据

**（a）经典 v1 端点：上游在 SQL 里就把种子按房间收窄**（源码取证：`synapse/storage/databases/main/event_federation.py:2161-2218`）：

```python
# docstring 原文：check that latest_events and earliest_events are in the correct room,
# appropriately ignoring any that aren't
WHERE event_id IN (...) AND room_id = ?
```

上游把「`latest_events` 的 event id 可能属于别的房间」写进 docstring 当作前置事实，
**在取种子这一步就用 `AND room_id = ?` 过滤**，随后才走 DAG 展开。

**（b）MSC4242 state DAG 端点的同类修复 —— #20436**（v1.166.0rc1，Bugfix）：
> *Ignore events from other rooms in `latest_events` when handling experimental MSC4242 state DAG `/get_missing_events` requests.*

对应上游 `event_federation.py:1261` 起的状态 DAG 查询：它 JOIN `msc4242_state_dag_edges e`
并加 `e.room_id = ?`，因此跨房间种子在该表里**根本没有边**，自然被排除。

> **归因更正**：#20436 修的是 **MSC4242 state DAG** 那条新端点；本仓实现的是**经典 v1
> `/get_missing_events`**（`synapse-web/src/routes/federation/events.rs` 只有一条路由），
> 所以本仓这个缺口**不是** #20436 的残留，而是本仓自写递归 CTE 时漏掉了 (a) 里上游早就有的
> 房间约束。两处引用的结论一致（跨房间种子必须显式排掉），但责任方是本仓实现，不要记成「上游已修、
> 本仓待跟进」。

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

#### 实施记录（2026-12-12，P2）

**上游依据**：经典 v1 `/get_missing_events` 在取种子那一步就带 `AND room_id = ?`
（`synapse/storage/databases/main/event_federation.py:2161-2218`，docstring 明写
*"check that latest_events and earliest_events are in the correct room, appropriately ignoring any that aren't"*）。
本仓漏的是这层约束，与 #20436（MSC4242 state DAG）无关，责任方是本仓自写的递归 CTE。

**改动 · SQL 层**（`synapse-storage/src/event/dag.rs`）

| 位置 | 改动 |
|---|---|
| `:75-80` | 新增 `FED-DAG-01` 注释：写明输入来自联邦请求体（路由层只校验 origin 能否观察该房，**不**校验每个 event_id 归属），危害是「与合法候选争抢外层 `LIMIT $3` 名额 + 单请求数据库工作量与攻击者输入成正比」 |
| `:88` | 基础分支加 `AND e.room_id = $5` |
| `:95` | 递归分支 `INNER JOIN events e ON e.event_id = dw.event_id AND e.room_id = $5` |
| `:110` | 参数绑定末尾追加 `room_id`（`$5`；既有顺序 `$1` latest / `$2` earliest / `$3` limit / `$4` max_depth 不变） |
| `:119-121` | 修正此处注释：原写 *"the DAG walk should already be room-scoped, but this prevents any cross-room leakage"* 与实现不符（walk 当时并未 room-scoped），改为「CTE 已按房间收窄，这里再过滤一次，保证任何后续改动都不会把跨房事件带进响应」 |

**关于注释口径的一处自我更正**：最初写的危害是「跨房节点吃掉 `MISSING_EVENTS_MAX_DEPTH` 深度预算」。
细读 CTE 后确认 `dw.depth` 是**每条回溯路径各自递增**、跨房分支与本房分支各走各的，不存在共享预算；
真正被消耗的是外层 `LIMIT $3` 的名额与遍历本身的工作量。已在 `:75-80` 按后者表述，避免留下第二个失实注释。

**测试**（`synapse-storage/src/event/db_tests/part7.rs:146-157` 注释、`:158`
`test_get_missing_events_ignores_cross_room_latest_events`）

建房间 A（`root_a ← middle_a ← leaf_a`）与房间 B（独立链 `root_b ← leaf_b`），断言
`get_missing_events_between(A, [root_a], [leaf_a], 10)` 与
`get_missing_events_between(A, [root_a], [leaf_a, leaf_b], 10)` **逐元素相等**，且结果恰为 `[middle_a]`、
不含 `leaf_b`。

> **测试位置**：原计划放在 `part3.rs`（与 `test_get_missing_events_between_walks_dag` 同处），
> 但加上该用例后 `part3.rs` 从 593 行涨到 668 行，触发 `check_file_size_ratchet.py` 的 600 行硬上限；
> 故整体搬到 `part7.rs`（该文件原本只有 144 行），`part3.rs` 回到 593 行。

**变异自证：在 API 层不可观测（如实声明）**

计划原写「把 CTE 的 `e.room_id = $5` 去掉，上述测试必须变红」。**实测不成立**：
把谓词改成 `($5::text IS NOT NULL)`（保留参数以避开 `query_scalar!` 的未使用参数编译错）后，
该用例**仍然 PASS** —— 因为尾部取事件查询自带 `WHERE room_id = $1`，跨房 id 根本到不了响应，
本用例只能观测「响应里没有跨房事件」，观测不到「CTE 少走了跨房分支」。
同理，计划里「逐元素相等」这一断言也不足以分辨变异。

结论：**CTE 层收紧的可证伪点在本仓该 API 下不存在**，只能靠代码评审 + 上游对齐保证；
用例的价值改为钉住**响应契约**（任何一层都不得漏事件），测试注释 `:153-156` 已如实写明「已实测」
与「不能反向证伪」，避免后续维护者误以为这条用例守着 CTE 谓词。

**`.sqlx` 同步**

该 SQL 用 `query_scalar!` 宏，SQL 文本（**含 SQL 内注释**）任一字符变化都会改变条目哈希。
用唯一入口 `bash scripts/ci/sqlx_prepare.sh` 重生成：条目 `query-59912fe1….json` → `query-6f5fb2c4….json`
（同一条 DAG 查询，仍只有 1 条；缓存总数 1451 → 1451）。

> 生成前置：所选库必须是**干净应用过迁移**的库。本地旧库的 `rendezvous_session.updated_ts` 是 nullable
> （建表语句带 `IF NOT EXISTS`，旧表被跳过），会让在线编译在 8 处报 `expected i64, found Option<i64>`；
> 本次改用 `createdb synapse_prep_dag01` + `RESET_PUBLIC=0 TARGET_SCHEMA=public scripts/init_test_public_schema.sh`
> 重建（261 表，`updated_ts NOT NULL`）后重生成成功。

**未纳入本次改动（保持边界）**

1. **路由层前置校验** —— 已于 2026-12-13 补上（本节的「备选方案」），见下方
   `#### 实施记录（2026-12-13，P2）`。
2. 未给 `latest_events` 的**空房间**情形加额外分支：`e.room_id = $5` 与 `event_id = ANY($1)` 同时不命中，
   CTE 自然返回空集，与既有 `latest_events.is_empty()` 早退行为一致。

**顺带修复（IMP-04 遗留，`--all-targets` 编译才暴露）**

- `tests/integration/transaction_tests.rs:138` 补 `rendezvous: synapse_rust::common::config::RendezvousConfig::default(),`
  —— IMP-04 给 `Config` 加字段时漏了这个集成测试的构造点；
- `src/common/config/mod.rs:15` 补 `pub use synapse_common::config::rendezvous::*;` —— 门面按模块逐条
  re-export，缺它则上一条无法解析。

**验证**

```text
cargo nextest run -p synapse-storage --lib --all-features -E 'test(/missing_events/)'   → 3 passed
bash scripts/ci/check_sqlx_cache_fresh.sh --compile                                    → OK
```

**兼容性**：纯收紧。`latest_events` 本就在本房的正常调用行为完全不变，无 API/载荷变更。

#### 实施记录（2026-12-13，P2）

**范围**：本节「备选方案（更早失败，推荐叠加）」的路由层前置校验。SQL 层收紧已于 2026-12-12 落地
（上一条实施记录）。

**实现位置（与计划所写文件的偏差）**

| 文件 | 改动 |
|---|---|
| `synapse-web/src/routes/federation/mod.rs:81-116` | 新增纯谓词 `first_foreign_latest_event` 与校验器 `validate_latest_events_belong_to_room`，紧跟在既有的 `validate_federation_origin_can_observe_room` 之后，与其余联邦入口校验同处 |
| `synapse-web/src/routes/federation/events.rs:64-65` | `get_missing_events` 在进入 DAG 前调用一次校验器 |
| `synapse-web/src/routes/federation/mod.rs:475-506` | 单测 `first_foreign_latest_event_requires_room_ownership_and_presence` |
| `tests/integration/api_federation_tests.rs:887-998` | 集成用例 `test_get_missing_events_rejects_latest_event_outside_the_room`（含 3 个 helper） |

**偏差原因**：本节「涉及模块」表把校验标在 `events.rs`。但该文件已是 1073 行，正处在
`scripts/ci/check_file_size_ratchet.py` 的 grandfather 基线（`scripts/ci/file_size_baseline:34`
= `1073 synapse-web/src/routes/federation/events.rs`），该基线**只允许文件变短、不允许变长**。
为守住门禁，校验器主体放进 `mod.rs`（437 → 510 行，仍在 600 行阈值内），`events.rs` 只留一行调用，
并把该函数原有 6 行注释压到 5 行，使文件保持 1073 行不变。

**实现要点**

- 复用 `MessagingService::get_event_records`（`synapse-services/src/room/messaging/events/reads.rs:23`
  → 既有静态查询 `get_events_map`），**未新增 SQL，`.sqlx` 缓存无需重生成**。
- 校验口径按本节原文：`latest_events` 中**任一** event_id「本地不存在」或「`room_id` 不属于本房」
  ⇒ `ApiError::bad_request`（`synapse-common/src/error/constructors.rs` 里该构造器发出的 errcode 正是
  `M_BAD_JSON`、状态码 400），不用 403（本节的提醒：403 会与「无权限」混淆）。
- 只校验 `latest_events`（DAG 的种子集）。`earliest_events` 是排除集，跨房 id 最多不命中，
  没有放大效应；本节也只点名 `latest_events`。
- `latest_events` 为空时直接放行（与 SQL 层「CTE 自然返回空集」一致），不多查一次库。
- **与上游的有意分歧**：上游经典 v1 对不在本房的种子是「忽略」（`event_federation.py:2161-2218`
  的 docstring 原文 *"appropriately ignoring any that aren't"*），本仓选择显式 400。理由是「尽早暴露调用方
  缺陷 + 不进入遍历」，代价是对端若把本机未曾收到的事件放进 `latest_events`，会由「200 空结果」变成 400。
  该分歧已写进 `mod.rs:89-97` 的文档注释，避免维护者误认为与上游逐字一致。

**验证**

```text
cargo test -p synapse-web --lib --all-features first_foreign_latest_event          → 1 passed（3 组断言）
cargo test --test integration --features="test-utils privacy-ext voice-extended \
  voip-tracking beacons server-notifications" \
  test_get_missing_events_rejects_latest_event_outside_the_room                      → 1 passed
```

集成用例真起 `create_router`、真建房（A/B）、真发消息拿 event_id、真 `X-Matrix` 签名，断言 4 条：
①同房 `latest_events` ⇒ 200 且带 `events` 数组；②混入 B 房事件 ⇒ 400 `M_BAD_JSON`；
③本地不存在的 event_id ⇒ 400 `M_BAD_JSON`；④跨房 id 只出现在 `earliest_events` ⇒ 仍 200
（钉住校验边界只覆盖 `latest_events`）。

**变异自证**

临时注释掉 `events.rs:65` 的调用后重跑集成用例，在「跨房种子必须被拒绝」处失败：
`left: 200 right: 400` —— 证明该用例确实由这行调用守着。恢复后 4 条断言全绿。

> 顺带观察：变异后的响应体里全是**房间 A 自己的**事件（每条 `room_id` 均为 A），B 房事件一条都没有。
> 这与 2026-12-12 那条记录一致 —— SQL 层已保证不漏内容，路由层这一层改变的是**状态码与是否进入遍历**，
> 不是响应内容。

---

### 1.2 RTC-MSC4195-01 · MSC4195 LiveKit 端点缺失

**状态：已升级为实施项 —— 完整方案见 [§5-IMP-02](#imp-02--msc4195-livekit-直连完整实现方案)。**

本节仅保留「差距识别」结论，实现设计、步骤、验证与风险统一收敛到 §5，避免两处描述漂移。

**上游依据**：**#20569**（v1.167.0rc1，Feature，v1.167 头号变更）—— 默认提供 MSC4195 LiveKit 端点，并新增
`matrix_rtc.advertise_msc4195_stable`（默认 `false`）宣告 `org.matrix.msc4195.stable`。

**本地现状（2026-12-12 实施后 / 源码取证）**：MSC4143 `rtc/transports` 已稳定提供；
MSC4195 **全部 6 条**已注册：客户端 `get_token` ×2（`synapse-web/src/routes/assembly.rs:238`/`:242`）、
客户端 `delegate_delayed_leave` ×2（`assembly.rs:249`/`:253`，恒 400）、
联邦 `get_token` ×2（`federation/mod.rs:332`/`:336`，恒 400），
stable `v1` 与 unstable `io.element.msc4195` 均共用 `handlers/rtc_livekit.rs`；`matrix_rtc` 配置段与
`org.matrix.msc4195.stable` 宣告已就位（§5.2.7.0–§5.2.7.4）。
**跨服务器转发已实现**（2026-12-12，P4，见 §5.2.7.4b）：`server_name` ≠ 本机时转发给对端，
对端不可达 ⇒ 502，对端拒绝 ⇒ 原样 403/400。

**差距影响**：仅用 TURN 中转的通话不受影响；客户端按 MSC4195 请求**本机** SFU 的 token 已可用，
「同房间用别家 SFU」这条路径也已可用（§5.2.7.4b）。

---

### 1.3 RTC-CFG-01 · `matrix_rtc.transports[].type` 拒收上游稳定值 `m.livekit`

**状态：已修复（2026-12-12，P1）—— 实施记录见本节末尾。**

**优先级：P2（互通 + 启动失败）**

#### 上游依据（源码取证）

- `synapse/config/matrixrtc.py` 的 `Transports`：`type` 是 `StrictStr`（**不枚举**），条目**原样**下发给客户端；
  仅两条校验 —— `m.livekit` 必须给 `url`；`livekit` 必须给 `url` 或已弃用的 `livekit_service_url`。
- `docs/usage/configuration/config_documentation.md`（release-v1.167，`matrix_rtc` 段）：
  - `m.livekit` —— **稳定**的 transport 类型，必填 `url`；
  - `livekit` —— **已弃用**；`docs/upgrade.md` 的 v1.165.0 段原文：
    *"the `livekit` MatrixRTC transport type is deprecated in favour of `m.livekit`"*。

#### 本地现状（2026-12-12 修复前）

> 以下三段是修复前的取证结论，保留以说明「为什么这是缺陷」；修复后的实际状态见本节末尾的
> `#### 实施记录`，两者不可混读。

- `synapse-common/src/config/matrix_rtc.rs:73`：`TYPE_LIVEKIT = "livekit"` 是**唯一**接受值；
  `:110-116` 对其它值直接判红，错误文案（`:112-113`）写着
  *"`m.livekit` is a common mistake and is silently ignored by clients"*；
  单测 `:175 rejects_m_livekit_typo` 把这条**反向结论**固化成了断言。
- `synapse-web/src/routes/handlers/rtc_transports.rs:64` 恒发 `{"type": "livekit", "url": ...}`。

#### 差距影响

1. **运维直接起不来**：把上游现存配置（`type: m.livekit`）搬过来，本仓 `validate()` 判红、进程退出。
2. **新客户端拿不到 SFU（更隐蔽）**：稳定版 MSC4143 客户端按 `type == "m.livekit"` 匹配 transport，
   本仓只发已弃用的 `livekit` ⇒ 客户端视作「无可用 SFU」，群聊通话**静默降级**
   （不报错、能进房间、但没有媒体），比启动失败更难排查。
3. 方向相反：本仓把上游**稳定值**当错误，把上游**弃用值**当唯一正确值。

#### 建议优化

1. 配置层：接受 `m.livekit` 与 `livekit`，**保留配置原值**（不再重写成统一常量）；`url` 按上游规则校验
   （`m.livekit` 必须 `url`；`livekit` 允许 `url` 或 `livekit_service_url`）。其它值仍拒绝。
2. 下发层：`assemble_transports` 原样输出 type，并保留 `livekit_service_url`（§1.5）。
3. 签发层：`issuing_transport_for_url` 按 URL 匹配（含 `livekit_service_url` 回退），**不以 type 作为签发条件**。
4. 反转 `:175` 单测：`m.livekit` 必须被接受；新增「`m.livekit` 缺 `url` 必须被拒」。

#### 验证方式

```bash
cargo nextest run -p synapse-common --lib -E 'test(/matrix_rtc/)'
cargo nextest run -p synapse-web --lib -E 'test(/rtc_transports/)'
```

断言：对 `m.livekit` 输入，下发条目 `type == "m.livekit"`。
**变异自证**：把 `assemble_transports` 改回硬编码 `TYPE_LIVEKIT`，该断言必须变红。

#### 风险注意事项

- 只放宽 type，**不**放宽 `url` / `livekit_api_key` / `livekit_api_secret` 的必填关系，
  否则笔误配置会变成「起得来但不工作」。
- 继续接受 `livekit`（弃用 ≠ 移除）；建议启动时 warn 一次，提示迁移到 `m.livekit`。

#### 实施记录（2026-12-12，P1）

**改动 1 · 配置层**（`synapse-common/src/config/matrix_rtc.rs`）

| 位置 | 改动 |
|---|---|
| `:76` / `:79` | 保留 `TYPE_LIVEKIT = "livekit"`（弃用），新增 `TYPE_M_LIVEKIT = "m.livekit"`（稳定） |
| `:82-84` | 新增 `has_accepted_type()`：两个值都算合法，其它值仍不认 |
| `:115`、`:121-128` | `validate()` 改用 `has_accepted_type()`；错误文案改为列出 `"m.livekit"`（稳定）与 `"livekit"`（弃用），并带上实际收到的值 |
| `:130-145` | `url` 校验按 type 分流：`m.livekit` 只认 `url`（缺则报 ``requires `url` `` 并显式说明不接受 `livekit_service_url`）；`livekit` 仍走 `effective_url()` 的旧字段回退 |

`livekit_api_key`/`livekit_api_secret` 成对、两个可签发条目 URL 唯一两条规则**未改动** —— 只放宽 type，
不放宽必填关系（本节「风险注意事项」第 1 条）。

**改动 2 · 下发层**（`synapse-web/src/routes/handlers/rtc_transports.rs`）

- 新增 `LivekitTransport { transport_type, url }`（`:29-37`），删除本地常量 `TYPE_LIVEKIT` 并改为复用配置层类型；
- `TransportInputs.livekit_urls: Vec<String>` → `livekit: Vec<LivekitTransport>`（`:52`），URL 与 type 一起传递，避免下游重新猜 type；
- `assemble_transports` 以**配置原值**下发（`:76`：`{"type": t.transport_type, "url": t.url}`），并把它固化为不变式 **I-4**；
- handler 侧按 `!t.effective_url().is_empty()` 过滤、原样保留 `transport_type`（`:105-116`）。

**测试**

- `matrix_rtc.rs`：删除把反向结论固化的 `rejects_m_livekit_typo`；新增 `accepts_stable_m_livekit`、
  `rejects_m_livekit_without_url`（断言错误含 ``requires `url` ``）、`rejects_unknown_transport_type`
  （`livekitx`，断言错误列出 `m.livekit`）。共 11 条全绿。
- `rtc_transports.rs`：新增 `i4_transport_type_is_verbatim`，同时断言 `m.livekit` 与 `livekit` **都不得被改写**。
  共 8 条全绿。

**验证**

```text
SQLX_OFFLINE=true cargo check -p synapse-common -p synapse-web --all-features   → OK
cargo nextest run -p synapse-common --lib -E 'test(/matrix_rtc/)'              → 11 passed
cargo nextest run -p synapse-web --lib -E 'test(/rtc_transports/)'            → 8 passed
```

**变异自证**：把 `:76` 的 `t.transport_type` 改回字面量 `"livekit"` 后，`i4_transport_type_is_verbatim` 变红，
失败信息为 `left: String("livekit") / right: "m.livekit"`（断言文案「稳定值不得被改写」）；恢复后转绿。
即该用例确实锁住了「改写 type」这一具体退化，而不是只锁住「数组非空」。

**未纳入本次改动（保持边界）**

1. ~~`livekit_service_url` 的**下发**~~ —— **已由 P2 覆盖**（2026-12-12，见 §1.5 实施记录）：P1 只保证
   `type` 原样，P2 才把 `livekit_service_url` 加进下发条目，避免引入对外载荷的中间形态。
2. ~~unstable 路径的返回键名~~ —— **已由 P2 覆盖**（2026-12-12）：改为 `rtc_transports`，并挂到
   `experimental.msc4143_enabled` 下。
3. 「启动时 warn 一次提示迁移」未实现：`validate()` 是不依赖日志的纯函数，为此引入 `tracing` 依赖
   或把告警塞进 `validate` 都会污染该层；弃用告警不影响功能正确性，登记为可选后续项。

**兼容性**：既有 `type: livekit` 配置无需迁移，行为与修复前一致；新增能力仅为「接受并原样下发 `m.livekit`」。

---

### 1.4 RTC-AS-01 · AS 代理的 LiveKit 端点被内置静态路由遮蔽

**状态：已修复（2026-12-12，P2，取方案 (a)）—— 实施记录见本节末尾。**

**优先级：P2（迁移即失效，且症状误导）**

#### 上游依据（源码取证）

- `synapse/config/matrixrtc.py`：`livekit_proxied_to_appservice` 为真 ⇔
  `experimental_features.msc4512_enabled` 且存在 `proxy_prefix` 命中 `rtc/livekit` 的 AS。
- `synapse/rest/client/matrixrtc.py`：为真时**默认 servlet 根本不注册**（AS 接管）；
  `docs/upgrade.md` v1.167.0 段：*"If an application service is proxying the LiveKit endpoints,
  then the stable ones are served by the application service instead of Synapse"*。

#### 本地现状

- MSC4512 是 **router fallback**（`synapse-web/src/routes/assembly.rs:320`），
  代码注释自己写明：*"a path under a registered application service `proxy_prefix` is not a static route,
  so it can only be resolved after every real route has been tried"*。
- 但 `/rtc/transports`（`assembly.rs:219`/`:226`）与 `/rtc/livekit/get_token`（`:229`/`:237`）
  都是**静态路由**，先于 fallback 命中。

#### 差距影响

AS 只要声明了 `rtc/livekit` 的 `proxy_prefix`，其实现就**永远收不到请求**：请求被内置 handler 接管，
结果是 400（本机无 SFU）或本机签发的 token。**排障时极易误判成 AS 配置写错**——因为日志里看不到任何
转发尝试。与上游「AS 优先」的语义正好相反。

#### 建议优化

推荐 **(a)**：在 fallback 之前加一层 prefix 探针中间件 —— 命中某个 AS 的 `proxy_prefix` 时直接交给
`msc4512_proxy`，不再落到静态路由；代价小，行为与上游等价。
**(b)** 备选：启动时按 AS 配置**裁剪**这两条内置路由（更贴合上游「不注册」），但要改 route ledger /
快照 / `docs/openapi/route-table.json`，成本高且会让「路由表随配置变化」，不利于契约稳定。

#### 验证方式

- 单测：注册一个 `proxy_prefix = rtc/livekit` 的 AS，断言 `POST /_matrix/client/v1/rtc/livekit/get_token`
  打到 stub AS（而不是内置 handler）。
- 变异自证：去掉探针中间件，该测试必须变红（会拿到内置 400）。

#### 风险注意事项

- 探针只看 `proxy_prefix` 前缀匹配，**不要**顺手把认证提前做两遍（AS 转发仍需带上 `access_token` 上下文，
  与现有 `msc4512_proxy` 的鉴权路径保持一致）。
- 若同时实现 §1.5（信封键改动），注意 AS 返回体的键名由 AS 决定，本仓不应重写。

#### 实施记录（2026-12-12，P2）

**落点判定**：方案 (a)。方案 (b)（按 AS 配置裁剪内置路由）要求路由表在启动时随配置变化，会牵动
route ledger / 路由快照 / `docs/openapi/route-table.json` 三条契约，且与「路由表静态可审计」的既有约束冲突，
收益仅是「少一层中间件」，不划算。

**改动 1 · 抽出共用分发核心**（`synapse-web/src/routes/msc4512_proxy.rs:90`）

| 位置 | 改动 |
|---|---|
| `:90-98` | 新增 `enum ProxyClaim { NotClaimed, Refused(Response), Forwarded { scheme, target } }` |
| `:104-135` | 新增 `claim_proxy(state, path) -> ProxyClaim`：只判定、**不消费**请求；`NotClaimed` 时调用方仍持有原请求 |
| `:137-183` | 新增 `forward_claimed()`：认领之后才读体、鉴权、转发（原 fallback 的后半段整体搬入） |
| `:117` | 门控前移到「零分配前缀比较」：注册期已把 `proxy_prefix` 限制在 `ALLOWED_PROXY_PREFIXES`（当前只有 `rtc/livekit`）内，故 `remainder` 不匹配它们时**不可能**有服务认领，直接退回，热路径不必触碰代理路由缓存 |
| `:186` | 新增 `msc4512_prefix_probe`：`NotClaimed` 交 `next.run()`，其余直接返回，即「命中即接管，未命中零影响」 |
| `:196` | `msc4512_proxy_fallback` 退化成三行：`NotClaimed => unrecognized()` —— 仍是全局 fallback 的 404 语义 |

**为什么是「判定 / 消费」两段而不是 `Result<Response, Request<Body>>`**：后者的 `Err` 变体是
`Request<Body>`（240 字节），`clippy::result_large_err` 在 `-D warnings` 下直接判编译失败；照 clippy 的建议
装箱，又会在**最热**的放行路径（每条非 AS 请求都要走一次判定）上多一次分配。两段式让「未认领」只需
返回一个枚举、原请求原地不动。另：`claim_proxy` 收 `path: &str` 而非 `&Request<Body>`，因为
`axum::body::Body` 是 `!Sync` 的，`&Request` 一旦跨越 `resolve_proxy_target(...).await` 就把整个 future
变成 `!Send`，`Handler` / 中间件都编译不过（本次实测踩到，非推测）。

**改动 2 · 装配层**（`synapse-web/src/routes/assembly.rs:366`）

- 新增 import `use super::msc4512_proxy::msc4512_prefix_probe;`（`assembly.rs:1`）；
- 把探针注册为**最内层**中间件（`.layer()` 链的第一条 = 最内层），即排在所有既有门禁之后、路由之前 ——
  这样审计、限流、CSRF、影封、CORS 对 AS 转发路径的观感与改动前完全一致，唯一变化是「谁来处理」；
- WEB-04 的请求流向注释同步补上 `client_audit → msc4512_prefix_probe → routes`（`assembly.rs:354`）。

**为什么最内层而非最外层**：探针若在外层，`client_audit`/限流/CSRF 就都看不到被 AS 接管的请求，
等于给 AS 路径开了一条绕过门禁的旁路；最内层则让「转发目标选择」成为路由的一部分，其余行为零漂移。

**认证不重复**（本节「风险注意事项」第 1 条）：探针与 fallback 共用同一条 `dispatch_to_proxy` ——
client 面仍是 `extract_token` + `token_auth.validate_token` 后注入 `X-Matrix-User-Identifier`，
federation 面仍是 `authenticate_federation_request`，没有任何一条鉴权被提前或做两遍。

**测试**（`tests/integration/api_msc4512_proxy_tests.rs`，就地扩写，不新建文件）

| 用例 | 断言 |
|---|---|
| `appservice_claiming_rtc_livekit_shadows_the_static_handler`（`:278`） | 注册 `proxy_prefix = rtc/livekit` 的 AS 后，`POST /_matrix/client/v1/rtc/livekit/get_token` 返回 AS 的 `200 {"jwt":"as-issued"}`；stub AS 恰好收到 **1** 次、路径原样、且带 `X-Matrix-User-Identifier` = 注册用户 |
| `unclaimed_rtc_livekit_still_reaches_the_static_handler`（`:311`） | 无人认领时同一路径仍落到内置 handler（非成员 ⇒ `403 M_FORBIDDEN`），即探针**未**改变既有行为 |

请求体由 `livekit_body()`（`:146`）给全四个字段，内置 handler 才能走到底、以「非成员 403」暴露身份；
否则 400/422 会把「请求根本没到 handler」和「到了但参数不全」混为一谈。

**变异自证**：注释掉 `assembly.rs:366` 的那层 `.layer(...)` 后，第一条用例变红，实际状态码 **403**
（内置 handler 的 `M_FORBIDDEN`，非成员），stub AS 收到 0 次请求；恢复后转绿。注意与本节「验证方式」
预估的 **400** 不同 —— 那是 `livekit_body()` 字段齐全、绕过参数校验后才暴露出来的下一道门，语义上更严格。

**验证**

```text
cargo test --test integration --features="test-utils privacy-ext voice-extended voip-tracking beacons server-notifications" api_msc4512_proxy_tests
→ 10 passed（含本节 2 条新用例）
```

**未纳入本次改动（保持边界）**

1. 不裁剪静态路由（方案 (b)），理由见「落点判定」；`/rtc/transports` 也不在 `rtc/livekit` 前缀之下，
   探针不会碰它，§1.5 的口径不受影响。
2. 探针**不**改写 AS 返回体（本节「风险注意事项」第 2 条）：转发仍是逐字节回传。
3. MSC4512 仍由 `experimental.msc4512_enabled` 门控；未开启时探针第一行即退回，静态路由行为与改动前逐位一致
   （由既有 `msc4512_disabled_by_default_returns_unrecognized` 与 `enabled_but_unclaimed_prefix_returns_unrecognized` 继续锁定）。

---

### 1.5 RTC-DISCOVERY-01 · `/rtc/transports` 未按上游口径返回

**状态：已修复（2026-12-12，P2）—— 实施记录见本节末尾。**

**优先级：P3（载荷层面不一致，老客户端会静默丢字段）**

#### 上游依据（源码取证）

`synapse/rest/client/matrixrtc.py`：

| 端点 | 上游行为 |
|---|---|
| `GET /_matrix/client/v1/rtc/transports` | 返回 `{"transports": <配置条目逐字>}` —— 不裁剪、不改写，`livekit_service_url` 也在内 |
| `GET /_matrix/client/unstable/org.matrix.msc4143/rtc/transports` | 返回 **`{"rtc_transports": [...]}`**（空时为 `{}`），且**仅**在 `experimental_features.msc4143_enabled` 为真时注册 |
| 两者 | 均 `allow_guest=True` |

#### 本地现状（2026-12-12 修复前）

> 以下是修复前的取证结论，保留以说明「为什么这是缺陷」；修复后的实际状态见本节末尾的
> `#### 实施记录`，两者不可混读。

- `synapse-web/src/routes/handlers/rtc_transports.rs:107`：两条路径共用同一 handler，恒发
  `{"transports": ...}`；`:64` 只发 `type` + `url` 两个字段。
- `assembly.rs:219`：unstable 路径**无条件注册**（无 `msc4143_enabled` 开关）。

#### 差距影响

1. 只认 `livekit_service_url` 的老客户端拿不到地址（上游会给）。
2. 按上游 unstable 契约读 `rtc_transports` 的客户端拿到空 ⇒ 视作「无 transport」。
3. 本仓把实验端点常开；上游可用开关关闭，属可观测的攻击面差异（虽小）。

#### 建议优化

1. stable：返回配置条目**逐字**（保留 `livekit_service_url`、`m.livekit` 等全部字段）。
2. unstable：按上游用 `rtc_transports` 键（不要给两条路径塞同一个信封键）。
3. unstable 路由挂到 `experimental_features.msc4143_enabled` 开关下；本仓作为稳定能力卖点时，
   至少要在 `ROUTE_CONTRACT.md` 写明「本仓常开」是**有意差异**。
4. MSC4403 ICE server 条目属**本地扩展**（上游 `matrix_rtc` 不下发 ICE），继续只走 `transports` 数组，
   并在文档里标注为扩展，避免被误当成上游契约。

#### 验证方式

```bash
cargo nextest run -p synapse-web --lib -E 'test(/rtc_transports/)'
```

新增两条断言：stable 键为 `transports` 且含 `livekit_service_url`；unstable 键为 `rtc_transports`。

#### 风险注意事项

- 改键名会影响已按本仓当前实现写死的调用方与 `docs/openapi/route-table.json`；本仓尚未对外承诺该契约，
  成本主要在快照更新。
- **不要**为兼容而在 unstable 里同时发两个键 —— 那会把上游契约和本地扩展混在一起，后续无法判断谁在读哪个。

#### 实施记录（2026-12-12，P2）

**上游取证（复核行号）**

| 事实 | 上游位置 |
|---|---|
| stable 恒返回 `{"transports": self._transports}` | `synapse/rest/client/matrixrtc.py:52` |
| unstable 返回 `{"rtc_transports": ...}`，**列表为空时返回 `{}`** | `synapse/rest/client/matrixrtc.py:75-78` |
| unstable servlet 仅在 `experimental_features.msc4143_enabled` 为真时注册 | `synapse/rest/client/matrixrtc.py:164-165` |
| 该开关默认 `False` | `synapse/config/experimental.py:318` |
| `matrix_rtc.transports` 是 `list[dict[str, Any]]`，只校验 `type`/`url`/`livekit_service_url`，其余键不透传也不存在 | `synapse/config/matrixrtc.py` |

**改动 1 · 门禁配置**（`synapse-common/src/config/experimental.rs`）

新增 `msc4143_enabled: bool`，`#[serde(default)]` ⇒ 默认 `false`，与上游一致；手写 `Default` 与
`clone_preserves_values` 测试字面量同步。

**改动 2 · 下发层**（`synapse-web/src/routes/handlers/rtc_transports.rs`）

| 位置 | 改动 |
|---|---|
| `sfu_entry` | 由「固定 `type` + `url`」改为按**客户端可见字段**重建条目：`type` 恒出、`url` 非空才出、`livekit_service_url` 非空才出 |
| `collect_inputs` | 原 handler 内装配逻辑抽出，携带 `livekit_service_url`（此前在 `LivekitTransport` 里没有该字段） |
| `stable_body` | 恒 `{"transports": [...]}` |
| `unstable_body` | `{"rtc_transports": [...]}`，**空数组时为 `{}`**（逐字对齐上游，不发 `transports` 兼容键） |
| `unstable_enabled` | 开关为假 ⇒ `404 M_UNRECOGNIZED` |
| `get_rtc_transports` | stable：**不受**开关影响 |
| `get_rtc_transports_unstable` | 先过门禁，再复用同一份装配 |

不变式由 I-1..I-4 扩到 I-5/I-6：**I-5** `livekit_service_url` 原样下发；**I-6** SFU 条目只含
`type`/`url`/`livekit_service_url` 三个键。

**为什么不是「配置字典整体透传」**：上游把管理员写的 dict 原样发出去；本仓把
`livekit_api_key` / `livekit_api_secret` / `livekit_api_url` 放在 transport 条目里（本地签发 JWT 用），
上游配置模型**没有**这几个键。若照搬「原样透传」，等于把服务端秘密发给任意已登录用户。
故取「已知客户端字段逐字 + 未知键/秘密字段不透传」，并用键集合断言（I-6）锁住。

**改动 3 · 路由**（`synapse-web/src/routes/assembly.rs`）

unstable 路径改指 `get_rtc_transports_unstable`，两条路径不再共用 handler。门控沿用既有先例
（`msc4388_rendezvous.rs:88`）：路由表是静态单表，不引入配置维度，改为常注册 + handler 内 404。

**契约与快照**

```text
python3 scripts/contract/gen_route_handlers.py            → ROUTE_HANDLERS.json 1 行变化（unstable 的 handler 名）
python3 scripts/contract/gen_derived_routes.py --check    → OK（997 行）
python3 scripts/contract/gates.py fast                    → 8 项全绿
python3 scripts/ci/check_doc_metrics.py                   → RS_LINES 565223 → 565433（快照已同步）
```

`ROUTE_CONTRACT.md` 重新生成后派生部分无 diff（995 routes / 45 categories）：本次只换 handler 名与载荷，
未增删路径；人工附录新增 `A.13` 记录本节的 wire format 与门控差异（附录在重生成时被保留，已用
`gen_contract_doc.py` 二次执行验证幂等）。`route-table*.json` 与 `ledger_export/*.json` 不含 handler 名，无需改动。

**测试**

```text
cargo nextest run -p synapse-common --lib -E 'test(/experimental/)'                              → 7 passed
cargo nextest run -p synapse-web --lib -E 'test(/rtc_transports/)'                               → 15 passed
TEST_ISOLATED_SCHEMAS=1 cargo nextest run --test integration --features="test-utils privacy-ext \
  voice-extended voip-tracking beacons server-notifications" -E 'test(/rtc_transports_tests/)'   → 3 passed
```

新增用例：`i5_livekit_service_url_is_forwarded`、`deprecated_only_transport_omits_url_key`
（只配旧字段时**不**补空 `url`）、`i6_sfu_entry_carries_only_client_visible_keys`（断言键集合恰为
`["livekit_service_url","type","url"]`）、`stable_body_uses_transports_key`、
`unstable_body_uses_rtc_transports_key`、`unstable_body_empty_is_empty_object`、
`unstable_gate_disabled_is_404_unrecognized`；集成侧
`test_unstable_transports_uses_rtc_key_when_enabled`（开关开 ⇒ 200 + `rtc_transports`，且无 `transports` 键）。

**变异自证**

三处变异均使对应用例变红，恢复后转绿：`stable_body` 的键改回 `rtc_transports`（打红
`stable_body_uses_transports_key`）；删除 `sfu_entry` 里的 `livekit_service_url` 分支（打红 I-5 与 I-6）；
`unstable_enabled` 恒 `Ok`（打红 `unstable_gate_disabled_is_404_unrecognized`）。

**与上游的可观测差异（有意保留，已记录）**

1. **未认证 + 开关关闭**：上游「路由不存在」⇒ 404；本仓常注册 ⇒ 鉴权 extractor 先执行，得 401。
   差异只在「开关关闭且未认证」这一格，且本仓不因开关变化而改变鉴权行为。
2. **`allow_guest=True` 无差异**：本仓 `AuthenticatedUser` 不拒 guest token，语义已等价，未改。
3. ICE server 条目（MSC4403）仍是**本地扩展**（上游 `matrix_rtc` 不下发 ICE），只走 `transports` 数组；
   上游若只配 `matrix_rtc`、不配 coturn，本仓会多一条 `org.matrix.msc4403.ice-server-transport`。
   该扩展需在 `ROUTE_CONTRACT.md` 的 `rtc/transports` 条目里继续按「本地扩展」标注。

**未纳入本次改动**：§1.4（AS 代理遮蔽 `rtc/livekit`）是独立问题，留待后续排期；`livekit/get_token`
的载荷不变。

**兼容性**：本仓尚未对外承诺 unstable 契约，改键名成本主要在快照（已完成）；stable 路径只**增加**
`livekit_service_url` 一个键，不删不改既有 `type`/`url`。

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

#### 实施记录（2026-12-12，P2）

**上游源码取证补充**（本地判断的直接依据，`/private/tmp/synapse-upstream`，`release-v1.167`）：

- `/context` 的 404 只在**一个**条件下发生：`synapse/handlers/room.py` 里判
  `event.internal_metadata.outlier and type == m.room.member and state_key == user`
  才抛 *"No context is available for this event"*（404）；其余非成员一律 403。
- `/forget` 只允许 membership ∈ `{None, LEAVE, BAN}`；`INVITE` 走 `400`
  （`synapse/handlers/room_member.py` 的 forget 分支）。

**实测结论（先测后改，未预设返回码）**

| 用例（`tests/integration/api_room_access_semantics_tests.rs`） | 实测返回码 | 与上游 | 处置 |
|---|---|---|---|
| `:159` 拒绝邀请后 `GET /rooms/{id}/state` | `403 M_FORBIDDEN` | 一致 | 只加测试 |
| `:197` 撤回 knock 后 `GET /rooms/{id}/members` | `403` | 一致 | 只加测试 |
| `:265` `GET /rooms/{id}/context/{本人 membership eventId}` | `403` | **不一致**（上游 404） | 不改代码，见下 |
| `:290` 服务器不在房间 + pending invite 时 `POST /rooms/{id}/forget` | `200`（改前） | **不一致**（上游 400） | **改代码** |

**唯一需要改代码的一项：forget 放行了 pending invite**

`synapse-services/src/room/membership/actions.rs:481-497` 原允许项是
`"ban" | "leave" | "invite" | "forget"`。`invite` 在此分支被 forget 掉之后，
`room_memberships` 的 invite 投影消失，客户端既无法接受也无法拒绝这条邀请（上游 #20501 的动机）。
改为：

- `"ban" | "leave" | "forget"` 仍允许（重复调用幂等，BIZ-03 不变）；
- `"invite"` → `400` *"Cannot forget a room with a pending invite. Reject the invitation first."*；
- `_` 分支仍以 `400` 拒绝 knock 等未知状态，未放宽。

`leave_and_forget`（`:509`，`/leave` 带 `forget: true`）**不变**：它由 join 态进入，
与「服务器不在房间 + pending invite」不是同一场景。

**`/context` 为什么保留 403 而不对齐成 404**

本地没有 outlier 概念：`get_event_context` 先过 `ensure_room_member_strict_ctx`，
非 `join` 一律 403，请求根本到不了「事件是否存在」那一步。要复现上游的 404，需要
在 `events` 或 handler 层引入 outlier 语义（schema 级改动），超出本节「补测试」的范围。
两者的可观测效果一致（都不返回任何上下文、都不返回 500），仅状态码字面不同，
属**已知差异**而非缺陷。用例断言本地实测值 `403`，并在文件头 `:12-13` 与用例 `:255-263`
的注释里如实写明「上游 404 / 本地 403」及理由，避免后续维护者误以为已对齐。

**测试造数的两个坑（已写入用例注释，避免后来者重踩）**

1. `createRoom` 的 `preset` 本地只认 `private_chat` / `trusted_private_chat` / `public_chat`；
   传 `"private"` 会 `400 Invalid preset value`。用例取 `private_chat`，
   使 `rooms.is_public = false`，从而 `get_room_members` 的「公开房间」放行分支不生效。
2. 拒绝邀请 / 撤回 knock 必须走 `POST /rooms/{id}/leave`（membership 服务允许从
   `invite` / `knock` 自我 leave），**不能**用 `PUT .../state/m.room.member/{user}` ——
   那条路径被 state 写入门禁拦成 403 *"You must be a member of this room to send state events"*，
   会让用例在「还没测到读取语义」时就失败。

**环境坑：`TEST_DB_TEMPLATE_SCHEMA=public`**

本机 shell 导出的 `TEST_DB_TEMPLATE_SCHEMA=public` 会让夹具把**空的** `public` schema
当作模板克隆，新建 schema 里 0 张表，所有 DB 集成测试以
`relation "users" does not exist` 假失败（连既有的 `test_forget_room_matches_synapse_semantics`
也一起红）。必须 unset 后运行，夹具会回落到复用 `test_template_v2_c8726048fdf821d9`（259 表）。

**验证**

```bash
env -u TEST_DB_TEMPLATE_SCHEMA cargo nextest run --profile ci --all-features --test integration \
  -E 'test(/room_access_semantics/)' --test-threads 1
# Summary: 4 tests run: 4 passed, 1874 skipped

env -u TEST_DB_TEMPLATE_SCHEMA cargo nextest run --profile ci --all-features \
  -E 'test(/forget/)' --test-threads 1
# Summary: 5 tests run: 5 passed
```

回归覆盖 `test_forget_member_invite` / `_leave` / `_joined_no_effect` /
`test_forget_room_matches_synapse_semantics`（均为存储层直调，不受本次策略改动影响）。

**顺带修正的失效注释**

`tests/integration/room_service_tests_migrated.rs:969-972`
（`test_forget_room_matches_synapse_semantics` 的 doc）原只写「join 状态必须拒绝」，
补一句「上游 #20501 起 pending `invite` 也必须拒绝」，并指向本节新增用例，避免两条
口径相反的注释同时存在。

**未纳入本次改动（保持边界）**

1. `/context` 的 404 语义未实现（理由见上，需 outlier 支持）。
2. `/initialSync`（#20500 同条 release note 里也提到）未单独加用例：它与 `/state` 共用同一个门禁
   （`synapse-web/src/routes/handlers/room/management/metadata.rs:66` 的 `ensure_room_view_access`，
   且在 `:64` 先用 `not_found` 挡住不存在的房间），`/state` 的用例已覆盖该分支。
3. 路由层未新增任何错误映射：另 3 条用例实测已正确，按本节「零风险」原则不动代码。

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

#### 实施记录（2026-12-12，P3）

**上游依据**：#20487（v1.166.0rc1）——*滑动同步与 `/keys/changes` 在用户「被邀请后加入」时不把该用户报进
`device_lists.changed`*。上游是在**读取侧**（`synapse/handlers/device.py` 的 `get_user_ids_changed`）用
`m.room.member` 的成员增量补齐「请求者已加入房间里新 join/invite/knock 的用户」。

**实测结论（先测后改，两段分开下结论）**

| 场景 | 实测 | 原因 |
|---|---|---|
| A、B 都在本机，A 邀请 B 后 B 接受 | **已绿**（不需要改） | 本地 2026-11-21 的 **P2-3** 已在 `synapse-services/src/room/membership/actions.rs:239-257` 的 `join_room` 里给加入者补写一行 `device_lists_stream`（`record_device_list_change(user_id, None, "changed")`），`/sync` 的共享房间过滤随即把它带出来 |
| B 在**另一台服务器**，经联邦 `send_join` 加入 | **红**（`changed = []`） | 联邦入站 `send_join` / `send_join_v2` 自己 `add_member`，**不经过** `join_room`，所以 P2-3 的补写点被绕开 |

即：计划里那句「本地 `device_lists.changed` 的触发条件是否覆盖 invite→join **未取证**」现在的答案是
**本地加入已覆盖、联邦加入未覆盖**。第二条才是 #20487 的真实形态（A 是本机成员，B 是远端成员）。

**改动**（`synapse-web/src/routes/federation/membership/join.rs`）

| 位置 | 改动 |
|---|---|
| `:212`、`:366` | `send_join`（v1）与 `send_join_v2` 的 `add_member(...)` 之后再补一行 `record_joiner_device_list_change(&ctx, &room_id, <加入者>)` |
| `:416-437` | 新增 helper `record_joiner_device_list_change`：调 `ctx.account_device_list_service.record_device_list_change(user_id, None, "changed")`，失败只记 `error` 日志、不让 join 失败（成员行此时已提交） |

**为什么选「写侧」而不是照抄上游的「读侧」**

本仓有三个读面共用 `device_lists_stream`：`/sync`（`sync_helpers::changed_device_lists_since`）、
滑动同步（同一 helper，见 `sliding_sync_service/extensions.rs` 的 e2ee 扩展）、`/keys/changes`
（`account_device_list_service::get_changed_user_ids`）。照抄读侧要给这三条通道各接一个「事件流位点」参数
（滑动同步的 `since_pos` 与 `/sync` 的 token 编码并不相同），而写侧补一行就被三者共同看见，
且与既有 P2-3 完全同构——**同一类事实只有一处写法**。

`stream_writers` 约束：本改动与 P2-3 处于同一约束面——都在「处理该成员事件的实例」上写
`device_lists`。若部署把 `events` 与 `device_lists` 拆到不同实例，P2-3 与本次改动会同样受影响，
本次没有引入新的约束面。

**测试**（新增 `tests/integration/api_sync_device_lists_changed_tests.rs`，293 行，3 条用例）

| 用例 | 断言 | 实测 |
|---|---|---|
| `sync_device_lists_changed_includes_user_who_joins_after_invite` | 本地用户 alice 邀请 bob、bob 接受后，alice 的 `device_lists.changed` 含 bob，且不含 alice 自己 | 改前已 PASS（P2-3 覆盖，用作回归锁） |
| `sync_device_lists_changed_includes_remote_user_joining_via_federation` | 远端 `@remote_joiner:localhost` 经 `PUT /_matrix/federation/v2/send_join/...` 加入后，alice 的 `device_lists.changed` 含该用户 | **改前 FAIL**（`changed = []`）→ 改后 PASS |
| `sync_device_lists_changed_ignores_users_without_shared_rooms` | `since` 之后注册、但与 alice 无共享房间的用户不得出现在 `changed` | 改前后均 PASS（反例护栏，防「补成员增量」退化成全量返回） |

**未纳入本次改动（保持边界）**

1. **invite / knock 阶段不补报**：上游读侧把「新 invite、新 knock」也并入 `changed`；本地只在 `join`
   补写。理由是本地 `device_lists.changed` 的语义被三条读面复用，凭空为「还没加入」的用户写
   `changed` 行会让 `/keys/changes` 对所有本机用户报一次无关变更；而加密房间真正需要对方密钥的时刻是
   `join`（`invite` 事件本身不加密、也不能读时间线）。
2. **`/keys/changes` 未单独加测试**：它读的是同一张 `device_lists_stream`（全局、不按房间过滤），
   新写的行落在 `from..to` 窗口内即可见——这是代码路径推导，本次没有为它补端到端用例。
3. **滑动同步未改代码**：与 `/sync` 共用 `changed_device_lists_since`，写侧补齐后自动生效。

**门禁**：`env -u TEST_DB_TEMPLATE_SCHEMA bash scripts/quality/preflight.sh --slow` 全绿；
新增 3 条集成用例与既有 `send_join` 相关 3 条用例全部 PASS。`join.rs` 481 → 507 行（未触 600 行硬上限，
且不在 `scripts/ci/file_size_baseline` 中）。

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

#### 实施记录（2026-12-12，P3）

**上游依据**：#20458（v1.167.0rc1）——*appservices could stay down indefinitely if a failed send had
already started a recoverer for one of them before the scheduler started*。上游的 `_Recoverer` 是**独立对象**，
失败时会自行起一个延迟任务并留下「已激活」状态；若它在调度循环启动前就激活，`_schedule` 随后会认为该 AS
「已在恢复中」而不再重排，AS 于是永久停机。

**结论：本仓构造不出该时序（不是「已修」，是「不存在」）**，依据是恢复器的所有权与读写位置：

| 事实 | 证据 |
|---|---|
| 恢复器不是独立任务/对象，只是调度器上的字段 | `synapse-services/src/application_service/scheduler.rs:125`（`recoverers: Mutex<HashMap<String, Recoverer>>`），初值 `scheduler/construct.rs:69` |
| 唯一写入口在调度器自己的 tick 里 | `scheduler/tick.rs:135`（`Err` 分支的 `recoverer_record_failure`）；全仓无其它调用点 |
| 每 tick 都会重新判一次是否可投递 | `scheduler/tick.rs:69`（`if !self.is_recoverer_ready(...) { continue }`） |
| 判定只看时间，没有「已激活/已排程」布尔位 | `scheduler/failure.rs:167` 的 `is_recoverer_ready` = `r.is_ready()`，而 `Recoverer::is_ready` 只比较 `Instant` |

⇒ 调度器实例不存在时恢复器也不存在；即使失败记录写在 `start()`（`scheduler/construct.rs:85-129`）之前，
它落在调度器实例上，之后每个 tick 都会重新判时间，最迟 `RECOVERY_MAX_BACKOFF_MS` 后必然被重新调度。

**为什么不按计划第 2、3 步「加启动顺序保证 + 加竞态单测」**

计划第 2 步的前提是「恢复器在调度器之前可能就绪」，实测不成立（见上表），加 `OnceCell`/`Notify` 属于
给不存在的缺陷加机制。第 3 步「调度器未启动时恢复器被触发」在本仓**没有可写出的构造方式**：
`recoverer_record_failure` 是 `pub(super)`，且只能从 tick 里调用，测试无法在调度器之外触发它。

**新增单测**（`synapse-services/src/application_service/scheduler/tests.rs:204-241`
`test_recoverer_state_cannot_park_appservice_forever`）：钉住可观测的那一半不变量——退避封顶
`RECOVERY_MAX_BACKOFF_MS`、窗口过后**无条件**就绪（不依赖任何外部「解封」事件）、成功一次即回到初始退避。
这条用例能反向证伪的改动是「引入粘滞位」或「去掉封顶」，两者都会让上游那种永久停机成为可能。

**未纳入本次改动（保持边界）**

1. **未加调度器实例级的「先失败后 `start()`」端到端用例**：需要 wiremock + 真库 + 真实等待退避窗口，
   而 `tests/integration/room_service_tests_migrated.rs` 已 6150 行（触发 `check_file_size_ratchet.py`
   的 600 行硬上限且未登记基线，不能继续加行）；单开新文件只为一个无法反向证伪的场景复制整套夹具，
   收益不抵成本。计划里「已实测不可构造」的结论本身已写进上面的证据表。
2. **未改启动顺序/关闭路径**：没有代码改动，`CancellationToken` 优雅关闭面不受影响。

**门禁**：`env -u TEST_DB_TEMPLATE_SCHEMA bash scripts/quality/preflight.sh --slow` 全绿；
`scheduler::tests` 4 条（含新增 1 条）全部 PASS。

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

#### 实施记录（2026-12-12，P3）

**落点判定（先定面，再动手）**

| 要求 | 落在哪 | 依据 |
|---|---|---|
| ① sender 进懒加载成员 | **经典 `/sync`** | 本仓唯一真实的懒加载实现在经典 `/sync`（`response.rs:240` 的 `enabled: lazy_load_members` → `lazy_load.rs` 的 `apply_lazy_load_members`）；本地 sliding sync 的 `sticky_events` 扩展是 MSC4508 通用格式，不做成员懒加载（`m.room.member:*` 直接返回全量成员），没有可放行的白名单 |
| ② per-room `limit` | **经典 `/sync`，恒定按上游缺省 100** | 本地 `/sync` 没有 MSC4354 扩展的请求契约（`sticky_events` 是每房间内联数组，不是扩展），因此没有客户端 `limit` 可读 ⇒ 按上游缺省值截断，详见下 |

**① 的实现口径：只放行白名单，不额外补一条成员事件**

懒加载形态下，`state` 的输入本来就是**整份当前成员表**（`data_fetch.rs:183-187`
`get_state_events_by_type_batch(room_ids, "m.room.member")`），随后由白名单（`required_members`）
过滤。置顶事件不骑 timeline，作者不会被「timeline 发送者」这条规则带出来 ⇒ 白名单会把他挡掉。
所以上游那句「sender 进懒加载成员」在本仓的等价实现就是**把 sender 塞进白名单**，
无需再单独拼一条成员事件（那样反而会和输入里的同一条重复）。这与上游把 sender 并进
`timeline_membership` 是同一件事。

**改动清单**

| 文件 | 改动 |
|---|---|
| `synapse-services/src/sync_service/sticky_inject.rs` | 47 行 → 约 150 行：新增 `MAX_STICKY_EVENTS_PER_ROOM = 100`（`:27`）、`RoomSticky { events, senders }`、`load_for_sync(service, user_id, room_ids, include_senders)`（`:45`，一次预取、`events.truncate(...)`（`:70`）按房间截断、fail-open）、`sender_user_ids`（批量 `get_events_map` 取 sender，按房间去重）、`insert_sticky_events`（`:132`）；删除 `inject_room_sticky_events` |
| `synapse-services/src/sync_service/lazy_load.rs` | `apply_lazy_load_members(request, sticky_senders)`（`:235`）；纯函数改名 `apply_lazy_load_members_with_sticky_senders`（`:329`，第 8 参 `sticky_senders`），非重建分支把 sender 并入 `required_members`（`:390`）；`apply_lazy_load_members_with_cache` 降为 `#[cfg(test)]` 薄封装（`:291`），22 处单测调用点零改动 |
| `synapse-services/src/sync_service/response.rs` | 一次预取 `load_for_sync(...)`（`:143`）取代原 `get_sticky_event_rooms` + 逐房二次查询；注入改 `insert_sticky_events`（`:275`）；删除已无调用者的 `get_sticky_event_rooms`。**行数 838 → 827**（`scripts/ci/file_size_baseline` 的基线 838 是硬上限，只许减不许增） |

**为什么 `limit` 是「按房间 100」而不是读客户端参数**

上游 #20376 把 MSC4354 扩展的 `limit` 变成按房间生效（缺省 100、硬上限 100，
`MAX_EVENTS_PER_ROOM_IN_SLIDING_SYNC`）。本仓 `/sync` 从没有这个扩展的请求契约，
凭空加一个旋钮等于发明协议；按上游**缺省即硬上限**截断，既满足「每房间有界」，
又与上游在不带 `limit` 时的行为逐字一致。该边界写在 `sticky_inject.rs:22-27` 的常量文档里。

**测试**（`tests/integration/api_sync_sticky_lazy_load_tests.rs`，新文件，避开
`room_service_tests_migrated.rs` 6150 行 / 600 行棘轮）

1. `lazy_load_members_include_the_sender_of_a_sticky_event`：真 `RoomService` 建房 → 邀人 → 入房 →
   该作者发消息 → 房主初始同步拿 `since` → 写入**房级**置顶行（owner key = 裸 origin，
   `get_rooms_with_is_sticky_events` 的可见集合）→ 房主再发一条制造增量窗口 →
   带 `lazy_load_members` filter 的**增量**同步。形态是关键：增量 `state` 是 delta（本就不含该成员）、
   timeline 未裁剪（`limited=false` ⇒ 走白名单分支而非「重建形态」）、该作者在窗口内既没发消息也没改成员
   ⇒ **只有放行白名单才能看到作者**。断言 `state.events` 含该作者的 `m.room.member`，
   且同条件不带 filter 时不含（对照）。
2. `sticky_events_are_capped_per_room`：一个房间写 101 个不同 `event_type` 的房级置顶行
   （`DISTINCT ON (event_type)` 会全部留下），断言 `/sync` 的 `sticky_events.len() == 100`。

**变异自证**（两条都实测变红后再复原）：把 `:390` 的循环改成 `.iter().take(0)` ⇒ 用例 1 在
`state.events` 的主断言处（测试文件 `:276-279`）失败；把 `:70` 的 `truncate(MAX_STICKY_EVENTS_PER_ROOM)`
改成 `truncate(101)` ⇒ 用例 2 的 `sticky.len() == 100` 断言失败。

**门禁**：`env -u TEST_DB_TEMPLATE_SCHEMA bash scripts/quality/preflight.sh --slow` 全绿；
`cargo nextest` 的 `sync_service` 49 条 + 新增 2 条全 PASS；`check_doc_metrics.py` 与
`doc_credibility_guard_tests` 20 条全 PASS（指标已同步到 `TESTING.md`、对比文档、`project_rules.md`）。

**保持边界（未做）**

1. **未给本地 sliding sync 加 sticky 懒加载白名单**：它的 `m.room.member:*` 本来就返回全量成员，
   sender 天然在内，不存在要补的缺口。
2. **未新增 MSC4354 扩展的 `limit` 请求参数**：本地 `/sync` 没有该扩展契约（见上），
   加参数属于新增协议面，不在本项范围。

---

## 3. 本地天然免疫项（无需行动，建议在对比文档中登记）

| 上游条目 | 上游的问题 | 本地为何免疫（附证据） |
|---|---|---|
| **#20382** server ACL 缓存内存 | 为非 glob 的 `*` / `*suffix` 条目**预编译正则**，缓存吃内存 | `synapse-federation/src/server_acl.rs:115` 用**手写字节级 `glob_match`**，无正则对象 |
| **#20545** 联邦 Authorization 签名体 | 签名体与实际发送体可能不一致 | `synapse-federation/src/client.rs:440` 用 `canonical_federation_request_bytes` 对**同一份 body** 签名 |
| **#20560** 联邦端口校验 | 端口需 1–5 位 ASCII 数字 ≤ 65535 | `client/requests.rs:20-25` 走 `parse_host_port` + `validate_federation_destination`，后者用 `ALLOWED_FEDERATION_PORTS`（443/8448）白名单；`port=0` 被白名单拒绝。有离线测试 `resolve_server_rejects_non_federation_port_without_network`（`client/tests.rs:720`）。**注意本仓比上游更严**：上游只要求端口是 1–5 位数字且 ≤65535（几乎所有合法端口都放行），本仓只放行 443/8448，因此 `example.com:1234` 这类经 `.well-known` 委派到自定义端口的合法联邦目标会被拒——属**有意收紧还是过度收紧，需产品确认** |
| **#20477** notary 缺 `minimum_valid_until_ts` 被拒 | Pydantic v2 迁移引入的回归 | `synapse-web/src/routes/federation/keys.rs:104-130` 用 `Value` 宽松解析，该字段**非必填** |
| **#20426** SQLite < 3.40 弃用 | 启动时实校验版本 | 本地**不依赖 SQLite**（`Cargo.toml` 中 sqlite 相关依赖数 = 0，Postgres only） |
| **#20548** `Retry-After` 暴露给跨域 | 被限流时浏览器读不到 | `synapse-web/src/middleware/cors.rs` 的 `Access-Control-Expose-Headers` **已含** `retry-after`，且有守卫测试 `exposed_headers_cover_every_header_the_server_writes` |
| **#20556** `state_groups_state` 可空 event_id | 为未来版本预留写空值 | 本地**无 `state_groups_state` 表**（全局搜索零命中），不存在该可空列 |

---

## 4. 不适用项（本地未实现对应特性 / 技术栈不同）

| 上游条目 | 本地状态 | 处理 |
|---|---|---|
| **#20493** MSC2228 自毁事件过期 | ✅ 已实现（IMP-01，`config/self_destruct.rs` + 存储/服务接线） | 见 §5 IMP-01 |
| **#20282** 联邦媒体 multipart 分块下载 | 未取证本地是否有该路径 | 若本地联邦媒体下载不依赖 multipart，则不适用 |
| **#20429** 媒体下载失败留空文件 | 本地 `media_service` 有独立实现 | 建议单独核查（不属本文范围） |
| **#20495** PG18 `device_lists_changes_in_room` 统计 | 本地表名为 `device_lists_changes`（无 `_in_room` 变体） | 若未来升 PG18 需评估统计抖动 |
| **#20558** 禁止本地用户开 E2EE | 本地无该配置项 | 上游标注为 undocumented option；本地按需 |
| **#20508/#20576** Rust 侧改进 | 本地本就是纯 Rust，无 PyO3 边界 | 不适用 |
| **#20513** 降低跑单测的内存占用 | 上游 Python 测试基建项，与运行时无关 | 不适用 |
| **#19997/#19998** Rust 数据库池基础 | 本地用 `sqlx::PgPool` | 不适用 |

---

## 5. 已决策实施项（全部要求实现）

> **决策记录（2026-12-12）**：用户明确要求 **阅后即焚、MSC4195 LiveKit 直连、MSC4536 profile query、MSC4388 限流/TTL** 全部**真实完整实现**。
> 因此本节从「需产品决策」升级为「实施项」。原 `DEC-03` 把 MSC4536 与 MSC4388 合并为一条，但二者实施上无耦合（一个新增路由、一个只改配置），故拆成 **IMP-03 / IMP-04** 独立推进，合计 **4 项**。
>
> **路由影响不等**：IMP-02（4 条）、IMP-03（1 条）**新增路由字面量 ⇒ 必须走契约链**；IMP-01 走**事件字段**（`m.self_destruct`）、IMP-04 只改**已有端点**的内部实现 ⇒ **二者不新增路由**。

### 实施项总览

> **状态（2026-12-15）**：下表 4 项全部已实现并关闭，不再作为待办。

| 编号 | 主题 | 现状基数 | 净新增工作量 | 优先级 | 是否改路由 |
|---|---|---|---|---|---|
| **IMP-01** | 阅后即焚（MSC2228 语义 + 本地 burn_after_read 融合） | 2900 行 + 7 张表 | 中（含 schema 变更） | **P1** | **否**（事件字段，非路由） |
| **IMP-02** | MSC4195 LiveKit 直连 | 仅 MSC4143 `rtc/transports` | 大（含 JWT 签发 + 联邦端点） | **P1** | 是（4 条） |
| **IMP-03** | MSC4536 profile query | 无 | 小 | P2 | 是（1 条） |
| **IMP-04** | MSC4388 限流 + 可配 TTL + auth 响应 | 已有实现，缺三项 | 小 | P2 | 否（仅内部改动） |

---

### IMP-01 · 阅后即焚：完整实现方案

**优先级：P1**

#### 5.1.1 关键认知：本地**已有**一套，但它与 MSC2228 语义不同

这是本项最容易走错的地方。桌面核查结论：

**本地现有实现**（2900 行，`synapse-storage/src/burn_after_read/`）：

| 维度 | 本地 `burn_after_read` |
|---|---|
| 触发主体 | **每用户 × 每房间**的设置行（`burn_after_read_settings`：`user_id`/`room_id`/`is_enabled`/`burn_after_ms`） |
| 过期粒度 | **每用户视角**——`burn_after_read_pending` 按 `(user_id, room_id, event_id)` 记账（`:2352`） |
| 生效方式 | 写入 pending 行 → 后台任务到期 → **删除/redact** |
| 传输形态 | **vendor 前缀**：`/_matrix/vendor/v1/rooms/{room_id}/burn[/pending\|/track\|/{event_id}]`（6 条，`derived_route_table_always.inc.rs:2919-2959`） |
| 特性开关 | Cargo feature `burn-after-read` |

**MSC2228 的语义**（上游实现的那套）：

| 维度 | MSC2228 |
|---|---|
| 触发主体 | **事件自身**携带 `m.self_destruct`（`{ "expiry_ts": <ms>, "destroy_after_ms"?: n }`） |
| 过期粒度 | **事件级、全局**——到期后该事件对所有人生效地消失，与谁读过无关 |
| 生效方式 | 调度器扫描全库到期事件 → redact |
| 传输形态 | 标准事件 content 字段，无专用路由 |

**⇒ 二者不是同一功能的两种写法，而是两种不同的能力。** 要做到「真实完整实现阅后即焚」，合理目标是：

```
主路径：MSC2228 事件级自毁（跨客户端、跨服务器可互操作）
         +
保留：本地 burn_after_read 作为「按用户/按房间的阅后即焚策略」
       （两者共存，不互相替代）
```

**不建议**把本地 vendor 接口改名为 MSC2228——它们的记账模型不同（per-user vs per-event），强行合并会破坏已有的 7 张表与 586 行 DB 测试。

#### 5.1.2 上游依据与本次要补的关键缺陷

- **MSC2228**（自毁事件）：事件 content 带 `m.self_destruct`，到期后由**服务端**执行 redaction。
- **#20493**（v1.167.0rc1，Bugfix，**这是本项必须复刻的教训**）：
  > *Fix a long-standing bug where an event purged (e.g. by message retention) before its MSC2228 expiry time would prevent all subsequent self-destructing events from being expired.*

  含义：调度器如果**按「最早未过期事件」取游标**，一条被 retention 提前删掉的行会让游标永久卡死 ⇒ **后续所有自毁事件都不再过期**。
  本地若照搬「取最早的到期行」这种写法，会**重蹈同一个 bug**。

#### 5.1.3 需要新增/变更的数据模型

现有 7 张表**全部保留**，另加一张 MSC2228 专用表（不要复用 `burn_after_read_pending`——它的主键是 `(user_id, room_id, event_id)`，装不下事件级语义）：

```sql
-- migrations/00000000_unified_schema_v12.sql（追加，基线是单文件，改它必须同步
-- EXPECTED_BASELINE_FINGERPRINT；新列/新表一律用可空或带默认值，避免阻塞存量部署）

CREATE TABLE IF NOT EXISTS event_self_destruct (
    event_id        TEXT PRIMARY KEY,
    room_id         TEXT NOT NULL,
    expiry_ts       BIGINT NOT NULL,           -- 到期时刻（ms）
    created_ts      BIGINT NOT NULL,
    is_done         BOOLEAN NOT NULL DEFAULT FALSE,
    -- #20493 的防线：事件被 retention/redaction 提前删除时标记，避免游标卡死
    vanished_ts     BIGINT,
    retry_count     INTEGER NOT NULL DEFAULT 0,
    next_retry_ts   BIGINT NOT NULL DEFAULT 0,
    last_error      TEXT
);

-- 扫描必须走这个索引：Q-a 取到期行，Q-b 取「已消失但未完成」的行
CREATE INDEX IF NOT EXISTS idx_event_self_destruct_due
    ON event_self_destruct (expiry_ts)
    WHERE is_done = FALSE AND vanished_ts IS NULL;

CREATE INDEX IF NOT EXISTS idx_event_self_destruct_vanished
    ON event_self_destruct (vanished_ts)
    WHERE is_done = FALSE AND vanished_ts IS NOT NULL;
```

> **为什么 `vanished_ts` 是必须的**：这是 #20493 的根因。事件被 retention 删掉后，调度器执行 redaction 会失败（事件不存在）；若把这行留在 `expiry_ts` 索引里反复重试，就会拖住整个扫描。正确做法是**探测到事件已不存在时置 `vanished_ts`、移出主索引、标记 `is_done = TRUE`**，并**继续处理下一批**。

#### 5.1.4 写入侧：解析与校验 `m.self_destruct`

新增到事件发送路径（**在认证与事件构造之间**，避免把非法值写进 DAG）：

| 校验项 | 规则 | 错误 |
|---|---|---|
| 存在性 | content 含 `m.self_destruct` 才处理 | — |
| 类型 | 必须是 object | `M_BAD_JSON` |
| `expiry_ts` | 必填，`i64`，**必须 > now** | `M_BAD_JSON` |
| `expiry_ts` 上限 | ≤ now + `max_self_destruct_ms`（建议默认 30 天） | `M_BAD_JSON` |
| `destroy_after_ms` | 可选，若存在须 1 ≤ n ≤ `max_self_destruct_ms` | `M_BAD_JSON` |
| 权限 | 有 `m.self_destruct` 的事件**不得**带 `state_key` | `M_FORBIDDEN` |

> 最后一条很关键：MSC2228 只适用于**消息事件**。允许 state 事件自带自毁会导致房间状态被静默删除，破坏状态解析。

写入成功后，**在同一事务内**插入 `event_self_destruct` 行——否则会出现「事件已落库但不会被过期」的静默漏洞。

#### 5.1.5 过期执行器

复用仓库既有后台任务范式（`CancellationToken` + `tokio::select! { biased; ... }`）：

```rust
// 每 tick（建议 5s，可配）:
//   Q-a: SELECT event_id FROM event_self_destruct
//        WHERE is_done = FALSE AND vanished_ts IS NULL
//          AND expiry_ts <= $now AND next_retry_ts <= $now
//        ORDER BY expiry_ts ASC, event_id ASC   -- ← 决胜键必需（本地有 ts_order 守卫）
//        LIMIT $batch
//   对每条：redact；成功 → is_done = TRUE
//           事件不存在 → vanished_ts = now, is_done = TRUE   ← #20493
//           失败 → retry_count += 1, next_retry_ts = 指数退避
//                 超过 max_retry → 进死信（复用 burn_after_read 的 dead_letter 模式）
```

**必须注意的两点**：

1. `ORDER BY` **必须带决胜键**（`event_id`）。本地有 `check_ts_order_tiebreak.py` 守卫，裸 `ORDER BY expiry_ts` 会直接红（当前工作区里 `push/retry.rs:95` 就是这种违规）。
2. 提前探测事件是否存在，**不要依赖 redact 的报错来区分**「不存在」与「DB 抖动」——两者都可能是 `sqlx::Error`，混为一谈就会退化成 #20493。

#### 5.1.6 与 retention 的交互（#20493 的完整答案）

`retention.lifecycle_cleanup_enabled: true` 已在本地开启（`homeserver.yaml:412`）。retention 删事件时**必须同时**把 `event_self_destruct` 对应行置 `vanished_ts`：

- 方案 A（推荐）：retention 的删除 SQL 里加 `UPDATE event_self_destruct SET vanished_ts = $now, is_done = TRUE WHERE event_id = ANY($deleted)`。
- 方案 B（兜底）：执行器探测到 `events` 里不存在时自行标记（`§5.1.5` 已包含）。**两者都做**，A 是主路径，B 防遗漏。

#### 5.1.7 保留本地 burn_after_read

- **6 条 vendor 路由保持不变**（不改名、不废弃）。
- `burn()` 的语义**不动**：仍是「按用户/房间策略，读后 n 秒销毁」。
- 新增的 MSC2228 走**事件自带的 `expiry_ts`**，两套并存：一条消息可同时受两者影响（谁先到谁生效，实现上以更早的为准即可）。

#### 5.1.8 涉及模块

| 文件 | 改动 |
|---|---|
| `migrations/00000000_unified_schema_v12.sql` | 新表 + 2 索引（**同步 `EXPECTED_BASELINE_FINGERPRINT`**） |
| `synapse-common/src/config/` | 新增 `self_destruct` 配置段（`enabled`/`max_self_destruct_ms`/`sweep_interval_secs`/`batch_size`/`max_retry`） |
| `synapse-storage/src/event/self_destruct.rs`（新） | 写入/扫描/标记三组查询 |
| `synapse-services/src/event/self_destruct_service.rs`（新） | 校验 + 调度器 |
| `synapse-services/src/room/messaging/` | 发送路径接入校验与落表（同事务） |
| `src/tasks/mod.rs` 或 worker | 注册后台执行器 |
| `synapse-storage/src/pruning.rs` | retention 删除时同步标记 |

**路由**：MSC2228 **不新增路由**（是事件字段）⇒ **不触碰契约链**。这是本项相对另两项的优势。

#### 5.1.9 实施步骤

1. 加配置段与校验函数（纯逻辑，先写单测）。
2. 加表与索引，跑迁移校验；同步基线指纹。
3. 写入路径接入：构造事件时校验 → 落库同事务插行。
4. 实现扫描执行器（含 `vanished_ts` 分支）。
5. retention 侧同步标记。
6. 端到端测试。

#### 5.1.10 验证方式

| 层 | 用例 |
|---|---|
| 单测 | `expiry_ts` 缺失/过去/超上限 → 各自错误码；state 事件带自毁 → `M_FORBIDDEN` |
| DB 测试 | 写入后 `event_self_destruct` 有行且与事件同事务 |
| **回归（#20493 本体）** | 造 3 条自毁事件 → **主动删除中间那条**（模拟 retention）→ 断言另外 2 条**仍能正常过期**（不卡死） |
| 集成 | 发一条 `expiry_ts = now+2s` → 等到期 → `GET /rooms/{id}/event/{eid}` 得 404 或 redacted |

```bash
TEST_DATABASE_URL="postgresql://synapse:$(bash scripts/lib/db_credentials.sh password)@localhost:5432/synapse_test" \
  SQLX_OFFLINE=true cargo nextest run -p synapse-storage --lib --all-features -E 'test(/self_destruct/)'
```

#### 5.1.11 风险

- **基线指纹**：修改单文件基线必须同步 `EXPECTED_BASELINE_FINGERPRINT`，否则 `test_get_missing_events` 同类守卫会红。
- **`ts_order` 守卫**：所有新 `ORDER BY *_ts` 必须带决胜键。
- **retention 交互**是本项最大风险点——若只做执行器侧的探测（方案 B）而不改 retention（方案 A），在 retention 大批量删除时会有短暂窗口内反复重试。
- 客户端兼容：不认识 `m.self_destruct` 的客户端会正常显示，只是到期后消息消失（符合预期，但**用户可能困惑**，建议客户端有 UI 提示）。

#### 实施记录（2026-12-12，P1）

**落点**（按计划 §5.1.8 的模块表逐项对齐，只有服务层文件名与计划不同——见下方第 2 条）：

| 层 | 文件:行 | 内容 |
|---|---|---|
| 配置 | `synapse-common/src/config/self_destruct.rs` | `SelfDestructConfig { enabled, max_self_destruct_ms, sweep_interval_secs, batch_size, max_retry }` + `Default`（默认开启、上限 30 天、5s 扫描、批 100、重试 5） |
| 配置接入 | `synapse-common/src/config/mod.rs:48-49,111-112,232` | 模块、re-export、`Config.self_destruct` 字段 |
| schema | `migrations/00000000_unified_schema_v12.sql:6473-6491` | 表 + 两条部分索引，列与计划 §5.1.3 **完全一致**（含 `next_retry_ts NOT NULL DEFAULT 0`） |
| 基线指纹 | `tests/unit/test_isolation_unification_tests.rs:392` | `afedb3ad73964c25`（290644 字节；`f6f0ff539` 落盘后按实测收口） |
| storage | `synapse-storage/src/event/self_destruct.rs` | `schedule`(:32) / `fetch_due`(:61) / `mark_done`(:89) / `mark_vanished`(:107) / `record_failure`(:126) / `is_live_event`(:151) / `mark_vanished_for_room`(:165) / `mark_vanished_for_events`(:190) |
| 校验 | `synapse-services/src/event/self_destruct.rs:69` | `validate_content`，逐条对应 §5.1.4 的规则表 |
| 执行器 | 同上 `:136` `sweep_due`、`:214` `run_sweeper` | tick 由 `sweep_interval_secs` 决定（`tokio::time::interval`，不用「扫完再 `sleep`」以免撞 `check_sleep_ratchet.py` 的 PROD 棘轮，且周期不随扫描耗时漂移），`tokio::select!` 监听 `broadcast::Receiver<()>` 停机 |
| 写入接入（消息） | `synapse-services/src/room/messaging/messages.rs:221` | `schedule_declared(&mut tx, …)` 在 `tx.commit()` 前 |
| 写入接入（HTTP 校验） | `synapse-web/.../events/timeline.rs:256`、`.../state/write.rs:64,168,281,356` | 见下方第 3、6 条 |
| 清理侧联动 | `synapse-storage/src/retention.rs:294`、`room/lifecycle.rs:72`、`room/admin.rs:101` | 见下方第 5 条 |
| 后台注册 | `src/server/startup_tasks.rs:280`、`src/server/mod.rs:153` | 与其它全局维护任务同一个 `run_global_maintenance` 开关 |
| 集成测试 | `tests/integration/api_self_destruct_tests.rs` | 6 个用例 |

**与计划不一致或需要说明的地方**：

1. **服务层文件名为 `synapse-services/src/event/self_destruct.rs`**，不是计划 §5.1.8 写的 `self_destruct_service.rs`。仓库 `synapse-services/src/event/` 下既有模块（`redaction`、`relations`）都不带 `_service` 后缀，本文件跟随该目录既有命名。已更新 `synapse-services/src/event/mod.rs` 的 `pub mod` 与 re-export。

2. **§5.1.3 的注释与 `is_done` 语义有一处计划自身的前后矛盾，已按"两支分离"实现**：§5.1.3 的说明文字写「探测到事件已不存在时置 `vanished_ts`、**标记 `is_done = TRUE`**」，但同节 schema 与 §5.1.5 的伪代码只写 `vanished_ts = now`。实现取后者并让两支都离开到期索引（索引谓词 `is_done = FALSE AND vanished_ts IS NULL`），这样「已抹除」与「按 §5.1.6 方案 A/B 收口」可以分别计数（`SweepReport.redacted` / `vanished`），也避免把 `is_done` 变成"两种完全不同的终态"共用的一个布尔。`event_self_destruct` 的 `last_error` 仍只由失败路径写入。

3. **策略校验放在 HTTP 层、机制放在服务层**（计划 §5.1.4 只说"事件发送路径"）。`validate_content` 需要 `&SelfDestructConfig`，而 `MessagingService`/`RoomService` 的构造点分别是 13 处/8 处；把配置塞进服务层会把一个纯策略判断扩散成大面积构造改动。因此：`timeline.rs:256`（消息）、`state/write.rs:64,168,281,356`（三条状态写入入口）做「开关 / 上限 / state 禁用」的策略判断，服务层 `messages.rs:221` 只做**无策略**的解析 + 同事务登记。代价是：非 HTTP 的内部写事件路径不做策略校验——但这些路径本来也不会带 `m.self_destruct`（应用服务/AI 回复的 content 由服务端构造）。

4. **`destroy_after_ms` 只做范围校验（1 ≤ n ≤ max），不改写 `expiry_ts`**。MSC2228 原文只给了字段形态、没有给出「`destroy_after_ms` 与 `expiry_ts` 同时存在时谁优先」的权威定义，而计划 §5.1.4 把 `expiry_ts` 定为必填。自行发明"以 `destroy_after_ms` 覆盖 `expiry_ts`"的语义会让本地行为与未来上游实现分叉，故按"声明即校验，`expiry_ts` 权威"实现，并在 `validate_content` 就地注释。单测 `destroy_after_ms_is_range_checked` 覆盖浮动/字符串/0/负数。

5. **#20493 做了 A + B 两条防线**，且 A 覆盖三条删除路径：
   - `retention.delete_local_messages_before` 改成 `DELETE … RETURNING event_id` + `mark_vanished_for_events`（`retention.rs:294`）；
   - `delete_room`（`lifecycle.rs:72`）与 admin 空房清理（`admin.rs:101`）调 `mark_vanished_for_room`；
   - sweeper（`self_destruct.rs:154`）对每条到期事件先 `is_live_event` 探测，为假则 `mark_vanished` —— 兜住"其它删除路径"（联邦拒绝、管理端单条删除等）。
   `redact_event_content` 在事件不存在时返回 `Ok(())`（`synapse-storage/src/event/redaction.rs`），所以 **B 的探测不能省**：不探测就会把"事件早就没了"误记成"抹除成功"。

6. **状态事件的四条写入入口全部守住**。routes 表里 `PUT /state/{eventType}`（空 state_key）与 `PUT /state/{eventType}/{stateKey}` 是两个独立 handler，`POST` 是第三个，`put_power_levels` 复用空 key 分支。只堵一个，客户端换个动词就能把房间状态写成到期自毁；`state_events_cannot_declare_self_destruct` 逐条断言三种入口都 403。

7. **`timeline.rs` 的校验点放在 `ensure_message_write_access` 之后、`schedule_delayed_event_if_requested` 之前**：MSC4140 延迟投递会把事件暂存到 `scheduled_events` 再后台投递，若校验在其后，非法 `expiry_ts` 会先落进延迟表。

8. **与本地 burn_after_read 的关系**：两套机制**完全并存**、互不读写对方的状态。§5.1.7 说「谁先到谁生效，实现上以更早的为准即可」——这一点由两个机制自身满足（自毁走 `event_self_destruct`，读后销毁走 `burn_after_read_pending`，任一方到达即 redact，另一方随后发现事件已抹除会各自收口），**不需要**跨表比较时间戳。刻意没有做「合并成一张表/一个执行器」，理由见 §5.1.1。

9. **抹除方式复用既有唯一收口点 `redact_event_content(&event_id, &room_id, None)`**（`synapse-services/src/room/messaging/events/queries.rs:301` → `synapse-storage/src/event/redaction.rs:108`）：`content` 按房间版本规则裁剪、`is_redacted = TRUE`、`redacted_by = NULL`。**不产生 `m.room.redaction` 事件、不广播**——MSC2228 的自毁是服务端本地行为，不是用户发起的撤回。

10. **门禁把三处写法钉死了**（不是设计选择，是既有棘轮）：①`run_sweeper` 用 `tokio::time::interval` 而不是「扫完 `sleep` 一轮」，否则 `check_sleep_ratchet.py` 的 PROD 桶 25 → 26 直接红 —— 顺带好处是周期不随一轮扫描耗时漂移；②新增 8 条静态查询必须同步 `docs/audit/SQLX_STATICIZATION_PLAN_2026-09-23.md` 的 `SQLX_CACHE_ENTRIES`（1451 → 1459，该块由 `check_plan_numbers_fresh.sh` 对照 `.sqlx` 实算条数）；③抹除/调度新增的 SQL 一律用 `query!`/`query_as!` 静态宏（`BASELINE_STATIC` 只许不降），测试内则故意用运行时 `sqlx::query` —— `cargo sqlx prepare` 不编译 test target，写成宏会让离线编译以"缓存缺失"报错。

**变异自证**（都确认转红后还原）：

| 变异 | 期望转红的用例 | 结果 |
|---|---|---|
| `sweep_due` 的 `Ok(true) => {}` 改成 `Ok(_) => {}`（不再区分"事件已不存在"） | `vanished_event_does_not_block_the_rest`（`(scanned,redacted,vanished)` 从 `(3,2,1)` 变 `(3,3,0)`） | 红 |
| 删掉 `retention.rs:294` 的 `mark_vanished_for_events` | `retention_cleanup_marks_schedule_vanished`（`vanished_ts` 为空） | 红 |
| 删掉 `state/write.rs:168`（带 state_key 的 PUT）的校验 | `state_events_cannot_declare_self_destruct`（`PUT with-key` 得 200） | 红 |
| `timeline.rs` 把 `&ctx.config.self_destruct` 换成 `&Default::default()` | `disabled_server_rejects_self_destruct_instead_of_ignoring_it`（得 200） | 红 |

**为满足文件行数棘轮做的压缩**：`messages.rs`（814 行即 HEAD 上限）、`retention.rs`（941）、`room/admin.rs`（975）都是"已封顶零增长"文件，新增逻辑靠压缩同文件既有注释（DB-03-a、D-103/D-100、`delete_local_messages_before` docstring）腾出空间，未删任何既有说明的事实内容。

**验证命令**（本地无 `nextest` 时用 `cargo test`）：
```bash
TEST_DATABASE_URL="postgresql://synapse:$(bash scripts/lib/db_credentials.sh password)@localhost:5432/synapse_test" \
  SQLX_OFFLINE=true cargo test --test integration --features="test-utils privacy-ext voice-extended voip-tracking beacons server-notifications" \
  api_self_destruct_tests
```

---

### IMP-02 · MSC4195 LiveKit 直连：完整实现方案

**优先级：P1**

#### 5.2.0 先厘清：三种通话路径与「TURN 的两个层面」

> 本节是对「MSC4195 补齐后能否删掉 coturn」这个问题的完整回答。**结论不能用一个「是/否」给**，
> 因为本地同时存在三种媒体路径，它们的 TURN 归属不同。

**A · 传统 1:1 VoIP**（`m.call.invite` / `m.call.answer` / `m.call.candidates`）

- 媒体终点是**另一个客户端**（P2P）。ICE 打洞失败时必须靠 TURN 中继。
- TURN 凭证由 Synapse 的 `/voip/turnServer` 用 `voip.turn_shared_secret` 签发 → **必须是 coturn**。
- 本地已配置：`docker/config/homeserver.yaml:458-472`（`turn_uris` + `turn_shared_secret` + `stun_uris`）。
- **只有旧客户端才走这条路。**

**B · Element Call + LiveKit SFU**（MSC4143 发现 + MSC4195 取 token）

- 媒体终点是**一个公网可达的 SFU**。SFU 本身就是中继点 ⇒ 常规网络下 **不需要任何 TURN**。
- 客户端用 `host` / `srflx` candidate 直连 SFU；UDP 不通时用 **TCP 7881** 兜底。
- 只有**对称 NAT / 完全封锁 UDP** 的严格网络才需要 TURN 中继，且由 **LiveKit 内建 TURN**（`rtc.turn`）提供，
  **与 Synapse 无关，也不经 coturn**。
- 本地：**已实现**（IMP-02，MSC4195 `get_token` / 联邦转发 / stable 宣告 / SFU 成员摘除均已落地）。

**C · 本地当前实际形态（缺口所在）**

本地 `synapse-web/src/routes/handlers/rtc_transports.rs:49-56` 只返回：

```json
{ "transports": [ { "type": "org.matrix.msc4403.ice-server-transport",
                    "ice_servers": [ /* 全部来自 voip 配置 */ ] } ] }
```

即 **MSC4143 发现端点只回 coturn 的 ICE server，没有 `livekit` transport**。源码注释写的是
*"so clients can use them for MatrixRTC calls even without a dedicated SFU"* —— 也就是说本地当前的
MatrixRTC 假设是「用 coturn 打洞」，而不是「连 SFU」。

##### ⇒ 两个层面必须分开设计

| 层面 | 内容 | 归属 | 补齐 MSC4195 后 |
|---|---|---|---|
| **层面 1 · Synapse 的 TURN 配置** | `voip.turn_uris` / `turn_shared_secret`，服务于 `/voip/turnServer` | 只服务路径 A | **仍要保留**，除非确认客户端不再发 1:1 通话 |
| **层面 2 · NAT 穿透的中继** | 打洞失败后谁转发媒体 | A 归 coturn；B 归 LiveKit 内建 TURN | B 的部分**不需要 coturn**，但需要 LiveKit 侧配置 |

##### ⚠️ 本地存在一个「删 coturn 就整体失效」的耦合陷阱

`rtc_transports.rs:22-24`：

```rust
if !voip_service.is_enabled() {
    return Ok(Json(json!({ "transports": [] })));   // ← 直接返回空
}
```

即 **`rtc/transports` 的返回内容完全依赖 `voip` 是否启用**。若按上游指南「Element Call 场景删掉
`turn_uris` + `turn_shared_secret`」，在本仓会导致：

```
voip 未启用 → rtc/transports 返回 { "transports": [] }
            → 客户端连 livekit transport 都拿不到（即使 MSC4195 已实现）
```

**这是本项最容易踩的坑**：上游能「删 coturn 只留 livekit transports」，是因为它的
`matrix_rtc.transports` 是**独立配置源**，不依赖 `voip` 段；而本仓目前把它绑在了 `voip` 上。

##### 因此 IMP-02 的设计要求（对 §5.2.3 / §5.2.4 的补充约束）

1. **`rtc/transports` 必须改成「多源组装」**：先取 `matrix_rtc.transports`（livekit 条目），
   再按需追加 `voip` 的 ICE server 条目，**任一源为空都不影响另一源**。
   当前的单一 `voip` 依赖必须解除 —— **具体改法与不变式见 [§5.2.7.0](#5270-展开解耦的具体做法已核实代码现状)**。
2. **`voip` 段允许为空**：`turn_uris` / `turn_shared_secret` 缺失时 `voip` 视为「不提供 ICE server」，
   而不是让整个 `rtc/transports` 返回空数组。
3. **`matrix_rtc.transports` 是独立配置键**（对齐上游），`type` 的**稳定值**是 `m.livekit`
   （必填 `url`）；`livekit` 是上游 v1.165 起**弃用**的旧值，本仓仍需接受（**§1.3**）。
   SFU 地址字段优先用 `url`；`livekit_service_url` 自 1.161 起弃用，**仅供 `type: livekit` 作回退**。
4. **MSC4143 稳定性开关**：上游的 `experimental_features.msc4143_enabled` **只门控 unstable 路由**
   （`/_matrix/client/unstable/org.matrix.msc4143/rtc/transports`，源码取证 `synapse/rest/client/matrixrtc.py`），
   稳定端点和 `matrix_rtc` 配置段都不受它控制。本仓两条路径都常开、也没有该开关，
   属**有意差异**（§1.5），需在 `ROUTE_CONTRACT.md` 写明。

##### 配置示例（对齐本仓，非照抄上游）

```yaml
# homeserver.yaml —— 补齐 MSC4195 后的推荐形态

# 层面 1：保留 coturn 以支持旧客户端的 1:1 通话。
# 若确认客户端只用 Element Call，可以整体注释掉本段（见下面的约束 2）。
voip:
  turn_uris:
    - "turn:${TURN_HOST:-matrix.test}:${TURN_PORT:-3478}?transport=udp"
    - "turn:${TURN_HOST:-matrix.test}:${TURN_PORT:-3478}?transport=tcp"
  turn_shared_secret: "${TURN_SHARED_SECRET:-}"
  stun_uris:
    - "stun:${TURN_HOST:-matrix.test}:${TURN_PORT:-3478}"

# 层面 2（SFU 路径）：新建，与 voip 解耦
matrix_rtc:
  advertise_msc4195_stable: false
  transports:
    - type: livekit
      url: "wss://livekit.example.com"          # SFU 的 WebSocket URL
      livekit_api_key: "${LIVEKIT_API_KEY:-}"   # 成对出现；有 key 才签发 token
      livekit_api_secret: "${LIVEKIT_API_SECRET:-}"
      livekit_api_url: ""                       # 可选，默认由 url 推导
```

```yaml
# livekit.yaml —— SFU 侧（不属于本仓配置面，仅作部署参考）
rtc:
  tcp_port: 7881              # UDP 不通时的兜底
  port_range_start: 50100
  port_range_end: 50200
  use_external_ip: true       # 用 STUN 发现公网 IP，同时提供 host + srflx candidate

  # 仅严格网络（对称 NAT / 全封 UDP）才开内建 TURN。
  # ⚠️ 若同时运行 coturn，两边 relay 端口范围必须错开：
  #    coturn 用 49152-49200（或其既有配置），LiveKit 用 52200-52299。
  # turn:
  #   enabled: true
  #   udp_port: 3478
  #   relay_range_start: 52200
  #   relay_range_end: 52299
```

> **端口错开这条不是可选建议**：coturn 与 LiveKit 内建 TURN 同时监听 relay 端口时，
> 后启动的一方会绑定失败（或部分端口静默不可用），表现为「某些用户能连、某些不能」——
> 极难排查。两个 range **必须**互不重叠。

---

#### 5.2.1 规范要点（已取证）

**端点**（上游共 **6 条**；源码取证：`synapse/rest/client/matrixrtc.py` 的 `_get_token_route` /
`_delegate_delayed_leave_route` + `synapse/federation/transport/server/federation.py`）：

| 端点 | 方法 | 认证 |
|---|---|---|
| `/_matrix/client/v1/rtc/livekit/get_token` | POST | 用户 token（`allow_guest=True`） |
| `/_matrix/client/unstable/io.element.msc4195/rtc/livekit/get_token` | POST | 同上 |
| `/_matrix/client/v1/rtc/livekit/delegate_delayed_leave` | POST | 同上 |
| `/_matrix/client/unstable/io.element.msc4195/rtc/livekit/delegate_delayed_leave` | POST | 同上 |
| `/_matrix/federation/v1/rtc/livekit/get_token` | POST | ServerSignatures |
| `/_matrix/federation/unstable/io.element.msc4195/rtc/livekit/get_token` | POST | ServerSignatures |

> **更正（此前本文写「4 条」并称 `delegate_delayed_leave` 上游也未做）**：上游**有**这两条
> `delegate_delayed_leave`，只是默认实现**恒返回 400 `M_INVALID_PARAM`**（理由同联邦端点：本机没有 SFU，
> 无「同 SFU 内延迟离开」可代理）。因此本仓若只做 4 条，客户端会拿到 **404 `M_UNRECOGNIZED`**，
> 而按上游会拿到 **400** —— 客户端对这两种错误的处理不同（后者被当作「服务器不支持延迟离开」）。
>
> 同理，上游的**联邦** `get_token` 默认实现里**没有**成员校验/ACL 校验，只有一句
> `raise no_local_sfu_error()`（400 `M_INVALID_PARAM`，`errcode` 文案见 §5.2.7.4）。

**客户端请求体**（ruma `client_api::rtc::livekit::get_token::Request` 已定型，可直接对齐）：

```json
{
  "url": "wss://livekit.example.com",   // SFU 的 WebSocket URL
  "room_id": "!abc:example.com",
  "slot_id": "the_id",                   // m.rtc.member 里的 slot id
  "member_id": "xyzABCDEF10123",         // 本人 m.rtc.member 的 member.id
  "server_name": "example.com"           // 可选：指向别的服务器的 SFU
}
```

**响应**：`{ "jwt": "<HS256 JWT>" }`

**JWT claims**（对齐 MSC4195 测试向量）：

```
iss = <livekit_api_key>
sub = participant identity
nbf = now
exp = now + 1h
video = { room, roomJoin: true, canPublish: true, canSubscribe: true,
          roomCreate: false, canUpdateOwnMetadata: false }
```

**关键派生规则**（**必须用 MSC 的测试向量验证**）：

- LiveKit room name = `unpadded_base64(sha256(canonical_json([room_id, slot_id])))`
- participant identity = `unpadded_base64(sha256(canonical_json([user_id, member_id])))`

#### 5.2.2 本地现状与差距

| 项 | 实施前 | 现在（源码取证） |
|---|---|---|
| MSC4143 `/_matrix/client/v1/rtc/transports` | ✅ 已有 | ✅ `assembly.rs:226` |
| MSC4143 unstable `org.matrix.msc4143/rtc/transports` | ✅ 已有 | ✅ `assembly.rs:219`（**无条件注册**，上游有 `msc4143_enabled` 门控，见 §1.5） |
| MSC4195 client `get_token` ×2 | ❌ **无** | ✅ `assembly.rs:238`/`:242` |
| MSC4195 `delegate_delayed_leave` ×2 | ❌ **无** | ✅ `assembly.rs:249`/`:253`（恒 400，与上游默认实现逐字对齐） |
| MSC4195 federation `get_token` ×2 | ❌ **无** | ✅ `federation/mod.rs:332`/`:336`（恒 400，同上） |
| 跨服务器转发（`server_name` ≠ 本机） | ❌ **无** | ✅ 转发到对端，502/403/400 映射与 unstable 回退（§5.2.7.4b） |
| `matrix_rtc.transports` 配置段 | ❌ **无** | ✅ 但**拒收 `m.livekit`**（§1.3） |
| JWT（HS256）签发能力 | ❌ 需新增 | ✅ `synapse_common::livekit_jwt` |
| `org.matrix.msc4195.stable` 宣告 | ❌ **无** | ✅ 双重门禁（与上游口径不同，见 §5.2.7.1） |

> 按 2026-12-12 实施后的真实状态重写；§5.2.0 的「现状」是**实施前快照**，只作设计背景保留，勿再当现状引用。

#### 5.2.3 配置设计

完整 YAML 示例见 [§5.2.0](#520-先厘清三种通话路径与turn-的两个层面)（含 `voip` 与 `matrix_rtc` 两段）。
此处只列**结构决策与校验规则**。

**键名与类型**（以上游为准，勿自创）：

| 键 | 说明 |
|---|---|
| `matrix_rtc.transports` | **列表**。上游自 1.161 起用此名（早期文档里的 `rtc_foci` 是 `.well-known` 侧的键名，不是配置键） |
| `transports[].type` | **`m.livekit`（稳定，v1.165 起）**；`livekit` 已弃用但仍须接受（见 §1.3）。上游**不枚举**该字段，原样下发 |
| `transports[].url` | SFU 的 WebSocket URL，如 `wss://livekit.example.com`。`m.livekit` **必填** |
| `transports[].livekit_service_url` | 上游已弃用（1.161 起）；**仅 `type: livekit` 可作 `url` 的回退**，`m.livekit` 不接受 |
| `matrix_rtc.advertise_msc4195_stable` | bool，默认 `false`。**仅在本机不自带端点（即 AS 代理）时才有意义** —— 上游内置端点模式下**恒宣告**该 feature flag |

**校验规则**：

> 上游只校验「`url` 是否存在」（**源码取证**：`synapse/config/matrixrtc.py` —— 上游从不自己签 token，
> 所以不关心 key/secret）。下列第 1–4 条是**本仓扩展**（因为本仓要签发），实现时务必在代码注释里
> 标注为本地约束，不要写成「上游要求」。

- `livekit_api_key` / `livekit_api_secret` **必须成对**出现
- 带 key 的 transport **必须**有 `url`（否则无法推出 token 的 `iss`）
- 两个签发 token 的 transport **不能共用同一个 `url`**
- 缺 key 的 transport 只做「宣告」，不签发 token
- **`matrix_rtc.transports` 与 `voip` 互不依赖**：任一为空都不得让 `rtc/transports` 整体返回空
  （见 §5.2.0 的耦合陷阱）

#### 5.2.4 端点行为

**客户端 `get_token`**（源码取证：`synapse/handlers/matrixrtc_livekit.py:119-225`）：

判定顺序（**上游真实顺序**）：

1. `server_name` 缺省或等于本机 ⇒ **立即 400**（`no_local_sfu_error()`，**先于**成员校验）；
2. `server_name` 语法非法 ⇒ 400 `M_INVALID_PARAM`；
3. 请求者未 join ⇒ 403；4. 目标服务器不在房间 ⇒ 403；
5. 转发：body 写入 `user_id`、**去掉 `server_name`**、超时 30s；
6. 错误中继：目的端 `403 M_FORBIDDEN` ⇒ 本机 403；`400 M_INVALID_PARAM` ⇒ 本机 400
   （文案 *"The destination homeserver rejected the specified `url`"*）；**其余一律 502**；
   响应缺 `jwt` 字符串 ⇒ 502；
7. 回退：**仅** `is_unknown_endpoint`（404 / `M_UNRECOGNIZED`）时改打 unstable，
   并把 `slot_id` 从 `m.call#room` 映射回 unstable 的 `m.call#ROOM`（`M_CALL_ROOM_SLOT_ID*`，
   上游 issue #20580 跟踪）。

本机 SFU 分支（上游**没有**，本仓自有）：`url` 必须匹配已配置且能签发的 focus，否则 400；
随后 `RoomService/CreateRoom`（Twirp，结果缓存 1 分钟）→ 签 JWT → `{ "jwt": ... }`。

> **本仓现状差异（仅本机分支，已记录）**：本机分支先判成员（403）再判 `url`（400），
> 因此 `{server_name: null}` + 非成员 会得到 **403**（上游 400）。远程分支（§5.2.7.4b）已按上游顺序：
> `server_name` 语法 400 → 成员 403 → 对端在房间 403 → 转发。

**联邦 `get_token`**（源码取证：`synapse/federation/transport/server/federation.py`）：

上游**默认实现只有一句** `raise no_local_sfu_error()` —— 即：

- **恒返回 400 `M_INVALID_PARAM`**，文案（逐字，`synapse/handlers/matrixrtc_livekit.py:51-57`）：
  *"The request `url` does not match a LiveKit SFU of this server"*。
  > **更正（2026-12-12，P3 源码取证）**：此前此处引的是
  > *"This server does not have a LiveKit SFU, or the requested `url` does not match one of its SFUs."*，
  > 该句在 release-v1.167 的源码与 CHANGES 中**均不存在**，是实现者凭语义自拟的版本。
  > 上游同一句话同时表示「本机无 SFU」与「`url` 不属于本机 SFU」，没有单独的「无 SFU」分支文案。
- **没有** ACL 校验、**没有**成员校验、**没有** `user_id` 归属校验、也**不**校验 `url` 是否已配置。

> **更正**：此前本文把「本机在房间 / `user_id` 属 origin 且已 join / ACL 允许 origin / `url` 必须匹配」
> 写成「联邦 get_token 的防御要点，缺一不可（上游要求）」。这四条在**上游默认实现里根本不存在** ——
> 它们只在「本机持有 SFU 并真的签发 token」时才成为必要条件（那时是 MSC4195 对签发方的要求，
> 不是上游 Synapse 的实现）。本仓默认无 SFU，照抄空壳即可；**实现时唯一要对齐的是错误码与文案**。

**限流**：上游联邦 servlet 走 `BaseFederationServlet` 的**通用联邦限流**（`RATELIMIT = True`），
并没有为 `get_token` 单独定义配额。此前本文的「每个 origin 5 次/秒，burst 20」**无出处，已删除**。
本仓应复用既有联邦限流器；若确需具体数值，须在实现处写明基线来源（例如沿用本仓 `federation` 分类的现有配额），
不要凭空给数。

#### 5.2.5 涉及模块

| 文件 | 改动 |
|---|---|
| `synapse-common/src/config/matrix_rtc.rs`（新） | `MatrixRtcConfig` + `RtcFocus` + 校验 |
| `synapse-services/src/rtc/livekit.rs`（新） | JWT 签发、room/identity 派生、CreateRoom |
| `synapse-services/src/rtc/mod.rs`（新） | 服务装配 |
| `synapse-web/src/routes/handlers/rtc_livekit.rs`（新） | 6 条路由共用 3 个 handler：client `get_token`、client `delegate_delayed_leave`、federation `get_token` |
| `synapse-web/src/routes/assembly.rs` | 路由注册 |
| `synapse-federation/src/client/endpoints.rs` | 联邦转发方法 |
| **路由契约链（7 处）** | 见 §5.2.6 |

#### 5.2.6 路由契约链（**本项最耗时**）

本项共 **6 条**路由字面量（client 4 条 + 联邦 2 条），全部已落地：client `get_token` ×2 见 5.2.7.3，
余下 client `delegate_delayed_leave` ×2 + federation `get_token` ×2 见 5.2.7.4。每加一条都必须同步：

> **计数更正（2026-12-12，P3）**：此处原写「共 7 条（client 6 + 联邦 1）」。按 release-v1.167 源码逐条点数，
> 实际是 **client 4 + 联邦 2 = 6 条**（`rest/client/matrixrtc.py` 的 `_get_token_route` /
> `_delegate_delayed_leave_route` 各注册 stable + unstable；`federation/transport/server/federation.py:917-941`
> 同样注册 stable + unstable 的 `get_token`）。原「联邦 1 条」漏了 unstable 联邦路径 —— 若只做 1 条，
> 只实现 unstable 的对端会拿到 404 而不是上游同款 400。

```
1. routes/** 的 #[route] 注解（两处：client + federation）
2. scripts/contract/extract_registered.py 重新生成
3. 3 张派生表：derived_route_table_always.inc.rs / _oidc.inc.rs / 第 3 张
4. 6 个 fixtures
5. 2 个 ledger 快照
6. ROUTE_CONTRACT.md
7. route-table.json + 文档计数
```

**只做一半是本仓最高频的既有红灯**。建议**单独一个 commit**，只做契约链同步，不混业务逻辑。

#### 5.2.7 实施步骤（分 5 个可独立验证的子步）

| 子步 | 内容 | 可验证点 |
|---|---|---|
| **5.2.7.0** ✅ | **解除 `rtc/transports` 对 `voip` 的单源依赖**（多源组装） | **已完成**（2026-12-12）：7 个单测 + 变异自证 |
| **5.2.7.1** ✅ | 配置结构 + 校验 + `/versions` 宣告（默认 false） | **已完成**（2026-12-12）：双重门禁 + 4 组合断言。**上游只在 `/versions` 宣告**（`config/matrixrtc.py:65-67`、`:124-126` 明写 "advertise ... in `/versions`"），well-known 侧无对应键，故本仓不注册 well-known 是正确的 |
| **5.2.7.2** ✅ | JWT 签发核心（room/identity 派生 + claims）| **已完成**（2026-12-12）：2 组规范向量逐字节通过 + 注入测试 |
| **5.2.7.3** ✅ | 客户端 2 条端点 + CreateRoom | **已完成**（2026-12-12）：2 条路由 + 契约链全量同步 + 补齐先前遗漏的集成测试编译 |
| **5.2.7.4** ✅ | 余下端点：client `delegate_delayed_leave` ×2 + federation `get_token` ×2（**计数已更正，见 §5.2.6**），**全部恒 400**（与上游默认实现逐字对齐，见 §5.2.4） | **已完成**（2026-12-12）：4 条路由的 400 断言 + 契约链全量同步；**不需要** ACL/成员防御用例（上游默认也没有） |
| **5.2.7.4b** ✅ | 跨服务器转发（`server_name` ≠ 本机） | **已完成**（2026-12-12，P4）：三条映射 + unstable 回退 + `slot_id` 映射，实施记录见 §5.2.7.4b |

> 强烈建议按此顺序，每步单独提交。
>
> **5.2.7.0 必须最先做**：它是本项的前置条件。当前 `rtc_transports.rs:22-24` 在 `voip` 未启用时
> 直接返回 `{ "transports": [] }`，于是「按上游建议删掉 coturn 配置」会让 Element Call 连
> livekit transport 都拿不到。不先解除这个耦合，后面所有端点都白做。
>
> **5.2.7.2 必须先过测试向量**——room name 与 identity 派生错一个字节，客户端就连不上 SFU，
> 且表现为「token 无效」难以定位。

##### 5.2.7.0 展开：解耦的具体做法（已核实代码现状）

**现状三处事实**（均在本地实测）：

1. `handlers/rtc_transports.rs:22-24` 在 `!voip_service.is_enabled()` 时**直接早退返回空数组**。
2. `VoipConfig::is_enabled()`（`synapse-common/src/config/voip.rs:71-73`）的定义是
   `!turn_uris.is_empty() || !stun_uris.is_empty()` —— 即**删掉 turn/stun 就等于「voip 未启用」**。
3. `RtcInfraService`（`synapse-services/src/rtc/infra.rs:43-45`）**只持有 `Arc<VoipConfig>`**，
   没有第二个配置来源。

**关键发现：外层的早退是冗余的。** `generate_turn_credentials`（`infra.rs:69-76`）内部已经做了两道守卫：

```rust
if !self.is_enabled() { return Err(bad_request("VoIP/TURN is not configured")); }
if self.config.turn_uris.is_empty() { return Err(bad_request("No TURN URIs configured")); }
```

所以 handler 里再判一次「整个服务是否启用」然后把**所有** transport 都清空，是过度反应——
它把「ICE server 源为空」错误地升级成了「整个 transports 列表为空」。

**改法（三步，均为小改动）**：

```
① RtcInfraService 增加第二个配置来源
   pub struct RtcInfraService {
       config: Arc<VoipConfig>,
       matrix_rtc: Arc<MatrixRtcConfig>,   // 新增
   }

② handler 改为「逐源收集」，不再有全局早退
   let mut transports = Vec::new();
   // 源 1：livekit（来自 matrix_rtc）
   for t in matrix_rtc.transports { transports.push(livekit_json(t)); }
   // 源 2：ICE server（来自 voip），内部自行判空
   if let Some(ice) = build_ice_servers(&voip, &user_id) { transports.push(ice); }
   Ok(Json(json!({ "transports": transports })))

③ 删除 rtc_transports.rs:22-24 的早退分支
```

**注意 `voip` 段的必填占位符**：`docker/config/homeserver.yaml:468` 写的是
`${TURN_SHARED_SECRET:?TURN_SHARED_SECRET is required}`，即**不提供就启动失败**。
解耦之后若运维只想跑 Element Call，必须把这个占位符改为可空：

```yaml
voip:
  # 不提供 coturn 时整段可注释；这里改成默认空，避免「不配 TURN 就起不来」
  turn_shared_secret: "${TURN_SHARED_SECRET:-}"
```

> 但**不要**在同一步里就把 `voip` 段整体注释掉。5.2.7.0 的目标是「两源互不依赖」，
> 而不是「删掉 coturn」。删 coturn 是部署决策，等 MSC4195 全链路验证通过后再单独做。

**三条不变式**（写进测试，防止回归）：

| 不变式 | 断言 |
|---|---|
| I-1 | `matrix_rtc.transports` 为空 **不**影响 `voip` 的 ICE server 下发 |
| I-2 | `voip` 为空（`turn_uris`/`stun_uris` 都空）**不**影响 `matrix_rtc` 的 livekit transport 下发 |
| I-3 | 两者都空 ⇒ `transports: []`（空数组，而非错误） |

###### 实施记录（2026-12-12，分支 `feat/upstream-align-imp02-decouple`）

**已完成。** 实际改动与上面「改法」的差异只有一处：`RtcInfraService` 的
**两个**配置来源封装为 `new_with_matrix_rtc(voip, matrix_rtc)`，同时保留原有的
`new(voip)`（内部 `matrix_rtc` 取默认值）以避免改动既有 4 个测试的构造点。

| 文件 | 改动 |
|---|---|
| `synapse-common/src/config/matrix_rtc.rs` | **新增**。`MatrixRtcConfig` + `RtcTransport` + `validate()`（**需修**：当前拒收 `m.livekit`，见 §1.3；其余校验为本地扩展） |
| `synapse-common/src/config/mod.rs` | 声明 `mod matrix_rtc`、`pub use`、`Config.matrix_rtc` 字段 |
| `synapse-common/src/config/loader.rs` | `matrix_rtc` 字符串字段**无条件**插值（不跟随 `is_enabled`，理由见代码注释） |
| `synapse-common/src/config/validation.rs` | `Config::validate` 末尾接入 `self.matrix_rtc.validate()?` |
| `synapse-common/src/config/tests.rs` | `Config` 字面量补 `matrix_rtc` 字段 |
| `synapse-services/src/rtc/infra.rs` | 加 `matrix_rtc` 字段 + `new_with_matrix_rtc` + `matrix_rtc_transports()` / `has_livekit_transports()` / `advertise_msc4195_stable()` |
| `synapse-services/src/test_config.rs` | `Config` 字面量补字段 |
| `synapse-services/src/wiring/extensions.rs` | 装配改用 `new_with_matrix_rtc` |
| `synapse-web/src/routes/handlers/rtc_transports.rs` | 重写：抽出纯函数 `assemble_transports`，删除早退分支 |
| `docker/config/homeserver.yaml` | 新增 `matrix_rtc` 段；`turn_shared_secret` 由 `:?` 改 `:-`（可空） |

**为什么把拼接逻辑抽成 `assemble_transports` 纯函数**：它需要 `RoomContext`（依赖
DB 与全部服务装配）才能跑真实 handler。若在测试里重写一遍拼接过程，改坏 handler
后测试仍然绿 —— 那就成了假测试。抽成纯函数后，测试调用的是**handler 实际使用的那段
代码**，变异自证才能生效。

**变异自证结果**（已执行）：

```
注入变异：注释掉 assemble_transports 里 livekit 的 push
  → i2_empty_voip_keeps_livekit_transport          FAILED
  → both_present_concatenates_livekit_then_ice     FAILED
  → multiple_livekit_transports_emit_one_entry_each FAILED
  → test result: FAILED. 4 passed; 3 failed
恢复后：test result: ok. 7 passed
```

**验证命令与结果**：

```bash
cargo fmt --all -- --check                      # 通过
cargo clippy -p synapse-common --lib --all-features --locked -- -D warnings    # 零告警
cargo clippy -p synapse-services --lib --features test-utils --all-features --locked -- -D warnings
cargo clippy -p synapse-web --lib --all-features --locked -- -D warnings       # 零告警
cargo test -p synapse-common --lib matrix_rtc            # 9 passed
cargo test -p synapse-web --lib --all-features rtc_transports  # 7 passed
cargo test -p synapse-common --lib config::              # 290 passed
cargo test -p synapse-services --lib --features test-utils --all-features -- --test-threads=1 rtc::  # 50 passed
python3 scripts/ci/check_doc_metrics.py                  # OK
```

> **已知的既有测试隔离缺陷（非本次引入）**：`synapse-services` 的
> `rtc::metrics::tests::test_concurrent_increments` 在**并行**执行时会失败
> （`left: 1001, right: 1000`）。原因是它断言一个**进程级全局静态计数器**
> （`TURN_CREDENTIALS_ISSUED`）的精确值，而同批其它测试也在调用
> `increment_turn_credentials_issued()`。用 `--test-threads=1` 跑即全绿。
> 这是既有的测试设计问题（全局状态 + 并行），与本次改动无关，建议后续单独处理
> （改成「记录基线差值」或在测试内加互斥）。

**仍未做的（刻意留到后续子步）**：

- ~~`advertise_msc4195_stable` 尚未接到 `/_matrix/client/versions`~~ —— **已在
  5.2.7.1 完成**（见下节）。
- `matrix_rtc.transports` 目前只做**下发**（`rtc/transports`），不签发 token —— 属 5.2.7.2+。
  在此之前配置 `livekit_api_key/secret` 不会产生效果，已在 yaml 注释里写明。

##### 5.2.7.1 实施记录（2026-12-12，同一分支）

**已完成。** 把 `org.matrix.msc4195.stable` 接到 `/_matrix/client/versions` 的 `unstable_features`。

**关键设计：双重门禁，不是「配置为真就宣告」。**

本仓有一条守卫 `test_unstable_features_require_a_route_probe_or_whitelist_entry`：
在**空路由面**上取值为 `true` 的每个键，必须要么有路由探针，要么在
`BEHAVIOR_ONLY_UNSTABLE_FEATURES` 白名单里。而 `org.matrix.msc4195.stable` 的语义是
「客户端可以拿 LiveKit token」—— 当时本仓**还没有** `get_token` 端点（属 5.2.7.2+，现已落地）。

若只按配置开关宣告，就等于告诉客户端「来取 token」，而它一旦来取就是 404，
客户端会反复重试并报「token 无效」—— **比不宣告更糟**。

因此 `msc4195_stable_capability()` 要求**同时**满足：

```rust
config.matrix_rtc.advertise_msc4195_stable          // 运维显式开启（默认 false）
  && manifest_has_route("POST", "/_matrix/client/v1/rtc/livekit/get_token")  // 端点已注册
```

端点落地前（历史状态），**即使把配置写成 `true` 也不会宣告** —— 刻意的 fail-closed。
第二条门禁在 5.2.7.3 落地端点后自然生效（**代码未改**，仅探针从「只认 stable」改成「stable 或 unstable 任一」，见 5.2.7.3 的实施记录）；当前端点已存在，是否宣告由 `advertise_msc4195_stable` 控制（默认 `false`）。

> **与上游口径的差异（有意保留，勿当 bug 修）**：上游的 `advertise_msc4195_stable` 只在
> **AS 代理**场景下起作用；一旦 Synapse 自己提供端点（本仓即此形态），它**恒宣告**该 flag，
> 不看配置（源码取证：`synapse/config/matrixrtc.py`，`should_advertise = not livekit_proxied_to_appservice，
> 或被 config 覆盖`）。本仓要求运维显式 `advertise_msc4195_stable: true`，因此**默认不宣告**。
> 后果：Element Call 默认走 unstable 路径（本仓也提供），功能不受影响，只是不体现「已稳定」。
> 若要与之对齐，把默认值改为「有端点即 true」，但这与上文的 fail-closed 守卫冲突（空路由面不得为 true），
> 需先确认探针守卫的语义 —— 属**产品决策**，不要顺手改。

| 文件 | 改动 |
|---|---|
| `synapse-services/src/capability_governance/capabilities.rs` | 新增 `msc4195_stable_capability()`（双重门禁） |
| `synapse-services/src/capability_governance/versions.rs` | 在 `unstable_feature_flags()` 插入该键 |
| `synapse-services/src/capability_governance/tests/capabilities.rs` | 新增 `test_msc4195_stable_capability_requires_both_config_and_route`（4 个组合） |
| `docs/sdk/discovery.md` | 两处 `unstable_features` 快照同步（`/versions` 与 `/capabilities`） |
| `TESTING.md` / `docs/synapse-rust-vs-synapse-comparison.md` | 代码规模与 `config/mod.rs` 行数随新增文件同步 |

**测试覆盖的四个组合**：

| 配置开关 | `get_token` 路由 | 期望宣告 | 说明 |
|---|---|---|---|
| off | 有 | `false` | 默认档 |
| **on** | **无** | **`false`** | **核心安全语义**：宣告了却拿不到 token |
| on | 有 | `true` | 门禁齐全 |
| off | 有 | `false` | 键**存在**且为 `false`（客户端靠「键存在」区分「不支持」与「未实现」） |

**变异自证（已执行）**：把 `&& endpoint_present` 去掉，只按配置判定 ⇒
`test_msc4195_stable_capability_requires_both_config_and_route` 立即失败于
「没有 get_token 端点时不得宣告 msc4195.stable」。恢复后 28 passed。

**验证**：

```bash
cargo fmt --all -- --check                                            # 通过
cargo clippy -p synapse-services --lib --features test-utils --all-features --locked -- -D warnings   # 零告警
cargo test -p synapse-services --lib --features test-utils --all-features -- --test-threads=1 capability_governance  # 28 passed
python3 scripts/ci/check_doc_metrics.py                               # OK
```

> **注**：`unstable_features` 的既有守卫（空路由面上不得有未背书 `true`）与
> `docs/sdk/discovery.md` 的快照比对（精确 `assert_eq!`）都要求**新增键必须同步**。
> 后者在本次改动中先失败、同步快照后通过 —— 这正是它应该有的行为。

##### 5.2.7.2 实施记录（2026-12-12，同一分支）

**已完成。** 落在 `synapse-common/src/livekit_jwt.rs`（纯计算模块，无网络/无 DB）。

###### 测试向量：先取到，再动手

按上一轮定下的规矩「没有向量不动手」，先去 `matrix-org/matrix-spec-proposals` 取到了
`proposals/4195-matrixrtc-livekit.md` 的 *Hash derivation test vectors* 一节，**并用
`openssl` 独立复核了两组期望值**（hex 与 base64 都逐字节一致）：

| 用例 | 输入（Canonical JSON） | 期望（unpadded base64） |
|---|---|---|
| room name | `["!roomid:example.com","slot1234"]` | `O8437W3+jmzMVjoIP3tNwbm+XxHQk2iKpOA7aqw3qSc` |
| participant identity | `["@alice:example.com","memberABC"]` | `M3VnsLXrkbxIDINXO64u8PZzFyD9ZYFiQULR2dshWYs` |

###### 实现

```rust
livekit_room_name(room_id, slot_id)          // Base64( SHA256( Canonicalize([room_id, slot_id]) ) )
livekit_participant_identity(sender, member_id)  // 同上，输入是 sender + member.id
sign_livekit_jwt(api_key, api_secret, identity, &grant, now_secs) -> LivekitToken
```

- 复用本仓既有的 `canonical_json()`（`synapse-common/src/canonical_json.rs`），
  **未引入任何新依赖** —— `sha2 0.11` / `hmac 0.13` / `base64 0.22` 都是工作区已有版本。
- 输出编码用 `STANDARD_NO_PAD`（**不是** `URL_SAFE_NO_PAD`）。规范向量里出现了 `+`，
  说明用的是标准表。
- JWT 的 header/payload 用**普通** JSON（非 Canonical）—— Canonical 会重排键序，
  虽不影响验签，但会让本仓产出的 token 与其它实现长得不一样，徒增排障难度。
- `sign_livekit_jwt` 显式接收 `now_secs`，使 token 可复现（测试必需）。

###### claims 对齐（规范 *Access token properties*）

`iss` = api_key，`sub` = participant identity，`nbf` = now，`exp` = now + 3600，
`video` = `{ room, roomCreate:false, roomJoin:true, canPublish, canSubscribe:true, canUpdateOwnMetadata:false, hidden:false }`。

其中三个值**固定在测试里**（`video_grant_pins_security_sensitive_flags`）：

- `roomCreate: false` —— 该权限同时允许持有者**删除任意** LiveKit 房间并踢出所有人，是 DoS 面。
- `hidden: false` —— 否则参与者可潜伏窃听他人流。
- `canUpdateOwnMetadata: false` —— 规范 SHOULD。

###### 变异自证（两轮，第二轮发现了测试不足）

**变异 1：`STANDARD_NO_PAD` → `URL_SAFE_NO_PAD`**

```
msc4195_vector_room_name                         FAILED
derivation_uses_standard_base64_without_padding  FAILED
→ 9 passed; 2 failed
```

> 注意 **participant identity 向量没红** —— 它的期望值恰好不含 `+` / `/`，两种 base64 表
> 结果相同。这正是我额外加 `derivation_uses_standard_base64_without_padding` 那条断言的理由。

**变异 2（第一轮）：跳过 `canonical_json`，手拼 `format!("[\"{a}\",\"{b}\"]")`**

```
→ 11 passed; 0 failed     ← 没抓住！
```

这是个**真实的测试缺陷**：规范向量的输入都是「干净字符串」，手拼与正解结果一致。
于是我补了一条注入测试 `derivation_escapes_special_characters`，输入含
双引号 / 反斜杠 / 换行，期望值用 **Python `json.dumps`** 作为第二份实现独立算出
（不是从 Rust 实现反推）。

**变异 2（第二轮，补测后重跑）**

```
derivation_escapes_special_characters            FAILED
→ 11 passed; 1 failed     ← 精确命中
```

恢复后 12 passed。

###### 验证

```bash
cargo fmt --all -- --check                                     # 通过
cargo clippy -p synapse-common --lib --all-features --locked -- -D warnings   # 零告警
cargo test -p synapse-common --lib livekit_jwt                  # 12 passed
cargo test -p synapse-common --lib --all-features               # 1069 passed, 1 failed（见下）
```

> **既有的无关失败 —— 已修复（见 §5.2.7.5）**：`crypto::tests::every_binary_entry_point_validates_the_token_hash_secret`
> 原本报 `src/bin/admin_totp.rs 没有调用 ensure_token_hash_secret_or_exit(`。已用 `git stash`
> 把本次改动移除后复现同一失败，确认是既有问题；随后单独修复，见下方 §5.2.7.5。

###### 刻意未做的

本子步**只做纯计算**，不含端点。以下仍属后续：

- `5.2.7.3` 客户端 2 条端点 + LiveKit `RoomService/CreateRoom`
- `5.2.7.4` 余下 3 条端点（client `delegate_delayed_leave` ×2 + federation `get_token` ×1，全部恒 400）+ `5.2.7.4b` 跨服务器转发（**均已完成**，见 §5.2.7.4 / §5.2.7.4b）

因此 `sign_livekit_jwt` 当时**没有生产调用方**（dead code 风险由 `pub` 导出避免）。
`advertise_msc4195_stable` 的双重门禁第二个条件（端点存在）当时仍是 `false`，宣告逻辑不变。

> **2026-12-12 后记**：`5.2.7.3` 落地后上述两条**都已改变** —— `sign_livekit_jwt` 的生产调用方在
> `handlers/rtc_livekit.rs:97`，双重门禁的第二个条件已能被真实路由点亮
> （`capability_governance/capabilities.rs:76-85`）。本节其余内容保留为当时的实施快照。

##### 5.2.7.5 附带修复：`admin_totp` 缺启动期密钥校验（既有缺陷）

**这条不在原计划内**，是实施 5.2.7.2 时跑全量回归撞见的既有失败，按用户要求一并修掉。

###### 症状与判据

`crypto::tests::every_binary_entry_point_validates_the_token_hash_secret` 失败：

```
src/bin/admin_totp.rs 没有调用 ensure_token_hash_secret_or_exit(：
release 构建缺 TOKEN_HASH_SECRET 时，它会在第一次 hash_token 调用处 panic，而不是启动即退出
```

先确认既有性：`git stash` 移除当轮改动后**复现同一失败** ⇒ 与本轮无关。

###### 根因有两层，第二层是意外发现

**第一层（表面）**：`src/bin/admin_totp.rs` 的 `main` 没有调用 guard，
且它也不在守卫的期望清单里（清单只列了 8 个，实际有 9 个 bin）。

**第二层（修完才暴露）**：加上 guard 后 `cargo check --bin admin_totp` 直接编译失败：

```
error[E0603]: module `smtp` is private
  --> src/common/config/mod.rs:20:33
   | pub use synapse_common::config::smtp::*;
```

`synapse-common/src/config/mod.rs` 里写的是私有 `mod smtp;`（只导出 `SmtpConfig` 类型），
而根 crate 以 `pub use synapse_common::config::smtp::*;` **整体重导出该模块**
（与 `sms` / `voip` / `search` 等同级模块一致，它们都是 `pub mod`）。

**为什么长期没暴露**：`src/bin/admin_totp.rs` 原先**不引用 `synapse_rust::`** 的任何符号
（只用 `sqlx`），所以 root crate 的 lib 从未因它被编译 —— 这个可见性矛盾一直躺在那里。
是本次加的 `synapse_rust::common::crypto::ensure_token_hash_secret_or_exit(...)` 调用
**第一次把 root lib 拉进了该 bin 的编译单元**，才把它翻出来。

> 教训：`cargo check --bin <name>` 才是验证 bin 的手段；只看 `--lib` 或走源码扫描的守卫
> 都会漏掉这类「bin 依赖的 lib 面本身是坏的」问题。

###### 改动（3 个文件，+15/−1）

| 文件 | 改动 |
|---|---|
| `src/bin/admin_totp.rs` | `main` 首行加 `ensure_token_hash_secret_or_exit("admin_totp")`，并写明为何要在启动期退出 |
| `synapse-common/src/config/mod.rs` | `mod smtp;` → `pub mod smtp;`（补 doc 注释说明为何必须 pub，以及这个不一致为何长期未暴露） |
| `synapse-common/src/crypto.rs` | 守卫的期望清单补 `"admin_totp.rs"`（按字母序置首） |

###### 变异自证

把 guard 那一行注释掉：

```
every_binary_entry_point_validates_the_token_hash_secret  FAILED
→ 报错正是「src/bin/admin_totp.rs 没有调用 ensure_token_hash_secret_or_exit(」
```

且守卫只扫**代码**不认注释（它逐行 `split("//")` 后再匹配），所以注释掉骗不过它。
恢复后 1 passed。

###### 验证

```bash
cargo fmt --all -- --check                                        # 通过
cargo check --bin admin_totp --all-features                        # 通过（修复前 E0603）
cargo clippy --bin admin_totp --all-features --locked -- -D warnings   # 零告警
cargo test -p synapse-common --lib --all-features                  # 1070 passed, 0 failed
cargo check --lib --all-features                                   # 通过
```

> 全量 baseline 从 **1069 passed / 1 failed** 变为 **1070 passed / 0 failed**。

##### 5.2.7.3 实施记录（2026-12-12，分支 `feat/imp02-livekit-token-endpoints`）

**已完成。** 新增 2 条路由 + SFU 控制面，并**全量同步契约链**。

###### 端点

| 路径 | 方法 | handler |
|---|---|---|
| `/_matrix/client/v1/rtc/livekit/get_token` | POST | `rtc_livekit::post_livekit_get_token` |
| `/_matrix/client/unstable/io.element.msc4195/rtc/livekit/get_token` | POST | 同上（响应体相同，只有命名空间不同） |

###### 实现

**`synapse-services/src/rtc/livekit_sfu.rs`（新）** —— SFU 控制面：

- `LivekitSfuClient::ensure_room()`：调 `POST {api_base}/twirp/livekit.RoomService/CreateRoom`
- **建房缓存 1 分钟**，键 `(sfu_api_base, room_name)`。这不是优化：N 人通话会有 N 个客户端
  各自取 token，不缓存就是 N 次 HTTP 往返且集中在建立通话的一两秒内。
- `http_base_from_ws_url()` / `resolve_api_base()`：`wss→https`、`ws→http`；
  `livekit_api_url` 显式给出时优先（便于 SFU 在内网、客户端走公网的分层部署）。

**`synapse-web/src/routes/handlers/rtc_livekit.rs`（新）** —— handler，校验顺序：

1. **必须是房间成员** → 否则 403（复用 `ensure_room_view_access`，与其他房间读接口同口径）
2. `server_name` 缺省/等于本机 ⇒ 本机 SFU；**带别的 server_name ⇒ 400 并明确说未实现**
   （联邦转发属 5.2.7.4b。若静默当成本机处理，会用本机 key 签一个指向别人 SFU 的 token，必然被拒）
3. `url` 必须是**已配置且能签发 token** 的 focus → 否则 400 `M_INVALID_PARAM`
4. 派生 `livekit_room_name(room_id, slot_id)` 与 `livekit_participant_identity(sender, member_id)`
5. 预建房间（token 里 `roomCreate` 恒 `false`）
6. 签发 HS256 JWT，返回 `{ "jwt": ... }`

**`RtcInfraService`** 增加 `sfu` 字段与 `issuing_transport_for_url()`（只匹配 key/secret 齐全的条目）。

###### 契约链同步（本项最耗时的部分）

新增路由字面量后，按仓库的链式规则逐层重生成：

| 环节 | 命令 | 产物 |
|---|---|---|
| 派生表 | `gen_derived_routes.py --bootstrap` → `--check` | 3 张 `derived_route_table_*.inc.rs` + `derived_routes.rs`（995 → 997 行） |
| SDK 车道 | `scripts/generate_sdk_ledger_fixtures.sh` | `fixtures/ledger_export_sdk/*` |
| 金标准车道 | `synapse_ledger_export --profile={default,worker,all}`（**默认 feature**） | `fixtures/ledger_export/*` |
| 快照 | `UPDATE_ROUTE_LEDGER_SNAPSHOTS=1 cargo test --all-features --test integration api_route_ledger` | 2 个 `*.snapshot` |
| 契约文档 | `gen_contract_doc.py` | `ROUTE_CONTRACT.md` |
| handler sidecar | `gen_route_handlers.py` | `ROUTE_HANDLERS.json` |
| 路由表 | `gen_route_table.py`（两条 lane） | `route-table.json` / `route-table-sdk.json` |
| 覆盖度计数 | `route_metrics.py --write` | `API_COVERAGE_REPORT.md` 5 个生成块 |

最终对账：**995 条源码可见面 = 981 条出货面 + 14 条 feature 门控**，`check_route_surface_reconciliation.py` 通过。

> `route_metrics.py --check` 报「总览三口径与 sidecar 不一致」时，**不要手改数字** ——
> 用 `--write` 重生成。本次 995/791/771 全部由脚本写入。

###### 本轮发现并修掉的三个问题

**① 上一轮 5.2.7.0 漏了集成测试的编译**

`tests/integration/transaction_tests.rs` 的 `Config` 字面量缺 `matrix_rtc` 字段，导致
`cargo test --test integration` 直接编译失败。上一轮只跑了 `--lib`，所以没暴露。

> **教训**：`Config` 加字段后必须跑一次 `cargo test --test integration --no-run`，
> 只跑 `--lib` 会漏掉集成测试里的结构体字面量。

**② `msc4195_stable_capability` 只探 stable 路径**

原实现只认 `/_matrix/client/v1/...`，**不认 unstable 路径**。两条路径共用同一 handler、
对客户端能力等价，只认一条会让「只注册 unstable」的构建宣告静默失效。

是**新加的端到端测试**抓到的（`test_msc4195_stable_turns_on_with_the_real_get_token_route`
断言两条路径各自都能触发宣告）。已改为任一存在即可。该测试还带自证：把路径改一个字符
必须退回 `false`，确保「为 true」不是探针恒真的假象。

**③ `ledger_annotations.txt` 与 media handler 的 `ts` 参数不同步（既有缺陷，未修）**

`EXTRACT_STRICT=1` 报 10 处 `query_params` 不匹配，全在 `/media/**/download*` 上：
handler 的 `SignedMediaQuery` 有 `ts`（matrix-js-sdk 的拼法），而 annotation 只登记了
`expires,signature`，另有 8 条 legacy 路径完全未登记。

**已用 `git stash` 在干净 HEAD 上复现同一失败**，与本轮无关。修它需要同步
`EXPECTED_ANNOTATIONS`（硬编码在 `extract_registered.py:1439`）+ fixtures 三方，
属独立工作，本次未动。

> 影响：`check_route_contract.sh` 仍会在 `EXTRACT_STRICT` 环节整体非零退出。
> 但**它之后的各环节本次均已单独跑通**（见上面的对账表），因此本轮的路由面改动是完整且正确的。

###### 验证

```bash
cargo fmt --all -- --check                                              # 通过
cargo clippy -p synapse-services --lib --all-features -- -D warnings    # 零告警
cargo clippy -p synapse-web --lib --all-features -- -D warnings         # 零告警
cargo test -p synapse-web --lib --all-features rtc_                     # 10 passed
cargo test -p synapse-services --lib --all-features -- --test-threads=1 capability_governance  # 29 passed
cargo test --all-features --test integration api_route_ledger           # 18 passed
python3 scripts/contract/gen_derived_routes.py --check                  # OK（997 行）
python3 scripts/contract/check_route_surface_reconciliation.py          # OK
python3 scripts/contract/check_unsupported_endpoints.py                 # OK
python3 scripts/contract/route_metrics.py --check                       # OK
```

###### 仍未做

> **更新（2026-12-12，P3）**：下面第 1 条（余下端点）**已完成**，实施记录见 §5.2.7.4；
> 端点面合计 6 条（client 4 + 联邦 2），与上游逐条对齐。

- ~~**5.2.7.4 余下端点**~~ ✅ client `delegate_delayed_leave` ×2 + federation `get_token` ×2，
  全部恒 400 `M_INVALID_PARAM`（`no_local_sfu_error()` 同一文案）。
- ~~**5.2.7.4b** client 端跨服务器转发~~ ✅ **已完成**（2026-12-12，P4），实施记录见 §5.2.7.4b。
- 成员离开时从 SFU 移除（SHOULD，需 webhook）。

##### 5.2.7.4 实施记录（2026-12-12，P3）

**已完成。** 新增 **4 条路由**（计数更正见 §5.2.6：联邦侧实际是 stable + unstable 两条），
全部**恒 400 `M_INVALID_PARAM`**，并全量同步契约链。至此 MSC4195 端点面 6 条齐备。

###### 端点

| 路径 | 方法 | handler | 行为 |
|---|---|---|---|
| `/_matrix/client/v1/rtc/livekit/delegate_delayed_leave` | POST | `rtc_livekit::post_livekit_delegate_delayed_leave` | 恒 400 |
| `/_matrix/client/unstable/io.element.msc4195/rtc/livekit/delegate_delayed_leave` | POST | 同上 | 恒 400 |
| `/_matrix/federation/v1/rtc/livekit/get_token` | POST | `rtc_livekit::fed_livekit_get_token` | 恒 400 |
| `/_matrix/federation/unstable/io.element.msc4195/rtc/livekit/get_token` | POST | 同上 | 恒 400 |

注册位置：`synapse-web/src/routes/assembly.rs:249`/`:253`（client）、
`synapse-web/src/routes/federation/mod.rs:332`/`:336`（联邦，走 `create_federation_router` 的
签名校验 + 联邦限流中间件，**不自定配额**）。

###### 实现

`synapse-web/src/routes/handlers/rtc_livekit.rs`：

- `:124` `NO_LOCAL_SFU_MESSAGE` —— 上游文案的**逐字**常量；
- `:130` `no_local_sfu_error()` —— `ApiError::validation(...)` ⇒ 400 `M_INVALID_PARAM`；
- `:140` `post_livekit_delegate_delayed_leave` —— **不取 `Json` extractor**，因为上游在 raise 之前
  根本不读请求体（`rest/client/matrixrtc.py:154-158`）：空 body 与畸形 body 必须得到同一个 400，
  而不是 400 `M_BAD_JSON`；
- `:151` `fed_livekit_get_token` —— 只有一句 `Err(no_local_sfu_error())`。
  上游此处**没有** ACL / 成员 / `user_id` 归属 / `url` 已配置这些校验（`federation.py:926-929`），
  本仓**同样不加**；多一条校验就多一处「上游 400、本仓 403」的互通差异。

**为什么必须注册而不是让它 404**：客户端与对端按 `errcode` 区分「不支持该能力」与「端点不存在」。
不注册 ⇒ 404 `M_UNRECOGNIZED`，客户端会认为服务器根本没有实现 MSC4195 延迟离开；
上游默认实现虽不能干活，但明确回 400 `M_INVALID_PARAM`，语义是「有这个端点，只是没有本机 SFU」。

###### 两处更正（本轮取证）

1. **文案**（§5.2.4 已改）：原文引的 *"This server does not have a LiveKit SFU, or the requested `url`
   does not match one of its SFUs."* 在 release-v1.167 源码与 CHANGES 中**都不存在**。
   上游真实文案只有一句：*"The request `url` does not match a LiveKit SFU of this server"*
   （`synapse/handlers/matrixrtc_livekit.py:51-57`）。
2. **联邦路径计数**（§5.2.6 已改）：原写「联邦 1 条」，实际 stable + unstable **两条**
   （`federation/transport/server/federation.py:917-941`）。只做 stable 会让「只实现 unstable 的对端」
   拿到 404。

###### 契约链同步

| 环节 | 命令 | 结果 |
|---|---|---|
| handler sidecar | `gen_route_handlers.py` | `ROUTE_HANDLERS.json` |
| 派生表 | `gen_derived_routes.py --bootstrap` → `--check` | 997 → **1001** 行 |
| SDK 车道 | `scripts/generate_sdk_ledger_fixtures.sh` | `fixtures/ledger_export_sdk/*` |
| 金标准车道 | `synapse_ledger_export --profile={default,worker,all}`（默认 feature） | `fixtures/ledger_export/*` |
| 快照 | `UPDATE_ROUTE_LEDGER_SNAPSHOTS=1 cargo test --all-features --test integration api_route_ledger` | 2 个 `*.snapshot` |
| 契约文档 | `gen_contract_doc.py` | `ROUTE_CONTRACT.md`：**999** 条源码可见面 |
| 路由表 | `gen_route_table.py`（两条 lane） | `route-table.json` 912 → **916**；`route-table-sdk.json` 981 → **985** |
| 覆盖度计数 | `route_metrics.py --write` | `API_COVERAGE_REPORT.md` 5 个生成块 |

对账：**999 条源码可见面 = 985 条出货面 + 14 条未随 all-extensions 出货的 feature 门控**，
`check_route_surface_reconciliation.py` 通过；`route_metrics.py --check` 通过。

###### 验证

```bash
cargo fmt --all -- --check                                              # 通过
cargo clippy -p synapse-web --lib --all-features -- -D warnings          # 零告警
cargo test -p synapse-web --lib --all-features rtc_                      # 19 passed（含新增 1 条）
cargo nextest run --all-features --test integration -E 'test(/rtc_transports_tests/)'   # 6 passed
cargo nextest run --all-features --test integration -E 'test(/declared_route_manifest|route_ledger/)'  # 18 passed
python3 scripts/contract/gen_derived_routes.py --check                   # OK（1001 行）
python3 scripts/contract/check_route_surface_reconciliation.py           # OK
python3 scripts/contract/route_metrics.py --check                        # OK
```

**新增测试**（`tests/integration/rtc_transports_tests.rs`）：

| 测试 | 断言 |
|---|---|
| `test_livekit_delegate_delayed_leave_always_returns_invalid_param` | 两条 client 路径：空 body 与带 body **都** 400 + `M_INVALID_PARAM` + 文案逐字一致 |
| `test_livekit_delegate_delayed_leave_requires_auth` | 未认证 ⇒ 401（先鉴权后 raise，与上游顺序一致） |
| `test_federation_livekit_get_token_always_returns_invalid_param` | 两条联邦路径（真实签名的 `X-Matrix` 请求）⇒ 400 `M_INVALID_PARAM`，且 `url` 故意**未配置**也不会变成 403/404 |
| 单测 `no_local_sfu_error_matches_upstream_contract` | `kind == BadRequest`、`code == InvalidParam`、文案逐字 |

**变异自证**：把 `no_local_sfu_error()` 里的 `ApiError::validation` 改成 `ApiError::bad_request`
（即 `M_BAD_JSON`），单测与集成测试**同时变红**（`errcode` 断言命中），恢复后全绿。

###### 仍未做

- ~~**5.2.7.4b** 跨服务器转发（`server_name` ≠ 本机）~~ ✅ **已完成**（2026-12-12，P4），
  实施记录见 §5.2.7.4b。
- 成员离开时从 SFU 移除（SHOULD，需 webhook）。

```bash
# 5.2.7.0 多源组装（先证明解耦）
cargo nextest run --test unit -E 'test(/rtc_transports.*multi_source/)'

# 测试向量（最关键）
cargo nextest run -p synapse-services --lib -E 'test(/livekit.*vector/)'

# 端点
cargo nextest run --profile ci --all-features --test integration -E 'test(/livekit/)'

# 契约
bash scripts/contract/check_route_contract.sh
```

**解耦的三种组合都必须覆盖**（对应 `rtc_transports` 的表驱动测试，即 §5.2.7.0 的 I-1/I-2/I-3）：

| `voip` 配置 | `matrix_rtc.transports` | 期望 `transports` | 对应不变式 |
|---|---|---|---|
| 有 turn/stun | 空 | 只有 `ice-server-transport` | I-1 |
| 空 | 有 livekit | **只有 `livekit` transport**（当前返回空数组 ⇒ 回归点） | I-2 |
| 空 | 空 | `[]`（空数组，非错误） | I-3 |

> **验证要点**：I-2 这条是**唯一能证明解耦成功**的用例。改动前它必然失败（返回空数组），
> 改动后必须通过。建议先写这条测试、观察它变红，再改代码——即先证伪再修复。

**另需一条变异自证**：临时把 handler 里新加的 livekit 分支注释掉，I-2 必须重新变红，
否则说明测试没有真正覆盖到组装路径（可能只测了早退分支）。

##### 5.2.7.4b 实施记录（2026-12-12，P4）

**已完成。** 客户端 `POST /rtc/livekit/get_token` 在 `server_name` ≠ 本机时不再返回
「未实现」400，而是按上游语义转发给对端。至此 MSC4195 的端点面与端点行为**都没有已知差距**
（剩余一条 SHOULD：成员离开时从 SFU 移除）。

#### 上游依据

取证对象：`release-v1.167` 的 `synapse/handlers/matrixrtc_livekit.py`。

| 行为 | 上游位置 |
|---|---|
| `server_name` 缺省/等于本机 ⇒ `no_local_sfu_error()`（**先于**成员校验） | `matrixrtc_livekit.py:119-120` |
| `parse_and_validate_server_name` 失败 ⇒ 400 `M_INVALID_PARAM` ``Invalid `server_name` `` | `matrixrtc_livekit.py:122-127`、`synapse/util/stringutils.py:143-177` |
| 请求者未 join ⇒ 403；对端不在房间 ⇒ 403（**同一句**通用文案） | `matrixrtc_livekit.py:131-137`、`:60-68` |
| 转发体 `{user_id, url, room_id, slot_id, member_id}`（**不含** `server_name`），超时 30 s | `matrixrtc_livekit.py:139-148`、`:187-198`、`:219-225` |
| `is_unknown_endpoint` ⇒ 改打 unstable，并把 `m.call#room` 映射为 `m.call#ROOM` | `matrixrtc_livekit.py:199-217`、`synapse/http/client.py:1360-1392` |
| 对端 403/400 原样转述，其余 502；响应缺 `jwt` ⇒ 502 | `matrixrtc_livekit.py:149-183` |

#### 方案

按 `server_name` 分两条分支；**远程分支的顺序与上游逐条一致**：

1. 缺省 / 空串 / 等于本机 ⇒ 本机分支（本仓自有，见 §5.2.4），继续签发 token；
2. 其余 ⇒ `federated_get_token`：语法 400 → 成员 403 → 对端在房间 403 → 转发 → 结果映射。

转发复用现成的 `FederationClientApi::proxy_federation_request`
（`synapse-federation/src/client_api.rs`），不新增路由 —— 这只是一次**出站**请求，
联邦签名与 30 s 超时沿用既有的 `send_signed_request`。

#### 实施记录

- `synapse-web/src/routes/handlers/rtc_livekit.rs:77` `post_livekit_get_token` 现在只做分流；
  本机签发抽到 `:93` `local_get_token`（**行为不变**，仍先成员 403 再 `url` 400），
  远程走 `:144` `federated_get_token`。
- 四条逐字文案常量：`:192` `ACCESS_DENIED_MESSAGE`、`:195` `BAD_GATEWAY_MESSAGE`、
  `:198` `DESTINATION_REJECTED_URL_MESSAGE`、`:201` `INVALID_SERVER_NAME_MESSAGE`；
  两条联邦路径常量 `:181` / `:183`。
- 纯函数（均可单测）：`:250` `is_unknown_endpoint`、`:266` `with_unstable_slot_id`、
  `:282` `map_remote_failure`、`:292` `bad_gateway_error`、`:301` `is_valid_server_name`、
  `:328` `valid_ipv6_literal`；`:207` `request_remote_token` 负责 stable → unstable 回退，
  `:231` `send_token_request` 把传输层失败（解析/连接/超时/联邦被拒）统一折成 502。
- `synapse-common/src/error/constructors.rs:196` 新增 `ApiError::bad_gateway`（502 + `M_UNKNOWN`）；
  两处分叉登记表同步：`kind.rs:104`（`STATUS_DIVERGENCE_WHITELIST`）、
  `kind.rs:125`（`M_UNKNOWN_MEANINGS`），穷举表与状态断言见
  `synapse-common/src/error/tests/codes_and_divergence.rs:175`。
- `synapse-services/src/room/membership/host_joined.rs:17` 新增 `MembershipService::is_host_joined`
  （对端在本房间是否有已加入成员），底层仍走 `get_joined_servers_in_room`。
  该方法**没有**留在 `service.rs`：那里的行数已贴着 600 行基线棘轮的 ceiling（889），
  再加 18 行就会超限，故按 `restricted_join.rs` 的既有体例抽成同目录独立模块
  （`mod.rs:17` 声明），`service.rs` 行数不变。

**门禁修复**（三项都是进入本项前就红的既有项，不是本项代码引入；不修则无法交付）：

- `scripts/contract/extract_registered.py:2180` 的 `EXPECTED_ANNOTATIONS` 补上 MSC4195 的 4 行
  `unsupported=true`（`ledger_annotations.txt:439-442` 早有、pin 表漏登，P3 遗留）——
  `check_annotation_fidelity` 的「表 vs 数据文件」层因此由红转绿。4 条 handler 至今仍恒返
  400 `M_INVALID_PARAM`（联邦签发是**入站**那半边，本项只改客户端的**出站**转发），
  故 `unsupported` 语义依旧成立，与 `check_unsupported_endpoints.py` 的双向比对一致。
- `docs/synapse-rust/ROUTE_CONTRACT.md` 重新生成：`unsupported` 清单 11 → 15 条。
  该 gate 把重生成结果与 `HEAD` 比对，**提交前构造性红**（`preflight.sh` 显式 SKIP 并说明），
  提交后需复核。
- `docs/synapse-rust-vs-synapse-comparison.md:143-146` 的路由计数（993 → 999 / 781 → 795 /
  761 → 775 / 970 → 985，日期 2026-12-12）与 `synapse-common/src/config/matrix_rtc.rs:43`
  的 `docs/upgrade.md` 指针（改指上游 v1.165.0 的 upgrade 说明），分别修掉
  `counts_match_the_route_contract` 与 `code_referenced_docs_exist` 两项既有红。

**三个实现决策**（都有注释留在代码里）：

1. **本机分支保持原样**。上游默认实现没有 SFU、对 `server_name` 缺省一律 400；本仓能签发，
   故保留签发路径（§5.2.4 已声明为「本仓自有」）。代价是「缺省 + 非成员」在本仓得到 403
   （上游 400），这处顺序差异仍记在 §5.2.4。
2. **空 body 的判定**。`proxy_federation_request` 把「空 body」与「`{}`」都退化成空对象，
   无法区分；按**空 body** 处理（上游对这种老服务器显式宽容）。宁可对明确回 404 的对端
   多打一次 unstable，也不把 404 透给客户端。
3. **转述要求状态码与 errcode 同时命中**（`(403, M_FORBIDDEN)` / `(400, M_INVALID_PARAM)`），
   否则一律 502 —— 与上游的 `if` 链一致，避免把「403 + 别的 errcode」误报成成员问题。

#### 验证

```bash
cargo test -p synapse-common --lib
cargo test -p synapse-web --lib rtc_livekit
# 需 DB：容器 synapse-test-db（localhost:55432）
TEST_DATABASE_URL="postgresql://synapse:synapse@localhost:55432/synapse_test" TEST_ISOLATED_SCHEMAS=1 \
  cargo test --all-features --test integration rtc_transports_tests
bash scripts/quality/preflight.sh --slow   # 契约 gate 在提交前 SKIP，其余全绿
```

新增单测锁住五件事：`server_name` 语法（8 合法 + 9 非法）、`is_unknown_endpoint` 的 8 种组合、
`slot_id` 映射（含「原 body 不被就地修改」）、对端错误映射（403/400 原样 + 4 种 502）、
502 的 `kind`/`errcode`/文案契约。集成测试新增两条：
`tests/integration/rtc_transports_tests.rs:291`（语法非法 ⇒ 400，**且证明先于**成员校验）、
`:322`（远程 + 非成员 ⇒ 403 通用文案，证明不再是旧的「未实现」400）。

**变异自证**：把 `federated_get_token` 里的语法校验挪到成员校验**之后**，重跑集成测试，
`:291` 立刻变红（403 `M_FORBIDDEN` vs 期望 400）；恢复后全绿。

#### 仍未做

- ~~成员离开时从 SFU 移除（SHOULD，需 webhook）~~ ✅ **已完成**（2026-12-13，P2），
  实施记录见 §5.2.7.6。

##### 5.2.7.6 实施记录（2026-12-13，P2）—— 成员离开时从 SFU 摘除

**已完成。** 至此 MSC4195 的最后一条 SHOULD 落地：`leave` / `kick` / `ban`（含联邦入站的
`m.room.member`）提交后，homeserver 主动向 LiveKit 发一次 `RemoveParticipant`，不再等
JWT 到期（默认 1 小时）或客户端自觉断开。

###### 核心约束：identity 不可反查

`livekit_participant_identity(room/user, member_id)` 与 `livekit_room_name` 都是**单向哈希**，
成员事件里只有 `user_id`，SFU 侧只有 `identity`。所以清理不能事后推导，只能**签发时登记**。

###### 登记表

新增 `synapse-services/src/rtc/livekit_tracking.rs`：

- `:51` `Participation { api_base, room_name, identity, exp }` —— **不含** api_key/secret
  （凭据不落缓存），也不含 user_id（它只是 L1 的键）；
- `:71` `LivekitParticipationTracker`：L1 为
  `Mutex<HashMap<room_id, HashMap<user_id, Vec<Participation>>>>`；
- `:88` `track` / `:109` `take_user` / `:146` `tracks_room` / `:178` `publish`。
  挂了 `CacheManager` 时每次变更写穿 L2（key `rtc:livekit:participants:{room_id}`），
  `take_user` 取 L1 ∪ L2 去重 —— 多 worker 部署下签发与离开可能落在不同进程；
  未挂缓存时退化为纯 L1（单进程与单测形态）；
- `:252` `ttl_for`：TTL 恒为 `max(exp) - now`（下限 1 秒），不会比 token 活得更久。

###### 清理挂点

`MembershipService::project_member_state` 是本地与联邦所有 `m.room.member` 的唯一汇点。
把它整段搬出 `service.rs`（889 行体积基线上，只许变短）到新模块
`synapse-services/src/room/membership/member_state.rs`（`mod.rs:21` 声明），原处只留注释，
`service.rs` 因此**净减 26 行**（889 → 863，仍小于体积基线的零余量上限）。

`synapse-services/src/room/membership/sfu_cleanup.rs`（`mod.rs:29` 声明）：

- `:58` `after_membership_committed` —— 在投影之后**无条件**调用（`member_state.rs:47`）；
  投影失败也要收尾，因为清理只依赖「事件已提交」，与 resolved-state record 无关；
- 守卫顺序（`:59` → `:64` → `:68` → `:82`）：未注入 RTC ⇒ 返回；房间从未签发过 token ⇒
  返回（**零数据库读**，绝大多数成员事件与通话无关）；读事件；只有 `leave` / `ban` 继续
  （`:102` `is_departure`，缺字段/类型错都按"不是离开"处理，宁可不摘也不误踢）；
- `:87` `take_user(room_id, state_key)` —— 只摘**离开的那个人**，同房间其他人继续通话；
- `:91` 逐条 `tokio::spawn`：`leave` 已提交并已回包，SFU 的 HTTP 往返不挂在请求路径上；
- `:111` `remove_participant` 按 `api_base` 经 `RtcInfraService::transport_for_api_base`
  **重新解析** key/secret（登记表里没有凭据）；解析不到只记失败指标 + 告警，让连接自然过期。

###### 装配与签发

- `synapse-services/src/rtc/infra.rs:91` `with_cache`、`:97` `participations()`、
  `:105` `transport_for_api_base`；
- `synapse-services/src/wiring/extensions.rs:167` 生产装配挂上 `infra.cache`；
- `synapse-web/src/routes/handlers/rtc_livekit.rs:142-149` 签发成功后登记；
- `synapse-services/src/container.rs:171` 在 Phase 5 调 `rebind_rtc_participant_tracker()`
  （`:384`）：`RoomService` 已在 `Arc` 里，用
  `Arc<RwLock<Option<Arc<RtcInfraService>>>>`（`service.rs:112`）实现 `&self` 注入且可重绑，
  集成测试重建 RTC 运行时后据此重新挂上；
- `synapse-services/src/rtc/metrics.rs:12-13` / `:50-65`：摘除成功数与失败数两个指标。

###### 测试

单测：`livekit_sfu.rs:252`/`:273`/`:293` 三条 wiremock（Twirp 请求体 + basic auth、
404 视为成功、500 上报并截断 body）；`livekit_tracking.rs` 七条（登记-取走、重复登记收敛、
一人离开不影响他人、多设备全摘、过期不登记、房间隔离、L2 TTL）；`sfu_cleanup.rs:154`
三条谓词用例（`leave`/`ban` 是离开；`join`/`invite`/`knock` 不是；缺字段/类型错不算）。

集成测试 `tests/integration/rtc_sfu_cleanup_tests.rs`（真 router + 真库 + wiremock 冒充
LiveKit）：`:191` 取 token 后离开 ⇒ 收到 `RemoveParticipant` 且 identity 是那个哈希；
`:212` 没取过 token 的房间离开 ⇒ **零请求**；`:232` bob 离开不误踢 alice，alice 随后自己
离开才摘她；`:262` `ban` 同样触发。

> **测试装置的一个坑**：用例的建房者与被移出者必须分开（`:128` `room_with_members`）。
> 创建者随即离开会撞上 `room_summaries.member_count` 的既有计数时序问题
> （`synapse-services/src/room/summary/service.rs:346` 的 check 约束报 -1），与 RTC 无关。

###### 验证

```bash
cargo test -p synapse-services --lib --features "test-utils voip-tracking" rtc::
env -u TEST_DB_TEMPLATE_SCHEMA -u TEST_ISOLATED_SCHEMAS \
  TEST_DATABASE_URL="postgresql://synapse:$(bash scripts/lib/db_credentials.sh password)@localhost:5432/synapse_test" \
  SQLX_OFFLINE=true cargo test --test integration \
  --features="test-utils privacy-ext voice-extended voip-tracking beacons server-notifications" \
  rtc_sfu_cleanup            # 4 passed
bash scripts/quality/preflight.sh --slow
```

**变异自证**（两次）：

1. 注释掉 `member_state.rs:47` 的 `after_membership_committed` 调用 ⇒ ①③④ 立刻红
   （3 failed / 1 passed —— 只有"零请求"那条本来就该绿）；
2. 再去掉 `tracks_room` 闸门、并把"查登记表"换成"按 `state_key` 直接摘"（天真实现）⇒
   **4 条全红**，包含 ②「零请求」。证明确实是"登记表 + 闸门"共同挡住了无谓的 SFU 调用，
   而不是某一条断言恰好成立。

###### 已知边界（本项不做）

- **webhook 入站路由**：上游还靠 LiveKit webhook 感知"客户端自己断开了"。本仓只处理矩阵
  侧的离开；客户端主动下线后残留的 participant 仍要等 LiveKit 判定超时。不影响正确性
  （该用户已在房间外），只影响 SFU 资源回收速度。
- **远端 HS 的 SFU**：`server_name` ≠ 本机时 token 由对端签发（§5.2.7.4b），登记表在对端
  进程里，本仓无从摘除 —— 与上游一致。
- **空房清理**：最后一个成员离开后不主动删 LiveKit 房间（上游同样留给 LiveKit 的空房超时）。

#### 5.2.9 风险

- **新增依赖**：HS256 JWT 需 `jsonwebtoken` 或 `ring`/`hmac`+`sha2`。本仓已有 `sha2`（0.10 + 0.11 双版本，见 INF-07），选依赖时**避免再引入第三个版本**。
- **CreateRoom 缓存**是必需品，不是优化——否则 N 人通话会发 N 次 `CreateRoom`。
- **`delegate_delayed_leave` 不是 SHOULD，是端点**：上游有 2 条（stable + unstable）且恒返 400。
  本仓缺它会让客户端拿到 404 而非 400（§5.2.1）。~~真正的 SHOULD 只剩「成员离开时从 SFU 移除」（需 webhook）~~
  —— 该条已于 2026-12-13 完成（§5.2.7.6），MSC4195 侧再无未做 SHOULD。
- 联邦转发需注意：本地 `stream_writers` 的 `events` 与 `device_lists` 必须同实例的约束与本项无关，但 RTC 相关 EDU 若涉及 device_lists 需遵守。
- **`voip` 与 `matrix_rtc` 的配置解耦**已于 5.2.7.0 完成（多源组装，7 个单测 + 变异自证）；
  在此之前「按上游文档删 coturn ⇒ `rtc/transports` 整体为空」的陷阱已消除。
- **coturn 与 LiveKit 内建 TURN 的 relay 端口必须错开**（如 coturn `49152-49200`、LiveKit `52200-52299`）。
  重叠时后者绑定失败或部分端口静默不可用，表现为「部分用户能连、部分不能」，极难排查。
- **`type` 必须写 `m.livekit`（稳定），不要写 `livekit`**：后者是上游 v1.165 起的弃用值。
  本仓现状恰好相反（拒收 `m.livekit`、只发 `livekit`），见 §1.3 —— 这是要修的缺陷，不是约定。

---

### IMP-03 · MSC4536 profile query：完整实现方案

**优先级：P2**

#### 5.3.1 规范要点（已取证，对齐 Synapse 行为）

| 项 | 值 |
|---|---|
| 端点 | `POST /_matrix/client/unstable/org.matrix.msc4536/profile/query` |
| 宣告 | `org.matrix.msc4536`（unstable feature） |
| 认证 | 需要 token；**guest 允许** |
| 限流 | 与 profile **写**端点同档 |
| 请求 | `{ "users": [1..100 个 user id], "fields"?: [1..30 个字段名，每个 1..255 字节] }` |
| 响应 | `{ "profiles": { "@a:x": { "displayname": "...", "avatar_url": "..." } } }` |
| 缺 `users` | `M_MISSING_PARAM` |
| 其他校验失败 | `M_BAD_JSON` |
| 体积 | 64 KiB 上限 → `413 M_TOO_LARGE` |
| **仅本地资料** | **不发联邦请求**（MSC 要求，Synapse 亦如此） |
| 无资料的用户 | **从结果中省略**，不要映射成 `{}` |
| 读失败的用户 | 记日志后**省略**，不要整批失败 |
| 未在 AS 注册的用户 | 不向 AS 查询 |

#### 5.3.2 本地现状

> **2026-12-15 复核**：已按本节方案实现。路由在 `synapse-web/src/routes/assembly.rs`，
> handler 在 `synapse-web/src/routes/handlers/profile_query.rs`，开关为
> `experimental.msc4536_enabled`（默认 `false`，关闭时 404 `M_UNRECOGNIZED`，对齐上游）。
> 以下为实施前现状记录。

- **实施前完全没有**：派生表 `4536` 零命中，无 handler，无配置。
- 但**有可复用的底层**：
  - `synapse-web/src/routes/account_compat.rs` 已有单用户 profile 读取（含 `can_view_profile_for_requester` 可见性判断）
  - `account_identity_service` 有 `can_view_profile_for_requester_batch`（**批量可见性判断已存在**）

#### 5.3.3 设计要点

```
handler:
  1. 解析 body（64 KiB 上限）
  2. 校验 users 非空、1..=100；校验 fields 若存在则 1..=30 且每项 1..=255
  3. 去重 users（保持首次出现顺序）
  4. 用 can_view_profile_for_requester_batch 批量判可见性
  5. 过滤出「本地用户」（server_name == self）——远端一律跳过
  6. 逐个读资料（最多 100 次小查询；上游同类实现也是逐个读）
  7. 按 fields 裁剪；无资料/无请求字段 → 省略
  8. 返回 { "profiles": {...} }
```

**关键决策**：`fields` 的语义是**白名单**——只返回请求里点名的字段。若 `fields` 省略，返回全部公开字段（`displayname` / `avatar_url`）。

#### 5.3.4 涉及模块

| 文件 | 改动 |
|---|---|
| `synapse-web/src/routes/handlers/profile_query.rs`（新） | handler |
| `synapse-web/src/routes/assembly.rs` | 路由注册（**1 条新增**） |
| `synapse-web/src/routes/versions.rs` | 宣告 `org.matrix.msc4536` |
| `synapse-common/src/config/` | 可选开关 `enable_msc4536`（默认 false，与上游 experimental 一致） |
| 路由契约链 | 1 条新增 ⇒ 全链同步 |

#### 5.3.5 实施步骤

1. 配置开关 + versions 宣告。
2. handler（含全部校验分支）。
3. 路由注册 + 契约链同步。
4. 测试。

#### 5.3.6 验证方式

| 用例 | 期望 |
|---|---|
| 正常批量（2 个本地用户） | 返回 2 条完整资料 |
| 带 `fields: ["displayname"]` | 只返回 displayname |
| 重复 user id | 结果去重，不重复计数 |
| 不存在的本地用户 | 结果中**省略**（不是 `{}`） |
| 远端用户 | **省略**，且**不发联邦请求**（用 mock 断言零调用） |
| `users` 缺失 | `M_MISSING_PARAM` |
| `users: []` | `M_BAD_JSON` |
| 101 个用户 | `M_BAD_JSON` |
| body > 64 KiB | `413 M_TOO_LARGE` |

#### 5.3.7 风险

- **可见性**：本地有 `can_view_profile_for_requester` 的语义（可能受 `require_auth_for_profile_requests` 影响），批量版必须与单用户版**完全一致**，否则会出现「单查看不到、批查能看到」的越权。**建议写一条对照测试**：对同一对 (requester, target)，断言单查与批查可见性一致。
- 契约链 1 条新增也要走全链（不能只改 `assembly.rs`）。

#### 实施记录（2026-12-13，P2）

**落地范围**（1 个端点，真实现，非桩）

- 开关：`synapse-common/src/config/experimental.rs:36-47` 新增 `msc4536_enabled`（默认 `false`，
  `Default` 与默认值测试同步：`:298`、`:338-339`）。
- 能力宣告：`synapse-services/src/capability_governance/capabilities.rs:237-241`
  （`manifest_has_route` 与开关同时成立才 `true`）+ `versions.rs:71` 写入
  `/versions`、`/capabilities` 的 `unstable_features`；`docs/sdk/discovery.md:61`、`:154`
  两个快照块同步为 `false`。
- handler：`synapse-web/src/routes/handlers/profile_query.rs`（327 行，含 9 个单测），
  模块挂在 `handlers/mod.rs`，路由注册在 `assembly.rs:266-271`。
- 集成测试：`tests/integration/api_profile_query_tests.rs`（309 行，6 个用例），
  `tests/integration/mod.rs` 注册模块。

**校验链与语义**（顺序即错误优先级）

1. `ensure_enabled`（`profile_query.rs:45`）：开关关闭 → `404 M_UNRECOGNIZED`。
2. 限流：复用 profile 写端点的 `rc_profile` 桶（`account_compat.rs` 的
   `take_rc_profile_token` —— 可见性由 `pub(super)` 提升，避免另立一套配额）。
3. `read_body`（`:60`）：`MAX_BODY_BYTES = 64 KiB`（`:40`），用 `+1` 字节探测真超限，
   超限 → `413 M_TOO_LARGE`；`serde_json` 失败 → `400 M_NOT_JSON`；Content-Type 非 JSON
   → `400 M_NOT_JSON`（允许 `application/json; charset=...`）。
4. `parse_request`（`:84`）：缺 `users` → `M_MISSING_PARAM`；非对象 / `users` 非数组 /
   空数组 / 超 `MAX_USERS=100`（`:34`）/ 元素非字符串 / id 形状非法 → `M_BAD_JSON`；
   `fields` 缺省或 `null` → `None`，否则 `1..=MAX_FIELDS(30)`（`:36`）、每项
   `1..=MAX_FIELD_BYTES(255)`（`:38`）；`users` 与 `fields` 均去重且保持首次出现顺序。
5. `validate_user_id_entry`（`:134`）：`@localpart:server`，两者非空、总长 ≤ 255。
6. `query_local_profiles`（`:169`）：按 `user_server_name`（`:163`，取**第一个** `:` 之后的
   server，兼容 `host:port` 与 IPv6 字面量）过滤 `server == ctx.server_name`，远端直接省略，
   **handler 内无任何联邦调用**；可见性走单查端点内部用的同一条
   `can_view_profile_for_requester_batch`，单个 `get_profile` 失败只 `tracing::warn!` 后跳过。
7. `project_profile`（`:149`）：只输出 `PUBLIC_PROFILE_FIELDS`（`:43`，`displayname` /
   `avatar_url`），投影为空（无资料 / 全空串 / 只点了非公开字段）则整条用户省略，
   绝不返回 `{}`。

**偏差说明**（4 处，均刻意，且注释里写明）

1. 配置键用 `experimental.msc4536_enabled`，不是计划里的 `enable_msc4536` —— 本段既有开关
   全是 `mscXXXX_enabled`（`experimental.rs:43-46` 有说明）。
2. 关闭时路由**仍静态注册**并返回 404，而不是"不注册"：路由表是编译期静态
   `create_router`（`assembly.rs`），运行期开关只能"注册 + 显式 404"；与 MSC3720 等既有
   开关一致，也让契约表/派生表不随配置漂移。
3. `fields` 只支持公开字段白名单：MSC 里其它字段（如 `m.tz`）本地尚未建模，点名也不返回，
   而不是返回空值。
4. 风险项「单查/批查对照测试」以**结构性复用**替代：批查调用的
   `can_view_profile_for_requester_batch` 正是单查 `can_view_profile_for_requester` 内部的
   那个函数（`account_compat.rs:58-60` 是它的单元素包装），口径不可能分叉；行为侧由
   `profile_query_omits_profiles_hidden_by_privacy_settings` 锁定。

**契约链同步**（1 条新增路由的全链产物，均按 `gen_derived_routes.py` docstring 的顺序重生成）

| 产物 | 变化 |
|---|---|
| `derived_route_table_always.inc.rs` | +1 行；派生表 1001 → **1002** 行，去重 999 → **1000** |
| `tests/unit/fixtures/ledger_export/{default,worker,all}.json` | 各 +1 条（golden default 916 → **917**） |
| `tests/unit/fixtures/ledger_export_sdk/{default,worker,all,manifest}.json` | 各 +1 条（sdk all 985 → **986**） |
| `ROUTE_CONTRACT.md` | 总览 999/795/775 → **1000/796/776**；逐模块清单 +1；附录 B 与 E.12 同步 |
| `API_COVERAGE_REPORT.md` | TOTALS / CLIENT / UPSTREAM_CLIENT 三个生成块（用户模块 23 → 24） |
| `docs/openapi/route-table.json` / `route-table-sdk.json` | **917** / **986** 行 |
| `docs/synapse-rust/ROUTE_HANDLERS.json` | +1 条（`post_profile_query`） |

**验证**

```bash
cargo test -p synapse-web --lib profile_query                                    # 9/9
cargo test -p synapse-services --features test-utils --lib capability_governance # 绿（含 msc4536 能力位）
cargo run --bin synapse_ledger_export -- --profile={default,worker,all} ...      # 三档 fixture 重生成
python3 scripts/contract/gen_derived_routes.py --check                           # 配对认证绿
bash scripts/contract/check_route_contract.sh                                    # 除"相对 HEAD 漂移"外全绿
env -u TEST_DB_TEMPLATE_SCHEMA -u TEST_ISOLATED_SCHEMAS TEST_DATABASE_URL=... \
  cargo test --test integration --features="test-utils privacy-ext voice-extended voip-tracking beacons server-notifications" api_profile_query_tests  # 6/6
```

集成测试覆盖：默认关闭 404、缺 token 401、批量正查（`fields` 裁剪 + 未知用户/远端用户省略）、
四类非法 body（`M_MISSING_PARAM` / `M_BAD_JSON` / `M_NOT_JSON` / `413`）+ 错误 Content-Type、
隐私设置隐藏（他人不可见、本人可见）、guest token 可用。

**变异自证**（两处都先红后绿，证明用例不是摆设）

1. 把 `query_local_profiles` 的可见性判断恒真 → `profile_query_omits_profiles_hidden_by_privacy_settings`
   立即红（`{"profiles":{"@pq_priv_alice…":{"displayname":"Alice Private"}}}` vs 期望 `{}`）。
2. 把 `parse_request` 的 `fields` 强制置 `None` → `profile_query_returns_visible_local_profiles_and_omits_others`
   红（只点 `displayname` 却多返回 `avatar_url`）。

---

### IMP-04 · MSC4388 限流 + 可配 TTL + auth 响应

**优先级：P2**

#### 5.4.1 上游依据

- **#20404**（v1.166.0rc1，Feature）：
  > *Update experimental MSC4388 (sign-in with QR code) implementation to add rate limiting, configurable session TTL, and correct auth responses.*

#### 5.4.2 本地现状（已核查）

`synapse-services/src/msc4388_rendezvous.rs`：

| 项 | 本地 | 差距 |
|---|---|---|
| TTL | **硬编码** `MSC4388_SESSION_TTL_MS = 2 * 60 * 1000`（`:24`） | ❌ 不可配 |
| 并发上限 | `MAX_UNAUTHENTICATED_SESSIONS = 1000`、`MAX_TOTAL_SESSIONS = 2000`（`:28`/`:36`） | ✅ 已有（但也是硬编码） |
| 载荷上限 | `MSC4388_MAX_PAYLOAD_BYTES = 4096`（`:20`） | ✅ 已有 |
| txn id 上限 | `MAX_TXN_IDS_PER_SESSION = 100`（`:41`） | ✅ 已有 |
| **限流** | **无** | ❌ **完全缺失** |
| auth 响应 | 有 `authenticated` 标志与 `constant_time_eq` | 需按 MSC 修正响应内容 |

#### 5.4.3 设计

**配置**（对齐同类实现的字段命名，落到本仓 `rendezvous` 段）：

```yaml
rendezvous:
  msc4388_enabled: true
  session_ttl_ms: 120000          # 原硬编码 2min，改为可配（默认值不变）
  max_unauthenticated_sessions: 1000
  max_total_sessions: 2000
  # 新增：每 IP 限流（仅 MSC4388 这一路）
  rate_limit:
    enabled: true
    per_second: 10                # 每 IP 每秒恢复的配额
    burst: 20                     # 突发上限
```

> **保留旧常量作为默认值**：`session_ttl_ms: 120000` 与现在的行为完全一致 ⇒ 默认无行为变更，避免影响现网。

**限流实现**：复用本地已有的 `rate_limit` 基础设施（`synapse-web/src/middleware/rate_limit.rs` 已按 IP 取桶，且有 `trusted_proxies` 处理）。**不要**另写一套计数器。

**auth 响应修正**：逐项比对 MSC4388 的响应要求。至少确认：
- 未认证创建会话时，discovery 响应应告知「不能创建」（若启用 `authenticated_only` 语义）
- 认证失败返回 `401`，不是 `403`
- 会话创建成功返回的 `expires_in_ms` 应反映**配置值**而非常量

#### 5.4.4 涉及模块

| 文件 | 改动 |
|---|---|
| `synapse-common/src/config/` | `rendezvous` 段新增字段 |
| `synapse-services/src/msc4388_rendezvous.rs` | TTL 参数化（构造时传入，不再直接用常量） |
| `synapse-web/src/routes/msc4388_rendezvous.rs` | 接入限流 + auth 响应修正 |
| `synapse-services/src/wiring/` | 装配时传配置 |

**路由**：**不新增**（端点是既有的）⇒ **不触碰契约链**。这是本项最轻的改动。

#### 5.4.5 实施步骤

1. 配置字段 + 默认值（保持现行为）。
2. `Msc4388SessionStore` 改为持有 `ttl_ms` 字段（而非读常量）。
3. 接入限流中间件（按 IP）。
4. 修正 auth 响应码与 `expires_in_ms`。
5. 测试。

#### 5.4.6 验证方式

| 用例 | 期望 |
|---|---|
| 默认配置下 TTL | 仍是 120s（**回归测试，确保默认不变**） |
| 配 `session_ttl_ms: 300000` | `expires_in_ms` 反映 300000 |
| 单 IP 超过 burst | `429` + `Retry-After` |
| 未认证 + `authenticated_only` | discovery 告知不能创建 |
| 错误 token | `401`（不是 403） |

```bash
cargo nextest run -p synapse-services --lib -E 'test(/msc4388/)'
cargo nextest run --profile ci --all-features --test integration -E 'test(/msc4388/)'
```

#### 5.4.7 风险

- **默认值必须保持不变**：现网若有客户端依赖 2min TTL，改默认值会破坏登录流程。所有新配置项都以「等于当前常量」为默认。
- 限流接入点要在**token 校验之前**（避免坏 token 也能打到校验逻辑），但要在**IP 解析之后**（依赖 `trusted_proxies`）。
- 不要与 `rate_limit.yaml` 的 section 级替换机制冲突：`rendezvous.rate_limit` 应走**自己**的配置读取路径，不要塞进 `rate_limit.endpoints`（后者会被 `rate_limit.yaml` 整体替换）。

#### 实施记录

**配置层**：新增 `rendezvous:` 段（`synapse-common/src/config/rendezvous.rs`）。

- 默认值常量与旧硬编码逐字相等：`:13` `DEFAULT_SESSION_TTL_MS = 2 * 60 * 1000`、
  `:19` `DEFAULT_MAX_UNAUTHENTICATED_SESSIONS = 1000`、`:22` `DEFAULT_MAX_TOTAL_SESSIONS = 2000`；
  新增限流默认 `:25` `DEFAULT_RATE_LIMIT_PER_SECOND = 10`、`:28` `DEFAULT_RATE_LIMIT_BURST = 20`。
- `:34` `RendezvousConfig { session_ttl_ms, max_unauthenticated_sessions, max_total_sessions, rate_limit }`、
  `:68` `RendezvousRateLimit { enabled, per_second, burst }`，均 `#[serde(deny_unknown_fields)]`
  且每个字段带 `#[serde(default = "...")]`，空段即等于旧行为。
- `synapse-common/src/config/mod.rs:41` 声明模块、`:102` 导出、`:164` 挂到 `Config`。

**校验层**：`synapse-common/src/config/rendezvous.rs:70`（`RendezvousConfig::validate`，由
`validation.rs:53` 调用）—— `session_ttl_ms` 必须落在 `1..=MAX_SESSION_TTL_MS`（MSC 规定
会话上限 5 分钟）；两个 cap ≥1 且 `max_total_sessions >= max_unauthenticated_sessions`；
`rate_limit.enabled` 时 `per_second`/`burst` ≥1。启动即拒错，而不是等到第一次建会话才 panic。
校验放在 `rendezvous.rs` 而不是 `validation.rs`：后者已贴着 600 行的文件棘轮上限。

**服务层**：`synapse-services/src/msc4388_rendezvous.rs`。

- `:32` `MSC4388_SESSION_TTL_MS` 保留为 `DEFAULT_SESSION_TTL_MS` 的公开别名（既有调用/测试仍可引用）；
  私有 `MAX_UNAUTHENTICATED_SESSIONS` / `MAX_TOTAL_SESSIONS` 删除，改由 `:40` `Msc4388Limits`
  承载（`:49` `Default` 等于旧常量、`:59` `From<&RendezvousConfig>`）。
- `Msc4388RendezvousStore` 多一个 `limits` 字段：`:159` `new()`（内置上限）、`:164` `with_limits()`；
  `create()` 用 `limits` 判上限，`:194` `expires_in_ms` 直接取配置 TTL（不再读常量）。
- `synapse-services/src/rendezvous_service.rs:110` 构造签名增加 `Msc4388Limits`；
  `synapse-services/src/wiring/admin.rs:262-265` 从 `config.rendezvous` 转换注入。

**Web 层**：`synapse-web/src/routes/msc4388_rendezvous.rs`。

- `:55` 端点标识 `RATE_LIMIT_ENDPOINT_ID = "msc4388_rendezvous"`，`:63` 在 `.with_state(state)`
  之前挂 `rate_limit_layer`；`:71` 该中间件按 `rendezvous.rate_limit` 取桶。
- 顺序是「关闭态放行 → 限流 → 401/403 → 业务」：`msc4388_mode: off` 或 `rate_limit.enabled: false`
  直接 `next.run()`，因此灰度前的探测不会拿到与功能无关的 429；限流层位于
  `OptionalAuthenticatedUser` **之前**，坏 token 无法先消耗一次 token 校验。
- IP 归因复用 `crate::utils::ip::effective_client_ip`（与全局限流器、登录锁定同一套
  `trusted_proxies` / `ip_header_priority`），桶复用 `CacheManager::rate_limit_token_bucket_take`
  —— Redis 可用时天然跨实例共享；配置了 `backend = redis` 但 Redis 不可用时按既有
  `fail_open_on_error` 语义处理，默认放行（MSC4388 自身还有进程内会话上限兜底）。
- 拒绝时返 429 + `Retry-After`，并打 `event = "rate_limit_rejected"` 的 warn（与全局限流器同字段）。
- **auth 响应**无需改代码：`OptionalAuthenticatedUser`（`synapse-web/src/routes/extractors/auth.rs:131`）
  对坏 token 已返回 `401 M_UNKNOWN_TOKEN`，而不是降级成匿名；`authenticated` 模式下匿名创建仍是
  403 `M_FORBIDDEN`（MSC 的「已启用但不允许你创建」），discovery 也按模式回 `create_available`。

**三处与计划草案的偏差**（均为避免双开关/无法表达的字段）：

1. `rendezvous:` 段**不含** `msc4388_enabled`。本仓的功能开关已经是三态
   `experimental.msc4388_mode`（`off`/`open`/`authenticated`），再放一个布尔开关会重演
   `media.url_preview_enabled` vs `experimental.msc4452_enabled` 那种双真相源问题。
2. 限流是**单条** per-IP 规则（`enabled` / `per_second` / `burst`），不是上游的
   `msc4388_rc_create`（0.1/s）+ `msc4388_rc_requests`（5/s）两条桶：本地
   `rate_limit_token_bucket_take` 的 `per_second` 是整数，表达不了 0.1/s，拆两条只会得到
   「同一个端点按路径再分两桶」的假精度。
3. 上游把这几个旋钮放在 `experimental:` 下，本仓放到独立的 `rendezvous:` 段；理由同上——
   `experimental` 段在本仓只放**开关**，数值旋钮一律进各自的功能段（`media`、`presence` 同例）。

**验证**：

```bash
cargo nextest run -p synapse-common --lib -E 'test(/rendezvous/)'
cargo nextest run -p synapse-services --lib --all-features -E 'test(/msc4388/)'
cargo nextest run -p synapse-web --lib --all-features -E 'test(/msc4388/)'
bash scripts/quality/preflight.sh --slow
```

新增单测锁住：默认段等于旧常量（`rendezvous.rs:156` / `msc4388_rendezvous.rs:391`）、
显式值只覆盖出现的字段（`rendezvous.rs:168`）、未知键报错（`rendezvous.rs:182`）、
非法 TTL / 倒挂 cap / 0 限流被拒（`rendezvous.rs:195` / `:210` / `:228`）、
配置 TTL 驱动 `expires_at_ms` 与 `expires_in_ms`（`msc4388_rendezvous.rs:396`）、
配置 cap 替换内置上限（`:411`）、限流在认证之前拒绝且带 `Retry-After`
（`msc4388_rendezvous.rs:344`）、关闭态不吃令牌（`:381`）。
默认值不变 ⇒ 现网行为零变更；路由未新增，契约链不受影响。

---

### 5.5 三项共同的门禁影响

| 门禁 | 影响 | 应对 |
|---|---|---|
| **路由契约链** | IMP-02（4 条）+ IMP-03（1 条）新增路由 | 每项单独 commit 同步全链；改完**提交后**复跑 `check_route_contract.sh` |
| **路由契约 gate SKIP** | `ROUTE_CONTRACT.md` 头部日期跨午夜变化 | 把那一行提交掉，否则之后每次提交都 SKIP（= 链根本没校验） |
| **admin RBAC** | 若新路由落进 admin 前缀 | 登记 `test-support/admin_rbac_write_allowlist.txt` + 重生成 decision matrix |
| **SQLx 棘轮** | IMP-01 新增多个 `query_as!`（静态，不违反）；若用 `sqlx::query()` 则计入动态 | 优先用宏；新动态站点要登记基线 |
| **文档度量** | 新增 `.rs` 文件 ⇒ `.rs 文件数` 漂移 | 提交前跑 `check_doc_metrics.py` 并同步对比文档的数字 |
| **`ts_order` 守卫** | IMP-01 的扫描查询 | 所有 `ORDER BY *_ts` 带决胜键 |
| **基线指纹** | IMP-01 改单文件基线 | 同步 `EXPECTED_BASELINE_FINGERPRINT` |

### 5.6 建议的执行顺序（含前置）

> **执行状态（2026-12-15）**：IMP-01…IMP-04 已全部完成，以下顺序保留为实施记录。

```
前置：先清掉工作区既有的 ts_order 违规（push/retry.rs:95），否则所有提交都被拦
  ↓
IMP-04（最轻，不改路由，先拿到一个完整闭环）
  ↓
IMP-03（1 条路由 + 契约链，练手契约同步流程）
  ↓
IMP-01（不改路由，但含 schema + 后台任务，独立性强）
  ↓
IMP-02（4 条路由 + 契约链 + JWT + 联邦，最重，最后做）
```

**理由**：`IMP-04` 不碰路由契约，风险最低，能最快拿到「配置化 + 限流」的完整验证；`IMP-03` 只有 1 条路由，是熟悉契约链同步的最小样本；`IMP-01` 虽大但不碰路由，适合并行；`IMP-02` 最重，放在最后避免与其它项的契约改动混在一起排障。

## 6. 建议执行顺序（差距修复 + 新特性实施 统一排序）

### 6.1 全景顺序

> **执行状态（2026-12-15）**：IMP-01…IMP-04 与 §1 的 5 项缺陷修复均已落地；以下排序保留为历史计划。

```
═══ 阶段 0：解除阻塞（必做，否则所有提交都会被拦）═══
 0. 修 push/retry.rs:95 的 ts_order 违规（缺决胜键）      ← 当前工作区既有红

═══ 阶段 1：小改动、零路由改动、拿到闭环 ═══
 1. IMP-04  MSC4388 限流 + 可配 TTL + auth 响应    P2   不改路由
 2. FED-DAG-01  /get_missing_events 递归收窄        P2   改 SQL（需 prepare）
 3. ROOM-SEM-01 房间读取语义集成测试（先测后改）     P2   可能零代码改动

═══ 阶段 2：路由契约链 ═══
 4. IMP-03  MSC4536 profile query                  P2   1 条新路由（练手契约链）
 5. IMP-02  MSC4195 LiveKit 直连                    P1   4 条新路由 + 联邦 + JWT（最重）

═══ 阶段 3：不改路由的大件 ═══
 6. IMP-01  阅后即焚（MSC2228 + 本地 burn 共存）    P1   schema + 后台任务

═══ 阶段 4：收尾与补测 ═══
 7. AS-RECOVER-01 appservice 恢复器竞态复核         P3
 8. SYNC-DL-01   device_lists 邀请后加入回归测试     P3
 9. SYNC-STICKY-01 sticky sender 懒加载 + per-room limit  P3
```

### 6.2 排序理由（不是随意排的）

| 决策 | 理由 |
|---|---|
| **阶段 0 必须最先** | `ts_order` 违规会让**所有人的提交**被 pre-commit 拦下；不修则后面每一步都在跟钩子搏斗 |
| **IMP-04 排第一** | 唯一**完全不碰路由**的项，只改配置文件与一处 TTL 参数化；能在最短时间内验证「配置化 + 限流」闭环，且**默认值不变**⇒回滚成本极低 |
| **IMP-03 排在 IMP-02 前** | 两者都要走契约链，但 IMP-03 只有 **1 条**路由。先用它走通「注解 → 派生表 → fixtures → ledger → 文档」全流程，再处理 IMP-02 的 4 条，可把契约链的排障成本压到最低 |
| **IMP-01 与路由阶段并行** | MSC2228 是**事件字段**不是路由，与契约链完全解耦，可与阶段 2 并行推进而不冲突 |
| **IMP-02 放最后** | 4 条路由 + JWT 测试向量 + 联邦防御 + 限流，任一处错都会表现为「token 无效/连不上」，排障最耗时。放在其它项已稳定后做，出问题时变量最少 |
| **阶段 4 可穿插** | 这三项都是「读代码/补测试」，不产生路由或 schema 变更，任何时候都可插入 |

### 6.3 依赖与冲突

- **FED-DAG-01 与 IMP-01 都改 SQL**：前者改 `dag.rs` 的 CTE，后者改 `unified_schema_v12.sql` + 新增 storage 文件。两者不冲突，但**分别单独提交**（都需重跑 `sqlx_prepare.sh`，混在一起会让缓存 diff 难以审阅）。
- **IMP-01 改基线文件** ⇒ 必须同步 `EXPECTED_BASELINE_FINGERPRINT`，且**不要与 IMP-02 的提交相邻**（IMP-02 也会触发大量门禁，两个红叠加难以定位）。
- **IMP-02 与 IMP-03 都动 `assembly.rs` 与派生表**：若并行开发，**必须串行提交**，否则派生表会被互相覆盖。
- **ROOM-SEM-01 若需改代码**，改动点在 `handlers/room/**`，与 IMP-03 的 profile handler 不同文件，无冲突。

### 6.4 每项提交的最小粒度

| 项 | 建议提交数 | 拆分方式 |
|---|---|---|
| IMP-04 | 1 | 配置 + TTL 参数化 + 限流 + auth 修正在一个 commit（同属一个小语义） |
| FED-DAG-01 | 1 | SQL + `.sqlx` 增量 + 测试同一 commit（否则离线编译断） |
| IMP-03 | 2 | ① 配置+handler+测试；② 路由注册+契约链全量同步 |
| IMP-01 | 3 | ① 配置+校验；② schema+storage；③ 执行器+retention 联动 |
| IMP-02 | 4 | 按 §5.2.7 的 4 个子步，每步一个 commit（5.2.7.2 必须先过测试向量） |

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

### 8.1 差距修复项

| 项 | 风险 | 缓解 |
|---|---|---|
| FED-DAG-01 改 CTE | `.sqlx` 缓存必须同步，否则离线编译失败 | `dag.rs` 与 `.sqlx/` 增量放**同一 commit** |
| ROOM-SEM-01 改错误码 | 可能把内部 500 误压成 403，掩盖故障 | 只对「明确的成员判定分支」返回 403，`sqlx::Error` 仍走 500 |

### 8.2 新特性实施项

| 项 | 风险 | 缓解 |
|---|---|---|
| **IMP-01** 改单文件迁移基线 | 不同步 `EXPECTED_BASELINE_FINGERPRINT` ⇒ 基线守卫红 | 改 SQL 与改常量在**同一 commit** |
| **IMP-01** 扫描查询排序 | 裸 `ORDER BY expiry_ts` 会触发 `check_ts_order_tiebreak.py` | 一律带决胜键（`event_id`） |
| **IMP-01** 与 retention 交互 | 只做执行器侧探测（方案 B）时，retention 大批删除会有重试窗口 | **方案 A + B 都做**（retention 主动标记 + 执行器兜底） |
| **IMP-01** 客户端兼容 | 不认识 `m.self_destruct` 的客户端会正常显示，到期消息静默消失 | 文档注明；建议客户端加 UI 提示 |
| **IMP-02** JWT 依赖 | 引入新 crate 可能与现有 `sha2` 双版本（INF-07）叠加 | **复用现有版本**，不引入第三个 `sha2` 主版本 |
| **IMP-02** room/identity 派生 | 派生错一个字节 ⇒ 客户端连不上，报「token 无效」，极难定位 | **必须**用 MSC 测试向量做逐字节断言（§5.2.7.2） |
| **IMP-02** CreateRoom 频率 | 不通话的每个成员都建一次 room | **必须**做 1 分钟缓存（不是优化，是必需） |
| **IMP-02** `voip` 耦合 | 当前 `rtc/transports` 在 `voip` 未启用时返回空数组；按上游建议删 coturn 会让 Element Call 拿不到 livekit transport | 已 **5.2.7.0 解耦**（多源组装 + 变异自证），部署文档可直接按上游建议删 coturn |
| **IMP-02** TURN 端口冲突 | coturn 与 LiveKit 内建 TURN 的 relay 端口重叠 ⇒ 部分用户连不上 | 两个 range **必须错开**（如 `49152-49200` vs `52200-52299`） |
| **IMP-02** `type` 写反 | 本仓拒收 `m.livekit`、只发 `livekit`（已弃用值）⇒ 新客户端静默忽略，通话无 SFU | **§1.3 修正**：接受 `m.livekit` 并原样下发；`livekit` 降为兼容接受 |
| **IMP-02** 端点数量 | 只做 4 条 ⇒ `delegate_delayed_leave` 返回 404 而非上游的 400 | **§5.2.7.4**：补齐 2 条，恒 400 即可 |
| **IMP-03** 可见性一致性 | 批量版与单用户版可见性不一致 ⇒ 越权 | 写对照测试：同一 (requester, target) 单查与批查结果必须一致 |
| **IMP-04** 默认值漂移 | 改 TTL 默认值会破坏现网登录流程 | 所有新配置项**默认值等于当前常量** |
| **IMP-04** 限流配置位置 | 塞进 `rate_limit.endpoints` 会被 `rate_limit.yaml` 整体替换掉 | 走**独立**配置路径（`rendezvous.rate_limit`） |

### 8.3 跨项门禁风险

| 门禁 | 触发条件 | 应对 |
|---|---|---|
| **路由契约链** | IMP-02（6 条，余 4 条）+ IMP-03（1 条） | 每项单独 commit；改完**提交后**复跑 `check_route_contract.sh` |
| **契约 gate SKIP** | `ROUTE_CONTRACT.md` 头部日期跨午夜变化 | 把那一行提交掉，否则之后每次提交都 SKIP（链根本没校验） |
| **admin RBAC** | 新路由若落进 admin 前缀 | 登记 `test-support/admin_rbac_write_allowlist.txt` + 重生成 decision matrix |
| **SQLx 棘轮** | IMP-01 若用 `sqlx::query()` 而非宏 | 优先用 `query_as!` 等宏；新动态站点必须登记基线 |
| **文档度量** | 新增 `.rs` 文件 | 提交前跑 `check_doc_metrics.py` 并同步对比文档的数字 |
| **多会话并发** | 本仓有其它会话在改 | **只 `git add` 自己的文件**（显式 pathspec）；提交后必 `git status` |
| **单文件基线** | IMP-01 改 `unified_schema_v12.sql` | 同步 `EXPECTED_BASELINE_FINGERPRINT`；新列用可空或带默认值 |

---

## 附录 A：上游 v1.167.0 / v1.166.0 变更条目全量映射

| PR | 类型 | 摘要 | 本地映射 |
|---|---|---|---|
| #20569 | Feature | MSC4195 LiveKit 端点 + `advertise_msc4195_stable` | **§5-IMP-02（已决策实现）** |
| #20376 | Feature | sticky event senders 进 sliding sync 懒加载成员 | **本地未实现**（`sync_service/sticky_inject.rs` 仅 47 行，无 sender 与 per-room limit 处理）→ §2.4 |
| #20453 | Bugfix | initial /sync 不返回被撤回邀请的 leave | **未取证**（`include_leave` 存在，无该场景测试） |
| #20458 | Bugfix | appservice 恢复器早于调度器启动 | **§2.3** |
| #20493 | Bugfix | retention 清掉的事件阻塞后续 MSC2228 过期 | **§5-IMP-01（已决策实现，`vanished_ts` 是该 bug 的正面解法）** |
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
| #20531 | Internal | CI 固定 Python 版本 | 不适用（无 Python 构建） |
| #20532 | Internal | CI 脚本用 VSCode 自动格式化 | 不适用 |
| #20533 | Internal | Schema Diff CI 假阳性 `pg_attver` | 不适用 |
| #20539 | Internal | PyO3 Cargo CI 构建 | 不适用 |
| #20540 | Internal | 校验 signed json 签名的脚本 | 不适用（开发脚手架，本地无对应工具链） |
| #20545 | Internal | 联邦 `Authorization` 在 Rust 侧按**实发** body 签名 | §3 已免疫（`synapse-federation/src/client.rs:440` 用 `canonical_federation_request_bytes` 签同一份 body） |
| #20556 | Internal | `state_groups_state` 支持读空 event_id | §3 不适用（本地无该表，全局搜 `state_groups_state` 零命中） |
| #20557 | Internal | 配置 schema 支持未文档化选项 | **有意差异**：本地 `synapse-common/src/config/mod.rs:136` 用 `deny_unknown_fields`，未知顶层键直接报错 |
| #20565/#20571/#20572 | Internal | `rust/Cargo.toml` 最低依赖版本修正 + CI 校验 | 不适用（本仓独立 workspace，MSRV 由 `Cargo.toml` 的 `rust-version` 自管） |
| #20567 | Internal | 联邦客户端的 server name Rust 解析器 | 本地等价实现：`routes/validators.rs:195` `validate_server_name` + `client.rs:314` `parse_host_port` |
| #20568 | Internal | IP 字面量联邦目的地的 Rust 黑名单 | §3 已免疫（`client.rs:274-307` 拒绝**全部** IP 字面量，比上游更严） |
| #20576 | Internal | 取消 Rust future 即中止 Rust 任务 | §4 不适用（本地纯 tokio，无 PyO3 边界） |
| #20579 | Internal | `add_local_messages_from_client_to_device_inbox` 简化 | 不适用 |
| #20404 | Feature | MSC4388 限流 + 可配 TTL + auth 响应 | **§5-IMP-04（已决策实现）** |
| #20405 | Feature | `synapse_thread_cpu_seconds_total`（按线程类型报 CPU 时间） | **本地已实现**（`synapse-common/src/thread_cpu_metrics.rs`，模块注释直接引 #20405） |
| #20332 | Feature | MSC4536 profile query | **§5-IMP-03（已决策实现）** |
| #20299 | Feature | AS 代理 `/rtc/transports`、`/rtc/livekit/*` 允许 guest | 与 §1.4 / §1.5 相关：本仓这两条路由 `allow_guest` 语义需与 AS 遮蔽问题一起解决 |
| #20282 | Bugfix | 联邦媒体 multipart 分块下载 | §4 未取证 |
| #20429 | Bugfix | 媒体下载失败留空文件 | §4 需单独核查 |
| #20402 | Bugfix | SIGHUP 后日志中断 | **未取证**（本地 SIGTERM 有 `SIGTERM_QUICK_REFERENCE.md`；SIGHUP 行为未核） |
| #20435 | Bugfix | 旧 token 的 sync 漏 membership | **未取证** |
| #20436 | Bugfix | MSC4242 `/get_missing_events` 跨房事件 | **§1.1 相邻证据**（上游修的是 MSC4242 state DAG 端点；本仓只有经典 v1 端点，缺口是本仓自写 CTE 漏约束，**不是**此 PR 的残留） |
| #20476 | Bugfix | 空 `m.invite_permission_config` 抢占 MSC4155 | **未取证** |
| #20477 | Bugfix | notary 缺 `minimum_valid_until_ts` 被拒 | §3 本地已免疫 |
| #20487 | Bugfix | `device_lists.changed` 邀请后加入 | **§2.2** |
| #20499 | Bugfix | `/leave` 等未在房间时 500 | **§2.1** |
| #20389 | Bugfix | `RemoteHandler` 断连 | 不适用 |
| #20390 | Bugfix | admin 统计 API 在无统计时 500 | **未取证** |
| #20245 | Docs | admin API：单用户限流覆盖仅作用于发消息 | 文档项；本地无该 admin 覆盖端点 → 不适用 |
| #20482 | Docs | MSC4143 transports 端点可跑在 worker 进程上 | 不适用（本仓无 worker 进程模型）；结论与 §1.5 的返回口径相关 |
| #20491 | Internal | SIGHUP 重建 TLS context | 不适用（TLS 由反代终止） |
| #20495 | Internal | PG18 `device_lists_changes_in_room` 统计 | §4 |
| #20475 | Internal | bug 报告模板加 "ESS" | 不适用（仓库流程项） |
| #20490 | Internal | `experimental_features.server_announcements.room_avatar_path` 当前无效 | 不适用（本地无 `server_announcements` 配置段） |
| #20505 | Internal | 发布流程去掉无用的 tag 检查 | 不适用 |
| #20509 | Internal | 每个测试结束跑 homeserver shutdown handler | 不适用（本地无 Python 测试基建） |
| #20511 | Internal | CI 弃用 `apt-key`（Ubuntu 26.04 已移除） | 不适用 |
| #20513 | Internal | 降低跑单测的内存占用 | 不适用 |
| #20522 | Internal | `portdb` CI job 升级 PG 客户端 | 不适用 |

> **覆盖率自证**：`v1.167.0rc1` **33 条**（其中 `#19997/#19998`、`#20565/#20571/#20572` 是两处多 PR 合并条目）
> \+ `v1.166.0rc1` **26 条** = **59 条**，去重后 **62 个 PR 号**，上表逐条覆盖、无遗漏。
> 两个正式版（`v1.167.0`、`v1.166.0`）原文均写 "No significant changes since ...rc1"，不新增条目。
>
> **「未取证」共 6 项**：`#20453`、`#20581`、`#20390`、`#20402`、`#20435`、`#20476`。本文不把它们写成缺陷，
> 也不把它们算作已对齐；另有 `#20282` 在 §4 标为未取证、`#20429` 标为需单独核查，不计入这 6 项。

---

## 附录 B：与既有文档的关系

| 文档 | 关系 |
|---|---|
| `docs/synapse-rust-vs-synapse-comparison.md` | 主对照文档，覆盖至 v1.165.0 + v1.166.0rc1。**本文应作为其 v1.166.0/v1.167.0 增量补丁**，建议在 §1–§10 完成后合并进该文档的 §5 待办表 |
| `docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md` | living audit，与本文无重叠（本文是**上游对齐**维度，审计是**内部缺陷**维度） |
| `docs/audit/INDEX.md` | 若本文结论后续被引用，需在其中登记 |
| `Tjg/docs/superpowers/reviews/2026-12-04-synapse-rust-remediation-tracker.md` | 134 条内部整改清单，与本文正交 |

---

## 附录 C：上游取证方法与更正记录（2026-12-12 第二轮）

### C.1 取证方法

第一轮的结论只能基于 `CHANGES.md` + `config_documentation.md` 的**文字转述**，遇到「上游到底怎么实现的」
（例如端点是否存在、默认是否注册、字段是否校验）就只能写「未取证」。第二轮把上游源码整份取下来离线核对：

```bash
# 1) 浅克隆目标 tag 的完整源码（仅一次，约几十 MB）
git clone --depth 1 --branch release-v1.167 \
  https://github.com/element-hq/synapse.git /tmp/synapse-upstream

# 2) 取文档（配置说明与升级说明，含 v1.165 起的弃用声明）
curl -sSL \
  https://raw.githubusercontent.com/element-hq/synapse/release-v1.167/docs/usage/configuration/config_documentation.md \
  -o /tmp/cfg167.md
```

本轮实际核对的 5 个上游文件：

| 上游文件 | 核对内容 |
|---|---|
| `synapse/config/matrixrtc.py` | `MatrixRtcConfig` / `Transports` 的字段校验、`livekit_proxied_to_appservice` 的生效条件、`advertise_msc4195_stable` 的有效值规则 |
| `synapse/rest/client/matrixrtc.py` | 6 条端点的路由注册（stable `v1` + unstable）、`allow_guest`、返回载荷形状、unstable transports 的注册条件 |
| `synapse/handlers/matrixrtc_livekit.py` | `get_token` 的转发/错误中继/slot 映射，以及 `delegate_delayed_leave` 的真实实现 |
| `synapse/federation/transport/server/federation.py` | 联邦 `get_token` servlet 的默认实现与限流开关 |
| `synapse/storage/databases/main/event_federation.py` | 经典 v1 `get_missing_events` 的房间前置过滤（`:2161-2218`）与 MSC4242 state DAG 查询（`:1261`） |

### C.2 本轮更正的 6 处错误主张

| # | 第一轮（release note 转述）的写法 | 第二轮（源码取证）的结论 | 影响面 |
|---|---|---|---|
| 1 | 暗示 `type: m.livekit` 是**笔误**、本仓拒收是对的 | **反了**：`m.livekit` 自 v1.165 起是**稳定**值，`livekit` 才是弃用值；上游 `type` 是 `StrictStr` 不枚举、原样下发 | 升级为缺陷 **§1.3（P2）** |
| 2 | 「联邦 `get_token` 每 origin 5 次/秒、burst 20」 | **无出处**，上游该 servlet 只有 `RATELIMIT = True`，走通用联邦限流；具体速率由 `rc_federation` 配置决定 | §5.2.4 已改为「复用通用联邦限流」 |
| 3 | 「`delegate_delayed_leave` 上游尚未实现」 | **上游有这两条端点**（stable + unstable），默认实现是恒 `400 M_INVALID_PARAM`（`raise no_local_sfu_error()`） | §1.2 / §5.2.1 由「SHOULD」改为「端点缺口」 |
| 4 | 「`advertise_msc4195_stable` 控制是否宣告 flag」 | 只在 **AS 代理**场景有意义：上游内置端点时**恒宣告**，该配置仅在 `livekit_proxied_to_appservice` 为真时决定代理侧是否宣告 | §5.2.7.1 补「与上游口径的差异（有意保留）」 |
| 5 | `#20436` 记为本仓 `/get_missing_events` 缺口的**来源** | #20436 修的是 **MSC4242 state DAG** 那条**新**端点；本仓只有经典 v1 端点，缺口是本仓自写递归 CTE 漏了上游 `:2161-2218` 早就有的 `room_id` 约束 | §1.1 增「归因更正」，附录 A 改标签 |
| 6 | 附录 A 自称「全量映射」（暗含 60 条）、「未取证 9 项」 | 实际 **59 条 / 62 个 PR 号**；未取证 **6 项**。原表把 `#20531–#20572` 压成一行并统称「CI / 打包」，掩盖了 `#20545`（联邦签名体）、`#20556`（`state_groups_state`）、`#20557`（配置 schema）、`#20567`（server name 解析）、`#20568`（IP 黑名单）这 5 条**与实现相关**的条目 | 附录 A 已展开为逐条 |

### C.3 由此新增的 3 个缺陷项

第二轮取证不只是「纠正措辞」，还发现了第一轮完全没登记的问题——均由**逐行比对上游实现与本仓实现**得出：

| 新项 | 发现方式 |
|---|---|
| **§1.3 RTC-CFG-01** | 读上游 `Transports` 校验规则与 `docs/upgrade.md` 的 v1.165 弃用声明，对比本仓 `matrix_rtc.rs:110-116` 的判红文案 |
| **§1.4 RTC-AS-01** | 读上游 `livekit_proxied_to_appservice` 的「默认 servlet 不注册」语义，对比本仓 MSC4512 的 router fallback 注册顺序（`assembly.rs:320` 自陈"only resolved after every real route has been tried"） |
| **§1.5 RTC-DISCOVERY-01** | 读上游两条 transports 路由的**不同返回形状**（`transports` vs `rtc_transports`）与注册条件，对比本仓两条路径共用同一 handler |
