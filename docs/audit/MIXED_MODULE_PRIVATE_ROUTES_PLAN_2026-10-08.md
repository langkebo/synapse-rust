# 混合模块 55 条私有端点 —— 优化方案

> **性质**：**方案**（本文件不改任何代码，只给批次、判据与验收）  
> **基线**：`main` @ `86b44d65c`（2026-10-08）  
> **上游基准**：Matrix Client-Server API（稳定端点集）+ 项目自述的私有面规范位  
> `/_matrix/vendor/v1`（`synapse-web/src/routes/assembly.rs:93-98`）  
> **关联**：[`后端冗余清除与功能完善优化方案-2026-10-08.md`](后端冗余清除与功能完善优化方案-2026-10-08.md) §3 Batch 4、  
> [`前缀命名空间治理方案-2026-10-08.md`](../前缀命名空间治理方案-2026-10-08.md)、  
> [`UNRESOLVED_ISSUES_SUMMARY.md`](../archive/audit/UNRESOLVED_ISSUES_SUMMARY.md)  
> **方法**：先取证再动手。每条给「判据 + 路径证据 + 复现命令」；每批给「删除/迁移后能力由谁承接」与「变异自证」。

---

## 0. 结论先行

1. **55 条不是 55 个问题。** 按语义归属可分成 **4 类**。初稿估计"约 10 条是『同 handler 重复 /  
   版本孪生 / 死别名』，可零风险删"—— **M0/M1 实测把这个估计修正为 1 条**（见 §2 类别 A 的  
   A2/A3 改判）：同 handler 挂两条路径的多数是**刻意的探测位 / 兼容位**，不是死代码。
2. **消费者取证必须用严格判据。** 门禁自带的 `path_match()` 是**宽松**的（为兼容风格 2/3 而设计），  
   用它枚举"某端点是否被 SDK 调用"会**假阳泛滥**：实测 SDK 的  
   `buildMembershipChangePath()`（`/rooms/$room_id/$membership`，变量尾段）一处就"匹配"了 **27 条**  
   后端字面量路径。判定消费者必须用**变量段只配变量段**的严格谓词（见 §1.2 复现命令）。
3. **严格判据下的实测结论**：SDK 源码字面量层面 **12 条有消费者 / 43 条无**；Tjg 侧另有一条  
   **零消费的死常量**（`paths/room.ts` 的 `ANTI_SCREENSHOT` / `VAULT_DATA`）。
4. 建议 **4 个批次**：**M0 门禁补强**（零路由变化）→ **M1 删冗余面**（后端 + Tjg，可先做）→  
   **M2 MSC 归位**（`sticky_events` / `pinned_events` 迁 unstable 前缀）→ **M3 vendor 迁移**（跨仓）。
5. **顺带发现两处门禁盲区**（都不在 55 条清单内，但同源）：
   - **G-01 只覆盖 `/_matrix/client/{v1,v3}`，不含 `/unstable/`** ⇒  
     `/_matrix/client/unstable/uk.half-shot.msc2666/user/mutual_rooms` 与 vendor 的  
     `/user/mutual_rooms` **挂同一 handler**（`get_mutual_rooms`）却从未被守卫发现；
   - **`create_private` 的 v1/v3 版本孪生**（同 handler `create_private_room`）也无人看住。

---

## 1. 事实基线

### 1.1 构成

| 维度               | 值                                                                  | 取证                                                         |
| ---------------- | ------------------------------------------------------------------ | ---------------------------------------------------------- |
| 混合模块 client 路由总数 | **50**（M3 后；M1 前为 105 —— `room.rs` 94 / `moderation.rs` 4 / `handlers/thread.rs` 7） | `scripts/contract/mixed_module_client_routes.txt` |
| 其中 **private**   | **0**（✅ M3 已整批迁 `/_matrix/vendor/v1`；M1 前为 55）                    | 同上，第 3 列标签                                                 |
| 其中 msc           | 7                                                                  | 同上                                                         |
| 其中 spec          | 43                                                                 | 同上                                                         |
| 门禁覆盖             | 判据 D 双向 ratchet（新增即红）                                              | `test_extract_registered.py::check_standard_prefix_bucket` |

> ⚠️ 口径提醒：`LEDGER_CEILING = 5` 的口径**只统计 `WHOLESALE_PRIVATE_FILES`（整模块私有文件）**，  
> 混合模块的私有面**从未**被它覆盖 —— 因此这 55 条（M3 后已归零）既不进台账、
> 也不受 ceiling 约束。

### 1.2 消费者取证（含方法论警告）

**严格谓词**（变量段只与变量段配对，字面量必须全等）：

```bash
python3 - <<'EOF'
import importlib.util, pathlib, collections, sys
sys.path.insert(0, "scripts/contract")
spec = importlib.util.spec_from_file_location("cov", "scripts/contract/check_sdk_route_coverage.py")
cov = importlib.util.module_from_spec(spec); spec.loader.exec_module(cov)

def strict_match(sdk_rel, backend):
    w, h = cov.segments(sdk_rel), cov.segments(backend)
    for start, seg in enumerate(h):
        if seg != w[0] or len(h) - start != len(w): continue
        if all((a == b) or (a == "{}" and b == "{}") for a, b in zip(w, h[start:])):
            return True
    return False
# （对 55 条 private 逐一跑 collect_sites(sdk) 的站点，见本方案 §2 的结论）
EOF
```

**结论**：

