#!/usr/bin/env python3
"""禁止"注释掉的源码声明"重新长回来（P4-1 的防复发门禁）。

## 为什么需要

2026-11-21 的 P4-1：`synapse-common/src/config/mod.rs` 里躺着 14 段 `/* ... */`，
合计 867 行、25 个 `pub struct`（外加一句"配置增强说明（取消注释即可启用）"）。
它们不参与编译、也不会让任何测试变红，所以能一直躺着；读代码的人则会以为这些
配置段已经实现。源码已删，本门禁负责"别再长回来"。

## 判据

扫描 `synapse-*/src/**/*.rs` 与 `src/**/*.rs`：

- `/* ... */` 块注释（支持嵌套）中有一行以 `pub struct` / `pub enum` / `pub trait` /
  `pub fn` / `pub type` / `pub const` / `pub static` / `pub mod` 开头 ⇒ 违规；
- 连续 `//` 行注释（**不含** `///` / `//!` 文档注释）里同样形态 ⇒ 违规。

文档注释里的示例是合法的（`/// pub struct ...` 常用来讲宏展开），字符串字面量、
raw string 里的内容也不是注释 —— 两者都用状态机跳过。不做这一步的话
`"/_matrix/client/*"` 这种 glob 会被当成块注释开头（实测 4 处误报）。

## 白名单

`scripts/ci/no_commented_structs_allowlist.txt`，格式 `<仓库相对路径>  # <理由>`。
只放确实需要保留"可执行示例"的文件；无理由的条目会被判红。

## 用法

    python3 scripts/ci/check_no_commented_structs.py                    # 校验
    python3 scripts/ci/check_no_commented_structs.py --mutation-check   # 判据自证
    python3 scripts/ci/check_no_commented_structs.py --print            # 列出命中

退出码：0 = 干净；1 = 有违规 / 白名单自身有问题 / 判据自证失败。
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
ALLOWLIST = REPO / "scripts/ci/no_commented_structs_allowlist.txt"

SCAN_GLOBS = ("synapse-*/src/**/*.rs", "src/**/*.rs")

# 只认 `pub` 声明：`impl ...` / `fn ...` 这类无 `pub` 的形态在块注释里与散文
# 太容易混淆（"impl of X is ..."），而 P4-1 的全部 25 个目标都带 `pub`。
DECL_RE = re.compile(
    r"^pub(?:\([^)]*\))?\s+(?:struct|enum|trait|fn|type|const|static|mod)\b"
)

RAW_RE = re.compile(r'(?:br|rb|r)(#*)?"')


def _skip_literal(text: str, i: int) -> int:
    """`i` 指向字面量起点，返回跳过整个字面量后的位置。"""
    n = len(text)
    m = RAW_RE.match(text, i)
    if m:
        terminator = '"' + (m.group(1) or "")
        j = text.find(terminator, m.end())
        return n if j < 0 else j + len(terminator)
    if text.startswith('b"', i):
        j = i + 1
    elif text[i] == '"':
        j = i
    else:  # 字符字面量；不匹配就当成 lifetime 的 `'`，只前进一格
        m2 = re.match(r"'(?:\\.|[^\\'])'", text[i:])
        return i + (m2.end() if m2 else 1)
    k = j + 1
    while k < n:
        if text[k] == "\\":
            k += 2
            continue
        if text[k] == '"':
            return k + 1
        k += 1
    return n


def _line_of(text: str, offset: int) -> int:
    return text.count("\n", 0, offset) + 1


def _normalise_block_line(raw: str) -> str:
    s = raw.strip()
    s = s.removeprefix("/*")
    s = s.lstrip("*")
    s = s.removesuffix("*/")
    return s.strip()


def find_violations(text: str) -> list[tuple[int, str]]:
    """返回 [(行号, 该行内容)]。"""
    hits: list[tuple[int, str]] = []
    i, n = 0, len(text)
    while i < n:
        if text.startswith("//", i):
            doc = i + 2 < n and text[i + 2] in "!/"
            end = text.find("\n", i)
            end = n if end < 0 else end
            if not doc:
                body = text[i + 2 : end]
                if DECL_RE.match(body.strip()):
                    hits.append((_line_of(text, i), body.strip()))
            i = end
            continue
        if text.startswith("/*", i):
            doc = text.startswith("/**", i) or text.startswith("/*!", i)
            depth, j = 1, i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth += 1
                    j += 2
                elif text.startswith("*/", j):
                    depth -= 1
                    j += 2
                elif text[j] == '"' or text[j] == "'":
                    j = _skip_literal(text, j)
                else:
                    j += 1
            if not doc:
                pos = i
                for raw_line in text[i:j].splitlines(keepends=True):
                    candidate = _normalise_block_line(raw_line)
                    if DECL_RE.match(candidate):
                        hits.append((_line_of(text, pos), candidate))
                    pos += len(raw_line)
            i = j
            continue
        ch = text[i]
        if ch == '"' or ch == "'" or RAW_RE.match(text, i) or text.startswith('b"', i):
            i = _skip_literal(text, i)
            continue
        i += 1
    return hits


def load_allowlist() -> tuple[set[str], list[str]]:
    allowed: set[str] = set()
    problems: list[str] = []
    if not ALLOWLIST.exists():
        return allowed, problems
    for lineno, raw in enumerate(ALLOWLIST.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        path, _, reason = line.partition("#")
        path, reason = path.strip(), reason.strip()
        if not path or not reason:
            problems.append(f"{ALLOWLIST.name}:{lineno} 需要 `<路径>  # <理由>`")
            continue
        if not (REPO / path).exists():
            problems.append(f"{ALLOWLIST.name}:{lineno} `{path}` 不存在")
            continue
        allowed.add(path)
    return allowed, problems


def scan_repo() -> tuple[list[str], list[str]]:
    allowed, problems = load_allowlist()
    violations: list[str] = []
    files = sorted({p for pattern in SCAN_GLOBS for p in REPO.glob(pattern)})
    for path in files:
        rel = path.relative_to(REPO).as_posix()
        if rel in allowed:
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        for lineno, content in find_violations(text):
            violations.append(f"{rel}:{lineno}: {content}")
    return violations, problems


MUTATIONS = [
    ("/* pub struct Dead { x: i32 } */\n", 1, "单行块注释"),
    ("/*\n * pub struct Dead {\n *     x: i32,\n * }\n */\n", 1, "星号对齐的块注释"),
    ("// pub struct Dead;\n", 1, "行注释"),
    ("/// pub struct Doc;\n", 0, "文档注释示例"),
    ("//! pub struct Doc;\n", 0, "内部文档注释示例"),
    ('const G: &str = "/_matrix/client/*";\n', 0, "字符串里的 /*"),
    ('const G: &str = r#"/* pub struct InRaw */"#;\n', 0, "raw string 里的块注释"),
    ("/* 这段说明 pub struct 的用途，不是注释掉的代码 */\n", 0, "散文提及"),
]


def mutation_check() -> int:
    failures = []
    for source, expected, label in MUTATIONS:
        got = len(find_violations(source))
        if got != expected:
            failures.append(f"  {label}: 期望 {expected} 处，实际 {got} 处")
    if failures:
        print("FAIL 判据自证失败：")
        print("\n".join(failures))
        return 1
    print(f"OK 判据自证：{len(MUTATIONS)} 个合成输入全部符合预期")
    return 0


def main(argv: list[str]) -> int:
    if "--mutation-check" in argv:
        return mutation_check()

    violations, problems = scan_repo()
    if "--print" in argv:
        for v in violations:
            print(f"  {v}")
        return 0
    if problems:
        print("FAIL 白名单自身有问题：")
        for problem in problems:
            print(f"  - {problem}")
    if violations:
        print("FAIL 发现注释掉的源码声明（编译不报错，读代码的人却以为它们生效）：")
        for v in violations:
            print(f"  - {v}")
        print(
            "\n处理方式：删掉这些注释块；确实要保留可执行示例的，写进 "
            f"{ALLOWLIST.relative_to(REPO)} 并给出理由。"
        )
    if problems or violations:
        return 1
    print("OK 源码中没有注释掉的 pub 声明")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
