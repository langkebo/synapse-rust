#!/usr/bin/env python3
"""DOCS-07 / 清理报告 §7-4：文档里的**本地相对链接**必须解析到真实文件。

与 lychee 的分工
----------------
`docs-quality-gate.yml` 里的 lychee 负责"访问得到"：外链、HTTP 状态、锚点
（`--include-fragments` 未开）。它有两条结构性缺口：

1. **必须联网**，本地改完文档没法先自查一遍就提交；
2. **归档区被整体排除**（`find docs -not -path "*/archive/*"`），所以归档区内的
   断链连一条告警都不会出现。

本脚本只做一件不重复的事：**离线**把 markdown 里的相对路径解析成文件系统路径。

* 受版本控制的 `*.md` 全量扫描（含 `docs/archive/`）；
* **非归档区断链 ⇒ 红**（退出码 1）；
* **归档区断链 ⇒ 只告警**：归档正文是历史快照，正文里的链接可能指向已删除文件，
  这是 `docs/archive/README.md` 声明的预期现象，不能拿它来卡 CI；
* 外链（`http(s)://`、`mailto:` 等）、站点绝对路径（`/foo`）、模板占位符
  （`{{...}}`、`<...>`）一律跳过 —— 它们不承诺"仓库内有这个文件"。

判据（可失败）
--------------
把任意一个被链接的非归档文档改名/删除而不改链接 ⇒ 红；把链接写成
`./不存在的文件.md` ⇒ 红。故意把某个链接改成 `docs/archive/...` 下的坏路径 ⇒
仍然绿（只告警），确认告警分类没写反。
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[2]
ARCHIVE_PREFIX = "docs/archive/"

# `[text](target)` / `![alt](target "<title>")`。目标里不允许空白（带空格的路径
# 在 CommonMark 里必须写 `<...>`，本仓库没有这种写法）。
INLINE_LINK = re.compile(r"!?\[[^\]]*\]\(\s*([^)\s]+?)(?:\s+\"[^\"]*\")?\s*\)")
# 引用式定义：`[label]: target`
REF_DEF = re.compile(r"^\s{0,3}\[[^\]]+\]:\s*(\S+)")
FENCE = re.compile(r"^\s{0,3}(```|~~~)")
INLINE_CODE = re.compile(r"`[^`\n]*`")

SKIP_PREFIXES = (
    "http://",
    "https://",
    "//",
    "mailto:",
    "tel:",
    "ftp://",
    "ftp:",
    "data:",
    "matrix:",
)


def tracked_markdown() -> list[str]:
    # `-z`：不加它时 git 会把非 ASCII 路径写成 `"docs/\\345..."`，Path 解析失败。
    out = subprocess.run(
        ["git", "ls-files", "-z", "*.md"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    )
    return [p for p in out.stdout.split("\0") if p]


def iter_links(text: str):
    """逐行产出 (行号, 目标)；跳过围栏代码块与行内代码。"""
    in_fence = False
    for lineno, line in enumerate(text.splitlines(), 1):
        if FENCE.match(line):
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        line = INLINE_CODE.sub("", line)
        for match in INLINE_LINK.finditer(line):
            yield lineno, match.group(1)
        ref = REF_DEF.match(line)
        if ref:
            yield lineno, ref.group(1)


def is_checkable(target: str) -> bool:
    if not target or target.startswith("#"):
        return False
    if target.startswith(SKIP_PREFIXES):
        return False
    # 站点绝对路径、模板占位符、以及 `<...>` 写法
    if target.startswith("/") or "{{" in target or target.startswith("<"):
        return False
    return True


def resolve(doc: Path, target: str) -> Path | None:
    """返回要检查的路径；`None` 表示本脚本不负责这个目标。

    `file:///...` 是绝对路径引用，其中指向 `docs/` 之外的（即源码文件）由
    `scripts/ci/check_doc_line_refs.py` 负责：那份守卫按"路径 + 行号漂移"口径
    带基线统计，而源码重构（模块搬家、整类删除）会让这些链接**合理地**失效，
    用"文件必须存在"来卡它们会与既有分工打架。
    """
    clean = unquote(target.split("#", 1)[0].split("?", 1)[0])
    if clean.startswith("file://"):
        path = Path(clean[len("file://") :])
        if not path.is_relative_to(ROOT / "docs"):
            return None
        return path
    base = doc.parent
    return (base / clean).resolve()


def main() -> int:
    broken_active: list[str] = []
    broken_archived: list[str] = []
    checked = 0

    for rel in tracked_markdown():
        doc = ROOT / rel
        try:
            text = doc.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            print(f"::warning file={rel}::非 UTF-8，跳过链接检查")
            continue
        for lineno, target in iter_links(text):
            if not is_checkable(target):
                continue
            resolved = resolve(doc, target)
            if resolved is None:
                continue
            checked += 1
            if resolved.exists():
                continue
            row = f"{rel}:{lineno}: {target}"
            if rel.startswith(ARCHIVE_PREFIX):
                broken_archived.append(row)
            else:
                broken_active.append(row)

    for row in broken_archived:
        print(f"warning（归档区，只告警）: {row}")
    for row in broken_active:
        print(f"error: 断链 {row}", file=sys.stderr)

    print(
        f"checked {checked} local links in {len(tracked_markdown())} markdown files; "
        f"broken: {len(broken_active)} active / {len(broken_archived)} archived"
    )
    if broken_active:
        print(
            "非归档区断链必须修复；归档区的断链只需确认 docs/archive/README.md "
            "的免责声明仍成立。",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