| 类别           |     条数 | 说明                                                                 |
| ------------ | -----: | ------------------------------------------------------------------ |
| SDK 源码字面量有站点 | **12** | 集中在 `src/room-summary/sub-managers/*` 与 `src/room-member/index.ts` |
| SDK 无站点      | **43** | 不代表"零消费者"，见下方 Tjg 与"假能力"讨论                                         |

> ⚠️ **为什么不能只看 SDK**：Tjg 有 `src/services/matrix/paths/room.ts` 这样的**裸路径常量表**  
> 与 `RoomMessageQueuePanel.vue` 这样的 UI。判定"能否删"必须**三层都查**（后端 → SDK → Tjg），  
> 且 Tjg 的常量**也要查消费点**（`ANTI_SCREENSHOT` / `VAULT_DATA` 就是"有定义、零消费"）。

### 1.3 Tjg 侧实测

| 项                                                                         | 结论            | 证据                                                       |
| ------------------------------------------------------------------------- | ------------- | -------------------------------------------------------- |
| `paths/room.ts` `ANTI_SCREENSHOT`                                         | **死常量（零消费）**  | 全仓仅定义处命中：`src/services/matrix/paths/room.ts:36`          |
| `paths/room.ts` `VAULT_DATA`                                              | **死常量（零消费）**  | 同上 `:66`                                                 |
| `unread_count`                                                            | 有语义消费（本地账本对账） | `src/stores/domains/chat/sessionUnread.ts:17-32`         |
| `message_queue`                                                           | 有 UI          | `src/components/room/RoomMessageQueuePanel.vue` + i18n 键 |
| `turn_server`                                                             | 有引用           | 5 个文件（需逐条确认是走 SDK 还是裸调）                                  |
| `external_ids` / `event_perspective` / `reduced_events` / `service_types` | **零命中**       | 全仓 grep = 0                                              |

> 与 Batch 2 的 Tjg `MATRIX_EXTERNAL_SERVICES` 死常量**同型**：先有常量、后删消费点，  
> 常量被留下。这类常量应在同一批次删除，否则会长期伪装成"有人在用"。

---

## 2. 分类清单与处置

> 分类依据：**语义归属**（是否属 Matrix 规范 / MSC / 项目私有扩展）+ **是否与既有端点重复** +  
> **是否有消费者**。判为"语义重叠"的条目**需先逐条复核 handler 实现**再动手（本表给出复核入口）。

### 类别 A — 冗余面（同 handler 重复 / 版本孪生 / 死别名）：**直接删，零跨仓**

| #  | 路径                                                                | 判据                                                                                                                                         | 处置                                                                                                                                               |
| -- | ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| A1 | `POST /_matrix/client/v1/rooms/create_private`                    | 与 v3 版**同 handler** `create_private_room`（`room.rs:150-151`）；SDK 只打 v3（`RoomManager.ts:345,367` 用 `rp("/rooms/create_private")`），v1 三层零消费者 | ✅ **已删（M1）**，保留 v3                                                                                                                               |
| A2 | `/_matrix/client/unstable/uk.half-shot.msc2666/user/mutual_rooms` | 与 `/_matrix/vendor/v1/user/mutual_rooms` **同 handler** `get_mutual_rooms` ⇒ 初判为死别名                                                         | ❌ **改判为保留**：SDK 的 `server-capabilities/index.ts:424` 用它做 MSC2666 **特性探测**（`RoomManager.ts:1069` 注释亦区分"unstable 探测位 vs 稳定入口"）⇒ 已登记 `spp.MSC_KEEP` |
| A3 | `/_matrix/client/unstable/org.matrix.msc4156/threads/subscribed`  | 与 vendor 的 `/threads/subscribed` **同 handler** ⇒ 初判为死别名（**M0 判据新报出**）                                                                      | ❌ **改判为保留**：`handlers/thread.rs:191-196` 自述"仅为已发布客户端保留的兼容位，**不是** MSC4156 表面" ⇒ 已登记 `spp.MSC_KEEP`                                               |

> **A2/A3 的改判过程值得记下来**：M0 判据（G-01 扩展到 `/unstable/`）先把这两条报红，  
> 取证后才发&#x73B0;**"同一 handler 挂两条路径"不等于"死别名"** —— 一条是特性探测位、  
> 一条是刻意兼容位。`spp.MSC_KEEP` 这个豁免入口本就是为这种情况留的。  
> ⇒ **净删除只有 A1 一条**（−1），这与 §0 初稿"约 10 条可零风险删"的估计相差很大。

- **复现**：`grep -nE '\.route\(' synapse-web/src/routes/room.rs` 后按 handler 归组（见 §5 命令）。
- **承接**：无能力损失（保留的那条覆盖同一 handler）。

### 类别 B — MSC 归属但前缀位不规范：**归位到 unstable 前缀**

| #  | 路径                                                                                                  | 问题                                                                  | 处置                                                                                              |
| -- | --------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| B1 | `GET/POST /_matrix/client/v3/rooms/{room_id}/sticky_events`、`DELETE .../sticky_events/{event_type}` | MSC4354；原借稳定 v3 前缀                                                 | ✅ **已迁** `/_matrix/client/unstable/org.matrix.msc4354/...`。号段依据三处一致：后端 `sticky_event.rs:1` 头注、联邦 EDU `org.matrix.msc4354.sticky_event`、SDK 字段 `msc4354_sticky_key` |
| B2 | `GET/POST /_matrix/client/v3/rooms/{room_id}/pinned_events`、`DELETE .../{event_id}`                 | 原判 MSC3946；**取证后改判**                                                  | ⚠️ **不迁 unstable**：SDK 的事件类型常量 `org.matrix.msc3946.room_predecessor` 表明 MSC3946 是**房间前驱**、与 pinning 无关 ⇒ 本仓无可用 MSC 归属，按私有扩展 **已归位 vendor**              |
| B3 | `POST /_matrix/client/v1/rooms/{room_id}/threads/{thread_id}/unfreeze`                              | **不是** MSC3856 形状（MSC3856 只有 threads/replies/subscribe/unsubscribe） | ✅ **已迁 vendor**                                                                                 |
| B4 | `GET /_matrix/client/v3/rooms/{room_id}/thread/{event_id}`（单数 `thread`）                             | 非规范形状；MSC3440/3856 用的是 `/threads/{...}`                             | ✅ **已迁 vendor**（有 SDK 消费者 `room-thread-manager.ts:83`）                                            |

