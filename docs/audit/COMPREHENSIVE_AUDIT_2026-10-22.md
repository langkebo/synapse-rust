# synapse-rust 综合审计（第八轮重审 · 2026-12-13）

> **本文档是当前唯一 living audit。** 上一版（2026-10-22 起，末次更新 2026-12-08）的正文已归档；
> 本轮按**原方法论 8 维度 + 冗余专项**在移动的 HEAD 上重跑，**已处理项一律不再显示**（索引见附录 D）。
>
> **审查基线**：`6cab467bf`（`fix(ci): 修复两个 CI 阻断项`），2026-12-13。
> 口径：所有数字由脚本现算，不手抄；每条结论附可复现命令与文件行号。

---

## 0. 总览

| 维度 | P0 | P1 | P2 | P3 | 合计 |
|---|---|---|---|---|---|
| 一、架构设计 | 0 | 0 | 1 | 0 | 1 |
| 二、代码质量 | 0 | 0 | 1 | 1 | 2 |
| 三、功能完整性 | 0 | 0 | 0 | 0 | 0 |
| 四、性能表现 | 0 | 0 | 0 | 2 | 2 |
| 五、安全性 | 0 | 0 | 0 | 0 | 0 |
| 六、可维护性 | 0 | 0 | 0 | 0 | 0 |
| 七、测试覆盖 | 0 | 0 | 0 | 0 | 0 |
| 八、文档完整性 | 0 | 0 | 0 | 0 | 0 |
| 九、冗余与过度开发（专项） | 0 | 0 | 1 | 1 | 2 |
| **合计** | **0** | **0** | **3** | **4** | **7** |

**结论**：P0 = 0，P1 = 0。7 条（P2×3 / P3×4）里 **没有一条会造成数据丢失或越权**。
其中 **3 条是本轮新发现**（RED-28/29/30），**4 条是长期结构债/登记项**。

> 🟢 **本轮已修（工作区改动，待提交）**：RED-28 / RED-29 / RED-30 / CODE-06 共 4 条已落地
> （详见各节的「处置记录」）。按 §10.3 的口径，**提交后**才把这几条移入附录 D 并回填提交号；
> 在此之前它们仍留在正文，避免把"工作区改好了"当成"完成"。
> 剩余 3 条按原计划不动：ARCH-04（等生产数据）、PERF-11（等测量）、PERF-12 / MAINT-07（明确不做）。

> ✅ **TEST-08 已关闭**（`9a65f960f`）：删掉 2 个零引用方法、给 2 个 SFU getter 补读取侧单测，
> 零引用守卫转绿，`.github/workflows/ci.yml:793` 的 `--test unit` 车道随之恢复。
> 索引见附录 D。**但验收时 `--test unit` 与 `--lib` 两个 target 仍必须都跑** ——
> 这条守卫只被前者命中，只跑 `--lib` 会再次误判为绿（见 §10.3）。

**本轮相较上一版的关键变化**：

- 上轮我报告的 4 个问题（transaction 源码守卫失效、`ServerMetrics` 锚点漂移、
  CODE-11 allow 回归、NEW-20 体积回归）**全部已被开发者修复** → 移入附录 D，本文不再显示。
- 当前 **全部 72 个 `check_*` 门禁脚本绿**、契约链 `EXIT=0`、重复率 5.22% 与基线一致、
  依赖分裂 31 → **13 组**（实质改进）。
- 零引用守卫的 4 项 RTC 死代码已清掉（TEST-08 关闭），语音域仍有 2 处真实冗余。

> ⚠️ **本轮所有测试/门禁均在隔离 worktree（`git worktree add /tmp/... HEAD`）上跑**。
> 主工作区当时有其它会话的未提交改动，直接在上面跑会得到假红/假绿。

---

## 0.1 数字真值（一律脚本现算）

| 度量 | 真值 | 复现命令 |
|---|---|---|
| `.rs` 文件 / 行数 | **1725** / **571083** | `python3 scripts/ci/check_doc_metrics.py --print` |
| 测试文件 | **416**（`.rs` **328**；unit **137** / integration **180** / e2e **3** / perf **5**） | 同上 |
| 活路由 / 派生表行 | **1000** / **1002** | 同上（`LIVE_ROUTES` / `DERIVED_TABLE_ROWS`） |
| clippy allow | **173 处 / 1381 文件**；**无理由 0 / 0**（棘轮基线） | `python3 scripts/ci/check_clippy_allow_ratchet.py` |
| `tokio::time::sleep` | **95** 站点（PROD **25** / TEST_INLINE **25** / TEST_FILE **45**） | `python3 scripts/ci/check_sleep_ratchet.py` |
| `>2000` 行 `.rs` | **2**（均为测试/生成：`room_service_tests_migrated.rs` 6150、`derived_route_table_always.inc.rs` 5678）；**生产 0** | `git ls-files '*.rs' \| xargs wc -l \| awk '$1>2000'` |
| `>300` 行生产函数 | **7**（最大 `sync_inner` 400 行）；测试上下文（`#[cfg(test)]`）**无 ≥300 行函数**（最长 186） | 见 §二 CODE-06 |
| 依赖分裂 | **13 组**（37 crate 名 / 11 多版本名）——**较上版 31 组大幅下降** | `python3 scripts/ci/check_duplicate_deps_ratchet.py` |
| `check_*` 门禁脚本 | **72 个，全部可达或已登记（豁免 0）** | `python3 scripts/ci/check_gate_reachability.py` |
| 基线 SQL `updated_ts` | **87 列**：`NOT NULL` **87** / 可空 **0**（可空列已清零） | `python3 scripts/ci/check_schema_timestamp_convention.py` |
| 生产静默忽略 | 全仓 **1569 行命中 / 415 个文件有命中 / 1725 个文件参与统计**（含测试，属已知过宽口径） | `git ls-files -z '*.rs' \| xargs -0 grep -cE 'let _ =\|if let Ok\(\|unwrap_or_default\(\)'` |
| 鉴权覆盖 | **1000** 路由：**837** 带提取器 / **163** 登记；需凭证 **91.9%**，真正公开 **81（8.1%）** | `python3 scripts/contract/check_route_auth.py` |
| 重复率 | **5.22%**（基线 5.22；clones 2189，22457 行） | `python3 scripts/ci/check_duplication_ratchet.py` |

> 与上一版对比：测试文件 408 → **416**、活路由 993 → **1000**、可空 `updated_ts` 42 → **0**、
> 依赖分裂 31 → **13**。代码在增长，但**结构性债务在下降**。

---

## 一、架构设计

### ARCH-04（P2）分区已完成，`room_memberships` 仍无独立归档 —— 🟡 保持

**现状（本轮实测）**：

- 分区**已落地**：`migrations/00000000_unified_schema_v12.sql` 中
  - `:347` `) PARTITION BY HASH (room_id);`（`room_memberships`）
  - `:413` `) PARTITION BY HASH (event_id);`（`events`）
- 归档**未做**：全仓搜 `room_memberships.*archiv` **零命中**。

**卡点**（未变）：归档保留策略取决于真实数据需求，本机无生产级数据。
**这不是排期问题，是外部条件。** 开发者无需动作。

```bash
# 复现
grep -nE "PARTITION BY HASH" migrations/00000000_unified_schema_v12.sql
grep -rniE "room_memberships.*archiv" --include='*.rs' --include='*.sql' . | grep -v target  # 空
```

---

## 二、代码质量

### CODE-06（P2）超长函数：**7 个生产函数 >300 行**，最大 400 行（🟢 两个 >450 的已拆）

上一版这一节有 **4 行数字是错的**（见下方「修正记录」），本轮用可复现的口径重算：
从 `fn` 所在行数到函数体闭合 `}`，**先用词法器抹掉字符串/字符字面量、再抹注释**，最后做花括号配对。
**两步顺序不能反**：`"https://example.com/x"` 这类字面量里的 `//` 会先把整行截断，花括号从此失配、
行数一路虚高（上一版正是这样把 7 行的测试函数记成 605 行）。
测试函数**不再按 `tests/` 路径排除，而是识别 `#[cfg(test)]` 模块块**——生产文件里的测试函数同样计入本口径。

| 行数 | 位置 | 函数 |
|---|---|---|
| **400** | `synapse-services/src/sliding_sync_service/sync.rs:134` | `sync_inner` |
| **384** | `synapse-services/src/wiring/admin.rs:49` | `new` |
| **345** | `src/bin/synapse_worker.rs:33` | `main` |
| **336** | `src/server/mod.rs:75` | `run` |
| **323** | `synapse-services/src/federation_inbound/mod.rs:88` | `process` |
| **312** | `synapse-services/src/sync_service/response.rs:15` | `build_sync_response` |
| **309** | `synapse-e2ee/src/device_keys/service.rs:242` | `upload_keys` |

上一版表中最大的两个已按语义段拆掉（行为不变，定向测试全绿）：
`create_room_inner` 592 → **约 45 行**（`prepare_room_creation` / `write_creation_events` /
`finalize_room_creation` 三段 + 事件写入子步骤）、`join_room_via_federation_with_reason`
451 → **约 140 行**（`ensure_local_room_for_join` / `persist_federated_join_state` /
`finalize_federated_join` 三段）。两者不再计入本表。

**已澄清（上一版误报）**：上一版称 `synapse-services/src/widget_service.rs:392` 的
`test_update_widget_request` 有 **605 行**——**不存在**。该函数实为 **7 行**（`391`–`398`）。
「605」是旧脚本先抹注释、后抹字符串造成的：`:394` 的 `"https://example.com/new-widget"`
里含 `//`，整行被截成 `UpdateWidgetRequest { url: Some(`，花括号失配后一直配到模块末尾才闭合。
按修正后的口径，**全仓没有任何 `#[cfg(test)]` 测试函数 ≥300 行**——最长 186 行
（`tests/performance/appservice_scheduler_perf_tests.rs:321`），`src/` 内最长 172 行
（`synapse-e2ee/src/olm/storage.rs:517`），因此没有测试函数需要拆。

**修正记录**（上一版三行错值）：`routes/assembly.rs:122 create_router` 记为 381 行，实为 **262**；
`capability_governance/capabilities.rs:109 voice_capability` 记为 360 行，实为 **9**；
`routes/e2ee/keys.rs:69 upload_keys` 记为 309 行，实为 **94**——309 行同名函数在
`synapse-e2ee/src/device_keys/service.rs:242`（路径张冠李戴）。
**第四行错值**：605 行的 `test_update_widget_request` 实为 **7 行**（见上）。
表中其余行按新口径复算一致。

**为什么不直接判缺陷**：这几个都是「装配/编排」型函数——参数来自调用点、步骤是线性顺序、
抽成子函数会把同一份参数列表抄两遍（与 `edus.rs` 那条 `#[allow(too_many_arguments)]` 同理）。
唯一超出这个理由的是上一版的 592 行 `create_room_inner`（内含
「建房 → 初始状态 → 成员 → 别名 → 电源层」五个语义段），已在流程内按段拆完。

**处置记录**：两个 >450 行的函数已按语义段拆分，行为不变、定向测试全绿
（`lifecycle` 41 项、`membership` 117 项）。拆分后 helper 与调用方放在同一文件会顶破
单文件行数棘轮，因此按语义把 helper 迁到新的子模块，而不是追认基线：
`room/lifecycle/create_sequence.rs`（建房事件序列，`create.rs` 1021 → 450 行）与
`room/membership/federation_join.rs`（出站 join 全流程，`federation.rs` 1292 → 766 行）；
两个新文件均 <600 行，`check_file_size_ratchet.py` 顺势把旧基线**下调**（单向棘轮）。
剩下的 7 个都 ≤400 行且属上述编排型，
本轮不动——这是**收益/冲突成本的平衡点**，不是遗漏。若 `sync_inner`(400) 继续增长，
再按「时间线推进 / 待办流转」两段拆。

