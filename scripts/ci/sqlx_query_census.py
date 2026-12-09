#!/usr/bin/env python3
"""SQLx 查询普查：把"动态 SQL / 编译期校验 SQL"按 **生产 vs `#[cfg(test)]`** 分区计数。

## 为什么需要独立脚本

旧的 `scripts/ci/check_sqlx_dynamic_ratio.sh` 用 `grep -rE … | wc -l` 计数，有三个
已登记缺陷（见 `scripts/ci/sqlx_dynamic_ratio_baseline` 头部）：

1. **不看注释**：散文里写一句 `sqlx::query(` 就会抬高棘轮（历史 +1 即此类）；
2. **按行计数**：同一行两处调用只算一处；
3. **不分区**：把 `#[cfg(test)]` 内联测试夹具与生产代码混在一个数字里，
   导致 2,151 处里哪些是**真实生产债务**不可见。

本脚本把这三条一次修掉：先做词法剥离（注释/字符串/字符字面量），再做出现次数
计数，最后按源码区域（生产 / test）归类。

## 区域归类口径（可复现）

逐行扫描剥离后的代码，维护花括号深度。遇到形如 `#[cfg(test)]` 或
`#[cfg(any(test, …))]` 的属性行时记下 `pending`，**下一个 `{`** 会把该属性所修饰的
条目的块体划入 test 区（`mod tests { … }` 是主要形态），块闭合即退出。
`#[cfg(test)]` 挂在**无块体**的条目（如 `use` 或 `mod x;`）上时，`pending` 会顺延到
下一个 `{` —— 这是**已知近似**：若同一文件在该声明之后还有生产条目，它会被误算进
test 区（生产计数偏低）。本仓的 `#[cfg(test)] mod x;` 一律写在文件末尾，实测未受影响；
往文件尾部追加生产代码前请先确认这一点（无 `--list-uncertain` 模式，用
`--list-production-dynamic` 逐点核对是最直接的检查方式）。

此外，`#[cfg(test)] mod x;`（**无块体**）的目标文件整份算 test 区，由
`collect_test_gated_files` 解析。该解析必须覆盖**两种子模块布局**：
`foo/mod.rs` + 同级 `foo/x.rs`，以及 `foo.rs` + `foo/x.rs`（Rust 2018 目录模块）。
只认前者会让"声明在普通文件里的测试模块"整份被算成生产区 —— 详见该函数的
docstring（2026-10-15 修复，影响面 6 处）。

## 用法

    python3 scripts/ci/sqlx_query_census.py            # key=value 摘要
    python3 scripts/ci/sqlx_query_census.py --verbose  # 附 Top-N 文件与分区
    python3 scripts/ci/sqlx_query_census.py --json     # 机器可读
    python3 scripts/ci/sqlx_query_census.py --list-production-dynamic <root>
        # 逐条列出**生产区**动态调用点：`path:line:literal|param|runtime`
        # `literal` = SQL 实参是字符串字面量，或同文件 `const`/`let` 的字面量绑定
        #             （Phase B2 起禁止新增；D-14 收紧后含"绑到别处再传进来"）
        # `param`   = SQL 实参是外层函数的形参（字面量在调用点；D-14 新类，单独棘轮）
        # `runtime` = 运行期拼装（`&format!(…)` 的结果），即已登记的合法残差
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from pathlib import Path

# 扫描范围与 `check_sqlx_dynamic_ratio.sh` 保持一致（根 crate + workspace 成员）。
SCAN_DIRS = [
    "src",
    "synapse-common/src",
    "synapse-cache/src",
    "synapse-storage/src",
    "synapse-e2ee/src",
    "synapse-federation/src",
    "synapse-services/src",
    "synapse-web/src",
    "synapse-test-utils/src",
]

# 动态：`sqlx::query(` / `query_as(` / `query_scalar(` / 以及 turbofish
# `query_as::<…>(` / `query_scalar::<…>(`。排除宏（`!`）。
DYNAMIC_RE = re.compile(r"sqlx::query(?:_as|_scalar)?\s*(?:[<(]|::<)")
# 静态（编译期校验）：`query!` / `query_as!` / `query_scalar!` / `query_file!`
STATIC_RE = re.compile(r"sqlx::query(?:_as|_scalar|_file)?!")
# 动态 SQL 组装器（合法动态：push_bind 仍参数化），单列统计，不计入棘轮两侧。
QUERY_BUILDER_RE = re.compile(r"QueryBuilder(?:\s*::<[^>]*>)?\s*::new")
CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\([^]]*\btest\b")
# `#[cfg(test)] mod db_tests;` / `#[cfg(any(test, feature = "test-utils"))] pub(crate) mod tests;`
TEST_MOD_DECL_RE = re.compile(
    r"#\s*\[\s*cfg\([^\]]*\btest\b[^\]]*\)\s*\]\s*"
    r"(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;",
    re.DOTALL,
)
# 内联模块开头 `mod x {`（用于算 `#[path]` 的相对基准，见 `collect_test_gated_files`）。
INLINE_MOD_OPEN_RE = re.compile(r"\bmod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{")
# `#[path = "…"] mod x;` —— 子模块文件名由属性显式给出，不再能从模块名推出来。
PATH_MOD_DECL_RE = re.compile(
    r'#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]\s*'
    r"(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;"
)
# `#[cfg(test)] #[path = "…"] mod x;` —— 两个属性**串联在顶层**的形态。
# `TEST_MOD_DECL_RE` 要求 cfg 属性后紧跟 `mod`（被 `#[path]` 隔开就匹配不到）；
# `PATH_MOD_DECL_RE` 的 test-region 分支又要求属性位于内联模块块内。两者之间
# 正好留下缺口，导致"仅 cfg(test) 下编译"的测试文件被算进生产区。
CFG_TEST_PATH_MOD_DECL_RE = re.compile(
    r"#\s*\[\s*cfg\([^\]]*\btest\b[^\]]*\)\s*\]\s*"
    r'#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]\s*'
    r"(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+[A-Za-z_][A-Za-z0-9_]*\s*;",
    re.DOTALL,
)


def strip_code(text: str, pad_comments: bool = False) -> list[str]:
    """逐行返回"只剩代码"的文本：注释与字符串/字符字面量内容被空格替换。

    保留换行与花括号，使行号与块深度可靠；`//`/`/* */`（含嵌套）/`r"…"`/
    `r#"…"#`/`"…"`/`'x'` 均被剥离。生命周期标注（`'a`）不会被误吞。

    `pad_comments=True` 时注释同样以**等长空格**替换（默认 `False` 直接删除）。
    默认行为用于计数（`census_file`）；等长模式让剥离后的文本与原文**逐字符对齐**，
    供 `iter_dynamic_sites` 把词法匹配位置映射回原文以判定 SQL 实参形态。
    """
    lines: list[str] = []
    buf: list[str] = []
    i = 0
    n = len(text)
    block_depth = 0

    def flush_newline() -> None:
        lines.append("".join(buf))
        buf.clear()

    def fill_span(start: int, end: int) -> None:
        """把 `text[start:end]`（字面量内容）替换为等长空格，但**保留换行**。

        换行必须保留：旧实现用 `buf.append(" " * (end - start))`，跨行字符串/
        raw string 里的 `\\n` 被一并吞成空格，`code` 的行数与源文件不再一一对应，
        依赖行号的输出（`--list-production-dynamic` 的 `path:line`）会整段漂移
        （实测同文件可差 30+ 行）。花括号/正则计数不受影响（换行两侧的内容本就
        已被空格替换）。
        """
        for k in range(start, end):
            if text[k] == "\n":
                flush_newline()
            else:
                buf.append(" ")

    while i < n:
        ch = text[i]

        if ch == "\n":
            flush_newline()
            i += 1
            continue

        if block_depth:
            if text.startswith("/*", i):
                block_depth += 1
                if pad_comments:
                    buf.append("  ")
                i += 2
            elif text.startswith("*/", i):
                block_depth -= 1
                if pad_comments:
                    buf.append("  ")
                i += 2
            else:
                if pad_comments:
                    buf.append(" ")
                i += 1
            continue

        if text.startswith("//", i):
            start = i
            while i < n and text[i] != "\n":
                i += 1
            if pad_comments:
                buf.append(" " * (i - start))
            continue

        if text.startswith("/*", i):
            block_depth += 1
            if pad_comments:
                buf.append("  ")
            i += 2
            continue

        # raw string: r"…" / r#"…"# / r##"…"##
        if ch == "r" and i + 1 < n and text[i + 1] in ('"', "#"):
            j = i + 1
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                j += 1
                closing = '"' + "#" * hashes
                k = text.find(closing, j)
                k = n if k == -1 else k + len(closing)
                fill_span(i, k)
                i = k
                continue

        if ch == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                    continue
                if text[j] == '"':
                    j += 1
                    break
                j += 1
            fill_span(i, j)
            i = j
            continue

        # 字符字面量 `'x'` / `'\n'`；生命周期 `'a` 原样保留。
        if ch == "'":
            j = i + 1
            if j < n and text[j] == "\\":
                j += 2
            else:
                j += 1
            if j < n and text[j] == "'":
                fill_span(i, j + 1)
                i = j + 1
                continue
            buf.append(ch)
            i += 1
            continue

        buf.append(ch)
        i += 1

    if buf:
        flush_newline()
    return lines


def enclosing_inline_modules(code: list[str]) -> list[tuple[str, ...]]:
    """逐行给出「该行**开始时**仍在内的内联模块名链」。

    "内联模块"指 `mod x { … }` 这种带块体的声明（与 `mod x;` 的文件模块相对）。
    只为 `#[path = "…"]` 的相对路径解析服务：Rust 参考规定，写在**内联模块块内**的
    `#[path]` 要把这些模块名当成逐级目录拼到基准目录后面。
    """
    stack: list[tuple[int, str]] = []
    depth = 0
    out: list[tuple[str, ...]] = []
    for line in code:
        out.append(tuple(name for _, name in stack))
        for match in INLINE_MOD_OPEN_RE.finditer(line):
            stack.append((depth, match.group(1)))
        depth += line.count("{") - line.count("}")
        while stack and depth <= stack[-1][0]:
            stack.pop()
    return out


def collect_test_gated_files(sources: list[Path]) -> set[Path]:
    """解析 `#[cfg(test)] mod x;`（含 `pub(crate)`、跨行）声明的文件。

    仅靠"文件内是否出现 `#[cfg(test)]`"会漏掉整份测试模块文件——它们的属性写在
    声明方里，例如 `event/db_tests.rs` 由 `event/mod.rs` 的
    `#[cfg(test)] mod db_tests;` 引入。把这类文件整份归入 test 区，生产计数才准。

    ⚠️ **两种子模块布局都要解析**（2026-10-15 修复）。Rust 的子模块既可以放在
    声明方**同目录**（`foo/mod.rs` + 同级 `foo/X.rs`），也可以放在**同名目录**下
    （`foo.rs` + `foo/X.rs`，Rust 2018 目录模块）。旧实现只找前者，于是声明在
    **普通文件**里的 `#[cfg(test)] mod x;` 解析不到目标文件 ⇒ 整份测试模块被当成
    **生产区**：

      * 实测后果（`db2ba7916` 把 `synapse-e2ee/src/megolm/storage.rs` 的内联测试块
        外置成 `megolm/storage/db_tests.rs`）：那 6 处动态 SQL 从 test 区**漂移**到
        production 区 ⇒ 生产计数虚高 6、测试计数虚低 6 ⇒ **测试区棘轮少报 6 处违规**
        （真实 758→769，门禁只报 758→763），同时生产区额度被虚耗 6 处。
      * 对照：同批外置的 `synapse-services/src/media/mod.rs`（**模块根**）不受影响 ——
        这正是"只认模块根"这个旧口径的错误所在。
    """
    gated: set[Path] = set()
    for path in sources:
        _collect_gated_from(path, gated)

    # 布局 ④：已判定为 test 区的文件，其**内部**的子模块声明同样整份属于 test 区。
    # 2026-11-20 补：把 `foo/db_tests.rs` 拆成 `foo/db_tests/{a,b,c}.rs` 后，`db_tests/mod.rs`
    # 属于 gated，但它里面的 `mod a;`（无 `#[cfg(test)]`，因为父模块已门控）不会被上面的
    # `TEST_MOD_DECL_RE` 命中 ⇒ 拆出去的 33 处测试区动态 SQL 全被算进生产区（105 → 138）。
    # 语义上 `#[cfg(test)] mod x;` 之下的整棵模块树都是测试代码，必须按闭包传播。
    worklist = list(gated)
    while worklist:
        current = worklist.pop()
        for name in _plain_mod_decls(current):
            for candidate in _submodule_candidates(current, name):
                if candidate.is_file() and candidate not in gated:
                    gated.add(candidate)
                    worklist.append(candidate)
    return gated


# crate 根文件：`mod x;` 从**同目录**解析（Rust 参考口径，与 `#[path]` 的基准一致）。
_CRATE_ROOT_STEMS = ("mod", "lib", "main")


def _submodule_candidates(path: Path, name: str) -> tuple[Path, ...]:
    """`mod name;` 的候选文件，**按声明方的布局**解析（不可混用两种布局）。

    * crate 根（`mod.rs` / `lib.rs` / `main.rs`）⇒ 子模块在同目录；
    * 普通文件（`foo.rs`）⇒ 子模块在 `foo/` 目录下（Rust 2018 目录模块）。

    旧实现同时返回两种布局，于是 `burn_after_read/db_tests.rs` 里的
    `mod pending;` 会误命中同目录兄弟 `burn_after_read/pending.rs`（生产文件），
    把整份生产代码算进 test 区 ⇒ 生产计数虚低、测试计数虚高。
    """
    if path.stem in _CRATE_ROOT_STEMS:
        return (path.parent / f"{name}.rs", path.parent / name / "mod.rs")
    return (path.with_suffix("") / f"{name}.rs", path.with_suffix("") / name / "mod.rs")


PLAIN_MOD_DECL_RE = re.compile(
    r"(?:^|\n)\s*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;",
)


def _plain_mod_decls(path: Path) -> list[str]:
    """列出文件里的 `mod x;`（不含 `#[cfg(test)]` 前置条件，供闭包传播使用）。"""
    text = path.read_text(encoding="utf-8", errors="ignore")
    if "mod " not in text:
        return []
    return PLAIN_MOD_DECL_RE.findall("\n".join(strip_code(text)))


# 单行 `mod x;`（可带 `pub` / `pub(crate)`）；内联 `mod x {` 不匹配（无 `;`）。
_PLAIN_MOD_LINE_RE = re.compile(
    r"(?:^|\s)(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;"
)


def _module_base_dir(path: Path) -> Path:
    """`mod x;` 的基准目录：crate 根取同目录，普通文件取同名目录（Rust 2018）。"""
    if path.stem in _CRATE_ROOT_STEMS:
        return path.parent
    return path.with_suffix("")


def _collect_inline_block_mods(
    path: Path, code_lines: list[str], gated: set[Path]
) -> None:
    """把**内联 `#[cfg(test)]` 块**里的普通 `mod x;` 递归归入 test 区。

    `#[cfg(test)] mod tests { mod partition_clone_tests; }`：属性修饰的是整块，
    块内 `mod x;` 不会命中 `TEST_MOD_DECL_RE`（属性与它隔了 `mod tests {`）。
    基准目录与内联模块链按 Rust 参考拼出：`foo.rs` → `foo/tests/x.rs`，
    `mod.rs`/`lib.rs`/`main.rs` → `tests/x.rs`。
    """
    chain = enclosing_inline_modules(code_lines)
    base = _module_base_dir(path)
    for idx, (line, in_test) in enumerate(iter_region_lines(code_lines)):
        if not in_test:
            continue
        for name in _PLAIN_MOD_LINE_RE.findall(line):
            names = chain[idx] if idx < len(chain) else ()
            for candidate in (
                base.joinpath(*names, f"{name}.rs"),
                base.joinpath(*names, name, "mod.rs"),
            ):
                if candidate.is_file():
                    gated.add(candidate.resolve())


def _collect_gated_from(path: Path, gated: set[Path]) -> None:
    text = path.read_text(encoding="utf-8", errors="ignore")
    if "cfg(" not in text or "mod " not in text:
        return
    code_lines = strip_code(text)
    code = "\n".join(code_lines)
    for name in TEST_MOD_DECL_RE.findall(code):
        for candidate in _submodule_candidates(path, name):
            if candidate.is_file():
                gated.add(candidate.resolve())

    # 布局 ⑤：`#[cfg(test)]` 修饰的是**内联模块块**，普通 `mod x;` 在块内。
    # `#[cfg(test)] mod tests { mod partition_clone_tests; }` 这种形态里，属性与
    # `mod x;` 之间隔了 `mod tests {`，`TEST_MOD_DECL_RE` 匹配不到；但整块都在
    # test 区（`iter_region_lines` 按花括号判定），块内的文件模块必须递归归入，
    # 否则 `synapse-common/src/test_isolation/tests/partition_clone_tests.rs`
    # 的 10 处测试 SQL 被算进生产区（2026-12-08 修复：生产 65 → 55）。
    _collect_inline_block_mods(path, code_lines, gated)

    # 布局 ③：`#[path = "…"] mod x;` —— 文件名由属性显式给出，推不出来。
    # 2026-10-28 补：拆文件时（`test_isolation.rs` 的 prune 回归挪到
    # `test_isolation/tests/prune_tests.rs`）这条路径没被解析，15 处**测试区**
    # 动态 SQL 被算进生产区 ⇒ 生产棘轮虚高 15（真实 105，门禁报 120）、
    # 测试区棘轮虚低 15。基准目录按 Rust 参考：非 mod-rs 文件（`foo.rs`）从
    # `foo/` 起算，`mod.rs`/`lib.rs`/`main.rs` 从同目录起算；属性位于内联模块块内时
    # 再把内联模块名逐级拼上。
    if "path" not in text:
        return
    inline_chain = enclosing_inline_modules(code_lines)
    test_lines = {
        idx for idx, (_, in_test) in enumerate(iter_region_lines(code_lines)) if in_test
    }
    bases = [path.parent]
    if path.stem not in ("mod", "lib", "main"):
        bases.insert(0, path.with_suffix(""))

    # 布局 ⑥：`#[cfg(test)] #[path = "…"] mod x;` —— 两个属性串联在**顶层**。
    # 2026-12-09：`actions_db_tests.rs`（8 处）、`saml_service/binding_tests.rs` 与
    # `logout_tests.rs`（各 1 处）共 10 处**仅测试编译**的 SQL 被算进生产字面量，
    # 使 `no_new_production_literal_dynamic_sql` 在 d4b6130ca 起持续误报。
    # 匹配走原文（`strip_code` 会把属性里的字符串路径抹成空格），但要求起始行在
    # 去注释后的代码里仍含 `cfg`，以免把注释中的示例当成声明。
    for match in CFG_TEST_PATH_MOD_DECL_RE.finditer(text):
        lineno = text.count("\n", 0, match.start())
        if lineno >= len(code_lines) or "cfg" not in code_lines[lineno]:
            continue
        rel = match.group(1)
        for base in bases:
            candidate = base / rel
            if candidate.is_file():
                gated.add(candidate.resolve())

    # 属性与 `mod x;` 常分两行，必须按全文匹配后换算行号（逐行扫会漏）。
    for match in PATH_MOD_DECL_RE.finditer(text):
        lineno = text.count("\n", 0, match.start())
        if lineno not in test_lines:
            continue
        # 注释里的 `#[path]` 已被 `strip_code` 抹掉，该行不再含 `path`。
        if lineno >= len(code_lines) or "path" not in code_lines[lineno]:
            continue
        rel = match.group(1)
        names = inline_chain[lineno] if lineno < len(inline_chain) else ()
        for base in bases:
            for depth in (len(names), 0):
                candidate = base.joinpath(*names[:depth], rel)
                if candidate.is_file():
                    gated.add(candidate.resolve())


def iter_region_lines(code: list[str], force_test: bool = False):
    """逐行产出 `(line, in_test)`；区域判定逻辑的唯一实现。

    `census_file`（计数）与 `iter_dynamic_sites`（逐点定位）共用本生成器，
    避免两处区域口径漂移。产出行内容**先于**该行的花括号深度更新，故与旧
    `census_file` 内联循环逐字等价。
    """
    depth = 0
    test_parent_depth: int | None = None
    pending_cfg_test = False

    for line in code:
        in_test = force_test or (
            test_parent_depth is not None and depth > test_parent_depth
        )

        if CFG_TEST_RE.search(line):
            pending_cfg_test = True

        yield line, in_test

        for char in line:
            if char == "{":
                depth += 1
                if pending_cfg_test and test_parent_depth is None:
                    test_parent_depth = depth - 1
                    pending_cfg_test = False
            elif char == "}":
                depth -= 1
                if test_parent_depth is not None and depth <= test_parent_depth:
                    test_parent_depth = None


def census_file(path: Path, force_test: bool = False) -> dict[str, int]:
    """返回单文件的 (prod/test) × (dynamic/static) 计数与 QueryBuilder 数。"""
    text = path.read_text(encoding="utf-8", errors="ignore")
    code = strip_code(text)
    counters = {
        "dynamic_production": 0,
        "dynamic_test": 0,
        "static_production": 0,
        "static_test": 0,
        "query_builder": 0,
    }

    for line, in_test in iter_region_lines(code, force_test):
        dyn_hits = len(DYNAMIC_RE.findall(line))
        static_hits = len(STATIC_RE.findall(line))
        counters["query_builder"] += len(QUERY_BUILDER_RE.findall(line))
        if dyn_hits or static_hits:
            counters["dynamic_test" if in_test else "dynamic_production"] += dyn_hits
            counters["static_test" if in_test else "static_production"] += static_hits

    return counters


def _find_open_paren(stripped: str, start: int) -> int | None:
    """从动态调用匹配起点出发，跳过 turbofish 的 `<…>`，返回调用圆括号的下标。

    只看**尖括号深度为 0** 处的 `(`：`query_as::<_, (i64, String)>(…)` 里的
    元组括号在深度 1，不会误判。
    """
    angle = 0
    i = start
    n = len(stripped)
    while i < n:
        ch = stripped[i]
        if ch == "<":
            angle += 1
        elif ch == ">":
            if angle:
                angle -= 1
        elif ch == "(" and angle == 0:
            return i
        i += 1
    return None


def _first_arg_offset(text: str, start: int) -> int:
    """跳过空白与注释，返回第一个实参 token 在**原文**中的下标。"""
    i = start
    n = len(text)
    while i < n:
        ch = text[i]
        if ch in " \t\r\n":
            i += 1
        elif text.startswith("//", i):
            while i < n and text[i] != "\n":
                i += 1
        elif text.startswith("/*", i):
            depth = 1
            i += 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth += 1
                    i += 2
                elif text.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    i += 1
        else:
            return i
    return n


def _starts_string_literal(text: str, i: int) -> bool:
    """`text[i]` 处是否为字符串字面量的起始（含 `r"…"` / `r#"…"#` / `b"…"`）。"""
    if i >= len(text):
        return False
    if text[i] == '"':
        return True
    j = i
    if text.startswith("br", j) or text.startswith("rb", j):
        j += 2
    elif text[j] == "r" or text[j] == "b" and j + 1 < len(text) and text[j + 1] == '"':
        j += 1
    else:
        return False
    while j < len(text) and text[j] == "#":
        j += 1
    return j < len(text) and text[j] == '"'


# ── D-14 收紧：实参形态解析（同文件字面量绑定 / 跨函数传参）─────────────────────
#
# 背景：`sqlx::query(&sql)` 里 `sql` 若来自同文件 `const SQL: &str = "…"`，或来自
# 外层函数的形参（字面量在调用点），旧版一律记 `runtime`，于是**绕过了字面量棘轮**
# —— 这正是 D-14 的覆盖缺口。本段把两类都识别出来：
#   * 同文件 `const`/`static`/`let` 的**字面量绑定** ⇒ 归入 `literal`（棘轮覆盖）；
#   * 外层函数**形参** ⇒ 新类 `param`（单独棘轮，防静默增长/迁移）。

_LITERAL_BINDING_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const|static)\s+([A-Za-z_]\w*)\s*(?::[^=]+)?=\s*(.*)$"
)
_LET_BINDING_RE = re.compile(
    r"^\s*let\s+(?:mut\s+)?([A-Za-z_]\w*)\s*(?::[^=]+)?=\s*(.*)$"
)
_FN_NAME_RE = re.compile(r"\bfn\s+[A-Za-z_]\w*")


def _literal_identifiers(text: str) -> set[str]:
    """同文件里"初值是字符串字面量"的标识符（`const` / `static` / `let`）。

    在**原文**上扫描（`strip_code` 会把字面量内容清成空格，无法判断初值形态）。
    初值换行到下一行（`let sql =\n    "SELECT …"`）也接受。注释里的同名绑定可能
    带来极少数假阳性，方向是**更严**（把站点归为 `literal`），可接受。
    """
    lines = text.split("\n")
    names: set[str] = set()
    for idx, line in enumerate(lines):
        for pattern in (_LITERAL_BINDING_RE, _LET_BINDING_RE):
            m = pattern.match(line)
            if not m:
                continue
            rhs = m.group(2).strip()
            if not rhs:
                # 初值在下一行：取下一非空行继续判定
                for follow in lines[idx + 1 : idx + 3]:
                    if follow.strip():
                        rhs = follow.strip()
                        break
            if _starts_string_literal(rhs, 0):
                names.add(m.group(1))
    return names


def _split_top_level_commas(segment: str) -> list[str]:
    """按顶层逗号切分（忽略 `()`/`[]`/`{}`/`<>` 内的逗号）。"""
    parts: list[str] = []
    buf: list[str] = []
    depth = 0
    angle = 0
    for ch in segment:
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
        elif ch == "<":
            angle += 1
        elif ch == ">":
            angle = max(0, angle - 1)
        if ch == "," and depth <= 0 and angle <= 0:
            parts.append("".join(buf))
            buf.clear()
            continue
        buf.append(ch)
    parts.append("".join(buf))
    return parts


def _fn_parameters(text: str) -> list[tuple[int, set[str]]]:
    """`(fn 所在行号, 形参名集合)` 列表（跳过 `self`），按行号升序。

    在**等长剥离**后的文本上定位 `fn` 与配平括号：签名跨行（本项目
    `begin_with_isolation_level` 就是）、注释/字符串里的括号都不会干扰。
    站点归属到**最近的、在其之前声明的**函数 —— 站点必然位于该函数体内
    （闭包/嵌套块也归到外层函数，正是需要的形状）。
    """
    code = "\n".join(strip_code(text, pad_comments=True))
    out: list[tuple[int, set[str]]] = []
    for m in _FN_NAME_RE.finditer(code):
        i = m.end()
        while i < len(code) and code[i] in " \t\r\n":
            i += 1
        if i < len(code) and code[i] == "<":
            angle = 0
            while i < len(code):
                if code[i] == "<":
                    angle += 1
                elif code[i] == ">":
                    angle -= 1
                    if angle == 0:
                        i += 1
                        break
                i += 1
            while i < len(code) and code[i] in " \t\r\n":
                i += 1
        if i >= len(code) or code[i] != "(":
            continue
        depth = 0
        params: str | None = None
        j = i
        while j < len(code):
            if code[j] == "(":
                depth += 1
            elif code[j] == ")":
                depth -= 1
                if depth == 0:
                    params = code[i + 1 : j]
                    break
            j += 1
        if params is None:
            continue
        names: set[str] = set()
        for raw in _split_top_level_commas(params):
            head = raw.split(":", 1)[0].strip()
            if not head or head[0] in "([":
                # 解构模式（`(a, b): (u32, u32)`）：拿不到单个名字，跳过
                continue
            head = re.sub(r"#\[[^\]]*\]", " ", head)
            found = re.findall(r"[A-Za-z_]\w*", head)
            if not found:
                continue
            name = found[-1]
            if name in ("self", "mut", "ref"):
                continue
            names.add(name)
        out.append((code.count("\n", 0, m.start()) + 1, names))
    return out


def _arg_identifier(text: str, i: int) -> str | None:
    """若实参是裸标识符或 `&ident`（可含空白），返回该标识符；否则 None。

    ⚠️ 宏调用/函数调用（`&format!(…)`、`&sql(x)`）**不算**裸标识符：紧跟 `!` 或
    `(` 的标识符是调用点本身，其形态与"把字面量绑到别处"无关，误判会伪造
    `param`/`literal` 归属。
    """
    j = i
    while j < len(text) and text[j] in " \t\r\n":
        j += 1
    if j < len(text) and text[j] == "&":
        j += 1
        while j < len(text) and text[j] in " \t\r\n":
            j += 1
    m = re.match(r"[A-Za-z_]\w*", text[j:])
    if not m:
        return None
    end = j + m.end()
    if end < len(text) and text[end] in "!(:":
        return None
    return m.group(0)


def iter_dynamic_sites(
    path: Path, force_test: bool = False
) -> list[tuple[int, str, str]]:
    """列出单文件全部动态 sqlx 调用点：`(行号, 区域, 实参形态)`。

    * 区域：`"production"` / `"test"`，口径与 `census_file` 同源；
    * 实参形态（D-14 收紧后共三类）：
      - `"literal"` = SQL 实参是字符串**字面量**，或同文件 `const`/`let` 的**字面量绑定**；
      - `"param"` = 实参是**外层函数的形参**（字面量在调用点，单文件解析看不到）；
      - `"runtime"` = 其它表达式（`&format!(…)` 等运行期拼装），即 Phase B2 允许的残差。

    实参形态靠**等长剥离**（`strip_code(..., pad_comments=True)`）把词法匹配位置
    映射回原文后判定：`(pad_comments=False)` 会删除注释、使列偏移错位。
    """
    text = path.read_text(encoding="utf-8", errors="ignore")
    code = strip_code(text, pad_comments=True)
    stripped = "\n".join(code)

    offsets: list[int] = []
    pos = 0
    for line in code:
        offsets.append(pos)
        pos += len(line) + 1

    # D-14：同文件字面量绑定 + 跨函数传参解析所需的上下文
    literal_idents = _literal_identifiers(text)
    fn_params = _fn_parameters(text)

    def enclosing_params(line_no: int) -> set[str]:
        params: set[str] = set()
        for fn_line, names in fn_params:
            if fn_line <= line_no:
                params = names
            else:
                break
        return params

    sites: list[tuple[int, str, str]] = []
    for li, (line, in_test) in enumerate(iter_region_lines(code, force_test)):
        for match in DYNAMIC_RE.finditer(line):
            kind = "runtime"
            open_paren = _find_open_paren(stripped, offsets[li] + match.start())
            if open_paren is not None:
                arg = _first_arg_offset(text, open_paren + 1)
                if _starts_string_literal(text, arg):
                    kind = "literal"
                else:
                    ident = _arg_identifier(text, arg)
                    if ident is not None:
                        if ident in literal_idents:
                            # 同文件 `const`/`let` 字面量绑定 ⇒ 与直接写字面量同性质
                            kind = "literal"
                        elif ident in enclosing_params(li + 1):
                            # 跨函数传参：字面量在调用点，单文件解析看不到 ⇒ 单列一类
                            kind = "param"
            sites.append((li + 1, "test" if in_test else "production", kind))
    return sites


def _is_excluded(root: Path, path: Path) -> bool:
    """排除构建产物与遗留 worktree 副本（**相对扫描根**判定，不与绝对路径耦合）。

    旧实现用 `"/target/" in str(path)`：当仓库本身位于一级 `target/` 目录之下
    （例如 `git worktree add target/cd-wt` 的验证树）时，**所有**源文件都含该子串，
    扫描面被整体清空 —— 守卫会以"0 个站点"假通过。改为按相对根的路径分量判定后，
    主树行为不变（`SCAN_DIRS` 从不落在 `target/`/`.claude/` 内），验证树也能被正常扫描。
    """
    try:
        parts = path.relative_to(root).parts
    except ValueError:
        return True
    return any(part in ("target", ".claude") for part in parts)


def collect_sources(root: Path) -> list[Path]:
    """按 `SCAN_DIRS` 收集待扫 `.rs`（排除遗留 worktree 副本与构建产物）。"""
    sources: list[Path] = []
    for rel in SCAN_DIRS:
        base = root / rel
        if not base.is_dir():
            continue
        for path in sorted(base.rglob("*.rs")):
            if _is_excluded(root, path):
                continue
            sources.append(path)
    return sources


def collect_tests_dir_sources(root: Path) -> list[Path]:
    """收集独立的 `tests/**/*.rs`（D-47：独立测试目标的自建 schema）。

    与 `collect_sources` 的 `SCAN_DIRS`（各 crate 的 `src/`）分开：这里的文件整份
    都是测试代码，`collect_test_ddl` 依赖的 `#[cfg(test)]` 区域判定不适用，故调用方
    一律以 `force_test=True` 分类。键仍是 `path::item`（`cargo fmt` 无关）。
    """
    tests_dir = root / "tests"
    if not tests_dir.is_dir():
        return []
    return [
        path for path in sorted(tests_dir.rglob("*.rs")) if not _is_excluded(root, path)
    ]


def list_production_dynamic(root: Path) -> int:
    """打印生产区每个动态调用点 `path:line:literal|param|runtime`（供守卫测试消费）。"""
    sources = collect_sources(root)
    test_gated = collect_test_gated_files(sources)
    for path in sources:
        for line_no, region, kind in iter_dynamic_sites(
            path, force_test=path.resolve() in test_gated
        ):
            if region != "production":
                continue
            print(f"{path.relative_to(root).as_posix()}:{line_no}:{kind}")
    return 0


def list_test_dynamic(root: Path) -> int:
    """打印 **test 区**每个动态调用点 `path:line:literal|param|runtime`。

    与 `list_production_dynamic` 严格对称（同一个 `iter_dynamic_sites`、同一个
    `collect_test_gated_files`），只是过滤方向相反。

    存在的理由：`dynamic_test` 是四道棘轮之一，但此前**没有对应的列出模式** ——
    要查"测试区到底新增了哪几处"只能靠逐提交二分或临时脚本（2026-10-15 复核就是
    这么定位那 6 处漂移的）。棘轮的每个分区都该能把它计数的**逐点**倒出来，否则
    判红之后的下一步永远要重造轮子。

    扫描面与 ratio 棘轮一致：只含各 crate 的 `src/`（`SCAN_DIRS`），**不含**
    独立测试目录 `tests/`（后者不在该棘轮的扫描范围内）。
    """
    sources = collect_sources(root)
    test_gated = collect_test_gated_files(sources)
    for path in sources:
        for line_no, region, kind in iter_dynamic_sites(
            path, force_test=path.resolve() in test_gated
        ):
            if region != "test":
                continue
            print(f"{path.relative_to(root).as_posix()}:{line_no}:{kind}")
    return 0


# =============================================================================
# D-36 守卫的扫描后端
#
# 两条守卫（`tests/unit/test_ddl_guard_tests.rs` 的 A、
# `tests/integration/insert_column_coverage_tests.rs` 的 B）都需要"源码里的 SQL
# 语句文本 + 它落在生产区还是 test 区 + 它属于哪个模块/函数"。本段是**唯一**
# 实现，守卫只消费它的输出，不自己重写一遍词法扫描。
# =============================================================================

# 建表/改表类 DDL：出现在 test 区就意味着该用例自建 schema，从而看不见迁移
# baseline 的 NOT NULL / CHECK / UNIQUE 约束（D-31 正是这样潜伏的）。
TEST_DDL_RE = re.compile(
    r"\b(CREATE\s+TABLE|CREATE\s+SCHEMA|CREATE\s+INDEX|ALTER\s+TABLE|DROP\s+TABLE|DROP\s+SCHEMA)\b",
    re.IGNORECASE,
)

# 列清单只有在这种形态下才可静态判定（全是裸标识符）。
INSERT_COLUMNS_RE = re.compile(
    r"\bINSERT\s+INTO\s+(?:\"?(?:[A-Za-z_][A-Za-z0-9_]*)\"?\.)?\"?([A-Za-z_][A-Za-z0-9_]*)\"?\s*\(([^()]*)\)",
    re.IGNORECASE | re.DOTALL,
)
IDENT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")

_DECL_RE = re.compile(
    r"\b(?:pub(?:\s*\([^)]*\))?\s+)?"
    r"(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?"
    r"(?:extern\s+\"[^\"]*\"\s+)?"
    r"fn\s+([A-Za-z_][A-Za-z0-9_]*)"
)
_MOD_RE = re.compile(r"\bmod\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{")


def read_string_literal(text: str, i: int) -> tuple[str, int]:
    """读取 `text[i]` 处的字符串字面量，返回 `(内容, 结束下标)`。

    支持 `"…"`（含转义）、`b"…"`、`r"…"`、`r#"…"#`、`r##"…"##`、`br"…"`。
    与 `_starts_string_literal` 的识别范围保持一致。

    普通字面量按 Rust 的**求值语义**解码（不只是"去掉引号"）：常见转义 + 行尾反斜杠
    续行。缓存条目是对求值后的字符串求摘要的，只做字面量切片的解析器会在续行处算错。
    """
    j = i
    raw = False
    if text.startswith("br", j) or text.startswith("rb", j):
        j += 2
        raw = True
    elif j < len(text) and text[j] == "b":
        j += 1
    if j < len(text) and text[j] == "r":
        j += 1
        raw = True
    hashes = 0
    while j < len(text) and text[j] == "#":
        hashes += 1
        j += 1
    if j >= len(text) or text[j] != '"':
        return "", j
    j += 1
    if raw:
        terminator = '"' + "#" * hashes
        end = text.find(terminator, j)
        if end < 0:
            return text[j:], len(text)
        return text[j:end], end + len(terminator)

    out: list[str] = []
    escapes = {
        "n": "\n",
        "t": "\t",
        "r": "\r",
        "0": "\0",
        "\\": "\\",
        '"': '"',
        "'": "'",
    }
    while j < len(text):
        ch = text[j]
        if ch == "\\" and j + 1 < len(text):
            # Rust 的**行尾续行**转义：`\` + 换行 ⇒ 删除该换行，并吞掉下一行的全部
            # 前导空白（Rust reference, STRING_CONTINUE）。
            #
            # 不实现它会让哈希算错：`sqlx` 按**求值后**的字符串建缓存条目，而原样保留
            # 换行与缩进算出的摘要必然对不上 ⇒ `--check-cache-fresh` 对任何用续行写
            # SQL 字面量的文件都报"缓存陈旧"（实际缓存是好的）。见
            # `tests/unit/sqlx_ratio_gate_tests.rs` 的续行用例。
            if text.startswith("\r\n", j + 1) or text[j + 1] == "\n":
                j += 3 if text.startswith("\r\n", j + 1) else 2
                while j < len(text) and text[j] in " \t\r\n":
                    j += 1
                continue
            nxt = text[j + 1]
            out.append(escapes.get(nxt, nxt))
            j += 2
            continue
        if ch == '"':
            return "".join(out), j + 1
        out.append(ch)
        j += 1
    return "".join(out), j


def iter_string_literals(text: str):
    """产出全部字符串字面量 `(起始行号, 内容, 起始下标, 结束下标)`。

    注释内的引号不计：`//` 行注释与 `/* */`（含嵌套）块注释被整体跳过。
    """
    i = 0
    n = len(text)
    line = 1
    while i < n:
        if text.startswith("//", i):
            while i < n and text[i] != "\n":
                i += 1
            continue
        if text.startswith("/*", i):
            depth = 1
            i += 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth += 1
                    i += 2
                elif text.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    if text[i] == "\n":
                        line += 1
                    i += 1
            continue
        if _starts_string_literal(text, i):
            start_line = line
            content, end = read_string_literal(text, i)
            line += text.count("\n", i, end)
            yield start_line, content, i, end
            i = end
            continue
        if text[i] == "\n":
            line += 1
        i += 1


def enclosing_item_names(code: list[str]) -> list[str]:
    """逐行给出该行所处的 `mod`/`fn` 名称路径（`a::b`），无则 `"<file>"`。

    只用花括号深度做栈，不解析 `impl`/`trait` 块（它们没有名字，不参与键）。
    这份近似足以稳定地给出 **`path::item`** 级键，从而避免行号型 allowlist 随
    `cargo fmt` 漂移（`scripts/shell_routes_allowlist.txt` 的前车之鉴）。
    """
    depth = 0
    stack: list[tuple[int, str]] = []
    names: list[str] = []
    for line in code:
        opens = line.count("{")
        closes = line.count("}")
        match = _DECL_RE.search(line) or _MOD_RE.search(line)
        name = match.group(1) if match else None
        if name is not None and opens > closes:
            depth += 1
            stack.append((depth, name))
            depth += opens - 1 - closes
        else:
            depth += opens - closes
        while stack and stack[-1][0] > depth:
            stack.pop()
        names.append("::".join(item for _, item in stack) if stack else "<file>")
    return names


def iter_sql_regions(path: Path, force_test: bool = False):
    """产出 `(行号, 区域, item, 字符串内容)`——**唯一**的"源码 SQL 语句"入口。

    区域判定与计数共用 `iter_region_lines`（先做等长剥离，再按花括号深度分区），
    因此守卫看到的"生产 / test"口径与棘轮完全一致。
    """
    text = path.read_text(encoding="utf-8", errors="ignore")
    code = strip_code(text, pad_comments=True)
    regions = list(iter_region_lines(code, force_test))
    items = enclosing_item_names(code)
    for line_no, region, item, content, _start, _end in _iter_literals_with_item(
        text, items, regions
    ):
        yield line_no, region, item, content


def _iter_literals_with_item(
    text: str, items: list[str], regions: list[tuple[str, bool]]
):
    for start_line, content, start, end in iter_string_literals(text):
        index = start_line - 1
        in_test = regions[index][1] if 0 <= index < len(regions) else False
        item = items[index] if 0 <= index < len(items) else "<file>"
        yield start_line, "test" if in_test else "production", item, content, start, end


def collect_test_ddl(root: Path) -> list[str]:
    """列出 test 区里自建 schema 的 DDL 语句：`path::item:line:VERB`。"""
    sources = collect_sources(root)
    test_gated = collect_test_gated_files(sources)
    hits: list[str] = []
    for path in sources:
        rel = path.relative_to(root).as_posix()
        for line_no, region, item, content in iter_sql_regions(
            path, force_test=path.resolve() in test_gated
        ):
            if region != "test":
                continue
            for match in TEST_DDL_RE.finditer(content):
                hits.append(f"{rel}::{item}:{line_no}:{match.group(1).upper()}")
    return hits


def collect_tests_dir_ddl(root: Path) -> list[str]:
    """列出 `tests/**/*.rs` 里自建 schema 的 DDL：`path::item:line:VERB`（D-47 守卫 A′）。

    与 `collect_test_ddl` 同一套词法/正则实现（`iter_sql_regions` + `TEST_DDL_RE`），
    只是扫描面换成独立测试目录、并整份按 test 区处理。守卫只消费输出，不重写扫描器。
    """
    hits: list[str] = []
    for path in collect_tests_dir_sources(root):
        rel = path.relative_to(root).as_posix()
        for line_no, _region, item, content in iter_sql_regions(path, force_test=True):
            for match in TEST_DDL_RE.finditer(content):
                hits.append(f"{rel}::{item}:{line_no}:{match.group(1).upper()}")
    return hits


def collect_inserts(root: Path) -> list[dict]:
    """抽出生产区所有 `INSERT INTO <table> (<cols>)` 的字面量列清单。

    列清单含非裸标识符（`format!` 拼装、`$1`、函数调用等）时记为
    `"dynamic": true`，由守卫按"未覆盖"处理而不是判通过——这类站点已由 §7 D-14
    登记，作为 allowlist 的显式条目。
    """
    sources = collect_sources(root)
    test_gated = collect_test_gated_files(sources)
    inserts: list[dict] = []
    for path in sources:
        rel = path.relative_to(root).as_posix()
        for line_no, region, item, content in iter_sql_regions(
            path, force_test=path.resolve() in test_gated
        ):
            if region != "production":
                continue
            for match in INSERT_COLUMNS_RE.finditer(content):
                table = match.group(1).lower()
                raw_columns = match.group(2)
                if raw_columns.strip() == "":
                    inserts.append(
                        {
                            "path": rel,
                            "item": item,
                            "line": line_no,
                            "table": table,
                            "columns": [],
                            "dynamic": True,
                        }
                    )
                    continue
                columns = [c.strip().strip('"').lower() for c in raw_columns.split(",")]
                dynamic = any(not IDENT_RE.match(c) for c in columns)
                inserts.append(
                    {
                        "path": rel,
                        "item": item,
                        "line": line_no,
                        "table": table,
                        "columns": [] if dynamic else columns,
                        "dynamic": dynamic,
                    }
                )
    return inserts


# =============================================================================
# COMPAT-06：`.sqlx` 缓存新鲜度断言
#
# `.sqlx/query-<hash>.json` 的文件名 `<hash>` = `sha256(query 字段文本)` 的 hex，
# 而 `query` 字段就是源码里 sqlx 静态宏的 SQL **字面量本身**（1:1，无归一化）。
# 于是可以纯静态地把"源码字面量"映射成"应有的缓存文件名"，与实际 `.sqlx/`
# 的文件名集合比对：缺失即缓存陈旧（改了 SQL 却没重生成缓存）。
#
# 覆盖面：只对"SQL 实参是字符串字面量"的调用点生效；实参是 `concat!`/`format!`/
# 变量等非常量表达式的站点**跳过**（无法静态求值，绝不误报）。缓存**完整性**仍由
# `--compile`（SQLX_OFFLINE 构建）权威证明；本断言是零成本前置哨兵，补上
# `--static` 只能查"存在/非空/被跟踪"抓不到"缓存陈旧"的缺口（COMPAT-06）。
# =============================================================================

# 静态宏名（含 `sqlx::` 限定与裸写法）。`_unchecked` 变体排在前面，避免被更短的
# 前缀抢先匹配；`query_file!` 需读外部 .sql 文件、其哈希口径不同，本仓零使用，故
# 不纳入（若将来引入需另立断言）。
_SQLX_STATIC_MACRO_RE = re.compile(
    r"\b(?:sqlx\s*::\s*)?"
    r"(query_as_unchecked|query_scalar_unchecked"
    r"|query_as|query_scalar|query_unchecked|query)"
    r"\s*!"
)

# 宏名 → SQL 实参在宏实参列表中的下标。`query_as!`/`query_as_unchecked!` 的第 1 个
# 实参是类型，SQL 在第 2 个；其余宏的 SQL 都是第 1 个实参。
_SQLX_SQL_ARG_INDEX = {
    "query": 0,
    "query_unchecked": 0,
    "query_scalar": 0,
    "query_scalar_unchecked": 0,
    "query_as": 1,
    "query_as_unchecked": 1,
}


def _static_arg_offsets(stripped: str, open_paren: int) -> list[int]:
    """返回 `open_paren` 处圆括号内各**顶层实参**的起始下标。

    只在"圆括号深度 == 1 且尖括号深度 == 0"处的 `,` 才切分：`query_as!` 的类型
    实参可能是元组/泛型（`Vec<(i64, String)>`），其中的逗号不能当分隔符。传入的
    `stripped` 须是等长剥离后的文本（字符串/注释已变空格），使下标可映射回原文。
    """
    offsets: list[int] = []
    depth = 0
    angle = 0
    arg_start = open_paren + 1
    i = open_paren
    n = len(stripped)
    while i < n:
        ch = stripped[i]
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth == 0:
                offsets.append(arg_start)
                return offsets
        elif ch == "<":
            angle += 1
        elif ch == ">":
            if angle:
                angle -= 1
        elif ch == "," and depth == 1 and angle == 0:
            offsets.append(arg_start)
            arg_start = i + 1
        i += 1
    offsets.append(arg_start)
    return offsets


def check_cache_fresh(root: Path, cache_dir: Path) -> int:
    """断言每个静态查询字面量都能在 `.sqlx/` 找到对应哈希条目（COMPAT-06）。

    返回 0 = 全命中；1 = 有缺失，或扫描器失效（0 处可核对，防静默假通过）。
    """
    if not cache_dir.is_dir():
        print(f"FAIL: 缺少 {cache_dir}，无法核对缓存新鲜度", file=sys.stderr)
        return 1

    cached: set[str] = set()
    for entry in cache_dir.glob("query-*.json"):
        name = entry.name
        if name.startswith("query-") and name.endswith(".json"):
            cached.add(name[len("query-") : -len(".json")])

    verified = 0
    unverifiable = 0
    missing: list[str] = []

    for path in collect_sources(root):
        text = path.read_text(encoding="utf-8", errors="ignore")
        code = strip_code(text, pad_comments=True)
        stripped = "\n".join(code)

        offsets: list[int] = []
        pos = 0
        for line in code:
            offsets.append(pos)
            pos += len(line) + 1

        rel = path.relative_to(root).as_posix()
        for li, line in enumerate(code):
            for match in _SQLX_STATIC_MACRO_RE.finditer(line):
                macro = match.group(1)
                open_paren = _find_open_paren(stripped, offsets[li] + match.start())
                if open_paren is None:
                    unverifiable += 1
                    continue
                arg_offsets = _static_arg_offsets(stripped, open_paren)
                idx = _SQLX_SQL_ARG_INDEX[macro]
                if idx >= len(arg_offsets):
                    unverifiable += 1
                    continue
                arg = _first_arg_offset(text, arg_offsets[idx])
                if not _starts_string_literal(text, arg):
                    # `concat!`/`format!`/变量等非常量实参：静态无法求值，跳过。
                    unverifiable += 1
                    continue
                content, _end = read_string_literal(text, arg)
                digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
                verified += 1
                if digest not in cached:
                    missing.append(f"{rel}:{li + 1}:{macro}!")

    if verified == 0:
        print(
            "FAIL: 未扫描到任何可静态核对的 sqlx 字面量，扫描器可能已失效",
            file=sys.stderr,
        )
        return 1

    if missing:
        print(
            f"FAIL: {len(missing)} 处源码查询字面量在 {cache_dir.name}/ 找不到对应条目"
            f"（缓存陈旧或未重生成）：",
            file=sys.stderr,
        )
        for site in missing:
            print(f"  {site}", file=sys.stderr)
        print(
            "      修复：bash scripts/ci/sqlx_prepare.sh（.sqlx 的唯一写入入口）",
            file=sys.stderr,
        )
        return 1

    print(
        f"OK: 源码 {verified} 处静态查询字面量全部命中 {cache_dir.name}/ 缓存"
        f"（{unverifiable} 处非字面量实参跳过）"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="SQLx query census (production vs #[cfg(test)])"
    )
    parser.add_argument("--root", default=".", help="仓库根目录（默认当前目录）")
    parser.add_argument(
        "--verbose", action="store_true", help="附 Top-N 文件与分区明细"
    )
    parser.add_argument("--json", action="store_true", help="输出 JSON")
    parser.add_argument("--top", type=int, default=20, help="--verbose 时列出的文件数")
    parser.add_argument(
        "--list-production-dynamic",
        nargs="?",
        const="",
        default=None,
        metavar="ROOT",
        help="列出生产区每个动态调用点 path:line:literal|param|runtime（ROOT 缺省取 --root）",
    )
    parser.add_argument(
        "--list-test-dynamic",
        nargs="?",
        const="",
        default=None,
        metavar="ROOT",
        help="列出 test 区每个动态调用点 path:line:literal|param|runtime（与 --list-production-dynamic 对称）",
    )
    parser.add_argument(
        "--list-test-ddl",
        nargs="?",
        const="",
        default=None,
        metavar="ROOT",
        help="列出 test 区自建 schema 的 DDL：path::item:line:VERB（D-36 守卫 A）",
    )
    parser.add_argument(
        "--list-tests-dir-ddl",
        nargs="?",
        const="",
        default=None,
        metavar="ROOT",
        help="列出 tests/**/*.rs 自建 schema 的 DDL：path::item:line:VERB（D-47 守卫 A′）",
    )
    parser.add_argument(
        "--emit-inserts",
        nargs="?",
        const="",
        default=None,
        metavar="ROOT",
        help="输出生产区全部 INSERT 列清单 JSON（D-36 守卫 B）",
    )
    parser.add_argument(
        "--check-cache-fresh",
        nargs="?",
        const="",
        default=None,
        metavar="ROOT",
        help="断言源码静态查询字面量都能在 .sqlx/ 找到对应哈希条目（COMPAT-06）",
    )
    args = parser.parse_args()

    if args.list_production_dynamic is not None:
        return list_production_dynamic(
            Path(args.list_production_dynamic or args.root).resolve()
        )

    if args.list_test_dynamic is not None:
        return list_test_dynamic(Path(args.list_test_dynamic or args.root).resolve())

    if args.list_test_ddl is not None:
        for hit in collect_test_ddl(Path(args.list_test_ddl or args.root).resolve()):
            print(hit)
        return 0

    if args.list_tests_dir_ddl is not None:
        for hit in collect_tests_dir_ddl(
            Path(args.list_tests_dir_ddl or args.root).resolve()
        ):
            print(hit)
        return 0

    if args.emit_inserts is not None:
        print(
            json.dumps(
                collect_inserts(Path(args.emit_inserts or args.root).resolve()),
                indent=2,
                sort_keys=True,
            )
        )
        return 0

    if args.check_cache_fresh is not None:
        cache_root = Path(args.check_cache_fresh or args.root).resolve()
        return check_cache_fresh(cache_root, cache_root / ".sqlx")

    root = Path(args.root).resolve()
    totals = {
        "dynamic_production": 0,
        "dynamic_test": 0,
        "static_production": 0,
        "static_test": 0,
        "query_builder": 0,
    }
    per_file: list[tuple[int, int, str]] = []

    sources = collect_sources(root)

    test_gated = collect_test_gated_files(sources)

    for path in sources:
        got = census_file(path, force_test=path.resolve() in test_gated)
        for key in totals:
            totals[key] += got[key]
        if got["dynamic_production"] or got["dynamic_test"]:
            per_file.append(
                (
                    got["dynamic_production"],
                    got["dynamic_test"],
                    str(path.relative_to(root)),
                )
            )

    dynamic = totals["dynamic_production"] + totals["dynamic_test"]
    static = totals["static_production"] + totals["static_test"]
    total = dynamic + static
    ratio = (dynamic / total) if total else 0.0

    summary = {
        **totals,
        "dynamic": dynamic,
        "static": static,
        "total": total,
        "ratio": round(ratio, 4),
    }

    if args.json:
        print(json.dumps(summary, indent=2))
    else:
        for key in (
            "dynamic_production",
            "dynamic_test",
            "static_production",
            "static_test",
            "dynamic",
            "static",
            "query_builder",
            "total",
            "ratio",
        ):
            print(f"{key}={summary[key]}")

    if args.verbose:
        per_file.sort(reverse=True)
        print(f"\n# Top {args.top} files by dynamic (production / test / path)")
        for prod, test, path in per_file[: args.top]:
            print(f"{prod:5d} {test:5d}  {path}")

    if total == 0:
        print("ERROR: 扫描到 0 处 sqlx 调用，扫描范围配置可能已失效", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