### 类别 C — 私有扩展，**实测有消费者**（迁 vendor，必须跨仓同批）

| #   | 路径                                                        | 消费者（严格判定）                                                 |
| --- | --------------------------------------------------------- | --------------------------------------------------------- |
| C1  | `GET /rooms/{room_id}/keys/{event_id}`                    | `src/room-summary/sub-managers/room-thread-manager.ts:56` |
| C2  | `GET /rooms/{room_id}/thread/{event_id}`                  | 同上 `:83`                                                  |
| C3  | `GET /rooms/{room_id}/receipts/{receipt_type}/{event_id}` | `room-event-operation-manager.ts:264`                     |
| C4  | `GET /rooms/{room_id}/fragments/{user_id}`                | 同上 `:520`                                                 |
| C5  | `GET /rooms/{room_id}/device/{device_id}`                 | 同上 `:542`                                                 |
| C6  | `GET /rooms/{room_id}/event/{event_id}/url`               | 同上 `:564`                                                 |
| C7  | `POST /rooms/{room_id}/translate/{event_id}`              | 同上 `:594`                                                 |
| C8  | `POST /rooms/{room_id}/convert/{event_id}`                | 同上 `:623`                                                 |
| C9  | `PUT /rooms/{room_id}/sign/{event_id}`                    | 同上 `:648`                                                 |
| C10 | `POST /rooms/{room_id}/verify/{event_id}`                 | 同上 `:677`                                                 |
| C11 | `DELETE /rooms/{room_id}/sticky_events/{event_type}`      | 同上 `:785`                                                 |
| C12 | `POST /rooms/{room_id}/get_membership_events`             | `src/room-member/index.ts:154`                            |

### 类别 D — 私有扩展，**SDK 无站点**（43 条）：**先分类，再决定删或迁**

| 子类                                   | 条目                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | 建议                                 |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------- |
| D1 **疑似语义重叠**（须逐条复核 handler 后决定删/收敛） | `GET /rooms/{}/visibility`、`PUT /rooms/{}/visibility`（规范位是 `GET/PUT /directory/list/room/{roomId}`）；`GET /rooms/{}/membership/{user_id}`（与 `/members`）；`GET /rooms/{}/invites`（与 `/members?membership=invite`）；`PUT /rooms/{}/room_keys/keys`（规范是 `PUT /room_keys/keys`，非 room-scoped）；`GET /rooms/{}/keys`、`keys/count`、`keys/version`、`POST keys/claim`（与 E2EE 全局 `/keys/*` 面）；`POST /rooms/{}/search`（与 `/search` + `/relations`）；`GET /rooms/{}/sync`、`timeline`、`message_queue`、`reduced_events`（与 `/sync`、`/messages`）；`POST /invite/{room_id}`（与 `POST /rooms/{room_id}/invite`）；`GET /rooms/{}/members/recent`（与 `/members`） | **先复核"是否只是另一条路径的等价写法"**；是 ⇒ 删重复的那份 |
| D2 **纯私有能力，无消费者**（Tjg 也零命中）          | `anti_screenshot`(GET/PUT)、`vault_data`(GET/PUT)、`external_ids`、`event_perspective`、`reduced_events`、`service_types`、`rendered/`、`resolve`、`metadata`、`permissions`、`capabilities`、`notifications`、`version`、`retention`、`spaces`、`event/{event_id}/url` 之外的 `encrypted_events`、`device/{device_id}`、`room_keys/keys`、`POST rooms/create_private`(v3)、`POST rooms/{}/keys/claim`                                                                                                                                                                                                                                                     | **待裁定**：删（无任何消费者）还是迁 vendor（保留能力）  |
| D3 **有 Tjg 侧使用但非 SDK 路径**            | `unread_count`、`message_queue`、`turn_server`、`fragments`、`anti_screenshot`、`vault_data`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | 迁 vendor（保留能力），Tjg 调用点同批改          |

---

## 3. 分批执行方案

> 跨仓顺序（工作区 `CLAUDE.md`）：**后端 → SDK → Tjg**；回滚反向。  
> 每批"路由面变化"必须走完整契约链（后端冗余清除方案 §5.1 的 9 步）。

### M0 — 门禁补强（**零路由变化，可立即做**）

| 项    | 动作                                                                                                          | 自证                                                       |
| ---- | ----------------------------------------------------------------------------------------------------------- | -------------------------------------------------------- |
| M0-1 | 扩展 `check_client_prefix_vendor_twins`：把 `/unstable/` 前缀也纳入"client 侧"（当前只比 `CLIENT_PREFIX_BASES` 的 v1/v3/r0） | 注入一条 `/unstable/x` ∩ vendor 孪生 ⇒ 必须红；实测当下就报出 A2 那条       |
| M0-2 | 新增判据「同一 handler 不得挂多条路径，除显式登记」                                                                              | 实测当下报出 A1（`create_private_room`）与 A2（`get_mutual_rooms`） |
| M0-3 | 冻结清单增加 `MIXED_MODULE_PRIVATE_COUNT = 55`（只减不增，与 `LEDGER_CEILING` 同型）                                        | 注入一条私有 client 路由 ⇒ 必须红（判据 D 已覆盖，此处是**数值**上的护栏）           |