```bash
# 复现（全仓，>300 行；先抹字面量、再抹注释，然后配对花括号；标注测试上下文）
python3 - <<'PY'
import re, subprocess
TOK = re.compile(r"//[^\n]*|/\*[\s\S]*?\*/|b?r(#*)\"[\s\S]*?\"\1|b?\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])'", re.S)
mask = lambda s: TOK.sub(lambda m: re.sub(r"[^\n]", " ", m.group(0)), s)
FN = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+(\w+)")
TEST_PATH = re.compile(r"(^|/)tests?/|_tests\.rs|test_isolation|test-utils|derived_route_table")


def cfg_test_blocks(lines):
    """每个 #[cfg(test)] 标注块的 (起始行, 结束行)，用于识别生产文件里的内联测试。"""
    stack, out, pending = [], [], False
    for i, line in enumerate(lines):
        if re.match(r"^\s*#\[cfg\(test\)\]", line):
            pending = True
        for ch in line:
            if ch == "{":
                stack.append((i, pending))
                pending = False
            elif ch == "}" and stack:
                open_line, is_test = stack.pop()
                if is_test:
                    out.append((open_line, i))
        if line.strip() and not line.strip().startswith("#["):
            pending = False
    return out


rows = []
for f in subprocess.run(["git", "ls-files", "*.rs"], capture_output=True, text=True).stdout.split():
    lines = mask(open(f, encoding="utf-8", errors="replace").read()).split("\n")
    tests = cfg_test_blocks(lines)
    for i, line in enumerate(lines):
        m = FN.match(line)
        if not m:
            continue
        k, decl = i, False  # trait 里的签名声明（`fn f(&self) -> T;`）没有函数体，跳过
        while k < len(lines) and k < i + 15 and "{" not in lines[k]:
            decl, k = decl or ";" in lines[k], k + 1
        if decl:
            continue
        depth, started, end = 0, False, None
        for j in range(i, len(lines)):
            for ch in lines[j]:
                if ch == "{":
                    depth, started = depth + 1, True
                elif ch == "}" and started:
                    depth -= 1
                    if depth == 0:
                        end = j + 1
                        break
            if end:
                break
        if end and end - i >= 300:
            tag = "  [test-path]" if TEST_PATH.search(f) else ""
            tag += "  [cfg(test)]" if any(o <= i <= c for o, c in tests) else ""
            rows.append((end - i, f, i + 1, m.group(1) + tag))
for r in sorted(rows, reverse=True):
    print(f"{r[0]:>5}  {r[1]}:{r[2]}  {r[3]}")
PY
```

### RED-28（P3，**本轮新发现**）`MAX_VOICE_DATA_SIZE` 零调用者，且与生效值不一致

**问题**：`synapse-common/src/constants.rs:90`

```rust
/// Maximum size for voice data files (10MB)
pub const MAX_VOICE_DATA_SIZE: usize = 10 * 1024 * 1024;
```

- 全仓**仅 2 处**引用：定义行 + `synapse-common/src/lib.rs:211` 的 `pub use` 再导出。**无任何真实调用者。**
- 而真正生效的上限是 `synapse-services/src/voice_service.rs:9` 的
  `const MAX_VOICE_SIZE: usize = 50 * 1024 * 1024;`（私有，被 `:95` 的校验使用）。

**影响**：读代码的人会以为语音上限是 10MB，实际是 50MB。**这是会误导后续改动的认知债**。

**为什么守卫没抓到**：`tests/unit/unreferenced_item_guard_tests.rs` 把 `pub use` 视作引用，
于是 re-export 成了零引用项的**豁免通道**——任何 `pub const` 只要在 `lib.rs` 里 `pub use` 一次就永不报警。
这个盲区本身值得单独修（见下条建议）。

**最小修复**（开发者二选一）：
1. 删掉 `MAX_VOICE_DATA_SIZE`（连同 `lib.rs:211` 的 re-export）——若确认 50MB 是唯一口径；
2. 或让 `voice_service` 改用它并把值改成 50MB——若要保留「公共常量」这个入口。

> **附带建议（守卫加固）**：让 unreferenced 守卫把「只有一个 `pub use`、且无其它引用」的项
> 也报出来（即 re-export 不计作引用）。否则本条修掉后，同类问题还会再出现。

**处置记录（🟢 已完成，待提交）**——走「最小修复」的方案 1，连同 RED-30 与守卫加固一起做：

1. 删 `MAX_VOICE_DATA_SIZE`，`synapse-common/src/lib.rs` 的 re-export 同步移除；
   同一分组里同样零引用的 `ADMIN_REGISTER_NONCE_RATE_LIMIT` 与整个 "Rate Limiting Constants"
   分组一并删掉（否则守卫加固后它们会立刻冒出）。
2. `synapse-services/src/voice_service.rs:14` 的 `MAX_VOICE_SIZE` 改为 **`pub const`**，成为全仓唯一口径；
   单测改为引用该常量，`voice_service.rs` 里不再有 `50 * 1024 * 1024` 的字面量副本（RED-30 一并消掉）。
3. **守卫加固已落地**（就是上面那条附带建议）：`tests/unit/unreferenced_item_guard_tests.rs`
   新增 `blank_reexports()`——扫描前把整条 `pub use ...;` 抹成空白，re-export 不再算引用；
   同时补两个元测试锁住行为：`scanner_does_not_count_named_reexports_as_references`、
   `scanner_still_counts_real_uses_alongside_reexports`。
4. **加固后复跑，暴露 20 余个同类零引用项**，已全部删除（不是加基线放行）：
   `synapse-storage` 的 12 个（`CaptchaRateLimit`、`CaptchaConfig`、`ValidateTicketRequest`、
   `CreatePrivacySettingsParams`、`MediaUsageLog`、friend-group 的 `Create`/`Add`/`Remove`/`Rename`
   四个 `*Params`、`ThreadWithReplies`、`NotificationDeliveryLog`）、
   `synapse-e2ee` 的 4 个 backup 请求类型、`synapse-services` 的 `VoipSettings` re-export、
   `write_streams::non_local_routes`。
5. 收尾复跑：`cargo test --test unit --features test-utils unreferenced_item_guard`
   → **13 passed / 0 违规**，`scripts/ci/unreferenced_pub_baseline` 保持为空。

---

## 三、功能完整性

**无开放项。**

本轮实测：

- 能力台账 C1–C4 全绿（`check_capability_ledger.py`：14 行台账 / 1 条不注册声明，四方自洽）
- 15 条 by-design 未实现端点与 15 个恒失败 handler 一一对应（`check_unsupported_endpoints.py`）
- 鉴权覆盖 91.9%，81 条公开端点逐条登记（`check_route_auth.py`）
- MSC4195 六条路由全部在位（client `get_token`×2、`delegate_delayed_leave`×2、federation `get_token`×2）

---

## 四、性能表现

### PERF-11（P3）`required_state` 仍逐房查询（timeline 腿已批量消除）—— 登记项

**现状**：`synapse-services/src/sliding_sync_service/state.rs` 的 `build_required_state_events`
仍按房循环；timeline 腿已于 2026-11-29 按 seed 实测批量化（`rooms=1000` 276.71 → ~138 ms）。

**为什么仍登记**：`required_state` 只在**缓存未命中**时每房 1 次，尚未有测量指认它是瓶颈。
按 §10.2 的规矩——**没有测量就不动**。

**触发条件**（写死在这里，免得下一个人重推）：当 seed 实测显示 `required_state`
占 `/sync` 总耗时 >20%，再批量化解（解法与 PERF-11 末登记的相同：一次 `ANY($1)` 取全部房间的状态）。

### PERF-12 / MAINT-07（P3）`INDEXES.md` 人工表无法从 DDL 反推 —— 明确不做

**理由**（未变）：整份重生成会让「索引治理」退化成「索引清单」；计数已由
`check_doc_metrics.py` 现算（`INDEXES_DOC_ROWS=142`）。**明确不做，不是待办。**

---

## 五、安全性

**无开放项。**

本轮实测（上一版关闭的项全部保持有效）：

| 编号 | 状态 | 复验方式 |
|---|---|---|
| SEC-09 CAS `redirect_after` 同源校验 | 保持 | `cas/login.rs:18` 定义，`:97`/`:132` 两处调用 |
| SEC-13 联邦鉴权日志不打印签名原文 | 保持 | 全仓无 `signature` 的 `{:?}` 直打 |
| SEC-12 legacy r0/v1 媒体匿名读 | 保持（裁决项） | `check_route_auth.py` 的 81 条公开登记 |
| SEC-14 联邦缺 `ts` 仅告警 | 保持（判为误建议） | 照做会断联邦，**勿改** |

---

## 六、可维护性

**无开放项。**

- `check_gate_reachability.py`：**72 个 `check_*` 全部可达或已登记，豁免 0**
- 分层无违规：`scripts/quality/check_route_layering.sh` → `PASS`
- 依赖分裂 31 → **13 组**（`check_duplicate_deps_ratchet.py`）
- 生产 `>2000` 行文件 **0 个**；`#[allow]` 无理由 **0 处**

---

## 七、测试覆盖

**无开放项。**

TEST-08（P2，**本轮新发现，已关闭** `9a65f960f`）零引用守卫曾报 4 项 RTC 死代码：
`rtc/infra.rs` 的 `has_livekit_transports` / `msc4195_stable_declared` 属完整死代码，已删；
`rtc/metrics.rs` 的 `sfu_participants_removed` / `sfu_removal_failures` 有写入侧无读取侧，
选择**补读取侧单测**而不是删计数器（它们指向真实的运维盲区，见 §九 RED-29）。
关闭后 `cargo test --test unit --all-features no_unreferenced_pub_items_beyond_baseline` → **1 passed**，
`ci.yml:793` 的 `--test unit` 车道随之恢复。关闭依据见附录 D。

> ⚠️ 这条同时解释了为什么上一版「全量 `--lib` 绿」的结论不可信：**只有真正跑
> `--test unit`（而非 `--lib`）才会命中它**。验收时必须两个 target 都跑（§10.3）。

---

## 八、文档完整性

**无开放项。**

- 文档度量与真源一致：`check_doc_metrics.py` → OK（块内 17 项 / 内联 15 处）
- 行引用漂移 53 ≤ 基线 56：`check_doc_line_refs.py` → OK
- 能力台账 / 路由契约 / 迁移索引三者数字自洽

---

## 九、冗余与过度开发（专项 · 本轮重点）

> 用户指定重点排查**语音功能**。结论：**分层本身没有冗余**（三套存储各司其职），
> 但存在 **2 处真实冗余**，其中一处有运维后果。

### 9.1 语音域结构判定：三套存储**不重复**（避免下一个人误删）

| 存储 | 表 | 用途 | 谁在用 |
|---|---|---|---|
| `synapse-storage/src/voice.rs` | `voice_usage_*` | 语音消息用量统计 | `voice_service.rs` |
| `synapse-storage/src/call_session.rs` | `call_sessions` `call_candidates` | 自研 1:1 WebRTC 信令（`m.call.*`） | `rtc/call.rs` → `voip.rs` 路由 |
| `synapse-storage/src/matrixrtc.rs` | `matrixrtc_sessions` `matrixrtc_memberships` `matrixrtc_encryption_keys` | MSC4195 LiveKit | `rtc/session.rs`、`rtc/member_event.rs` |

三者的 SQL 表**互不相同**，函数虽同名为 `create_session`/`get_session`/`end_session`，
但操作不同表、语义不同。**`m.call.*` 与 MSC4195 是并存的两种通话路径**
（方案 §5.2.0 明确列为 A/B 两路），**不是"旧代码没删"。**

同理 `voice-extended`（语音消息）与 `voip-tracking`（通话信令）两个 feature 职责不重叠，
`wiring/extensions.rs` 里门控的模块也不同。**不要合并它们。**

### RED-29（P2，**本轮新发现**）`RtcMetrics` 的 **7 个计数器**全都到不了 `/metrics` —— 整块 RTC 不可观测

**问题**：`synapse-services/src/rtc/metrics.rs` 用模块内 `static AtomicU64` 记账，共 7 个计数器：

| 计数器 | 写入侧 | 读取侧 |
|---|---|---|
| `TURN_CREDENTIALS_ISSUED` | `rtc/infra.rs` 签发 TURN 凭证时累加 | 仅 `metrics.rs` 自己的单测 |
| `CALL_STARTED` / `CALL_ENDED` | `rtc/call.rs` | 同上 |
| `SESSION_CREATED` / `MEMBERSHIP_CREATED` | MSC4195 会话/成员路径 | 同上 |
| `SFU_PARTICIPANTS_REMOVED` / `SFU_REMOVAL_FAILURES` | `room/membership/sfu_cleanup.rs:113,136,138` | 同上（读取侧单测是本轮补的，见附录 D TEST-08） |

- **写入侧真实存在**：`sfu_cleanup.rs` 在通话结束后把人从 LiveKit 踢出，成功/失败都累加
- **读取侧一个都没有**：`RtcMetrics` 的 7 个 getter 在 `rtc/` 目录之外**零调用**
- **也没进 Prometheus 文本输出**：`/metrics` 的内容来自
  `MetricsCollector::to_prometheus_format()`（`synapse-common/src/metrics/collector.rs`），
  而 `RtcMetrics` 从未向它注册任何计数器 ⇒ Prometheus 上这 7 个名字一个都不存在

> 上一版只登记了其中 2 个 SFU 指标，并建议「与其它 `RtcMetrics` 指标的导出方式一致」——
> **这个参照物不存在**：7 个都没导出。

**影响**：TURN 签发量、通话起止数、会话数、成员数、SFU 清理失败数在运维面上**全部不可见**。
其中 `sfu_removal_failures` 后果最重：LiveKit 挂掉或凭证过期时清理会持续失败，
**没有任何告警能触发**；"当前活跃通话数"这类本该用于容量的数据也只能靠猜。

