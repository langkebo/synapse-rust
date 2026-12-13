#!/usr/bin/env python3
"""房间读取前置检查的收敛棘轮：手写的 `room_exists` + `ensure_room_*_access` 只许减少。

背景
----
房间读取原先在 36 处 / 7 个文件里各自手抄同一段三步：

    validate_room_id(room_id)?;                 // 400 M_INVALID_PARAM
    if !room_exists(room_id).await? { … }       // 404 M_NOT_FOUND
    ensure_room_view_access(ctx, auth_user, room_id).await?  // 403 M_FORBIDDEN

顺序就是策略：房间不存在时必须先答 404（**哪怕调用者不是成员**），否则
`/rooms/!gone:server/xxx` 回 403，等于告诉客户端"这个房间存在"。这段判断散在
36 个 handler 里时，改一处文案、挪一次判断都不留痕迹 —— 2026-12 的收敛把它压成
`routes::room_access::require_room_view` 一个函数，本门禁守住"不再长回去"。

判据
----
1. `SAME_FN_BOTH`：**同一个函数体**里同时出现 `room_exists(` 与
   `ensure_room_view_access(` 的函数个数。当前合法值 0 —— 三步已全部收进
   `require_room_view`。任何新增都是在手抄那三步。
2. `SAME_FN_MEMBER`：同一个函数体里同时出现 `room_exists(` 与
   `ensure_room_member*`（`_ctx` / `_admin` / `_strict_*`）的函数个数。成员判定是
   view 判定的孪生形态，以前只数 view，于是 `room_exists → ensure_room_member_ctx`
   这种手抄在 10 处存活了很久。当前合法值 0 —— 用 `require_room_member`。
3. `ENSURE_VIEW_CALL_SITES`：`ensure_room_view_access(` 的调用点总数。它是
   `require_room_view` 的第三步，直接调用就等于跳过 404 判定（批 4 修掉过 9 个
   只做 view 检查、不做存在检查的端点）。当前 2 处：`require_room_view` 内
   1 处，`room_initial_sync` 1 处（它需要 room 记录，用 `get_room_record` 做存在
   判定，顺序本来就对，故意保留）。

   **不数 `ensure_room_member*` 的总调用点**：成员判定大量出现在"房间已由其它
   途径加载"的路径上，按总数计数会把每处合法用法都当成回归。判据要落在"手抄了
   404 腿"这个形状上，也就是 `SAME_FN_MEMBER`。

4. `ADMIN_ROOM_EXISTS_DIRECT`：`synapse-web/src/routes/admin/` 下函数体里
   `room_exists(` 的出现次数。管理端 25 处曾直接手写「存在即 404」，恶意构造的
   `!bad` 因此落到 404 而不是 400 `M_INVALID_PARAM`；收进
   `room_exists_admin` 后当前合法值 0。管理端新代码一律用
   `require_room_exists_admin(ctx, room_id)`。

三项都只许下降；减少后跑 `--update` 收紧基线，增加则必须改回对应 helper。

用法
----
    python3 scripts/ci/check_room_access_ordering.py            # 校验
    python3 scripts/ci/check_room_access_ordering.py --print     # 列出全部命中点
    python3 scripts/ci/check_room_access_ordering.py --update    # 收紧基线（只能变小）

为什么不按"文件里出现次数"计数
------------------------------
按文件计数会把两件事混成一个数字：`require_room_view` 的实现（必须同时有两者）与
某处顺手写的前置检查（必须没有）。所以判据落在**函数体**上：把每个 `fn` 的花括号
区间切出来，只在区间内匹配。解析是缩进 + 花括号配平的近似（不处理字符串字面量里
不配对的 `{`），对 Rust 源码足够 —— 误判方向是"多算一处"，会红，不会静默放行。
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
BASELINE = "scripts/ci/room_access_baseline"
SCOPE = "synapse-web/src"

# `fn` 定义行：允许 `pub(crate)` / `const` / `async` / `unsafe` / `extern "C"` 前缀。
FN_RE = re.compile(
    r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?"
    r'(?:extern\s+"[^"]*"\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)'
)
ROOM_EXISTS_RE = re.compile(r"\broom_exists\s*\(")
# `(?<!fn\s)` 排除函数定义行本身：`pub async fn ensure_room_view_access(` 不是调用点。
# 多行签名的首行落在函数区间内，只靠"区间内匹配"会把它算成一处调用。
ENSURE_VIEW_RE = re.compile(r"(?<!fn\s)\bensure_room_view_access\s*\(")
# 成员判定的三种形态（`_ctx` / `_admin` / `_strict_ctx` / `_strict_admin`）。
# `(?<!fn\s)` 同理排除定义行本身。
ENSURE_MEMBER_RE = re.compile(
    r"(?<!fn\s)\bensure_room_member(?:_strict)?_(?:ctx|admin)\s*\("
)
# 签名与函数体之间最多隔这么多行；超出就当成 trait 里的声明（`fn f();`）跳过。
MAX_SIGNATURE_LINES = 15


def tracked_sources() -> list[str]:
    out = subprocess.run(
        ["git", "ls-files", f"{SCOPE}/*.rs"],
        cwd=REPO,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    return [line for line in out.splitlines() if line]


def fn_spans(lines: list[str]) -> list[tuple[str, int, int]]:
    """返回 `(函数名, 起始行, 结束行)`（1-based，闭区间）。"""
    spans: list[tuple[str, int, int]] = []
    for idx, line in enumerate(lines):
        match = FN_RE.match(line)
        if not match:
            continue
        depth = 0
        started = False
        for cursor in range(idx, len(lines)):
            # MAX_SIGNATURE_LINES 只约束"找开括号"，不约束函数体：签名跨几行由它兜住，
            # 函数体多长都要配平到自己的 `}`。
            if not started and cursor > idx + MAX_SIGNATURE_LINES:
                break
            segment = line[match.end() :] if cursor == idx else lines[cursor]
            for ch in segment:
                if ch == "{":
                    depth += 1
                    started = True
                elif ch == "}":
                    depth -= 1
            if started and depth <= 0:
                spans.append((match.group(1), idx + 1, cursor + 1))
                break
            if not started and segment.rstrip().endswith(";"):
                break  # trait 声明 / 函数指针类型，没有函数体
    return spans


def collect() -> tuple[list[str], list[str], list[str], list[str]]:
    """返回 `(同函数体 view 手抄, 同函数体 member 手抄, 所有 ensure_room_view_access 调用点,
    管理端函数体内的 room_exists 出现点)`。"""
    same_fn: list[str] = []
    same_fn_member: list[str] = []
    call_sites: list[str] = []
    admin_room_exists: list[str] = []
    for rel in tracked_sources():
        try:
            lines = (
                (REPO / rel).read_text(encoding="utf-8", errors="replace").splitlines()
            )
        except OSError:
            continue
        for name, start, end in fn_spans(lines):
            # 注释行不参与匹配：`// if !room_exists(…)` 说明不了任何运行时行为。
            body = [
                l for l in lines[start - 1 : end] if not l.lstrip().startswith("//")
            ]
            exists = any(ROOM_EXISTS_RE.search(l) for l in body)
            views = sum(len(ENSURE_VIEW_RE.findall(l)) for l in body)
            members = sum(len(ENSURE_MEMBER_RE.findall(l)) for l in body)
            if rel.startswith("synapse-web/src/routes/admin/"):
                admin_room_exists.extend(
                    f"{rel}:{start} {name}"
                    for _ in range(sum(len(ROOM_EXISTS_RE.findall(l)) for l in body))
                )
            if views:
                call_sites.extend(f"{rel}:{start} {name}" for _ in range(views))
                if exists:
                    same_fn.append(f"{rel}:{start} {name}")
            if members and exists:
                same_fn_member.append(f"{rel}:{start} {name}")
    return same_fn, same_fn_member, call_sites, admin_room_exists


def current_counts() -> dict[str, int]:
    same_fn, same_fn_member, call_sites, admin_room_exists = collect()
    return {
        "SAME_FN_BOTH": len(same_fn),
        "SAME_FN_MEMBER": len(same_fn_member),
        "ENSURE_VIEW_CALL_SITES": len(call_sites),
        "ADMIN_ROOM_EXISTS_DIRECT": len(admin_room_exists),
    }


def read_baseline() -> dict[str, int]:
    path = REPO / BASELINE
    values: dict[str, int] = {}
    if not path.exists():
        return values
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        # `DETAIL …` 只给人看（路径会随代码移动而变），不参与比较。
        if line.startswith("DETAIL "):
            continue
        key, _, value = line.partition("=")
        try:
            values[key.strip()] = int(value.strip())
        except ValueError:
            print(f"FAIL {BASELINE}: `{line}` 不是 KEY=VALUE", file=sys.stderr)
            raise SystemExit(1) from None
    return values


def write_baseline(current: dict[str, int]) -> None:
    same_fn, same_fn_member, call_sites, admin_room_exists = collect()
    lines = [
        "# 房间读取前置检查的收敛棘轮（见 scripts/ci/check_room_access_ordering.py）。",
        "# 只允许减少：新增的同函数体写法一律改回 require_room_view / require_room_member（见脚本头注释）。",
        "",
    ]
    lines += [f"{key}={value}" for key, value in current.items()]
    lines.append("")
    lines.append("# 明细（仅供阅读；路径/行号会随代码移动，不参与比较）")
    lines += [f"DETAIL same_fn {site}" for site in same_fn]
    lines += [f"DETAIL same_fn_member {site}" for site in same_fn_member]
    lines += [f"DETAIL call_site {site}" for site in call_sites]
    lines += [f"DETAIL admin_room_exists {site}" for site in admin_room_exists]
    (REPO / BASELINE).write_text("\n".join(lines) + "\n", encoding="utf-8")


def main(argv: list[str]) -> int:
    current = current_counts()

    if "--print" in argv:
        same_fn, same_fn_member, call_sites, admin_room_exists = collect()
        print(f"SAME_FN_BOTH = {current['SAME_FN_BOTH']}")
        for site in same_fn:
            print(f"  {site}")
        print(f"SAME_FN_MEMBER = {current['SAME_FN_MEMBER']}")
        for site in same_fn_member:
            print(f"  {site}")
        print(f"ENSURE_VIEW_CALL_SITES = {current['ENSURE_VIEW_CALL_SITES']}")
        for site in call_sites:
            print(f"  {site}")
        print(f"ADMIN_ROOM_EXISTS_DIRECT = {current['ADMIN_ROOM_EXISTS_DIRECT']}")
        for site in admin_room_exists:
            print(f"  {site}")
        return 0

    baseline = read_baseline()
    if not baseline:
        if "--update" in argv:
            write_baseline(current)
            print(f"OK 已建立基线：{current}")
            return 0
        print(f"FAIL 缺少基线 {BASELINE}（先跑 --update 建立）", file=sys.stderr)
        return 1

    if "--update" in argv:
        worse = [k for k in current if current[k] > baseline.get(k, 0)]
        if worse:
            detail = ", ".join(
                f"{k} {baseline.get(k, 0)} → {current[k]}" for k in worse
            )
            print(
                f"FAIL --update 只能收紧：{detail}\n"
                "新增一处手写前置检查不是「更新基线」能批准的事 —— 改用 "
                "`require_room_view(ctx, auth_user, room_id)`，成员变体用 "
                "`require_room_member(ctx, auth_user, room_id, msg)`（routes::room_access）。",
                file=sys.stderr,
            )
            return 1
        write_baseline(current)
        print(f"OK 基线已收紧：{current}")
        return 0

    problems: list[str] = []
    for key in (
        "SAME_FN_BOTH",
        "SAME_FN_MEMBER",
        "ENSURE_VIEW_CALL_SITES",
        "ADMIN_ROOM_EXISTS_DIRECT",
    ):
        before = baseline.get(key, 0)
        after = current[key]
        if after > before:
            problems.append(f"{key} 从 {before} 增到 {after}（+{after - before}）")
    if problems:
        same_fn, same_fn_member, call_sites, admin_room_exists = collect()
        print(
            "FAIL 房间读取前置检查被重新手抄：\n  - " + "\n  - ".join(problems),
            file=sys.stderr,
        )
        # 只打印回归那一类的命中点：把合法的 call_site 也列出来会让读者以为它们错了。
        hits: list[str] = []
        if current["SAME_FN_BOTH"] > baseline.get("SAME_FN_BOTH", 0):
            hits += same_fn
        if current["SAME_FN_MEMBER"] > baseline.get("SAME_FN_MEMBER", 0):
            hits += same_fn_member
        if current["ENSURE_VIEW_CALL_SITES"] > baseline.get(
            "ENSURE_VIEW_CALL_SITES", 0
        ):
            hits += call_sites
        if current["ADMIN_ROOM_EXISTS_DIRECT"] > baseline.get(
            "ADMIN_ROOM_EXISTS_DIRECT", 0
        ):
            hits += admin_room_exists
        print("  命中点：", file=sys.stderr)
        for site in dict.fromkeys(hits):
            print(f"    {site}", file=sys.stderr)
        print(
            "  顺序（400 → 404 → 403）就是语义：房间不存在必须先答 404，哪怕调用者不是成员。\n"
            "  view 端点改成 `require_room_view(ctx, auth_user, room_id).await?;`，\n"
            "  成员端点改成 `require_room_member(ctx, auth_user, room_id, msg).await?;`，\n"
            "  管理端只做存在性判定改成 `require_room_exists_admin(ctx, room_id).await?;` ——\n"
            "  它们已经包含 validate_room_id / room_exists / 第三步判定，且文案统一。",
            file=sys.stderr,
        )
        return 1

    print(
        f"OK 房间读取前置检查未增加（SAME_FN_BOTH {current['SAME_FN_BOTH']} / "
        f"SAME_FN_MEMBER {current['SAME_FN_MEMBER']} / "
        f"ENSURE_VIEW_CALL_SITES {current['ENSURE_VIEW_CALL_SITES']} / "
        f"ADMIN_ROOM_EXISTS_DIRECT {current['ADMIN_ROOM_EXISTS_DIRECT']}）"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