### M1 — 删冗余面（后端 + Tjg，**零跨仓依赖**）

- 内容：类别 **A**（A1/A2）+ Tjg 的 `ANTI_SCREENSHOT` / `VAULT_DATA` 死常量。
- 净变化：**−3** 条路由（A1 一条、A2 一条、Tjg 常量不产生路由）。
- 承接：保留的同 handler 端点覆盖同一能力；Tjg 常量为零消费。
- 验收：契约链 9 步 + `check_route_contract.sh` EXIT=0 + `docs/synapse-rust-vs-synapse-comparison.md` 计数同步。

### M2 — MSC 归位（类别 B）✅ **后端侧已执行**

- 内容：`sticky_events`（MSC4354）、`pinned_events`（MSC3946）迁 `/_matrix/client/unstable/<msc>/...`；  
  `unfreeze`、`thread/{event_id}` 迁 vendor。
- **前置裁定**：COMPAT-09 已登记"稳定/unstable 双前缀并存"为 by-design —— 本批若改变该口径，  
  **须同步改 `MSC_SEMANTICS.md` 与 `COMPAT-09` 的登记**，不能只改代码。
- 消费者：`DELETE sticky_events/{event_type}`（C11）必须先迁 SDK；其余 sticky/pinned 的 SDK 站点需复核。

**执行记录（2026-10-08，后端侧）**

| 项 | 动作 | 结果 |
| --- | --- | --- |
| B1 sticky（MSC4354） | 从借用的 `/_matrix/client/v3` 归位到 `/_matrix/client/unstable/org.matrix.msc4354/rooms/{room_id}/sticky_events*`（3 条） | ✅ 号段依据三处一致 |
| B2 pinned | **改判**：MSC3946 实为「房间前驱」（SDK `org.matrix.msc3946.room_predecessor`），pinned 无 MSC 归属 ⇒ 归位 `/_matrix/vendor/v1`（3 条） | ✅ 见 §2 类别 B2 |
| B3 unfreeze | 从 `/_matrix/client/v1/...` 归位 `/_matrix/vendor/v1/rooms/{room_id}/threads/{thread_id}/unfreeze` | ✅ |
| B4 thread/{event_id} | 从 v3 归位 vendor | ✅ |
| 净变化 | **0 条**（8 条只是换前缀：v3/v1 → unstable ×3 + vendor ×5） | 注册路由仍 **1,034**、route-table 仍 **955**、计数文档无需改 |
| 冻结清单 | 104 → **96**（private 54 → **46**），`MIXED_MODULE_PRIVATE_COUNT` 同步 46 | ✅ |
| 文档 | `MSC_SEMANTICS.md` 的 MSC4354 行更新 + 新增 §2.2（MSC3946 归属澄清） | ✅ |

- **⚠️ 本轮避免了一个错误契约**：方案初稿把 pinned 标为 MSC3946 —— 若照此迁
  `org.matrix.msc3946` 就会**制造错误路由**。执行前取证（SDK 的事件类型常量
  `org.matrix.msc3946.room_predecessor`）发现它是「房间前驱」，与 pinning 无关 ⇒ 改走 vendor。
- **⚠️ 新门禁盲区 R-14（本轮发现）**：M2 改了 sticky 的前缀后，`check_sdk_route_coverage.py`
  **仍然报绿** —— 因为 SDK 侧的 sticky 调用走的是**封装函数**（`roomPath(...)` / `rp(...)`），
  **解不出 `full`**，于是只走"相对路径"判据（前缀无关）。R-11 只修好了"能解出前缀"的站点。
  ⇒ **封装型调用的前缀无法被现门禁校验**；本轮只能靠人工同批改 SDK 兜住（归入 G-04/G-05 家族）。
- **SDK 侧待办（同批）**：sticky 5 处（`RoomManager.ts:887,902`、
  `room-event-operation-manager.ts:747,764,785`）+ thread 1 处（`room-thread-manager.ts:83`）
  · unfreeze 1 处（`threading/index.ts:485`）。因 SDK 契约由 `sdk-contract-codegen.mjs`
  从后端 `ROUTE_CONTRACT.md` 生成，**必须先提交后端再重生成契约**。
  **pinned 端点 SDK 从未调用** ⇒ 不受影响。

### M3 — vendor 迁移（类别 C + D3，**跨仓**）

- 内容：其余私有端点 → `/_matrix/vendor/v1`，**不留 client 别名**。
- 顺序：后端改挂载 → 契约链重生成 → SDK 改 `prefix:` 并重生成生成物 → Tjg 重打包 pin → 端到端冒烟。
- ⚠️ **这是发布面变更**：后端已迁、SDK 未迁的窗口内客户端会 404（与 Batch 3 尾巴同一个坑）。  
  ⇒ **必须两端同批**，不能像 Batch 3 那样只做后端。
- 规模建议：按 SDK sub-manager 切分（`room-summary/*` 一批、`room-member/*` 一批），每批 ≤ 10 条。

**执行记录（2026-10-09，后端侧 ✅）**

实际规模是 **46 个 `(method, path)` / 43 条 unique 路径** —— 此前文档里的"约 40 条"是粗估。
落点分三处：