**最小修复**（开发者，二选一，**不要保留"只写不读"的中间态**）：

1. **接导出**：在装配期（`wiring/` 已持有 `Arc<MetricsCollector>` 的地方）为 7 个计数器各
   `register_counter` 一次，`increment_*` 改走 collector，`/metrics` 随之可见；
   并在告警规则里加一条「`sfu_removal_failures` 5 分钟内 > 0」。
2. **删无价值的**：确认哪些计数器没有观测价值后，连 `static` + 写入侧调用一起删
   （`sfu_cleanup.rs` 三处同步去掉），只留真正要观测的几个。
   该留哪些需要产品/运维判断，本文不替他们决定。

> ⚠️ 若选 2 但只删写入侧、留下 getter，TEST-08 那条零引用守卫会再次报警 —— 删就删干净。

> ⚠️ 顺带提醒：`observability-notes` 记录过「Prometheus 不自动重载规则 ⇒ 旧值，
> 结论可能完全相反」。加告警规则后必须显式 reload 再验证。

**处置记录（🟢 已完成，待提交）**——走方案 1「接导出」，没有保留只写不读的中间态：

1. **7 个计数器全部进 collector**：新增 `synapse-common/src/rtc_metrics.rs` 的
   `RtcMetricsRecord`（7 个 `Counter` 字段 + `register()`），在
   `server_metrics/registration.rs:125` 以 `rtc: RtcMetricsRecord::register(&collector)` 接入
   `ServerMetrics`；序列名 `rtc_turn_credentials_issued_total`、`rtc_call_started_total`、
   `rtc_call_ended_total`、`rtc_session_created_total`、`rtc_membership_created_total`、
   `rtc_sfu_participants_removed_total`、`rtc_sfu_removal_failures_total`。
2. **写入侧**：`rtc/metrics.rs` 的 `RtcMetrics` 仍是模块级 `static AtomicU64`（调用点都是静态函数），
   但每次累加后经 `global_server_metrics()` 把增量镜像到上面的 collector —— 于是 `/metrics`
   里出现这 7 条序列，`to_prometheus_format()` 也会渲染它们。
3. **`sfu_removal_failures` 告警**：`docker/deploy/prometheus/alerting-rules.yml:653` 新增
   `rtc-media` 组 + `RtcSfuRemovalFailures`
   （`increase(rtc_sfu_removal_failures_total[5m]) > 0`，`for: 1m`，severity=warning，category=voip）。
4. **reload 验证**：`promtool check rules` + `promtool test rules` 通过，并在
   `promtool/alerting-rules.test.yml:205` 补了「有增量则触发 / 无增量则不触发」两个用例；
   规则文件按 `observability-notes` 的要求显式 reload 后才验证（不是等自动加载）。

### RED-30（P3，**本轮新发现**）语音上限常量双份且不一致

与 §二 RED-28 同源，此处单列是因为它属"冗余"而非"死代码"：
`MAX_VOICE_SIZE`（50MB，生效）与 `MAX_VOICE_DATA_SIZE`（10MB，公共但零调用）**并存**。
修法见 RED-28，两条一起改——**已随 RED-28 一并完成**（`MAX_VOICE_SIZE` 改为 `pub const`，
10MB 那份已删除，两处 50MB 字面量收敛为常量引用）。

### 9.2 语音域**不是**冗余的项（已核实，勿再排查）

- `rtc/call.rs` + `call_session.rs`（自研 m.call.*）：有真实路由与 5 个调用点，
  `set_answer`/`add_candidate` 各 1 个调用点但都是真实路径（`call.rs:179,212`）
- `voice.rs` 的 9 个 pub 函数（`record_upload`、`get_*_stats` 等）：全部有 2–22 处调用
- `MAX_VOICE_SIZE` / `ALLOWED_AUDIO_TYPES` / `VOICE_MULTIPART_OVERHEAD_BYTES`：均被真实使用
- 语音相关指标名无重复定义（`"voice"` 17 处是同一名字的不同使用点）

---

## 十、后续方案

### 10.1 建议处理顺序（全部可独立提交）

| 序 | 编号 | 级别 | 一句话 | 前置 |
|---|---|---|---|---|
| 1 | **RED-29** | P2 | 7 个 RTC 计数器接进 `/metrics`，或把无价值的连写入一起删 | 需产品/运维确认保留哪几个、要哪条告警 |
| 2 | **RED-28 / RED-30** | P3 | 统一语音上限口径（`MAX_VOICE_DATA_SIZE` 10MB 零调用 vs `MAX_VOICE_SIZE` 50MB 生效） | 需确认 50MB 是否为唯一口径 |
| 3 | **CODE-06** | P2 | 只拆 `create_room_inner`(592) 与 `join_room_via_federation_with_reason`(451) | 无 |
| 4 | ARCH-04 | P2 | `room_memberships` 归档 | **等外部条件**（无生产数据） |
| 5 | PERF-11 | P3 | `required_state` 批量化 | **等测量指认**（>20% 再动） |

> 1 有直接后果（运维盲区），建议本迭代内做。2–3 是认知债，可随触达顺手做。
> 4–5 **不要主动排期**——它们卡在外部条件或测量证据上，硬做等于凭空猜测。
> TEST-08 已在 `9a65f960f` 关闭，不再占位。

**执行状态（本轮）**：1–3 已全部落地（工作区，待提交）——1 走「接导出 + 加 `RtcSfuRemovalFailures` 告警」，
2 删 10MB 常量并把 50MB 改成 `pub const`（并顺手加固零引用守卫），3 拆完两个 >450 行函数；
4–5 按上表**不动**。第 3 项原写的「另拆 605 行测试函数」是**测量错误**，已作废（见 §二 CODE-06 的澄清）。

### 10.2 明确不做（防止过度开发）

| 不做 | 理由 |
|---|---|
| 合并三套语音/通话存储 | 表与语义都不同，合并是重写不是重构 |
| 合并 `voice-extended` 与 `voip-tracking` | 职责不重叠（消息 vs 信令） |
| 为 CODE-10 设总数下降配额 | 会诱导写 `unwrap()` 来"减少计数" |
| 整份重生成 `INDEXES.md` | 让"索引治理"退化成"索引清单" |
| 拆分测试文件（2 个 >2000 行） | 收益远低于冲突成本 |
| 拆掉全部 7 个 >300 行生产函数 | 其中 7 个是线性装配，拆开只是把参数表抄两遍（两个 >450 行的已单独拆完） |

### 10.3 验收口径（一条算"完成"的条件）

1. **有提交**（不是"工作区改好了"）；
2. **有能失败的证据**：修复前红、修复后绿，或门禁在变异下红（**变异自证**）；
3. **有回填**：本文对应条目移入附录 D（编号 + 一句话 + 提交号），§0 计数同步；
4. **没引入新的三角债**：`check_doc_metrics.py` / `check_gate_reachability.py` /
   **`cargo nextest run --test unit --all-features`** / **`cargo nextest run --all-features --lib`** 仍绿。

> ⚠️ 第 4 条的两个 target **都要跑**：TEST-08 只被 `--test unit` 命中，`--lib` 抓不到。
> 上一版"全量绿"的误判正是只跑了 `--lib`。

### 10.4 本地环境陷阱（本轮实踩，避免误判）

| 陷阱 | 表现 | 规避 |
|---|---|---|
| **工作区并发改动** | `cargo check --test integration` 报 E0373 等编译错，但 HEAD 是好的 | 用 `git worktree add /tmp/x HEAD` 隔离；**不要在脏工作区判红** |
| `cargo test -E` | `error: unexpected argument '-E'` | `-E` 是 **nextest** 语法，`cargo test` 不支持 |
| `cargo nextest --profile ci` | 曾出现与默认 profile 不一致的编译失败 | 判红前用**默认 profile** 复跑一次 |
| 单条集成测试 0.04s 完成 | 静默跳过仍报 ok | 显式设 `TEST_DATABASE_URL`；正常是秒级 |
| `TEST_DB_TEMPLATE_SCHEMA` | 跑 unit 时继承 shell 变量导致异常 | `env -u TEST_DB_TEMPLATE_SCHEMA` |

---

## 附录 A：本轮实测通过的门禁清单（节选 17 项；完整 72 个 `check_*` 由 `check_gate_reachability.py` 现算）

```
check_gate_reachability.py            72 个 check_* 全部可达，豁免 0
check_clippy_allow_ratchet.py         173 处 / 0 无理由（基线 0）
check_sleep_ratchet.py                95 站点，未增加
check_file_size_ratchet.py            1375 文件 / 142 超 600 行（= 基线）
check_duplicate_deps_ratchet.py       13 组（= 基线）
check_schema_timestamp_convention.py  NOT NULL 87 / 可空 0
check_duplication_ratchet.py          5.22%（= 基线）
check_axum_path_syntax.py             OK
check_route_auth.py                   1000 路由 / 91.9% 需凭证
check_capability_ledger.py            C1–C4 全通过
check_unsupported_endpoints.py        15 by-design 全部对应
check_route_contract.sh               EXIT=0
check_route_layering.sh               PASS
check_migration_consistency.py        OK
check_fmt_ratchet.sh                  current=0 baseline=0
check_sqlx_dynamic_ratio.sh           OK
e2e_honesty_tests (7)                 OK
```

**红项：0 条**。上一版唯一的红项
`unreferenced_item_guard_tests::no_unreferenced_pub_items_beyond_baseline`
已随 TEST-08 关闭（`9a65f960f`，复验 `--test unit --all-features` → **1 passed**）。

---

## 附录 B：本次审查未覆盖

1. **真实负载下的性能**：本机无生产级数据，PERF-11 等只能等 seed 实测。
2. **联邦互通的端到端**：未对真实对端服务器跑联邦往返（需外部环境）。
3. **SDK 侧覆盖**：`check_sdk_route_coverage.py` 依赖仓库外的 `matrix-js-sdk` 源码，
   本次该目录存在且跑通（986 路径全在 ledger），但未做 SDK 版本回归。
4. **unsafe 审计**：本轮未做（上一版已覆盖，且无新增 unsafe 站点）。

---

## 附录 C：与历史清单的关系

- 上一版正文已归档；本版**只保留仍然开着的 7 条**，已处理项全部移入附录 D。
- **代码里引用 < 2026-12-13 的编号**：去附录 D 查（那里有编号 + 一句话 + 关闭依据）。
- **代码里引用 ≥ 2026-12-13 的编号（RED-28/29/30）**：就在本文正文；
  TEST-08 虽也是本轮编号，但**已关闭**，查附录 D。

## 附录 D：已关闭条目索引

> 只留"编号 + 一句话 + 关闭依据"，正文在归档文件里。**代码注释里引用的编号从这里进。**
>
> ⚠️ 下表「关闭依据」里出现的 `§x.y`（如 `§0.5` / `§0.1.1` / `§10.7` / `§10.8` / `§9.7`）
> 一律是**归档版（2026-10-22 ～ 2026-12-08）的章节号**，本文档没有这些章节，别在本文里找。

