#!/usr/bin/env python3
"""Generate docs/synapse-rust/ROUTE_CONTRACT.md from the extracted route surface + manifest coverage.

Source of truth for the route surface: artifacts/registered_routes.json (produced by
extract_registered.py from the real .route()/.nest() registrations in synapse-web/src/routes/**).

The generated doc embeds a volatile "自动生成于 <date>" line; CI drift gate
(scripts/contract/check_route_contract.sh) normalizes that line away before diffing, so the
gate only fails on *structural* drift, not on the timestamp.

Human-maintained content under "## 附录" (e.g. 附录 A) is preserved across regeneration so it
is never overwritten by the auto-generated body.
"""

import glob
import json
import os
import re
import subprocess
import sys

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ROOT = os.environ.get("SYNAPSE_RUST_ROOT") or os.path.dirname(
    os.path.dirname(SCRIPT_DIR)
)

# `ledger_annotations.txt` is the single declaration of "by-design unsupported"
# routes (see `check_unsupported_endpoints.py`, which keeps it in step with the
# handler sources). Importing the loader keeps this doc from growing a second,
# drifting copy of the list.
sys.path.insert(0, SCRIPT_DIR)
from extract_registered import load_ledger_annotations
from route_metrics import compute as compute_route_metrics


def _generated_stamp() -> str:
    """生成时间戳用 **HEAD 的提交日期**，不用 `date.today()`。

    为什么：这份文档是**代码的派生**，与"今天几号"无关。用当天日期时，任何跨午夜跑过
    生成器的 checkout 都会多出一行只差日期的 diff ⇒ 文件变脏 ⇒ preflight 判定
    "本次改动了契约链" ⇒ **整个契约 gate 被 SKIP**（等于链路根本没被校验）。
    丢弃那行没用：下次生成又出现。`check_route_contract.sh:136` 的归一化只保证
    "gate 不会因日期变红"，挡不住上游这个 SKIP。

    改用 HEAD 日期后，同一个 commit 永远生成同一份文档，diff 只在结构真的变化时出现。
    非 git 检出（从 tarball 构建）回落成 `unknown`，不假装知道日期。
    """
    try:
        out = subprocess.run(
            ["git", "log", "-1", "--format=%cs"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=True,
            timeout=5,
        )
    except (OSError, subprocess.SubprocessError):
        return "unknown"
    return out.stdout.strip() or "unknown"


with open(f"{ROOT}/artifacts/registered_routes.json") as _reg_f:
    reg_raw = json.load(_reg_f)
reg = reg_raw["modules"]
non_ns = reg_raw.get("non_namespace_routes", [])
OUT = f"{ROOT}/docs/synapse-rust/ROUTE_CONTRACT.md"

# ---- derived-table coverage -------------------------------------------------
# B2-2 deleted every hand-copied `*_route_manifest()` helper: the route table in
# `derived_routes.rs` is now the single source of route metadata, generated from
# the same `.route(...)` surface this doc is generated from. "Coverage" therefore
# no longer means "a human wrote a manifest" — it means "this module's routes
# made it into the derived table", which is checked here so a generator change
# that silently drops a module still shows up as ⚠️ in the contract doc.
re_derived_label = re.compile(
    r"RouteEntry::new\(\s*axum::http::Method::[A-Z]+,\s*\"[^\"]*\",\s*\"([^\"]+)\",?\s*\)"
)
DERIVED = f"{ROOT}/synapse-web/src/routes/derived_routes.rs"
# The rows are emitted into `include!`d per-profile files
# (`gen_derived_routes.py` `emit_data_per_profile`), so the labels live there.
# The table is SPLIT BY PROFILE (`_always` / `_worker` / `_oidc`); an earlier
# version of this scan hard-coded the pre-split single file
# `derived_route_table.inc.rs`, which no longer exists — that made
# `derived_labels` empty, so every module rendered as "⚠️派生表缺" and this gate
# was permanently red. Glob the whole family so the split cannot silently
# empty the label set again.
_derived_table_glob = sorted(
    glob.glob(f"{ROOT}/synapse-web/src/routes/derived_route_table*.inc.rs")
)
derived_labels = set()
for _derived_path in (DERIVED, *_derived_table_glob):
    if os.path.exists(_derived_path):
        with open(_derived_path) as _f:
            derived_labels |= set(re_derived_label.findall(_f.read()))
if not derived_labels:
    raise SystemExit(
        "gen_contract_doc: no derived route labels found — the derived-route table "
        f"layout changed again (looked for {_derived_table_glob or 'derived_route_table*.inc.rs'}). "
        "Refusing to emit a contract doc where every module reads '派生表缺'."
    )

# ---- per-profile registration gate -------------------------------------------
# The derived table is split by the LOWEST `RouteProfile` at which a row goes
# live (`_always` rank 0 < `_worker` 1 < `_oidc` 2), and `derived_route_manifest`
# keeps a row only while `rank <= profile_rank(flags)`. A route that appears ONLY
# in a non-`always` file is therefore *not registered at all* in a default build:
# it is absent from `RouteLedger` and the integration PATCH probe never sees it,
# so a caller that builds the URL from the module list further down gets a 404,
# not a 405. The flattened module list cannot express that — hence this scan.
#
# It reads the same generated `.inc.rs` artifacts as the coverage check above, so
# the annotation cannot drift from the real registration gate: adding or removing
# a profile guard changes these files. The row-count reconciliation below turns a
# layout change into a hard failure instead of silently un-annotating every row.
_ROW_RE = re.compile(
    r'RouteEntry::new\(\s*axum::http::Method::([A-Z]+),\s*"([^"]*)"', re.DOTALL
)
profile_rows = {}  # profile name -> [(method, path)]
for _profile in ("always", "worker", "oidc"):
    _p_file = f"{ROOT}/synapse-web/src/routes/derived_route_table_{_profile}.inc.rs"
    if not os.path.exists(_p_file):
        continue
    with open(_p_file) as _f:
        _p_txt = _f.read()
    _rows = _ROW_RE.findall(_p_txt)
    # Every emitted row is exactly one `RouteEntry::new(`; a mismatch means the
    # emission layout moved and this scan is now under-reporting.
    _ctors = _p_txt.count("RouteEntry::new(")
    if len(_rows) != _ctors:
        raise SystemExit(
            f"gen_contract_doc: parsed {len(_rows)} of {_ctors} `RouteEntry::new(` rows in "
            f"{os.path.basename(_p_file)} — the row emission layout changed; refusing to "
            "emit a doc whose per-route profile annotation would be silently stale."
        )
    profile_rows[_profile] = _rows

if len(profile_rows) < 3:
    raise SystemExit(
        "gen_contract_doc: found only "
        f"{sorted(profile_rows)} of the per-profile route tables "
        "(expected derived_route_table_{always,worker,oidc}.inc.rs); refusing to emit a "
        "doc that annotates nothing as profile-gated."
    )

# (method, path) -> profiles registering it. A missing key means the route is not
# in the derived table at all (the self-check below pins that count at 0).
profiles_of = {}
for _profile, _rows in profile_rows.items():
    for _m, _p in _rows:
        profiles_of.setdefault((_m, _p), set()).add(_profile)


def gated_profiles(meth, path):
    """Profiles whose registration is the ONLY one this route ever gets.

    Empty when the route is live in a `default` build — which includes a row a
    higher profile re-registers under a different `registered_by` (the two
    `/.well-known` OIDC twins): an override at a higher rank is not a gate; see
    `twin_profiles` for that case.
    """
    profs = profiles_of.get((meth, path), set())
    return [] if "always" in profs else sorted(profs)


def twin_profiles(meth, path):
    """Higher profiles re-registering a route that `always` already serves."""
    profs = profiles_of.get((meth, path), set())
    return sorted(profs - {"always"}) if "always" in profs else []


# Rows that no `default` build registers, grouped by the profile that adds them.
GATED_BY_PROFILE = {
    _profile: [
        (meth, path)
        for meth, path in profile_rows[_profile]
        if "always" not in profiles_of[(meth, path)]
    ]
    for _profile in ("worker", "oidc")
}
gated_only = sorted(
    (meth, path, gated_profiles(meth, path))
    for (meth, path), profs in profiles_of.items()
    if profs and "always" not in profs
)


def derived_candidates(mod):
    """Plausible `registered_by` labels for an extractor module path."""
    parts = mod[:-3].split("/") if mod.endswith(".rs") else mod.split("/")
    stem = parts[-1]
    cands = [stem]
    if len(parts) > 1:
        top = parts[0]
        cands.append(top)
        if top == "admin":
            cands.append(f"admin::{stem}")
            if stem == "mod":
                cands += [l for l in derived_labels if l.startswith("admin::")]
        if stem == "mod":
            cands.insert(0, top if len(parts) == 2 else parts[-2])
    elif stem == "assembly":
        cands += [l for l in derived_labels if l.startswith("assembly::")]
    return cands


def derived_covered(mod):
    return any(c in derived_labels for c in derived_candidates(mod))


CAT = {
    "federation": "联邦 (Federation)",
    "admin": "管理 (Admin)",
    "e2ee": "端到端加密 (E2EE)",
    "media": "媒体 (Media)",
    "sync": "同步 (Sync)",
    "sliding_sync": "滑动同步 (Sliding Sync)",
    "room": "房间 (Room)",
    "account": "账户 (Account)",
    "device": "设备 (Device)",
    "push": "推送 (Push)",
    "space": "空间 (Space)",
    "presence": "在线状态 (Presence)",
    "oidc": "OIDC",
    "voip": "通话 (VoIP)",
    "key_backup": "密钥备份 (Key Backup)",
    "key_rotation": "密钥轮转",
    "app_service": "应用服务 (AppService)",
    "search": "搜索 (Search)",
    "thirdparty": "第三方 (Third-party)",
    "dm": "私聊 (DM)",
    "friend": "好友 (Friends)",
    "widget": "小组件 (Widget)",
    "voice": "语音 (Voice)",
    "verification": "验证 (Verification)",
    "sticky": "粘性事件",
    "tags": "标签 (Tags)",
    "typing": "输入状态 (Typing)",
    "receipts": "回执 (Receipts)",
    "reactions": "反应 (Reactions)",
    "relations": "关联 (Relations)",
    "threads": "话题 (Threads)",
    "burn_after_read": "阅后即焚",
    "msc4108": "MSC4108",
    "rendezvous": "Rendezvous",
    "saml": "SAML",
    "cas": "CAS",
    "openclaw": "OpenClaw",
    "worker": "Worker",
    "push_notification": "推送通知",
    "ai_connection": "AI 连接",
    "ledger_export": "Ledger 导出",
    "delayed_events": "延迟事件",
    "ephemeral": "临时事件",
    "room_summary": "房间摘要",
    "moderation": "审核 (Moderation)",
    "feature_flags": "特性开关",
    "external_service": "外部服务",
    "guest": "访客 (Guest)",
    "captcha": "验证码 (Captcha)",
    "telemetry": "遥测 (Telemetry)",
    "account_compat": "账户兼容",
    "auth_compat": "认证兼容",
    "directory": "目录 (Directory)",
    "context": "上下文",
    "module": "模块",
    "assembly": "装配 (Assembly)",
    "background_update": "后台更新",
    "room_access": "房间访问",
    "pinned": "置顶",
    "event_report": "事件举报",
    "invite_blocklist": "邀请黑名单",
    "sticky_event": "粘性事件",
}


def category(mod):
    base = os.path.basename(mod).replace(".rs", "")
    # 优先按 basename 精确匹配（避免 friend_room.rs 被 'room' 子串误归到「房间」）
    for k, v in CAT.items():
        if base == k or base.startswith((k + "_", k + ".")):
            return v
    for k, v in CAT.items():
        if k in mod:
            return v
    return "其他 (Other)"


# group by category
bycat = {}
for mod, routes in reg.items():
    if not routes:
        continue
    c = category(mod)
    bycat.setdefault(c, []).append((mod, routes))

total = sum(len(v) for v in reg.values())
lines = []
lines.append("# synapse-rust 路由契约（Route Contract）")
lines.append("")
lines.append(
    f"> 自动生成于 {_generated_stamp()}，源 = `synapse-web/src/routes/**` 真实 `.route()` 注册面 + `derived_routes.rs`（含按 profile 拆分的 `derived_route_table_{{always,worker,oidc}}.inc.rs`）派生覆盖。"
)
lines.append(">")
lines.append(
    "> 本文件是后端 HTTP 契约的**事实来源之一**（机器侧权威为 `derived_routes.rs` 生成的 `RouteLedger`，"
    "启动时校验、集成测试 PATCH 探测）。人工文档（INDEX.md / API_COVERAGE_REPORT.md）须与之保持一致。"
)
lines.append(">")
lines.append(
    "> ⚠️ MSC 编号在本仓的**实际语义**以 [`MSC_SEMANTICS.md`](MSC_SEMANTICS.md) 为唯一真相源；"
    "若干编号（4155 / 4204 / 3967）被借用承载了与官方提案不同的功能，按编号推断语义前请先查表。"
)
lines.append("")
lines.append("## 总览")
lines.append("")
# 三口径必须由 `route_metrics.py` 这一份实现产出：这里如果手写数字（或只写一个口径），
# 重新生成就会悄悄把手写的另外两个口径抹掉，而 `route_metrics.py --check` 又会判红 ——
# 历史上 979 / 779 / 760 各说各话就是这么来的。
lines.append(
    "> **路由三口径**（互不可加、不可互换）的唯一计算实现是 `scripts/contract/route_metrics.py --json`，"
)
lines.append(
    "> 数据源为本目录的 `ROUTE_HANDLERS.json`；`route_metrics.py --check` 会拿本节三个数字与 sidecar 对账，"
)
lines.append(
    "> 任何一处手改或漂移都判红。引用「路由数量」时必须写明口径，三个数字不可互相替代。"
)
lines.append("")

_metrics = compute_route_metrics()
for _label, _definition, _key in (
    (
        "注册路由条目",
        "唯一 `(method, absolute_path)`，经 `.nest()` 前缀解析后去重",
        "registered_entries",
    ),
    ("唯一路径", "去掉方法后的唯一 `absolute_path`", "unique_paths"),
    (
        "逻辑端点",
        "唯一路径再折叠 `v1`/`v3`/`r0`/`unstable/<seg>` → `vX`",
        "logical_endpoints",
    ),
):
    _c = _metrics["calibers"][_key]
    lines.append(f"- **{_label}**（{_definition}）：**{_c['total']}**")
    lines.append(
        f"  · `/_matrix/client` {_c['client']} · `/_synapse/admin` {_c['admin']}"
        f" · 其他命名空间 {_c['other']}"
    )
lines.append(
    f"- 含路由注册的模块文件：**{sum(1 for v in reg.values() if v)}**"
    "（生成器口径；sidecar 口径 113/74/51 的差异见附录 B）"
)
lines.append(
    f"- `derived_routes.rs` 中的 `registered_by` 标签：**{len(derived_labels)}**"
)
# Deliberately NOT worded as "<n> 条注册路由": `doc_credibility_guard_tests.rs`
# scans this file for that phrase to learn the authoritative total, and this line
# is a different quantity (the profile-gated subset, already counted above).
lines.append(
    f"- 非默认 profile 门控的路由（`default` 构建不注册）：**{len(gated_only)}**"
    f"（worker **{len(GATED_BY_PROFILE['worker'])}** · oidc **{len(GATED_BY_PROFILE['oidc'])}**，"
    "明细见「运行时 Profile 门控」）"
)
lines.append(
    f"- 已被派生表覆盖的模块：**{sum(1 for m, v in reg.items() if v and derived_covered(m))}**"
)
lines.append("")
lines.append(
    "> **路径为何是绝对的**：本清单由 `extract_registered.py` 从真实 router 构造解析得到，"
)
lines.append('> 已递归应用 `.nest("/prefix", ..)` 的前缀。')
lines.append(
    "> 因此每一条都是客户端可直接拼接的 serve 路径，而不是子 router 内的相对字面量。"
)
lines.append("")
lines.append("## 生成期自校验（不是自证）")
lines.append("")
lines.append("提取器在生成时对两份事实来源做对账，任一项不达标即报错：")
lines.append("")
lines.append("| 对照源 | 含义 | 结果 |")
lines.append("|---|---|---|")
lines.append(
    "| `synapse-web/src/routes/derived_routes.rs` 派生表 | 由同一份 `.route()` 注册面机器生成，启动时按 `ProfileFlags` 过滤 | **本清单有而派生表缺 = 0** |"
)
lines.append(
    "| `tests/unit/fixtures/ledger_export/*.json` | 由真实 Rust 装配（`synapse_ledger_export`）导出、golden 测试守护 | **ledger 有而本清单缺 = 0** |"
)
lines.append("")
lines.append("第二条尤其关键：它保证本清单**不会漏掉任何一个真实对外服务的路由**。")
lines.append(
    "反向差额（本清单多于 ledger）来自源码扫描会看到、而默认 feature 构建不注册的路由"
)
lines.append("（SAML / CAS / Voice / ExternalServices 等 gated 模块）。")
lines.append("")
lines.append("## 运行时 Profile 门控（默认构建不注册的路由）")
lines.append("")
lines.append(
    "派生表按 `RouteProfile` **单调**分档：`always`（rank 0）⊂ `worker`（rank 1）⊂ `oidc`（rank 2）；"
    "`derived_route_manifest()` 仅在 `rank <= profile_rank(flags)` 时保留该行，`flags` 由运行时配置"
    "（`worker.enabled` / `oidc.enabled`）给出。"
)
lines.append("")
lines.append(
    "**下表的路由只有在对应 profile 打开时才注册**：默认构建里它们不在 `RouteLedger` 中，"
    "集成测试的 405 探测也不覆盖，照本文档拼接 URL 只会拿到 404 而不是 405；"
    "下游客户端的端点生成器若照单全收，会生成一批默认部署必然打不通的调用。"
    "名单由 `derived_route_table_{worker,oidc}.inc.rs` **机器反解**（不是手抄），随生成器一起更新；"
    "若提取布局变化导致反解失效，生成器直接报错而不产出缺标注的文档。"
)
lines.append("")
for _prof, _need in (
    ("worker", "`worker.enabled = true`"),
    ("oidc", "`oidc.enabled = true`"),
):
    _gated_rows = GATED_BY_PROFILE[_prof]
    lines.append(f"### 仅 `{_prof}` profile（{len(_gated_rows)} 条，需 {_need}）")
    lines.append("")
    if _gated_rows:
        lines.append("| Method | Path |")
        lines.append("|---|---|")
        for _m, _p in _gated_rows:
            lines.append(f"| `{_m}` | `{_p}` |")
    else:
        lines.append("_（无）_")
    lines.append("")
_twins = sorted(
    (meth, path, twin_profiles(meth, path))
    for (meth, path), profs in profiles_of.items()
    if "always" in profs and len(profs) > 1
)
lines.append("**逐模块清单里的两种标注**（都从派生表反解，不是人工维护）：")
lines.append("")
lines.append(
    "- 〔仅 `X` profile〕 —— 该路由**只**在 profile `X` 下注册，默认构建里不存在（即上表成员）；"
)
# ⚠️ 这两个数必须**算**出来。此处曾硬编码 "1168 行去重为 1166 条"，于是路由面每增删
# 一次，同一篇文档的总览（动态计算）与这句话（写死）就互相矛盾 —— 实测 2026-09-25
# 它已比真实值多 1。`RouteEntry::new(` 的解析在文件头已做过 `len(_rows) == _ctors`
# 的自检，故直接按行数求和即可。
_derived_row_total = sum(len(_rows) for _rows in profile_rows.values())
lines.append(
    "- 〔`always` / `X` 双档注册〕 —— 同一 `(method, path)` 在 `always` 与 `X` 两档都注册，"
    "但两档的 `registered_by` 不同（默认档走回退实现，`X` 档走完整实现）。默认档可用，"
    f"**不**计入上表；这类孪生行正是派生表 {_derived_row_total} 行去重为 {len(profiles_of)} 条的来源。"
)
lines.append("")
if _twins:
    lines.append(f"当前共 **{len(_twins)}** 条双档注册：")
    lines.append("")
    lines.append("| Method | Path | 额外档位 |")
    lines.append("|---|---|---|")
    for _m, _p, _tw in _twins:
        _names = " / ".join("`" + _t + "`" for _t in _tw)
        lines.append(f"| `{_m}` | `{_p}` | {_names} |")
    lines.append("")
else:
    lines.append("当前没有双档注册的孪生行。")
    lines.append("")
lines.append("## 前缀之外 / 未装配的注册")
lines.append("")
lines.append(
    "以下注册不属于 `/_matrix/`、`/_synapse/`、`/.well-known/` 任一命名空间。B5-4 之后，"
    "此表只剩**有意为之的根级协议与探活端点**：孤儿 router（定义了却从未 merge 进任何路由树）已全部清除，"
    "因此这里出现任何新成员都必须先回答「是有意新增的根级端点，还是又一个没人装配的 router」。"
)
lines.append("")
if non_ns:
    lines.append("| 模块 | Method | Path |")
    lines.append("|---|---|---|")
    for mod, meth, path in non_ns:
        lines.append(f"| `{mod}` | `{meth}` | `{path}` |")
else:
    lines.append("_（无）_")
lines.append("")
lines.append("## 契约覆盖（派生表一致性）")
lines.append("")
lines.append(
    "`RouteLedger` 在启动时校验派生表内 `(method,path)` 不重复，集成测试 `api_route_ledger_tests.rs` 对每个声明做 PATCH 探测（断言 405）。"
)
lines.append(
    "B2-2 已删除全部 ~120 个手抄 `*_route_manifest()` 助手：路由元数据只剩 `derived_routes.rs` 一个来源，"
    "因此「模块是否声明了 manifest」不再是覆盖度指标，取而代之的是「该模块的路由是否进入派生表」。"
)
lines.append("**已知缺口 / 漂移**：")
lines.append("")
lines.append(
    "- 无未装配的孤儿路由。`synapse-web/src/routes/threepid.rs` 曾定义 `create_threepid_router()`（裸 `/requestToken`、`/submitToken`，**从未** merge 进任何路由树且路径非 Matrix 规范形状）—— B5-4 已删除该模块：真实 3PID 端点在 `account_compat.rs`（`/account/3pid/...`，已在 `assembly.rs` 装配），被删代码自引入起即无调用方，纯属死代码。"
)
# ⚠️ 这几个数必须**算**出来。此处曾硬编码 "14 条（3 条探活 + 11 条 CAS）"，而
# 守卫 `check_non_namespace_bucket` 的 `expected` 集合与实际表格都只有 8 条
# （3 探活 + 5 CAS）—— 与 L367 那处同类漂移：桶成员一变，动态渲染的表格（用
# `non_ns`）与写死的这句话就互相矛盾。改为直接从 `non_ns` 计算。
_LIVENESS_PATHS = ("/", "/health", "/_health")
_root_liveness = sum(1 for _mod, _meth, _p in non_ns if _p in _LIVENESS_PATHS)
_root_cas = len(non_ns) - _root_liveness
lines.append(
    "  **机器证据**：`test_extract_registered.py::check_non_namespace_bucket` 现在把「前缀之外」桶**精确**钉死为 "
    f"{len(non_ns)} 条有意根级注册（{_root_liveness} 条探活 + {_root_cas} 条 CAS 根协议端点）。"
    "该桶出现任何新成员——无论是死灰复燃的未装配 router 还是新增非 Matrix 根端点——都会让守卫转红并要求显式裁定。"
)
lines.append(
    "- `space/children_hierarchy.rs`、`space/lifecycle_query.rs`、`space/membership_state.rs`、`space/summary.rs`："
    "路由在派生表中统一归入 `space` 标签（已覆盖）。"
)
lines.append("")
lines.append("## 有意不实现的端点（by-design unsupported）")
lines.append("")
_UNSUPPORTED = sorted(
    (method, path)
    for (method, path), ann in load_ledger_annotations().items()
    if ann.get("unsupported")
)
# 每条 by-design 未实现端点的恒定响应与裁定依据：让读者一眼区分
# "有意不支持" 与 "漏实现的缺陷"。集合必须与登记表完全一致，新增/删除
# 端点却没写依据时生成直接失败，避免文档悄悄缺列。
_UNSUPPORTED_META = {
    ("GET", "/_matrix/client/v3/rooms/{room_id}/keys/distribution"): (
        "`403 M_FORBIDDEN`",
        "服务端内部簿记，客户端无合法调用用途（RD-19）",
    ),
    ("GET", "/_matrix/client/v3/thirdparty/location"): (
        "`404 M_NOT_FOUND`",
        "本机未配置第三方身份桥（location），保留路由以区分「无桥」与未知路径（RD-15）",
    ),
    ("GET", "/_matrix/client/v3/thirdparty/location/{protocol}"): (
        "`404 M_NOT_FOUND`",
        "本机未配置第三方身份桥（location），保留路由以区分「无桥」与未知路径（RD-15）",
    ),
    ("GET", "/_matrix/client/v3/thirdparty/user"): (
        "`404 M_NOT_FOUND`",
        "本机未配置第三方身份桥（user），保留路由以区分「无桥」与未知路径（RD-15）",
    ),
    ("GET", "/_matrix/client/v3/thirdparty/user/{protocol}"): (
        "`404 M_NOT_FOUND`",
        "本机未配置第三方身份桥（user），保留路由以区分「无桥」与未知路径（RD-15）",
    ),
    ("POST", "/_matrix/client/v3/keys/backup/secure/{backup_id}/verify"): (
        "`410`（`M_NOT_FOUND`）",
        "服务端不再持有备份密钥，无法校验 passphrase；由客户端本地校验",
    ),
    (
        "POST",
        "/_matrix/client/unstable/io.element.msc4195/rtc/livekit/delegate_delayed_leave",
    ): (
        "`400 M_INVALID_PARAM`",
        "无本机 LiveKit SFU；与上游 `no_local_sfu_error()` 逐字对齐，unstable 别名（MSC4195/RD-17）",
    ),
    ("POST", "/_matrix/client/v1/rtc/livekit/delegate_delayed_leave"): (
        "`400 M_INVALID_PARAM`",
        "无本机 LiveKit SFU；与上游 `no_local_sfu_error()` 逐字对齐，stable 别名（MSC4195/RD-17）",
    ),
    (
        "POST",
        "/_matrix/federation/unstable/io.element.msc4195/rtc/livekit/get_token",
    ): (
        "`400 M_INVALID_PARAM`",
        "无本机 LiveKit SFU；与上游 `no_local_sfu_error()` 逐字对齐，联邦 unstable 别名（MSC4195/RD-17）",
    ),
    ("POST", "/_matrix/federation/v1/rtc/livekit/get_token"): (
        "`400 M_INVALID_PARAM`",
        "无本机 LiveKit SFU；与上游 `no_local_sfu_error()` 逐字对齐，联邦 stable 别名（MSC4195/RD-17）",
    ),
    ("POST", "/_matrix/vendor/v1/voice/{media_id}/convert"): (
        "`404 M_UNRECOGNIZED`",
        "MSC3245 明确编码在客户端完成；服务端不提供语音处理（`server_side_processing=false`，ARCH-03）",
    ),
    ("POST", "/_matrix/vendor/v1/voice/{media_id}/optimize"): (
        "`404 M_UNRECOGNIZED`",
        "MSC3245 明确优化在客户端完成；服务端不提供语音处理（`server_side_processing=false`，ARCH-03）",
    ),
    ("POST", "/_matrix/vendor/v1/voice/{media_id}/transcription"): (
        "`404 M_UNRECOGNIZED`",
        "MSC3245 明确转写在客户端完成；服务端不提供语音处理（`server_side_processing=false`，ARCH-03）",
    ),
    ("GET", "/_matrix/vendor/v1/rooms/{room_id}/keys/{event_id}"): (
        "`404 M_UNRECOGNIZED`",
        "无事件密钥存储；先校验房间可见性再恒定拒绝，避免旧 200 空列表误导（C-1/BE-02）",
    ),
    ("PUT", "/_matrix/vendor/v1/rooms/{room_id}/report/{event_id}/score"): (
        "`403 M_FORBIDDEN`",
        "举报评分不由客户端 API 修改；恒定拒绝并记录被拒请求（RD-18）",
    ),
}
_missing_meta = sorted(set(_UNSUPPORTED) - set(_UNSUPPORTED_META))
_extra_meta = sorted(set(_UNSUPPORTED_META) - set(_UNSUPPORTED))
if _missing_meta or _extra_meta:
    raise SystemExit(
        "by-design 未实现端点缺少/多余元数据："
        f"missing={_missing_meta} extra={_extra_meta}"
    )
lines.append(
    "以下端点**已注册且可达**，但规范描述的行为被有意不实现：handler 恒定返回同一个错误码，"
    "而不是给出一个可能被误当成真实结果的占位 200。登记表是 "
    "`scripts/contract/ledger_annotations.txt` 的 `unsupported=true`，"
    "守卫 `check_unsupported_endpoints.py` 把它与 handler 源码**双向**比对"
    "（漏登记 / 陈旧登记都转红），因此这张表不会悄悄漂移。"
)
lines.append("")
if _UNSUPPORTED:
    lines.append(f"当前共 **{len(_UNSUPPORTED)}** 条：")
    lines.append("")
    lines.append("| Method | Path | 恒定响应 | 依据 / 不实现原因 |")
    lines.append("|---|---|---|---|")
    for _meth, _path in _UNSUPPORTED:
        _resp, _basis = _UNSUPPORTED_META[(_meth, _path)]
        lines.append(f"| `{_meth}` | `{_path}` | {_resp} | {_basis} |")
else:
    lines.append("_（无）_")
lines.append("")
lines.append("## 模块级路由清单（逐模块）")
lines.append("")
for c in sorted(bycat):
    mods = sorted(bycat[c], key=lambda x: (-len(x[1]), x[0]))
    cat_total = sum(len(r) for _, r in mods)
    lines.append(f"### {c} （{cat_total} 条）")
    lines.append("")
    for mod, routes in mods:
        has = "✅派生表" if derived_covered(mod) else "⚠️派生表缺"
        # Per-route profile gate, so the badge and the bullets cannot disagree:
        # the badge counts the bullets that carry the 〔仅 … profile〕 marker.
        _marked = [
            (meth, path, gated_profiles(meth, path), twin_profiles(meth, path))
            for meth, path in routes
        ]
        _n_gated = sum(1 for _, _, _gp, _tw in _marked if _gp)
        if _n_gated:
            _gated_names = " / ".join(
                sorted({p for _, _, _gp, _tw in _marked for p in _gp})
            )
            has += f"（{_n_gated} 条仅 `{_gated_names}` profile）"
        lines.append(f"#### `{mod}` — {len(routes)} 条 {has}")
        lines.append("")
        for meth, path, _gp, _tw in _marked:
            _mark = ""
            if _gp:
                _mark = (
                    " 〔仅 " + " / ".join("`" + _p + "`" for _p in _gp) + " profile〕"
                )
            elif _tw:
                _mark = (
                    " 〔`always` / "
                    + " / ".join("`" + _p + "`" for _p in _tw)
                    + " 双档注册〕"
                )
            lines.append(f"- `{meth}` `{path}`{_mark}")
        lines.append("")
lines.append("---")
lines.append(
    "> 本文件由 `scripts/contract/extract_registered.py` + `gen_contract_doc.py` 生成。路由面随代码变化，请定期重新生成（或运行 `make route-contract-check` / CI `route-contract-gate` 门禁）。"
)

# 保留旧文件 `## 附录` 之后的人工维护内容（如「附录 A」），防止重新生成覆盖
manual_tail = ""
try:
    with open(OUT) as _f:
        _old = _f.read()
    if "## 附录" in _old:
        manual_tail = _old[_old.index("## 附录") :].rstrip()
except FileNotFoundError:
    pass

content = "\n".join(lines)
if manual_tail:
    content += "\n---\n" + manual_tail + "\n"

with open(OUT, "w") as f:
    f.write(content)
print(
    f"wrote {OUT}: {total} routes, {len(bycat)} categories"
    + (" (appendix preserved)" if manual_tail else "")
)