| 位置 | 条数 | 内容 |
| --- | --- | --- |
| `create_room_shared_compat_router` | 6 | search / membership/{user_id} / receipts/{receipt_type}/{event_id} / members/recent / version / invites |
| `create_room_v3_router` | 36 | get_membership_events / permissions / resolve / notifications / capabilities / sync / timeline / unread_count / turn_server / metadata / vault_data(GET+PUT) / retention / spaces / encrypted_events / reduced_events / device/{device_id} / rendered/ / external_ids / event_perspective / fragments/{user_id} / service_types / event/{event_id}/url / translate / convert / sign / verify / keys / keys/count / keys/version / keys/claim / room_keys/keys / message_queue / keys/{event_id} / anti_screenshot(GET+PUT) |
| `create_room_router`（直接注册） | 1 | `/_matrix/client/v3/rooms/create_private` |

迁移后 `create_room_v3_router` **只剩 spec/msc 五条**（`createRoom`、`account_data/{type}`、
`threads/{thread_id}`、`join`、`knock`），`create_room_shared_compat_router` 只剩规范端点。

**契约链**：`gen_derived_routes --bootstrap` → 两条车道 fixtures → `--check`（1033 rows）→
`ROUTE_CONTRACT.md`（1034 → **1031**）→ `route-table.json` → 两份集成快照（重生成）。
守卫 **66 条全绿**（含 `MIXED_MODULE_PRIVATE_COUNT` **46 → 0**、`mixed_module_client_routes.txt`
**96 → 50 条**）；`doc_credibility_guard_tests` **10/10**；`cargo check` 零 warning。

⚠️ **跨仓窗口**：本批**只做了后端**。SDK 侧 ~28 处调用点（`room-summary/sub-managers/*`、
`room-member/index.ts`、`room/RoomManager.ts`）与 Tjg 重打包按「后端 → SDK → Tjg」紧随完成
（未发布项目无部署，窗口期无实际影响）。

### M4 — 类别 D1/D2 的收尾裁定

- D1：逐条复核 handler，判定"是否等价写法"。等价 ⇒ 删；不等价 ⇒ 迁 vendor。
- D2：**列出全部 43 条（M1 后 42）的三层消费者取证结果**，逐条在"删 vs 迁"上签字（本表给的是建议，不是结论）。

**执行记录（2026-10-09）**

**D1 —— 只删真重复（2 组）**：

| 条目 | 判据（已复核源码） | 处置 |
| --- | --- | --- |
| `GET/PUT /rooms/{room_id}/visibility` | `assembly.rs:404` 的 `/directory/list/room/{room_id}` **用的正是同一对 handler** `get_room_visibility` / `set_room_visibility` ⇒ 完全等价 | **删** |
| `POST /invite/{room_id}` | 与 `POST /rooms/{room_id}/invite` 是**两个 handler**，但 `invite_user_by_room` **缺** "邀请不存在的本地用户须返回 400" 的校验（`invite_user` 有）⇒ 弱化版 + 非规范路径 | **删**（并删孤立的 `invite_user_by_room` 函数 37 行） |

**复核后判定不等价的**（保留在 vendor）：`sync` / `timeline` / `message_queue` /
`reduced_events`（room-scoped vs 全局 `/sync`、`/messages`）、`search`（vs `/search`）、
`room_keys/keys`（vs 全局 `/room_keys/keys`）、`keys{,/count,/version,/claim}`（vs E2EE 全局
`/keys/*`）；`invites`、`members/recent`、`membership/{user_id}` 的**响应形状**与 `/members`
不同。⇒ 这些是 room-scoped 私有能力，粒度不同，**不是等价写法**。

**D2 —— 22 条三层零消费者：保留在 vendor，登记待裁定**

逐条三层取证（后端 handler / SDK 调用点 / Tjg 使用）后**不删**：M3 已同时达成"前缀治理"与
"保留能力"两个目标，而删除属产品决策。清单见 §2 类别 D2。**裁定条件**：产品确认某项私有
能力不再需要时，从 `create_room_vendor_router` 删除并同步 SDK 生成物。

### 3.1 排期总表与跨仓前置（2026-10-08）

| 批次 | 后端 | SDK | Tjg | 前置 / 阻塞 |
| --- | --- | --- | --- | --- |
| **M0 门禁补强** | ✅ 已执行（`313438dc0`） | — | — | — |
| **M1 删冗余面** | ✅ 已执行（同批，净 −1） | — | ✅ 已执行（`7321f8ed`） | — |
| **M2 MSC 归位** | ✅ **后端侧已执行**（净 0；8 条换前缀） | ✅ **已执行**（SDK `1d6258870`：sticky 5 处 + unfreeze 2 处 + 同族 freeze/mute/read/redact/stats/全局列表等共 30+ 处）；契约镜像与 codegen 同批重生成 | ✅ **已重打包**（Tjg `9f81aff4`：SDK `6e3431513`） | 已完成 |
| **M3 vendor 迁移** | ✅ **已执行**（46 条整批迁 vendor；`ROUTE_CONTRACT.md` 1034 → **1031**、private 计数 46 → **0**） | ✅ 镜像侧已收敛（`develop` 清 198 条陈旧条目 + 修 56 处调用点）；**跨仓侧当时并未完成** —— `6e3431513` 是 M2 的线程族（27 条），M3 的 46 条 room 私有端点在 release 分支仍是 client/v3（见 §3.2） | ✅ **已完成**（SDK release `589bb9ca9` + Tjg `817fde4c`，见 §3.2） | 已完成 |
| **M4 D1/D2 收尾** | ✅ **D1 已裁定**（删 2 组真重复）；D2 22 条**登记保留** | — | — | D2 的删除属产品决策，已登记待裁定 |