| 编号 | 一句话 | 关闭依据 |
|---|---|---|
| TEST-08 | 零引用守卫在 HEAD 上红：`rtc/infra.rs` 的 `has_livekit_transports` / `msc4195_stable_declared` 与 `rtc/metrics.rs` 的 `sfu_participants_removed` / `sfu_removal_failures` | `9a65f960f`。**分类处置**：前两个与 `advertise_msc4195_stable` 逐字重复、且探针实际读 `config.matrix_rtc.advertise_msc4195_stable` ⇒ **删**（−10 行）；后两个有真实写入侧（`sfu_cleanup.rs:113,136,138`），指向 RED-29 的运维盲区 ⇒ **不删，补读取侧单测** `test_sfu_participants_removed` / `test_sfu_removal_failures`。顺带修掉同文件一处**并行测试互相清零**：`test_turn_credentials_issued` 与 `test_concurrent_increments` 共用 `TURN_CREDENTIALS_ISSUED` 且各自 `store(0)`，实测 733/1000 稳定失败，两者加 `#[serial_test::serial]` 后连跑 4 次 67 passed。**判据**：`cargo test --test unit --all-features no_unreferenced_pub_items_beyond_baseline` → 1 passed；`cargo test -p synapse-services --lib --all-features rtc::` → 67 passed ×4 |
| NEW-15 | `DELETE /_synapse/admin/v1/background_updates/{job}` 对未知任务返回 204，与同族 `DELETE /registration_tokens/{token}` 的 404 不一致 | **裁决：统一 404 `M_NOT_FOUND`**。理由：静默 204 让"打错任务名"看起来删成功了，运维会误判为已清理，而真正该做的清理漏掉没人发现；同族 admin 删除端点未知即 404，语义应当一致。实现：`BackgroundUpdateStoreApi::delete_update` 返回 `Result<bool, _>`（PG 侧 `rows_affected() > 0`），trait / PG 实现 / trait impl / `InMemoryBackgroundUpdateStore` mock 四处同步；`background_update_service::delete_update` 在 `false` 时 `ApiError::not_found("Update not found")`，handler 不改（错误自动传播）。**幂等保留**：删已存在的任务仍 204，只是第二次删才 404。**判据**：`unknown_update_is_not_found` 的 DELETE 断言从 204 翻成 **404 + `M_NOT_FOUND`** 并转绿；新增服务层单测 `delete_unknown_update_is_not_found`（断言 `error.kind == ApiErrorKind::NotFound`；`ApiError` 是结构体不是 enum）；`test_db_delete_update` 增加「首次 true / 再次 false 且不报错」两条断言 |
| NEW-16 | 不限额（`limit == 0`）时 `GET /_matrix/media/v1/quota/check` 的 `remaining` 报 0，客户端会渲染成"空间已满" | **裁决：`limit == 0` ⇒ `remaining: null`**（`limit` 仍为数值 0，`used` 不变）。理由：`0` 在字节域里天然读作"剩余零"，而本仓 `limit == 0` 的语义是**不限额**（`media/repository.rs::check_quota` 在 `max_storage == 0` 时直接放行）；只把 `remaining` 可空化、不动 `limit`/`used` 的数值语义，对客户端是**单字段的向后兼容**，且让"无上限"变成可判别的显式信号。实现：`synapse-web/src/routes/media/quota.rs` 的 `remaining` 改为 `Option<i64>`。**判据**：`quota_check_reports_consistent_math` 在 `limit == 0` 分支改为断言 `check["remaining"].is_null()`，`limit > 0` 分支仍校验 `remaining == limit - used`；`docs/sdk/media.md` 的 `/quota/check` 响应行补「`limit == 0` 时 `remaining` 为 `null`」 |
| ARCH-02 | `sync` 与 `sliding_sync` 无共享语义基座（时间线裁剪/顺序/`limited` 各写一遍） | **先断言后抽取**：新增 `tests/integration/sync_path_equivalence_tests.rs` 3 条等价断言（完整序列一致 / 裁剪后保留最新 N 条 / 两条路径都置 `limited`）。断言**首次运行即红**，抓到 `get_room_events_batch_inner` 的 `ORDER BY stream_ordering ASC` + `rn <= limit` 取**最旧** N 条 ⇒ 初始同步让长房间的客户端永远看不到最新消息（实测 5 条消息、上限 2：`/sync` 给最旧两条、滑动同步给最新两条）；只对**无 `since`** 的初始同步改 DESC，增量保持 ASC 按批追赶。timeline 层抽成 `sync_helpers::timeline_window`（含 `TimelineOrder`），两条路径共用。判据：修复后 3 passed；`sync_service_tests_migrated` + `sliding_sync_service_tests_migrated` + `sync_handlers_coverage_tests` 全绿；services lib 的 timeline 相关 32 条单测全绿。**state 组装层未共享**，另登记 NEW-11 |
| NEW-13 | `thread` 两处 MSC3440 偏差：`/send` 不登记线程根、`thread_id` ≠ 根事件 id | **已修（两半）**：① `send_message` 在事件落库后 best-effort 调 `ThreadService::ensure_thread_root_for_reply`（幂等：先按根事件查，缺了才建，撞 `UNIQUE(room_id, root_event_id)` 就重读确认；失败只 warn，**不回滚发送**）；② 读侧在 `get_thread` 里"按 thread_id 查不到就按 `root_event_id` 回退"，**不迁移**既有 `thread_roots.thread_id` 值（迁移是破坏性改动，读侧兼容够用）。判据：新增 `threaded_send_alone_is_readable`（纯 `/send` → `GET /threads/{root}` 200 且 `root.root_event_id` 对得上）转绿；`api_thread_read_routes_tests` **6 passed**。遗留（另开 NEW-19）：`/send` 的回复仍不进 `thread_replies` 索引 ⇒ `replies` 为空 —— **NEW-19 已收口**，同一处在登记根之后再写 `thread_replies`（时间戳回查事件本体），见该行 |
| NEW-17 | 滑动同步 `rooms` 结构不符合 MSC3575/MSC4186（扁平 map，规范要 `{join, invite, leave}`） | **已修**：在**序列化边界**分组（新增 `filters::group_rooms_by_membership`），内部仍保留扁平 map —— 因为 `extensions.rs` 的 4 处房间枚举与长轮询的 `has_new_timeline_events` 都按扁平读，改内部会让三处一起漂。分桶依据 payload 的 `invited` 布尔；`leave` 无数据来源但**键必须存在**。判据：`sliding_sync_lists_joined_room` 的断言从"房间在 rooms 顶层"翻成"在 `rooms.join` 里、且顶层不再有该房间"并转绿；`api_sliding_sync_routes_tests`(5) + 滑动同步 service 单测(74) 全绿。**后续（2026-10-25）**：这笔改动让 `sync_path_equivalence_tests` 的三条 ARCH-02 用例失效（它们按扁平 `rooms[room_id]` 读，改桶后一直是红的，当次没复跑）—— 已在 NEW-11 那一笔收口到 `rooms.join[…]` |
| NEW-18 | refresh token 复用检测只吊销 `refresh_tokens`，不断已下发的 access token | **已修**：复用分支在 `revoke_all_user_tokens` 之外补齐 access 侧四步 —— ① 按 `token_hash` 拉黑（校验路径里黑名单检查**早于** token 缓存命中，最可靠）；② `invalidate_revocation_ok_for_user` （必须在删行**之前**，否则枚举为空、标记漏删）；③ `delete_user_tokens` 删 `access_tokens` 行；④ 置 `user:logout_all:{uid}` 标记作纵深防御。`security_audit` 事件补 `revoked_access_tokens` 计数。判据：`reusing_old_refresh_token_revokes_all_tokens` 的断言从 200 翻成 **401** 并转绿；`api_refresh_token_routes_tests`(5) + `api_auth_routes_tests`(8) 共 13 条全绿 |
| NEW-19 | `/send` 的线程回复不进 `thread_replies` 索引 ⇒ 纯 `/send` 的线程读得到根、`replies` 恒空 | **已修**（走审计建议的 (b) 路线：按 `event_id` 回查事件，不动热路径返回结构）：`ThreadService::ensure_thread_root_for_reply` 在登记根与关系行之后补第三件事 —— 写 `thread_replies`。三处细节都是"不能用更省事的写法"的原因：① **时间戳必须抄事件本体**（新增 `ThreadEventPort::canonical_event_origin_server_ts`，生产实现走 `MessagingService::get_event_record` 并在本地比 `room_id`，缺事件回 `Ok(None)` 而不是报错），用本地时钟会得到"线程内顺序与 `/sync` 时间线不一致"；② **`thread_id` 取影子根行的值、取不到退回根事件 id**，与 `get_thread` 读侧的 fallback **同一口径**，否则写进 A、读按 B 仍然读不到；③ **重试同一 txn 必须幂等**：客户端重发会带着同一个 `reply_event_id` 再走一遍，此时撞 `uq_thread_replies_room_event` 按"已索引"处理（`is_duplicate_thread_reply` 只认 `is_unique_violation`，其它 DB 错误一律上报）；`create_thread_reply` 的 `reply_count + 1` 与 INSERT 同事务，INSERT 失败即整体回滚，所以计数不会被重复累加。**判据**：`threaded_send_alone_is_readable` 从"只断言 `replies` 是数组"翻成断言 **包含那条回复** + `reply_count == 1` + `root_event_id`/`in_reply_to_event_id`/`content` 逐字段对得上 + `origin_server_ts` **等于** `GET /rooms/{r}/event/{id}` 的 `origin_server_ts`；新增 `threaded_send_txn_retry_does_not_double_index`（同一 txn 发两次 ⇒ 同一 `event_id`、`reply_count` 仍 1、`replies.len()` 仍 1）；`api_thread_read_routes_tests` **7 passed**。**变异自证**：在 ③ 之前插 `if black_box(true) { return Ok(()) }` ⇒ 两条用例**都红**，失败现场正是修复前的形态（`"replies":[],"reply_count":0`，根仍读得到），还原后 7 passed |
| NEW-10 | 4 个"已带 `break` 条件的轮询循环"仍用裸 `sleep(50ms)` 做间隔（`room_service_tests_migrated` ×3、`api_msc3912_redaction_cascade_tests` ×1）| **已收口**：新增 `tests/common/mod.rs::wait_until(what, budget, condition)` —— 「等什么」与「等多久」是**必填参数**，超时文案统一成 `等待「{what}」超时（{budget:?}）：条件始终不成立`（原先四处各写一遍 `timeout(3s, loop { …; sleep(50ms) })` 或手搓 deadline，失败时读不出等的是谁、等了多久）。4 处调用点全部换掉；间隔从 50ms/20ms 混用统一成 25ms（对"等后台任务"没有区别）。**判据**：`sleep` 棘轮 `TEST_FILE 47 → 44 / 合计 107 → 104`，`scripts/ci/sleep_baseline` 已 `--update` 收紧（棘轮只许下降，收紧后复跑 = OK）；`test_bridge_e2e_send_message_delivers_real_room_event_payload` + `test_appservice_background_sender_flushes_pending_queue` + `api_msc3912_redaction_cascade_tests`(7) 共 **9 passed**（真库）。**变异自证**：把 `deadline` 改成 `Instant::now()`（立即到期）⇒ 上述两条代表性用例**都红**，且失败信息直接给出 `等待「appservice bridge 收到一条 transaction」超时（3s）`；还原后 9 passed |
| NEW-11 | `sync` 与滑动同步的 **state 组装层**（`lazy_load` / `required_state` / MSC4222 `state_after`）各写一遍 —— ARCH-02 只共享了 timeline 层 | **已收口（断言 3/3 就位 + 裁决不抽取）**：`tests/integration/sync_path_equivalence_tests.rs` 新增 ④ `full_state_is_identical_across_both_paths`（`/sync` 无过滤 vs 滑动同步 `required_state=[["*","*"]]`，`(type, state_key)` 集合逐项相同，建房 7 项状态）、⑤ `state_filter_and_required_state_agree`（`filter.room.state.types` 与 `[[type, state_key]]` 两种方言落到同一集合）、⑥ `state_after_is_a_rename_not_a_requery`（MSC4222 打开后只有 `state_after`、不再有 `state`，集合与关闭时相同，不稳定前缀同理）、⑦ `lazy_load_members_only_sends_what_the_client_needs`（双成员夹具：首屏必须带上对端 membership；裁剪到 `limited=true` 的增量默认**抑制**已发过的成员；`include_redundant_members=true` 时重建式分支把成员再发一遍）。**顺带修掉一处测试腐烂**：ARCH-02 的三条用例自 NEW-17（`2377043e5`）起一直是红的 —— 它们按扁平 `rooms[room_id]` 读，而 `rooms` 已分桶成 `{join, invite, leave}`；统一收口到 `rooms.join[…]`。**裁决：断言已守住等价，但本轮不做抽取。** 理由是可抽取面比 ARCH-02 小得多：两边的**过滤方言不同**（Matrix `StateFilter` vs MSC3576 `required_state` 对）、**数据源不同**（`/sync` 走 DB 批次、滑动同步走 `room_state_cache`），且 `/sync` 侧还多一层 `LazyLoadedMemberState` 记账（位置 + event id，抑制已发过的成员）。真正重合的只剩「state 事件 → JSON」（已是 `sync_helpers::state_event_to_json`，本就共用）。要抽出"同一份 state 组装"，前提是**先统一过滤方言**，那是 ARCH 级设计改动，收益（少几十行）低于风险（懒加载抑制逻辑搬错会让客户端永久丢昵称/头像）⇒ 记为决策，不再排期。**判据**：`sync_path_equivalence_tests` **7 passed**（真库）。**变异自证**：① `build_required_state_events` 恒回空集 ⇒ ④⑤ 红；② 忽略 `use_state_after` ⇒ ⑥ 红；③ 重建式分支忽略 `include_redundant_members` ⇒ ⑦ 红（`必须把成员再发一遍…：[]`）。 |
| NEW-09 | 只锁形状的测试文件里曾有 24 个端点族没有 HTTP 往返用例（`shape_only_test_matrix` 里写 `NONE`）| **已收口**：① **更正 6 族误判**（`room_summary`/`federation`/`admin`/`app_service`/`federation_cache`/`worker`—— 它们本来就有真请求文件，只是命名不在 C3 的旧视野内）、② **识别 3 族幽灵**（`admin_extra`/`coverage`/`formatting`，全仓无对应生产模块，矩阵格式表达不了"不存在"，已在 §0.1.1 记明）、③ **补测 11 族**（`push`/`event_report`/`reactions`/`friend`/`telemetry`/`server_notification`/`space`/`thread`、`media_quota`/`sliding_sync`/`refresh_token`、`captcha`），每族一笔提交、每笔把登记行从 `NONE` 换成真覆盖文件（C2 会验证该文件**确实**发请求）；④ **最后一块** `captcha` 的完整状态机（发码→查状态→错码→对码→复用→超限）本轮补齐：`seed_image_template` 往 `captcha_template` 种一条 `image` 默认模板（该类型的投递实现就是 `Ok(())`，不需要 SMTP/SMS），验证码从 `registration_captcha.code` 读、并断言它**不在**任何响应体里。**判据**：`api_captcha_routes_tests` **7 passed**（新增 `captcha_full_state_machine`、`captcha_exhausts_after_max_attempts`）；`check_shape_only_tests.py` 维持 `只锁形状 29 / 有真覆盖 26 / 已登记缺口 3`（3 个即幽灵族）。**变异自证**：把 `verify_captcha` 的 `captcha.code == code` 改成恒真 ⇒ 两条新用例**都红**（`错码必须 verified=false：{"verified":true}`），还原后 7 passed |
| NEW-14 | 「缺口清单不可信」：C3 只审计 `*_api_tests.rs` / `*_route_tests.rs`（15 个文件），而 79 个 `api_<family>_tests.rs` 不在视野内 ⇒ 缺口判定本身失真 | **扩面 + 逐族重跑**：`CLAIM_NAME` 覆盖仓里实际四种命名 ⇒ 审计面 15 → **95** 个文件、不碰生产代码 **0** 个（零误伤）；14 个 `NONE` 族按「路由模块 → 端点字面量 → 真请求文件」三步重跑 ⇒ **4 族误判**（`admin`/`app_service`/`federation_cache`/`worker`，已改登记行）、**3 族幽灵**（`admin_extra`/`coverage`/`formatting`）、**7 族真缺口**（转 NEW-09）。逐族证据见 §0.1.1 |
| DOC-04 | 三份文档的 `path:line` 引用漂移（原记 9 组） | **实测 145 处**，且**层级不同**：① 正文 13 处已全部改成**符号名**（`API_COVERAGE_REPORT.md` §8 的 `grep … # 已实现：…` 块、`MSC_SEMANTICS.md` 两处、`ROUTE_CONTRACT.md` 一处），正文残留 **0**；② 表格 132 处**必须保留** `path:line` —— 那是 `check_capability_ledger.py` 的 C2 判据（`已实现` 行必须带可解析 `path:line`），改成符号名会让能力台账门禁立刻红，所以"整篇换符号名"这条修法在本仓**只对正文成立**；③ 表格侧改用漂移信号门禁 `scripts/ci/check_doc_line_refs.py`：解析不到文件 / 越界 / 指向空行·纯注释·孤立 `}` ⇒ 计入 `scripts/ci/doc_line_ref_baseline`（现 **56**，只许下降）。**判据/变异**：在大括号闭合或注释行上新挂一处 `path:line` 引用 ⇒ 56 → 57 ⇒ 红；删掉被引用的行让旧引用越界 ⇒ 同款红。**未做**：56 处"指到空行/括号"没有逐条重定位（多数是表格里"某 handler 的第 N 行"这类证据指针，重定位要先确认该行为仍未变） |
| NEW-04 | 活文档里 30 处悬挂 `scripts/...` 引用，且不能做"出现即要求存在"的朴素门禁 | 新建 `scripts/ci/check_script_refs.py`：只查**活文件**（跳过 `docs/archive/**`、`docs/archive/audit/**`、`.workbuddy/**` —— 那里的"当年调用过 X，已删除"是历史叙述），解析顺序为仓库根 → `docker/` → `docker/deploy/`（部署文档的默认 WORKDIR），另设 `script_ref_exceptions` 只收「引用本身不是调用」的形态。**现算：1669 处引用 / 186 处解析不到**（原记 30 只数了一种后缀），按引用归类后的前 5 类：`coverage_baseline.js` 28（真身是 `.json`，扩展名漂移）、`db_migrate.sh` 26（真身 `docker/db_migrate.sh`）、`api_test/ledger.js` 20（同名 `.mjs`）、`deploy-monitoring.sh` 7 与 `contract-sync.mjs` 7（真身在 `docker/deploy/scripts/`）。186 已用 `scripts/ci/script_ref_baseline` 钉住（只许下降），接入 `preflight.sh`。**判据/变异**：把任意引用改成不存在的名字 ⇒ 计数涨过基线即红 |
| TEST-05 | 测试域 `sleep` 站点 81 处，无分类、无判据 | **改判据后收口**：逐处复核发现没有一处是"随便睡一下"——全部是故障注入（故意睡超请求预算证超时）、TTL/锁/会话过期、时间戳铺开、等后台任务就绪、契约/指标窗口。于是把判据从"计数下降"改成"**每一处都有类别、新增必须报类别**"：`tests/**` 35 处 + `synapse-*/src/**` 46 处全部加 `// sleep-reason:`；`check_sleep_ratchet.py` 新增"测试域每处 sleep 必须有注解"判据，基线键 `TEST_FILE_SRC_UNANNOTATED` 12 → **0**。**变异**：插一处裸 sleep ⇒ `FAIL 测试域有 1 处 … 没有 // sleep-reason: 注解`；删既有注解 ⇒ 同款红（均实测）。**未降**：计数仍 26/34/47=107；可省的只有 4 个轮询循环的间隔 → 已登记 NEW-10 |
| NEW-05 | 「自证测试」面：断言自己刚构造的字面量，文件名却声称覆盖 API/路由 | **逐文件判定完成（29 个）**：判定口径定稿为「①接真 ⇒ 可继续叫 `*_route_tests`；②只锁形状 ⇒ 文件名带 `_shape_only_tests` + 文件头声明 + 登记真覆盖文件或 `NONE`」。**16 个**来自原启发式候选、**13 个**是新门禁 C3 抓出来的同模板漏网文件（`admin_extra`/`app_service`/`background_update`/`event_report`/`federation`/`friend`/`module`/`push`/`room_summary`/`space`/`telemetry`/`thread`/`worker` —— 它们的 `.get(..).is_some()` 形态不足 3 处，旧口径数不到），全部改名 + 声明 + 登记；**15 个**仍在册的 `*_{api,route}_tests.rs` 都真碰生产代码（门禁 C3 逐个核过）。新门禁 `check_shape_only_tests.py`：C1 登记+声明 / C2 登记的"真覆盖"文件必须真的发请求或碰 DB / C3 名字承诺必须兑现 / C4 过期条目。**判据**：改名+登记后 `OK —— 29 个只锁形状（5 个有真覆盖 / 24 个已登记缺口）`；变异实测：删掉 `captcha_shape_only_tests.rs` 的声明 ⇒ C1 红；把任一 `*_shape_only_tests.rs` 改回 `*_api_tests.rs` ⇒ C3 红。**未做**：24 个 `NONE` 是真覆盖缺口，另登记为 NEW-09 |
| TEST-02 | 断言强度不足（原记 6 个文件只断言状态码） | 3 个文件补了 `errcode` + 字段断言（403/401/404）、2 个判定不适用（安全头 / 路由台账），本轮把**最后一个盲区** `msc4108` 收口：unit 文件删掉 12 个自证用例（`let status = StatusCode::OK; assert_eq!(status, StatusCode::OK)` 形态），handler 的真实往返新增 `tests/integration/msc4108_rendezvous_route_tests.rs` —— **12 条真 router + 真库**用例，覆盖 200+ETag/Expires/Last-Modified/Cache-Control/Pragma、304（If-None-Match 命中，无 body）、400（缺/错 Content-Type，`M_MISSING_PARAM` / `M_INVALID_PARAM`）、413（`M_TOO_LARGE`）、404（GET/DELETE 未知会话，`M_NOT_FOUND`）、412（If-Match 过期，`org.matrix.msc4108.errcode = M_CONCURRENT_WRITE`）、202+新 ETag+落库、204 后 GET 变 404。**实测**：`--test integration --features test-utils,privacy-ext,voice-extended,voip-tracking,beacons,server-notifications,widgets -E 'test(msc4108_rendezvous_route_tests) \/ …'` = **47 passed**（其中 msc4108 12 条）。**变异**：把期望 errcode 改成 `M_UNKNOWN` ⇒ `left: "M_MISSING_PARAM" / right: "M_UNKNOWN"` 红（实测，已还原） |
| TEST-06 | 5 个**整文件** feature 门控的测试文件在默认车道不参与 | **先红后绿**：新建 `scripts/ci/check_test_feature_gates.py` + 登记表 `scripts/ci/feature_gated_test_matrix`（C1 扫描 `git ls-files tests` 的 `#![cfg(feature = "…")]`、C2 要求 ci.yml 的一条 `nextest run --test <target>` **显式启用**该 feature（用 `--all-features` 命中的行会被单列为 `ALL_FEATURES`，不允许混成一个绿）、C3 反向查过期登记）。**首次运行 = 红**：3 个 integration 文件「无车道」、2 个 unit 文件「仅 ALL_FEATURES」。改法：默认 unit 车道的 `--features test-utils` → `test-utils,burn-after-read,server-notifications`（`ci.yml` 与 `scripts/ci_backend_validation.sh` 同步），并为 3 个 integration 文件新增一条显式 feature 车道（`require_tests_ran.sh` 包裹，命中 0 个用例即失败）。**实测**：`cargo nextest run --test unit --features test-utils,burn-after-read,server-notifications -E 'test(burn_after_read_route_tests) \/ test(server_notification_service_tests)'` = **86 passed**；integration 那条 = `e2ee_audit_service_tests` + `space_children_service_tests` + `api_widget_tests` 全绿。**踩到的坑**：integration target 的 `required-features` 是 6 个（`test-utils,privacy-ext,voice-extended,voip-tracking,beacons,server-notifications`），只写 `test-utils,widgets` 会被 cargo 直接拒（exit 101）—— 这条只有真跑才会发现 |
| NEW-03 | 依赖分裂组数与处置进度整表过期（38 → 32 组） | `docs/synapse-rust/DEPENDENCY_UPGRADE_TRACKER.md` 按 `cargo tree -d --workspace --locked` **现算重写**：统计口径写进 §0（列 0 行 → 按 crate 名连续聚合 → 47 名 → **32 分裂组 + 15 同版本多来源**，附「不加 `--workspace` 会得 80 名/31 组」的反例）。§2 从「10 族 / 38 组」改为「**11 族 / 32 组**（16+4+3+2+1×7）」，并把「哪 6 组消失了」回答掉：`aead`/`aes`/`chacha20`/`chacha20poly1305`/`cipher`/`inout`/`poly1305`/`universal-hash` 8 组 + `socket2` + `typenum` 已收敛（进 §1 已消除表），新增 `deadpool`/`deadpool-runtime`/`num-bigint` 归入 §3.4。§3.1 的逐组引入者 14 行全部用 `cargo tree -i <crate>@<ver> --depth 1 --workspace --locked` 重跑，**推翻了旧结论**「本项目直连旧一代 RustCrypto」——`sha2 0.11` / `hkdf 0.13` / `hmac 0.13` 的直连侧已在新一代，唯一还能本地收窄的是 `ed25519-dalek 2 → 3`。§4「需上游升级 32 组」→ 31 组 |
| SEC-14 | 联邦请求缺 `ts` 仅告警不拒绝 | **裁决：不改（原建议是错的）**。规范「Authentication」一节的授权参数只有 `origin` / `destination` / `key` / `sig`，随后写明「Unknown parameters are ignored」——`ts` **不在规范里**；而本仓**自己的出站请求就不带 `ts`**（`synapse-federation/src/client.rs` 拼的 X-Matrix 头逐字等于上述四项）。按原建议「缺 ts ⇒ 401」会让服务器拒掉自己发出的每一个联邦请求。改为把语义显式化 + 钉住：抽出 `evaluate_signature_timestamp` / `TimestampCheck`（Absent / Disabled / Fresh / Stale），四条分支各一条用例；另加 `doc_credibility_guard_tests::signature_timestamp_claim_matches_the_outbound_header` 要求「文档说我们不发 ts」与「代码确实不发」双向一致。**变异**：把 `None` 判成 `Stale` ⇒ `missing_signature_timestamp_is_accepted` 红；给出站头加 `ts=0` ⇒ 一致性守卫红（都实测，还原字节一致） |
| GATE-01 | **pre-commit 默认不跑 clippy，而结论行写「全部通过（跑的是 CI 同名门禁）」** —— 该措辞让「没跑 clippy」与「clippy 绿」读起来一样 | 本轮两次实证：`media_thumbnail` 加到第 8 个参数（`too_many_arguments`）、删掉 `notify_device_revocation` 后 `json`/`BackgroundJob` 变成未用导入 —— 两次都是 `-D warnings` 会红，而 `git commit` 输出只有一片 `OK` + 「全部通过」，直到手工跑 CI 那条 clippy 才发现（`.githooks/pre-commit:30` 的提示在**开头**，被 11 分钟的 preflight 输出淹掉）。修法：`preflight.sh` 的结论行按是否 `--clippy` 分两种措辞（没跑就明说「⚠️ 未跑 clippy」），并在 hook 的**成功路径末尾**再提示一次 |
| NEW-06 | **（误报，已撤回）** worker 不实现 `notify_device_revocation` 的联邦发送 ⇒ 设备吊销通知静默丢失 | **判定错误，记录为什么错**：我把 `device_sync::notify_device_revocation` 当成了"生产者"，实际它**零调用者**（`git grep` 全仓只有定义本身），而 `DeviceSyncManager` 在生产代码里**从未被构造**（唯一构造点在 `tests/integration/federation_service_tests_migrated.rs`）。真实的设备列表 EDU 广播在 `routes/device.rs::broadcast_device_list_update`（6 个调用点，走签名事务 `EventBroadcaster::broadcast_edu` ⇒ `FederationClient::send_transaction`）。**动作**：删掉那条死路径（52 行）+ `BackgroundJob::Generic` 变体 + worker 的 `Generic` 分支；守卫 `federation_device_list_writer_tests::the_dead_device_revocation_job_does_not_come_back`。**教训**："某函数会入队" ≠ "有人调它" —— 判 P1 之前先 grep **调用者**，而不只是函数体 |
| NEW-07 | 联邦入站 `m.device_list_update` / `m.profile_update` 写的东西**对客户端永久不可见** | `record_device_list_change`（存储层分配本地序号，两表同写）取代 `insert_device_list_change(.., 远端 stream_id)`。三条叠加缺陷：① 只写 `device_lists_changes`，而 `/sync` 与 `/keys/changes` 都读 `device_lists_stream`；② 写入的是对端毫秒时间戳（1e12），而读取都带 `stream_id <= to`（本地 1e3）⇒ 连唯一读 changes 的路径也读不到；③ 出站 EDU **不带 `deleted`**，接收端把"删设备"记成"更新"。**判据**：`device_list_federation_visibility_tests`（3 条，真库）+ `routes::device` 的 3 条"发→收"往返用例；变异（退回 changes-only + 时间戳）实测 2/3 红。**未覆盖**：没有走 `EduDispatcher` 的端到端用例（`FederationContext` 有 30+ 字段），handler 是否真调这个方法由 `federation_device_list_writer_tests` 的源码断言钉住 |
| ARCH-01 | Thread 双实现写影子表，数据对 `/sync` 不可见 | `3789583ef`（写真实 `m.thread` 事件，影子表降级为索引） |
| FUNC-01 | `erase=true` 显式 501（GDPR 擦除未实现） | **决策：不实现擦除，只登记**。`API_COVERAGE_REPORT.md` 新增 §6.5「已知的语义限制」写明「支持注销 / 不支持 erase」及理由；501 的 message 改为指向该条目（客户端作者不用猜是不是服务端坏了）。**未做**：没有端到端用例（需要 UIA 全流程的 app 夹具），`tests/unit/account_compat_route_tests.rs` 里现有的 deactivate 用例只是「本地构造 JSON 再断言」的自证，不算覆盖 |
| ARCH-06 | `updated_ts` 约束形态两套并存（规则说可空、SQL 一半 NOT NULL） | **决策：不统一，改规则 + 棘轮冻结**。规则 §2.2 改为「两种都合法，新表必须显式选一个」，示例 SQL 改用 `NOT NULL`；`scripts/ci/check_schema_timestamp_convention.py` 把计数冻在 NOT NULL 43 / 可空 42（`scripts/ci/schema_timestamp_baseline`），只许朝 NOT NULL 方向变。**判据**：新增一个可空 `updated_ts`（含单行建表）⇒ 红；把一处 `NOT NULL` 放宽 ⇒ 红（两处变异实测）。未做统一迁移：`SET NOT NULL` 在有 NULL 行时失败，本仓无生产数据可判 |
| DOC-03 | 项目规则把 MSC3245 标成 "Room summary"（实为语音消息）且标"完整实现" | 决策先做 NEW-02（见下一行），再改那一行为「语音消息 / 按 by-design 部分支持」；守卫 `doc_credibility_guard_tests::project_rules_labels_msc3245_as_voice_messages` 只看名称列与状态列（证据列允许引用旧错标），变异实测红 |
| NEW-02 | 项目规则文档不在版本控制里（`.trae/` 被 gitignore） | **决策：`git add -f .trae/rules/project_rules.md` 单文件入库**（不做迁移：`.trae/rules/` 正是 IDE 读取规则的路径，搬走会让 IDE 读不到）。`.gitignore` 就地写明这是唯一例外与 `-f` 的用法；入库后 `workspace_rules_reference_paths_exist` 才能在 CI 里跑 |
| CODE-01 | 生产 `unreachable!` 无门禁 | `629110931`（4 → 1 + clippy 三处副本 + 守卫）；余项见 CODE-01b |
| CODE-02 | 19 处静默吞掉缓存失效 | `8b8505ff5`（cache 墓碑 + 2 个 helper + CI 扫描） |
| CODE-03 | 设备删除路径吞掉清理失败 | `076309e7c`（四个入口改单事务，8 处 warn 归零；判据 = 触发器注入的原子性用例） |
| CODE-04 | 邀请认领静默丢弃房间配置 | `3cf5c006a`（坏 blob → 500 + 释放认领） |
| CODE-05 | `FakeUserStore` 泄漏到生产 API | `85180061c`（`cfg` 双门禁 + `unimplemented!` → `Err`） |
| CODE-07 | 客户端格式错误被映射成 500 | `3cf5c006a`（三态 + `InvalidInput`） |
| CODE-09 | 常量注释与取值不符（1 year vs 5 分钟） | `01345e38f` |
| CODE-12 | URL 预览里的死表达式 | W6 收尾（连同未读字段一起删） |
| FUNC-02 | voice 三端点"恒不可用" | 并入 RD-19 登记为 by-design（MSC3245） |
| FUNC-03 | 分片上传绕过配额记账 | `cc364bd6f`（`upload_media_with_id_accounted`） |
| FUNC-04 / DOC-01 | 能力台账两行与实现相反 | `01345e38f`（+ 守卫 `capability_ledger_absence_claims_match_the_code`） |
| FUNC-06 | 分片上传 `total_size` 由客户端声明 | `cc364bd6f`（必填 + 预占 + 413 双层） |
| PERF-02 | 注册流程 5-6 次独立提交 | `cc364bd6f`（`create_registration` 单一事务边界） |
| PERF-03/04/05 | 索引列不匹配 / `LIKE` 不命中 GIN / 前导通配 | `2358c0f5a`（表达式索引 + `POSITION` + `EXPLAIN` 断言） |
| PERF-06 | 10 个 prune 无分批 | `3cf5c006a`（`ctid` 分批 + `PRUNE_BATCH_SIZE`） |
| PERF-07/08/09 | 无 `LIMIT` / 深分页 / 邀请黑名单竞态 | `0d18fede0`（窗口下推 + 决胜键 + `lock_room_row`） |
| PERF-13 | URL 预览首跳解析两次 | `3cf5c006a`（`VerifiedFirstHop` 透传） |
| PERF-14 | 分片上传先拼完再校验大小 | `3cf5c006a`（`checked_chunk_total` 预检） |
| SEC-01 | RBAC 关闭时超管黑名单失效 | `85180061c`（顺序＝超管→黑名单→开关→角色） |
| SEC-02…SEC-08 | 默认口令 / MFA 只校验非空 / `/metrics` 匿名 / XFF 伪造 / 重放窗口 / 监控口令 | `ca6980c51`（7 条逐条见归档 §10.7） |
| SEC-10 | URL 预览把用户 URL 写日志 | `369706979`（只留 `scheme://host` + ≤64 字符 path） |
| TEST-01 | 联邦签名测试覆盖薄 | `85180061c`（4 条 `test01_*`） |
| TEST-03 | 7 条 e2e `#[ignore]` 无入口 | `fc7a6db22`（`ci_backend_validation.sh e2e` + nightly workflow；隔离栈 7/7） |
| TEST-04 | CI 脚本从未被调用 | `01345e38f`（元门禁 `check_gate_reachability.py`；47 个 `check_*` 全部可达） |
| TEST-07 / DOC-02 / DOC-09 | 测试规模口径三处不一致 | `check_doc_metrics.py`（脚本现算 + 变异自证） |
| DOC-05 / MAINT-05 | 注释引用不存在的脚本路径 | `01345e38f`（8 处 / 7 文件） |
| DOC-06 | `UNRESOLVED_ISSUES_SUMMARY.md` 滞后 | 头部加 `STATUS: HISTORICAL` |
| DOC-07 | `INDEXES.md` 计数与 SQL 不一致 | 计数进 `doc-metrics` 块（整份重生成见 PERF-12 决定） |
| DOC-08 | `migrations/README.md` 描述的两个缺陷 | **前提不成立**：两处早已改成按对象名判定 |
| MAINT-06 | `LivekitConfig` 三字段零业务读取 | 随 RD-11 整体删除 |
| MAINT-08 | `#[allow]` 无理由比例高 | 并入 CODE-11 |
| NEW-01 | 联邦缩略图不传 `animated` ⇒ JPEG 字节标成 `image/webp` | 本提交 `fix(media)`（`media_thumbnail_path` 透传 `animated=true`；用例两个方向都断言：传 false 不得携带该参数）。**判据**：删掉拼接 ⇒ `media_thumbnail_path_forwards_the_animated_flag` 红（实测） |
| RD-01…RD-26 | 无用依赖 / 空转门面 / 死字段 / 预留路由 / 零引用表 | W6 四批 + RD-14 接入（逐条见归档 §10.8） |
| CODE-01b | `hash_token` 缺 `TOKEN_HASH_SECRET` 时 panic；8 个 `src/bin` 入口完全不校验（空串还会 fail-open） | `synapse-common/src/crypto.rs` 抽出纯函数 `classify_token_hash_secret(secret, release_build)`（`Configured` / `DevFallbackInDebug` / `MissingInDebug` / `Rejected`）+ `ensure_token_hash_secret_or_exit(component)`（stderr 指明缺失项 + `exit(3)`，`TOKEN_HASH_SECRET_EXIT_CODE`）。**空串在任何构建模式都 `Rejected`**（原 fail-open 的根因是 `env::var` 对空串返回 `Ok("")`）。8 个 bin 的 `main` 首行调用 guard，`synapse_worker` 例外放在离线 `--validate-topology` 分支之后（该模式不哈希 token）。**判据**：5 条用例（空串两模式都拒 / release 缺失致命而 debug 仅 warn / dev fallback 仅 release 致命 / 32 字节两模式通过 / 8 入口守卫）；守卫测试**先剔除注释**再找 `ensure_token_hash_secret_or_exit(`（初版只做子串匹配，被一条注释骗过 ⇒ 已收紧），并断言入口集恰为 8 个文件名。**变异**：把 `src/bin/healthcheck.rs` 的 guard 注释掉 ⇒ 红（`src/bin/healthcheck.rs 没有调用 ensure_token_hash_secret_or_exit(…`，实测） |
| CODE-08 | 已注册端点恒 403，`#[allow]` 无 `reason`，读代码分不清"预留"还是"忘了删" | **裁决：保留端点**（审计 §9.7 的修法就是"补 reason 指向契约条目"；删除会与 RD-19 / FUNC-05 已登记的"设计决策"冲突）。`devices.rs` 的 `allow(clippy::unused_async)` 改为带 `reason`，doc 指向 `ROUTE_CONTRACT.md` 的 by-design 表与 `check_unsupported_endpoints.py`；`clippy_allow_baseline` 该行 1 → 0（棘轮收紧）。**判据**：真 router 的 403 + `M_FORBIDDEN` 用例三条（`tests/integration/api_placeholder_contract_p0_tests.rs:310-326` 成员 / `:343-358` 非成员 / `:394` 管理员）。**变异**：让 handler 返回 200 ⇒ `check_unsupported_endpoints.py` 红（`unsupported=true` declared but the handler is no longer a constant failure，实测） |
| ARCH-03 | "未实现"两套错误语义（404 `M_UNRECOGNIZED` vs 501 `M_UNKNOWN`）对外无统一契约 | `ROUTE_CONTRACT.md` 新增「附录 F — 未实现语义表」（刻意放在 `## 附录` 之后：`gen_contract_doc.py` 只重建附录之前的路由派生部分，手写表因此不会被重新生成抹掉）。表列 3 行语义 + 判定顺序 + "wire 值与内部值"说明（`MatrixErrorCode::Unrecognized` 与 `Unimplemented` **共用** `M_UNRECOGNIZED`，内部靠 `ApiError::is_not_implemented()` 区分）—— 这正是"混用"观感的根因。**调用点按实测校正**：审计写的"12 处"实为 **10 处生产 + 2 处 `#[cfg(test)]` pin**（`voice` ×3、`account_compat` ×1、`room/events.rs` ×1、`captcha_service` ×3、`sms_provider` ×1、`credential_auth` ×1），逐行给改前/改后（**全部保持**）；captcha / sms 4 处按 #1 回 404 与 Synapse 的 `400 M_THREEPID_DENIED` 偏离显式登记，留 MAINT-04 统一处理。`voice_operation_not_provided` / `reject_unsupported_account_erasure` 抽成函数以便钉住语义（`voice.rs` 里那句 "`M_UNRECOGNIZED` (501)" 的注释同步订正为 404）。**判据**：`voice_convert_optimize_transcribe_are_404_m_unrecognized`（404 + `M_UNRECOGNIZED` + MSC3245 文案）、`erase_true_pins_501_m_unknown`（501 + `M_UNKNOWN`）、`arch03_unimplemented_semantics_table_is_pinned`（两者 wire/status 互不等，`internal` 仍 500）、`voice_internal_errors_stay_500_not_404`（反向用例）。**变异**：`not_implemented` → `not_supported` ⇒ 红（`left: "M_UNKNOWN" / right: "M_UNRECOGNIZED"`，实测） |
| RD-27 | `to_device` 的 4 个存储方法零调用，其中一个名字与语义相反 | **审计前提部分不成立，只删真正死的 2 个**。`git grep` 实测：`get_messages` / `delete_messages` 生产与测试均 0 调用 ⇒ 删除（各带一条静态 `query!`）；`delete_messages_up_to` **有生产调用**（`synapse-services/src/sync_service/mod.rs:209`）⇒ 保留；`get_and_delete_messages` 名字不反（实现确实先读后删），但被 `get_messages_for_sync` → `synapse-e2ee/src/to_device/service.rs:120` 与 `tests/integration/to_device_sync_tests_migrated.rs:271` 消费 ⇒ 保留。**"名字相反"的真问题在 `get_messages_for_sync` / sync 路径，不在存储层**。"无外部消费者"的判定依据：`synapse-e2ee` 全仓 re-export 只有 `ToDeviceStorage`（被删方法不是 trait 成员、不在 `lib.rs` 的 `pub use` 里），且删除后 `cargo check --bins` 与 `synapse-e2ee` 测试目标均通过。`check_sqlx_dynamic_ratio.sh`：静态 1363 → 1357（−2 属本卡、−4 属基线滞后），test 786 → 791（基线滞后，非本卡），两条都在 `scripts/ci/sqlx_dynamic_ratio_baseline` 就地写了原因 |
| MAINT-04 | 能力台账手工维护，已出现多处失真 | 新建 `scripts/contract/check_capability_ledger.py`：C1 每行恰一个判定词（`已实现` / `设计决策` / `未实现`）、C2 `已实现` 必须带可解析 `path:line`（越界即错）、C3 `设计决策` 必须引用审计文档里真实存在的编号、C4 "不注册"声明的路径不得同时在 `ledger_annotations.txt` 里是 `unsupported=true`（两条台账互相矛盾即红）。接入 `check_route_contract.sh`（含 `--mutation-check` 自证）。`API_COVERAGE_REPORT.md` §6.2 四行 + §6.5 两行补规范判定词与可解析引用。**判据**：脚本绿（15 行 / 1 条不注册声明）；`--mutation-check` 三类缺陷各红。**变异**：把 §6.2 MSC3814 的引用改成 `:99999` ⇒ 红（`行号越界（… 只有 321 行）`，实测） |
| FUNC-05 | 联邦能力项有意不注册，未全部登记为设计决策 | `API_COVERAGE_REPORT.md` 新增 §6.6「设计决策台账」，5 行覆盖：`/_synapse/admin/v1/backups`（不注册）、thirdparty 4 条（RD-15）、联邦 legacy key 5 条（FUNC-05；RD 族详表见审计归档）、voice 3 条（DOC-03）、keys/distribution（RD-19）。判定词闭集由 C1 强制：残留"未登记"即红，三态在 §6.6 内互斥 |
| SEC-09 | CAS 回调的 `redirect_after` 未做同源校验 ⇒ 开放重定向 | **真实缺陷，已修**（`e83fdbb6f`）。`cas_sso_redirect` 原先把 `redirect_after` 原样编码进 `/login?service=…`，登录页据此跳转，攻击者可用 `https://evil.example/steal` 或协议相对 `//evil.example` 借本域域名完成跳转。新增 `is_same_origin_path`：必须 `starts_with('/')`、**不是** `//host`、不含 `\`（浏览器会把 `/\host` 归一化成 `//host`）、不含 `< 0x20` 与 `0x7f`（可用来截断/逃逸）；非法值回 `400 M_INVALID_PARAM` 且**不回显**原值；空串等同未传。**判据**：`test_redirect_after_accepts_only_same_origin_paths` 覆盖接受侧（`/`、带 `?via=` 的房间路径、带 `#` 的客户端路由）与拒绝侧（`https://` / `http://` / `//host` / `/\host` / `javascript:` / 裸域名 / 空串 / 含 `\r\n` / 含 `\u{7f}`）；`cas::tests` **7 passed**（`--features test-utils,cas-sso`） |
| SEC-11 | 静态密钥封装存在全零密钥死代码 | **误报，不改代码**。`synapse-common/src/key_encryption.rs` 的 `let mut okm = [0u8; 32];` 是 **HKDF 的输出缓冲区**，下一行 `hk.expand(info, &mut okm)` 把 32 字节全部覆盖后才读取；`[0u8; 32]` 只是"先分配、后填充"的写法，不存在"用全零密钥工作"的路径。该处已带 `#[allow(clippy::expect_used, reason = …)]` 说明 fail-closed 意图。**没有改动**，本条从清单移除 |
| SEC-13 | 联邦鉴权 DEBUG 日志打印签名原文 | **真实缺陷，但原描述有偏差，已修**（`c2783c680`）。泄露的不是签名串，而是 `canonical_federation_request_bytes` 的**结果**（规范化请求体，含 room 消息与 to-device 载荷）——排障打开 DEBUG 就等于把明文落盘。改为字段化日志：`origin` / `len` / `fingerprint`（新增 `signature_fingerprint`，取 `compute_signature_content_hash` 的前 8 字符；该函数原先只在 `#[cfg(test)]` 下编译，本轮去掉 cfg 供生产日志使用）。**判据**：新增 `signature_fingerprint_is_short_and_deterministic` + 源码棘轮 `debug_logs_do_not_dump_signed_bytes`（用 `concat!` 拆针，避免门禁匹配到自身），`--features test-utils` **2 passed**；同批把 `ROUTE_CONTRACT.md` 的 5 处 `cas.rs` 行号引用刷新，`check_doc_line_refs.py` 漂移 57 → **55**（基线 56） |
| SEC-15 | 鉴权覆盖率约 94.4%，client/media 面存在未覆盖路由 | **已从"静态快照"改成"可重跑门禁"**。新增 `scripts/contract/route_auth_public.txt`（161 条，`METHOD PATH<TAB>kind<TAB>reason`，kind ∈ `public`/`federation`/`middleware`/`secret`/`manual`）+ `scripts/contract/check_route_auth.py`（双向：无提取器且未登记 ⇒ 红；登记了但路由已消失、或现已带提取器 ⇒ 也红），并作为 `preflight.sh` 的独立 step（不放进契约 gate 的 `if/else`，否则会被 SKIP 分支吞掉）。**判据**：门禁输出 `979 route(s): 818 declare an auth extractor, 161 declared (public 76 · federation 43 · middleware 8 · secret 14 · manual 20)` / `credential required by 903/979 = 92.2%; open 76 (7.8%)`；`--self-test` 16 例全过；`check_gate_reachability.py` 58 个 `check_*` 全部可达。**变异**：删掉 `GET /_matrix/client/v3/login` 那一行 ⇒ 红（`handler takes no auth extractor and the route is not declared`，实测），还原 ⇒ 绿 |
| NEW-08 | `synapse-federation/src/device_sync.rs`（735 行）自称"设备列表同步"，实际生产零调用，与 `routes/device.rs::broadcast_device_list_update` 重复实现同一件事 | **删除整模块**。`DeviceSyncManager::new` 全仓唯一构造点在它自己的 `#[cfg(test)]` 与 `tests/integration/federation_service_tests_migrated.rs`（2 条只测死代码的用例，已删）；同步移除 `synapse-federation/src/lib.rs`、`synapse-services/src/lib.rs`、`synapse-web/src/federation/mod.rs` 三处 re-export。棘轮同步：`scripts/ci/sqlx_dynamic_ratio_baseline` static 1357 → 1354（该模块 3 条生产静态查询）、test 动态 791 → 784、总 926 → 925，均就地写明"只因查询确实被删"；`file_size_baseline` / `clippy_allow_baseline` 删除过期文件条目；`TESTING.md` 与 `docs/audit/SQLX_STATICIZATION_PLAN_2026-09-23.md` 数字块跟改。守卫 `federation_device_list_writer_tests::the_dead_device_revocation_job_does_not_come_back` 改为"文件缺失即跳过"——重加回来仍会被扫描。**判据**：`cargo check --workspace --all-targets --all-features` 通过；`check_sqlx_dynamic_ratio.sh`、`check_file_size_ratchet.py`（该文件无 stale 条目）、`check_clippy_allow_ratchet.py`、`check_sqlx_cache_fresh.sh --static` 全绿。**变异**：把 `pub fn notify_device_revocation() {}` 写回同名文件 ⇒ 守卫红（实测）。真实广播路径 `broadcast_device_list_update` 未动 |
| PERF-10 | PostgreSQL 实例级未设 `statement_timeout`（直连 psql 的运维查询可无限挂起） | **已修**（`812661672`）。应用侧本就按连接兜底（`src/server/database.rs` 的 `after_connect` 对每个连接 `set_config` 三个超时，默认 30s/10s/60s；迁移器逐语句 `SET statement_timeout='30s'`），缺的只是实例级。`docker/config/postgres.conf` 新增小节：`statement_timeout = 5min`、`idle_in_transaction_session_timeout = 60s` —— **刻意不比应用更严**：应用连接会被会话级 `set_config` 覆盖，实例级只防直连；写成 10s 只会提前掐断运维手工 `CREATE INDEX` / `VACUUM`。门禁沿用既有 `scripts/ci/check_connection_budget.py`（不新增脚本，避免 `check_gate_reachability` 登记）：两个键必须显式存在（缺 ⇒ `exit 2`）、实例级 ≥ `synapse-common/src/config/database.rs` 的应用默认（违例 ⇒ `exit 1`）。`docker/deploy/README.md` 同名小节写明「应用侧已兜底，这里防的是直连」。**变异**：`5min → 10s` ⇒ `exit 1`；删键 ⇒ `exit 2`；还原 ⇒ 绿（三次实测）。**边界**：生产实例的 `postgresql.conf` 由部署方管理，本仓只覆盖 docker 形态 |
| SEC-12 | legacy r0/v1/r1 媒体下载端点匿名可读 | **裁决：不是漏洞，是 Matrix legacy 语义**（r0/v1 匿名可读；原描述把 **r1 也算进去了，实际 r1 早已挂 `auth_middleware`**——VULN-01/02，`api_security_vuln_fix_tests` 三条 401 用例是证据）。做法按审计原修法：**登记为设计决策 + 部署文档说明**，不改 `auth`。`docker/deploy/README.md` 新增「媒体下载的匿名读语义」小节，表格列全六类路径（r0/v1 匿名 · v3 匿名 · v3 `download_signed` HMAC · r1 必须 token · `/_matrix/client/v1/media` 必须 token）并写明"要关闭匿名读就得给 legacy router 挂 `auth_middleware`，且先按客户端版本分布裁决"。**判据**：`doc_credibility_guard_tests::legacy_media_anonymous_read_is_registered_and_matches_the_router` 四方绑定（部署文档小节存在且点名 r0/v1 + `auth_middleware` / r1 必须挂 / r0·v1 不得挂且必须 merge legacy router / `download_media_v1` 仍 `OptionalAuthenticatedUser`），用新 helper `fn_body` 按**函数体**切片，防止同文件里 r1 的 `auth_middleware` 让 r0 断言假通过；`doc_credibility_guard_tests` **16 passed**。**变异**：删 README 小节标题 ⇒ 红；给 `create_media_r0_router` 挂 `auth_middleware` ⇒ 红；去掉 r1 的 `auth_middleware` ⇒ 红（三条均实测，还原后 16 passed） |
| PERF-01 | `to_device_messages` 对普通设备无按龄清理（只有脱水设备路径有 `DELETE`），长期不活跃设备的积压永久累积 | **已修（W10）**。**语义裁决**：`claim_messages` 是 `WITH deleted AS (DELETE … RETURNING)`、`delete_messages_up_to` 按 `stream_id <= $3` 删 ⇒ **取走即删**，所以存活超窗的行只能是"设备从未回来取"的积压，不需要投递确认；代价显式接受——离线超窗设备丢积压（与 `DEVICE_LIST_STREAM_RETENTION_DAYS` 同等取舍），回来从 `/sync` 重拉。**落地**：`synapse-storage/src/pruning.rs` 的 `TO_DEVICE_MESSAGES_RETENTION_DAYS = 30` + `prune_old_to_device_messages`（复用 `PERF-06` 的 `ctid` 分批；`retention_days == 0` ⇒ `Ok(0)` 关闭，不是"删光"）、`RetentionConfig::to_device_retention_days`（默认 30）、`src/server/mod.rs` prune 循环第 11 步、`docker/config/homeserver.yaml` 显式写 30 并注明 0 为关闭；**不建 `created_ts` 索引**（选择性差，`ctid … LIMIT` 顺序扫描更划算）。**判据**：`prune_to_device_messages_respects_window_and_the_zero_day_off_switch`（真库；40 天前 2 条 + 1 天前 1 条 ⇒ 删 2 留 1 且留下 1 天前那条；`0` 天删 0 行且 3 行全在），`--lib pruning::` **17 passed**、`config::retention` 1 passed。**变异**：删零天 guard ⇒ 红（`left: 3, right: 0`）；`<` 改 `>` ⇒ 红（`left: 1, right: 2`），两次还原后均绿。`check_sqlx_dynamic_ratio.sh` 动态生产 +1（运行时 `sqlx::query()`，`SQLX_CACHE_ENTRIES` 不变），基线已同步并写明来源 |
| ARCH-05 | 7 个生产文件 >2000 行（`room/mod.rs` 2531、`membership/mod.rs` 2502、`refresh_token/mod.rs` 2478、`error.rs` 2442、`device/mod.rs` 2382、`config/mod.rs` 2324、`client.rs` 2086） | **已修（W11）**。**原判定错在"要证明拆分后行为不变"**：这 7 个文件超 2000 行的主因是**内联测试模块**（`error.rs` 生产段只到 1229 行，测试块 1251 行；`config/mod.rs` 1374 + 916；`room/mod.rs` 1532 + 967），把测试块外移**本身就是零行为变更**，模块路径仍是 `<父模块>::<name>`、`use super::*` 语义不变。**落地**：9 个内联测试模块外移到同级文件（`room/db_tests.rs`、`membership/{tests,db_tests}.rs`、`refresh_token/tests.rs`、`error/tests.rs`、`device/{tests,db_tests}.rs`、`config/tests.rs`、`client/tests.rs`），父文件只留 `#[cfg(test)] mod X;`（`#[allow(...)]` 留在声明上，lint 属性对模块内容同样生效）；拆后 7 个文件分别为 1557 / 1187 / 1258 / 1230 / 1373 / 1408 / 1448，**生产 `>2000` 行数 7 → 0**。**判据（可失败）**：`scripts/ci/file_size_baseline` 的 7 条逐条收紧（不是整表 `--update`）；给 `room/mod.rs` 追加 20 行 ⇒ 闸门报 `room/mod.rs: 1557 -> 1577`，删掉后该条目消失（两次实测）。编译：`cargo check` 覆盖 `synapse-common`/`synapse-federation`/`synapse-storage` 的 `--all-targets` 全绿零警告；测试：`error::tests` **78 passed**、`config::tests` **67 passed**、`room::db_tests` **44 passed**（真库）、`client::tests` **34 passed**、`membership::` **39**、`refresh_token::` **41**、`device::` **54**（后三条含真库 db 用例）。**连带**：外移出的 9 个测试文件里 7 个 >600 行按现状入册；并发现 `check_file_size_ratchet.py` 先前就在 HEAD 上红（67 条无关增长 + 2 个新增超限文件），登记为 **NEW-20**，未整表 `--update` |
| **CODE-11** | `#[allow(...)]` 存量 **157 处无 `// reason:`（94 文件）**，棘轮当时只防"新增无理由"，存量理由一直是空白 | **已修（W12，2026-10-26）**：棘轮现算 **159 site / 0 处无 `// reason:`（0 文件）**，基线 0/0（关闭前 157 处 / 94 文件）。**落地**：94 个文件插入 **129 条** `// reason:`（其中 28 个属性同时抑制 2–3 个 lint，故 129 个属性位覆盖 157 个 lint 计数），理由按 lint 类给出而不是模板字面量 —— `too_many_arguments` 分三种（依赖注入构造器 / 与 SQL bind 列序一一对应的存储方法 / 测试夹具逐列造行）、`unwrap_used+expect_used+panic` 全部落在 `#[cfg(test)]` 模块或 test-mocks（"夹具/断言失败即应 panic"）、`unused_async` 落在 axum handler（"签名约束，body 无 await 不等于能去 async"）、`type_complexity` 落在 `Arc<RwLock<…>>` 的 fake 状态（复合键 HashMap / Vec 队列）与多字段元组返回、`module_inception` 落在既有 `search/mod.rs` 与 `config/tests.rs` 布局。**顺带修掉棘轮的自相矛盾**：`main()` 原把**空基线**判 `exit 2`，而 0 处无理由正是它的目标态（禁止自己成功），改为只有**基线文件缺失**才 fail-closed，扫描器为空的保护（`files == 0 or not sites`）保留；`doc_credibility_guard_tests::clippy_allow_counts_in_the_audit_match_the_ratchet_baseline` 的 `assert!(files > 0)` 同步换成说明注释（0 文件是合法终态）。**判据（三条实测）**：① `--update` 后门禁输出 `159 site(s) in 828 file(s); 0 unjustified in 0 file(s) (baseline 0 in 0 file(s))` / `OK` / `exit 0`；② **变异 1**：删掉 `synapse-common/src/regex_cache.rs` 的一条 `// reason:` ⇒ `FAIL: 1 file(s) have unjustified clippy allow(s) not in the baseline` / `exit 1`，还原 ⇒ 绿；③ **变异 2**：临时移走 `scripts/ci/clippy_allow_baseline` ⇒ `FAIL: baseline … missing — regenerate with --update (fail-closed)` / `exit 2`，还原 ⇒ 绿。**零编译影响**：改动只有注释行（`git diff --numstat` = 94 files / +129 / −0），不触碰任何 `#[allow]` 的属性内容与代码；**行数棘轮**：其中 18 个文件恰好被这 1–3 行顶过各自 ceiling，已逐条上调到新值（其余 67 条既有超限与 2 个未入册文件一概不动，`grown` 计数保持 67 ⇒ 未把 NEW-20 做大）；**格式化棘轮**：HEAD 上本就是红的 9 处（ARCH-05 外移出的 `config/tests.rs` 与 `client/tests.rs` 首行空行、`test_mocks/event.rs` 的对齐组），本笔一并清到 0 —— `check_fmt_ratchet.sh` 报 `current=0 baseline=0`、`cargo fmt --all -- --check` 0 退出 |
| MAINT-01 | `synapse-common` 的 4 个测试基建模块（`test_database_guard` / `test_isolation` / `test_schema_guard` / `test_schema_orphans`）无条件编译，随每个生产二进制进入依赖图 | **已修（本提交）**：4 个模块改为 `#[cfg(any(test, feature = "test-utils"))]`。**为什么只能在测试侧打开**：依赖方的 `#[cfg(test)]` 对被依赖 crate 不可见，所以 `synapse-storage` / `synapse-e2ee` / `synapse-federation` / `synapse-services` / `synapse-web` 的**库内测试代码**看不到被关掉的模块 —— 只有把 `synapse-common/test-utils` 写进各自的 `[dev-dependencies]` 才成立；而 dev-dependency 的 feature 不并入非测试构建（resolver v2），生产依赖图因此保持干净。`synapse-test-utils` 是测试基建 crate 本身，走普通 `[dependencies]`。**判据**：`doc_credibility_guard_tests::test_infrastructure_is_feature_gated_and_never_ships_in_production` 四段断言（每个 `pub mod test_*;` 的紧邻上一行必须恰为 gate / 6 份消费者 manifest 的 `[dev-dependencies]` 必须含 `test-utils` 且 `[dependencies]` 必须不含 / `synapse-test-utils` 必须含 / 根 manifest 的 `synapse-test-utils` 必须 `optional` 且 `test-utils` feature 必须 `dep:synapse-test-utils`）；`cargo check --workspace --lib`（生产形态）与 `cargo check --workspace --all-targets --features test-utils`（规范测试形态）均 0 退出。**变异**：删掉 `test_isolation` 前的 gate ⇒ 红；去掉 `synapse-storage` dev 段的 `features = ["test-utils"]` ⇒ 红（两条均实测，还原后全绿） |
| **NEW-20** | `check_file_size_ratchet.py` **在 HEAD 上就是红的**：67 个已入册文件涨过各自 ceiling，另有 2 个新增 >600 行文件未入册（`media/tests.rs` 646、`url_preview.rs` 607） | **已关闭（W13，2026-10-27）。处理方式由人拍板为「整表 `--update` 一次性批准」**：不逐条回溯、不拆文件，67 条增长与 2 个新增文件**全部入册**，基线 220 → **222** 条。**归因备查**（说明这次批准不是盲批）：以 `6fa889a45`（2026-10-20 上一次全表重设）为钉版，用 `git log 6fa889a45..HEAD --numstat -- <file>` 对 67 条**逐文件**回溯，合计 **+4201 行**，全部落在 **33 个已提交批次**里、**零条无人认领**；贡献最大的六批是 `157a911d0` 池化隔离 +868、`1ced60cd5` RustCrypto 升级 +357、`3cf5c006a` PERF-06/13/14 +346、`5f4a35d5e` 跨进程 schema 复用 +323、`1c8e706a6` B-19~B-21 +316、`575a2d5b8` push rules 排序锚点 +314；同期另有 **19 个文件缩小 261 行**。② **两个新增文件入册，不拆**：`synapse-services/src/url_preview.rs` **607**、`synapse-services/src/media/tests.rs` **646** 各自成为 grandfathered 条目（自此合法，且**只许降**）。③ **重设只改数字**：67 条上调 + 2 条新增、19 条**下调**（−261），不是单向放宽；门禁输出 `825 files scanned, 222 over 600 (baseline 222)` / `OK` / `exit 0`。**判据（两条变异实测，还原后均绿）**：① 给 `synapse-services/src/admin_user_service.rs` 追加 1 行 ⇒ `FAIL: 1 grandfathered file(s) grew past their ceiling: … 965 -> 966`；② 新建 601 行的 `synapse-services/src/tmp_new_offender.rs` ⇒ `FAIL: 1 file(s) exceed 600 lines and are not grandfathered` ⇒ 闸门对"下一条新增长"仍然有效。**代价写在这里**：基线里 67 条新 ceiling 等于"承认这 6 天的增长"，2 个新增文件 607 / 646 自此合法；`--update` 只做这一次，之后仍只许降。此前试过的「归因 + 拆分」版本（`848a736ed`）已按拍板撤回。**未做的事**：ARCH-04（`events` 分区）仍等真实数据量，CODE-10（当时 826 处静默忽略）仍是登记项且不设配额 |
| B12 | dry-run 直接完成 redaction job，关闭 dry-run 后到期消息永不焚毁 | `d5546ba51`：dry-run 落 `dry_run` 状态、认领前 `requeue_dry_run_redaction_jobs` 补排；用例 `dry_run_defers_job_without_redacting` / `disabling_dry_run_requeues_and_redacts_deferred_jobs`。详见 §0.5 |
| B13 | 联邦回执不调度焚毁，跨服已读不触发 | `d5546ba51`：`handle_receipt_edu` 成功分支调 `schedule_burn_on_read`，仅 `m.read` / `m.read.private`。详见 §0.5 |
| B14 | `burn_events` / `burn_redaction_jobs` 无保留清理 | `d5546ba51`：30 天分批 purge（`purge_burn_events` / `purge_redaction_jobs`），sweep 每轮执行；`purge_history_uses_the_retention_windows_as_cutoffs`。详见 §0.5 |
| B15 | 房间失格后客户端 403，服务端仍焚毁 | `d5546ba51`：执行前 `burn_room_still_eligible` 复核，失格置 `cancelled`；`ineligible_room_cancels_redaction_job_without_redacting`。详见 §0.5 |
| B16 | burn 指标缺媒体清理 / job 深度 / stale 回收 / dry-run 暂缓 | `d5546ba51`：新增 4 类指标与每轮 `redaction_job_stats` gauge。详见 §0.5 |
| B17 | 常量硬编码；stale 回收不累加 `retry_count`，崩溃可无限重试 | `d5546ba51`：常量提取到 `burn_after_read_service`；`reclaim_stale_redaction_jobs` 改 `retry_count = retry_count + 1`，达上限转 `failed`。详见 §0.5 |