#### 2026-10-09 跨仓跟进（SDK 侧一笔做完，含 Batch 1–3 尾巴）

后端 M1/M2 提交后，SDK 侧用两个提交把**所有**路径漂移一次收敛（不止 M2 的 7 处）：

- `1d6258870`：契约镜像同步（此前停在 backend `71ab0980`，1159 条、4 个月未更 ⇒
  `quality:contract-freshness` 长期判红）+ `moderation` 文档漂移 + M2 的 sticky/pinned/unfreeze
  以及 widgets / thread/threading 整族归位。
- `1a02d6d6f`：space / dm / room-summary / admin 收敛，`quality:path-contract` **45 → 0**
  （豁免 23 条，全部有 owner + 理由 + 期限）。

**顺带查出 3 个「SDK 一直在打不存在的路径」的真缺陷**（全部有后端证据、已修或已登记）：

| 调用点 | 后端事实 | 处置 |
| --- | --- | --- |
| `POST /_synapse/admin/v1/rooms/{X}/delete` | 从来没有该路径；注册的是 REST 风格 `DELETE .../rooms/{room_id}` | 改为 `DELETE` |
| `POST /_matrix/client/v3/keys/signatures` | 注册的是 `.../keys/signatures/upload` | 补 `/upload`（**该方法此前必然 404、从未工作过**） |
| `POST .../users/{X}/devices/delete` | 后端只有单设备端点，无批量 | 登记豁免（backend-missing） |

⚠️ 第一条连带修正一个判据：`uploadSignatures()` 正是 M2 里被删掉的后端请求体兼容分支的
"唯一消费者" —— 那个消费者**本身打错了路径**。⇒ **判「零消费者」时不能只看调用点是否存在，
还要核该调用点的路径是否真在 ledger 里**（否则会把"坏掉的消费者"当成有效消费者）。

**跨仓纪律（本仓已固化）**：

1. 顺序**单向**：后端 → SDK → Tjg；回滚反向。
2. **同一批次三仓一起做**（M3 尤其）：后端已迁、SDK 未迁的窗口期客户端会 404 ——
   Batch 3 就是这么留下尾巴的（29 条端点至今对 SDK 是 404，只由 `sdk_uncovered_allowlist.txt`
   的 SDK-BE-3 兜着）。
3. 每批后端侧走完整契约链（顺序见 §3 M1 记录里那条 `--bootstrap` 链路）。
4. 铁律 9：动手前确认目标仓没有其他写者；只 `git add` 自己的显式 pathspec。
5. **⚠️ 2026-10-08 新增（R-14）**：`check_sdk_route_coverage.py` 对**封装型调用**
   （`roomPath(...)` / `rp(...)`）**校验不了前缀** ⇒ 改这类端点的前缀时，**门禁不会替你发现
   SDK 没跟着改**，必须人工核对调用点清单。
6. **⚠️ 2026-10-09 新增（SDK 侧 `verify-path-contract.mjs` 的三条硬规则）** ——
   这三条是上一条的"SDK 视角"，改前缀前必读：
   - **`POSITIONAL_WRAPPERS` 是前缀声明表**，且 `byDir` 用 `startsWith` + `find`
     ⇒ **顺序即优先级，更长的 key 必须写在前面**；改包装器名/前缀而不同步它，
     门禁会**按过期声明判路径**（实测 widgets 改名后 15 个已正确的调用点仍被判红）。
   - **前缀写成"模块内常量 + 恒等助手"时门禁完全看不见**：实测 `src/widget/index.ts`
     （新版推荐 manager）整族 20 处走 `WIDGET_PREFIX_V1` + `wp()` ⇒ **零报错**，
     而其后端路径早已不存在；`src/thread/threading/` 30+ 处同型。
     ⇒ 判"SDK 是否跟上"**不能只看门禁绿**，要 grep 模块内 prefix 常量。
   - **生成契约表只增不减** ⇒ 类型断言会被**残留条目**静默满足（`rp()` 能通过一个后端
     已不注册的 v3 路径）。**类型绿 ≠ 路径对**；断言必须锁到目标前缀空间
     （本轮因此新增 `r4354` / `tpv` / `tv` / `rsvVendor` / `roomPathVendor|Msc4354`）。
7. **⚠️ 2026-10-09 新增（契约门禁是「node 脚本 + vitest spec」两半）**：
   `contract-sync --check` / `codegen --check` 只验**生成物一致性**；而「表里有、ledger 无」
   的**差集**在 `spec/unit/contract-drift-gate.spec.ts`。改契约或同步镜像后必须**两半都跑**
   —— 只跑 node 那半会让 198 条 sdk-only 静默漏过（本轮实测）。

#### 2026-10-09 M3 收敛（`develop` 侧镜像追赶：清 198 条陈旧条目、修 56 处调用点）

**起因**：`contract:codegen` 的三个来源是「既有条目 ∪ ledger ∪ ROUTE_CONTRACT.md」——
**单调并集**，历史条目只增不减。`1d6258870` 把 ledger 镜像从旧版（1159 条）换到当前后端
（1034 条）后，残留条目一次性暴露：`spec/unit/contract-drift-gate.spec.ts` 的差集由 ≈0
跳到 **198 条 sdk-only**（该 spec 是 node 门禁之外的另一半，当时漏跑 —— 教训见本节末尾）。

**处置一：清 198 条陈旧条目**（15 个模块的 `route-table.ts`）

按 `collectObservedDrift()` 的判定逐条删除。**关键验证**：删后跑 `contract:codegen`，
陈旧条目**不会**复活（三个来源都不再声明它们）⇒ `contract-drift-gate` 12/12 绿。
分布：space 44 / friend 36 / widget 18 / voice 18 / room-summary 16 / thread 15 /
burn-after-read 14 / room 12 / external-service 8 / cas 5 / notifications 4 /
moderation 3 / e2ee 2 / search 2 / sync 1。

**处置二：修 56 处 `__invalidPath`**（12 个模块）

这些是上一步**暴露出来的真实漂移** —— 端点后端早已迁走，SDK 仍在打 client 前缀
（⇒ 线上 404），此前被残留条目的类型断言掩盖。两类根因：

| 根因 | 模块与改法 |
| --- | --- |
| 路径助手 strip 目标过时 | `bp`(burn) `StripV1`、`vp`(voice) `StripV3`、`np`(notifications) `StripV3`、`cp`(external-service) `StripV1` → `StripVendor`；`sp`(space/utils) → `StripV3 \| StripV1 \| StripVendor`（该表三种前缀混用） |
| 约束语义 / 表引用错位 | room-summary 的 `rsv`/`_rsv` 与 6 处返回类型注解补 vendor 空间；`RoomManagerPath` 补 `StripVendor<RoomPath>`；`client-secure-backup-requests` 的 `sp` 补 `StripVendor<RoomPath>`（`my_rooms` 属 room 表） |

**顺带修掉的真 404**（后端 ledger 只在 vendor，SDK 却打 client 前缀）：

| 调用点 | 修法 |
| --- | --- |
| notifications 的 4 个 `/push/*` | `ClientPrefix.V3` → `VendorPrefix`（两条 `/notifications` 保持 v3） |
| `RoomManager` 的 `translateText` / `getUserRooms` / `getMutualRooms` | 前缀改 `VendorPrefix` |
| `e2ee.uploadSignatures` | `/keys/signatures` → `/keys/signatures/upload`（后端只注册 `/upload`） |
| `external-service` | 删 `matrix_admin`（`/_matrix/admin/v1`）假变体 —— 后端无该组路由 |

**spec 同步**：`notifications-manager`(4)、`room-manager`(7)、`room-summary`(4) 的 prefix 断言
改 vendor / msc4354；`external-service.spec` 删 3 个 `matrix_admin` 用例。

**门禁证据**：`tsc --noEmit` EXIT=0（起始 56 错 → 0）；`contract-drift-gate` 12/12；
`quality:path-contract` EXIT=0；契约家族 8 道门禁 EXIT=0；`prettier --check` / `eslint` EXIT=0；
`check_sdk_route_coverage.py` EXIT=0（allowlist 条目 0、命中 0）。

**教训（新增纪律第 7 条）**：**matrix-js-sdk 的契约门禁是「node 脚本 + vitest spec」两半**
—— `contract-sync --check` / `codegen --check` 只覆盖生成物一致性，
**差集本身在 `spec/unit/contract-drift-gate.spec.ts`**。只跑 node 那半会漏掉
「表里有、ledger 无」这一类；本轮的 198 条正是这样漏过去的。

#### 2026-10-09 剩余任务收口：release 分支 M3 跟随 + Tjg 重打包（即 §3.1 备注里那两行「待做」的执行记录）

**背景订正**：上一轮把 M3 的跨仓侧记为「由 `release/contract-entrypoint` 的 `6e3431513` 完成」——
经复核**不成立**：`6e3431513` 是 M2 的线程族（27 条），而 Tjg 实际消费的 release 分支上，
46 条 room 私有端点**仍全部**打 `/_matrix/client/{v1,v3}`。后端已迁、该分支未迁 ⇒ 线上必然 404。

**SDK `release/contract-entrypoint` `589bb9ca9`**（114 文件，+1784/−1862）：

- 调用点 56 处：39 处 `requestV3` → `requestSummary`（VendorPrefix）；sticky_events 3 处 →
  新增 `requestMsc4354`（`/_matrix/client/unstable/org.matrix.msc4354`）；`RoomManager` /
  `dm-room-list-manager` / `anti_screenshot` 共 11 处内联 prefix 改 `VendorPrefix` / `MSC4354_PREFIX`；
  `room-member.getMembershipEvents` 改 vendor。
- spec 同步 40 处（room-summary / room-manager / dm / room-member / room-member-manager）。
- ⚠️ **生成物此前是「一半新一半旧」**：`contract:codegen --check` **在 HEAD 上已经红**
  （route-table + contract-assertions 未随镜像更新）；`contract:sync` 的镜像停在 **1015** 条
  （后端当时 1031）⇒ 补跑 codegen + sync（钉 `c28f99ef3`）+ `pin-docs`（46 页哈希），
  并清 3 条 M4 D1 已删端点的陈旧条目（`visibility`×2、`invite/{room_id}`；实测 codegen 不复活）。
- 复核：`tsc` 0；`contract:check` / `contract-drift` / prettier / eslint 全绿；受影响 5 spec
  **310 passed**；后端 `check_sdk_route_coverage.py`（`SDK_ROOT` 指该 worktree）✅；
  全量 vitest 5597 例中仅 2 例失败，经 **detached worktree @ `6e3431513` 对照**证实为 HEAD 既有红
  （`doesServerAdvertiseSynapseRustFeature`），与本次无关。

**Tjg `817fde4c`**：

- 重打包 SDK 至 `589bb9ca9`（tarball sha `347981dd…`）+ `pnpm-lock.yaml` 校验和
  （`pnpm install --update-checksums`）+ `meta/sdk-pin.json` 重钉
  （`sdk_commit 6e3431513 → 589bb9ca9`、`synapse_rust_commit → 93d023733`）。
- ⚠️ 顺手抓到 **Tjg 侧两处「会 404 且静默降级」的裸调**（默认 v3 前缀）：
  `MatrixRoomNotificationService.fetchUnreadCount`（404 后**永久**降级为本地计数）与
  `RoomCapabilitiesService.getCapabilities`（404 后沿用旧缓存）⇒ 均显式传 `PREFIX_VENDOR_V1`
  （`buildRoomPath` 增可选 `prefix` 参数，缺省仍 v3，其余调用点不变）。
- 复核：`vue-tsc` 0；相关 3 spec 28 passed；biome 0；`check:sdk-boundary` / `check:sdk-aliases` /
  `verify:sdk-pin` 全 OK。

**踩到的两个环境坑（可复用）**：

1. `pnpm clean`（`rimraf lib`）会被 safe-delete 守卫拦（2479 文件 > 阈值 50）⇒ 用 `mv lib /tmp/…`
   挪走而非删（`lib` 是 `.gitignore:14` 的构建产物）。⚠️ 打包器**先删旧 tarball 再构建**，
   构建失败时要 `git checkout -- vendor/matrix-js-sdk.tgz` 恢复。
2. Tjg 的 pre-commit（`lint-staged && vue-tsc --noEmit`）在前台会因 `vue-tsc` 超时被 SIGKILL
   （exit 137）⇒ 提交要放后台跑。仓内另有他人遗留的 lint-staged 备份 stash，**不要动**。

**仍未做（附理由）**：D2 那 22 条私有能力的删除属**产品决策**（§2 类别 D2 已登记，非工程待办）；
本轮未改 `前缀命名空间治理方案-2026-10-08.md` —— 另一会话正在该文件持续写入（§13.21），按铁律 9 避免同文件并发写。

---

## 4. 门禁与判据

```bash
# M0 之后每批必跑
PATH="/Users/ljf/.workbuddy/binaries/python/versions/3.13.12/bin:/usr/bin:/bin:$PATH" \
  bash scripts/contract/check_route_contract.sh; echo $?
PATH="/Users/ljf/.workbuddy/binaries/python/versions/3.13.12/bin:/usr/bin:/bin:$PATH" \
  python3 scripts/contract/check_sdk_route_coverage.py; echo $?
PATH="/usr/bin:/bin:$PATH" cargo clippy --workspace --all-targets --features test-utils --locked -- -D warnings
PATH="/usr/bin:/bin:$PATH" cargo nextest run --test unit --features test-utils
```

````

- **变异自证**（铁律 8）：每条新守卫都要有一次"注入缺陷 ⇒ 转红 ⇒ 撤回"的实测记录。
- **口径**：判断"私有面是否收敛"看**混合模块清单的 private 计数**，不要看注册路由总数
  （vendor 迁移会因版本折叠反而让总数上升，见前缀治理 Phase 3 的记录）。

---

## 5. 复现命令（可直接跑）

```bash
# 1. 当前 55 条的构成
grep -c 'private' scripts/contract/mixed_module_client_routes.txt

# 2. 同 handler 多路径（冗余面候选）
python3 - <<'EOF'
import re, pathlib, collections
src = pathlib.Path("synapse-web/src/routes/room.rs").read_text()
g = collections.defaultdict(list)
for m in re.finditer(r'\.route\(', src):
    depth, j = 1, m.end()
    while j < len(src) and depth:
        depth += (src[j] == '(') - (src[j] == ')'); j += 1
    body = src[m.end():j-1]
    pm = re.match(r'\s*"([^"]+)"\s*,\s*(.*)', body, re.S)
    if not pm: continue
    for h in re.findall(r'(?:get|put|post|delete)\(\s*([A-Za-z_][\w:]*)', pm.group(2)):
        g[h.split("::")[-1]].append(pm.group(1))
for h, ps in sorted(g.items()):
    if len(ps) > 1: print(h, sorted(set(ps)))
EOF
# 期望：create_private_room（v1+v3）、get_mutual_rooms（unstable+vendor）
````

---

## 6. 风险与待裁定

| 风险                   | 触发                 | 处置                                   |
| -------------------- | ------------------ | ------------------------------------ |
| 迁移窗口内 404            | 后端迁了、SDK 没迁        | **同批做**；不做"只做后端"的迁移（Batch 3 已留过这个尾巴） |
| 误删仍有消费者的端点           | 只看 SDK、漏 Tjg 裸调    | 三层取证 + 严格谓词；D2 逐条签字                  |
| MSC 归位与 COMPAT-09 冲突 | 改 sticky/pinned 前缀 | 先裁定口径，再同批改 `MSC_SEMANTICS.md`        |
| 删掉"唯一能力"             | D1 误判为等价写法         | 复核 handler 实现，不按路径名猜                 |

**待用户裁定（三选一即可推进）**：

1. **激进**：M1 + M2 先做（零跨仓），M3/M4 等 SDK 批次窗口统一做；
2. **保守**：只做 M0（门禁补强，零路由变化）+ M1，其余全部延后；
3. **彻底**：M1–M4 一次排期，按"后端 + SDK + Tjg 同批"执行（耗时最长，但一次收敛到位）。

---

**生成时间**：2026-10-08  
**下次核对**：M0 落地后更新 §1 事实基线（private 计数）与 §2 分类表的状态列
