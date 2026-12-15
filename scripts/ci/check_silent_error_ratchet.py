#!/usr/bin/env python3
"""生产路径静默吞错棘轮（P3-2）：仅生产口径、按风险分档、只许下降。

背景
----
旧 `SILENT_IGNORE_RE = let _ =|if let Ok(|unwrap_or_default()` 扫全仓 `*.rs`
（含 `tests/` 与 `#[cfg(test)]`），既把测试夹具算进生产债务，又把
`.ok()` 完全漏在门外；`1c0f703f5` 删除旧度量后，P3-2 变成"无门禁、无权威计数"。

判据
----
1. **仅生产**：只扫 8 个生产源码根；排除路径任一段含 `test` 的测试域文件
   （`tests/`、`db_tests/`、`test_mocks/`、`test_utils.rs`、`*_tests*.rs` 等）
   以及生产文件里的 `#[cfg(test)]` 项区间；注释与字符串先遮蔽。
2. **按风险分档**（每行只归一个吞错档，优先级从高到低）：
   - `DB_SWALLOW`：吞错行含 DB 操作/句柄指示词（`sqlx`、`.execute(`、
     `.fetch_*`、`.query*`、`.begin/commit/rollback/transaction(`、
     `storage/repository/repo/db/pool/conn/tx`）；
   - `DISCARD_LET_UNDERSCORE`：`let _ =`；
   - `SWALLOW_OK`：`.ok()`；
   - `IF_LET_OK`：`if let Ok(`（丢弃 `Err` 分支）；
   - `FALLBACK_DEFAULT`：`unwrap_or_default()`。
3. **防作弊守卫**（防止把吞错改写成 panic 来"消数字"）：`PANIC_UNWRAP`
   （`.unwrap()`）、`PANIC_EXPECT`（`.expect(`）、`PANIC_MACRO`
   （`panic!/unreachable!/todo!/unimplemented!(`）。
4. **任一分档或守卫增长即红**；`--update` 只有在**所有分档都不增长**时才收紧
   基线（单向棘轮，禁止用 `--update` 追认增长）。
5. **不设总数下降配额**：设"N 处必须下降"会诱导把 `?` 改写成 `unwrap()`。

用法
----
    python3 scripts/ci/check_silent_error_ratchet.py                 # 校验
    python3 scripts/ci/check_silent_error_ratchet.py --print         # 逐档逐文件列出
    python3 scripts/ci/check_silent_error_ratchet.py --list DB_SWALLOW  # 列出命中行
    python3 scripts/ci/check_silent_error_ratchet.py --update        # 收紧基线（只许变小）
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
BASELINE = "scripts/ci/silent_error_baseline"

# 与 check_internal_error_detail.py / check_file_size_ratchet.py 同一组生产源码根
# （刻意不含 synapse-test-utils/src：测试夹具不是生产债务）。
ROOTS = (
    "synapse-common/src",
    "synapse-cache/src",
    "synapse-storage/src",
    "synapse-e2ee/src",
    "synapse-federation/src",
    "synapse-services/src",
    "synapse-web/src",
    "src",
)
EXCLUDED = ("/target/", "/.claude/", "/.worktrees/", "/vendor/", "/artifacts/")

SWALLOW_TIERS = (
    "DB_SWALLOW",
    "DISCARD_LET_UNDERSCORE",
    "SWALLOW_OK",
    "IF_LET_OK",
    "FALLBACK_DEFAULT",
)
GUARD_TIERS = ("PANIC_UNWRAP", "PANIC_EXPECT", "PANIC_MACRO")
TIERS = SWALLOW_TIERS + GUARD_TIERS

# 一行可能同时命中多个模式（如 `let _ = x.ok()`）；按固定优先级只归一个吞错档。
# 注意顺序：`.unwrap_or_default()` 不含 `.ok()`，但 `if let Ok(..ok())` 可能同时命中，
# 故优先级由 SWALLOW_TIERS 的顺序决定。
SWALLOW_PATTERNS = (
    ("DISCARD_LET_UNDERSCORE", re.compile(r"\blet\s+_\s*=")),
    ("SWALLOW_OK", re.compile(r"\.ok\s*\(\s*\)")),
    ("IF_LET_OK", re.compile(r"\bif\s+let\s+Ok\s*\(")),
    ("FALLBACK_DEFAULT", re.compile(r"\.unwrap_or_default\s*\(\s*\)")),
)
DB_INDICATOR_RE = re.compile(
    r"sqlx|\.execute\s*\(|\.fetch_(?:one|all|optional|many)\s*\(|"
    r"\.query(?:_as|_scalar)?\s*\(|\.begin\s*\(|\.commit\s*\(|"
    r"\.rollback\s*\(|\.transaction\s*\(|"
    r"\b(?:storage|repository|repo|db|pool|conn|tx)\b"
)
GUARD_PATTERNS = (
    ("PANIC_UNWRAP", re.compile(r"\.unwrap\s*\(\s*\)")),
    ("PANIC_EXPECT", re.compile(r"\.expect\s*\(")),
    ("PANIC_MACRO", re.compile(r"\b(?:panic|unreachable|todo|unimplemented)\s*!\s*\(")),
)

# 遮蔽注释与字符串/字符字面量（保留换行，行号不变）；顺序与 check_doc_metrics
# 的 FN_TOKEN_RE 一致：先注释、再原始字符串、普通字符串、字符字面量。
MASK_RE = re.compile(
    r"//[^\n]*|/\*[\s\S]*?\*/|b?r(#*)\"[\s\S]*?\"\1|b?\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])'",
    re.S,
)
CFG_TEST_RE = re.compile(r"^\s*#\[cfg\(test\)\]")
BASELINE_LINE_RE = re.compile(r"^([A-Z0-9_]+)=(\d+)$")


def mask_code(text: str) -> str:
    """抹掉字符串/字符字面量与注释（保留换行，行号不变）。"""
    return MASK_RE.sub(lambda m: re.sub(r"[^\n]", " ", m.group(0)), text)


def tracked_rust_files() -> list[str]:
    out = subprocess.run(
        ["git", "ls-files", "*.rs"],
        cwd=REPO,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    return [line for line in out.splitlines() if line]


def is_test_path(rel: str) -> bool:
    """路径任一段含 `test` 即视为测试域（`tests/`、`db_tests/`、`test_mocks/`、
    `test_*.rs`、`*_tests*.rs`、`tests_tokens.rs` 等），不计入生产债务。"""
    return any("test" in part.lower() for part in rel.split("/"))


def is_production_rel(rel: str) -> bool:
    if not rel.endswith(".rs"):
        return False
    if not any(rel.startswith(root + "/") for root in ROOTS):
        return False
    if any(marker in "/" + rel for marker in EXCLUDED):
        return False
    return not is_test_path(rel)


def cfg_test_spans(masked_lines: list[str]) -> list[tuple[int, int]]:
    """返回 `#[cfg(test)]` 项的行号区间（1-based，闭区间）。

    入参是已遮蔽注释/字符串的代码行：注释里或字符串里的 `#[cfg(test)]` 不会误判，
    花括号计数也不受字符串影响。同时覆盖 `#[cfg(test)] mod … { … }` 与
    `#[cfg(test)] fn/impl/… { … }`、`#[cfg(test)] use …;` 等单条具名项。
    """
    spans: list[tuple[int, int]] = []
    for idx, line in enumerate(masked_lines):
        if not CFG_TEST_RE.match(line):
            continue
        for probe in range(idx + 1, min(idx + 5, len(masked_lines))):
            if not masked_lines[probe].strip():
                continue
            if "{" in masked_lines[probe]:
                depth = 0
                started = False
                for cursor in range(probe, len(masked_lines)):
                    depth += masked_lines[cursor].count("{")
                    depth -= masked_lines[cursor].count("}")
                    if "{" in masked_lines[cursor]:
                        started = True
                    if started and depth <= 0:
                        spans.append((idx + 1, cursor + 1))
                        break
            else:
                for cursor in range(probe, len(masked_lines)):
                    if ";" in masked_lines[cursor]:
                        spans.append((idx + 1, cursor + 1))
                        break
            break
    return spans


def _classify_line(line: str) -> str | None:
    """返回该（已遮蔽）行的吞错档；无吞错返回 None。"""
    if not any(pattern.search(line) for _, pattern in SWALLOW_PATTERNS):
        return None
    if DB_INDICATOR_RE.search(line):
        return "DB_SWALLOW"
    for tier, pattern in SWALLOW_PATTERNS:
        if pattern.search(line):
            return tier
    return None


def scan_text(rel: str, text: str) -> dict[str, list[int]]:
    """对该文件分档扫描，返回 `{tier: [1-based 行号…]}`（纯函数，仅生产口径）。"""
    if not is_production_rel(rel):
        return {}
    masked = mask_code(text).splitlines()
    spans = cfg_test_spans(masked)
    hits: dict[str, list[int]] = {}
    for idx, line in enumerate(masked):
        lineno = idx + 1
        if any(start <= lineno <= end for start, end in spans):
            continue
        swallow = _classify_line(line)
        if swallow is not None:
            hits.setdefault(swallow, []).append(lineno)
        for tier, pattern in GUARD_PATTERNS:
            if pattern.search(line):
                hits.setdefault(tier, []).append(lineno)
    return hits


def collect() -> dict[str, dict[str, int]]:
    """返回 `{tier: {file: count}}`。"""
    buckets: dict[str, dict[str, int]] = {tier: {} for tier in TIERS}
    for rel in tracked_rust_files():
        if not is_production_rel(rel):
            continue
        try:
            text = (REPO / rel).read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for tier, linenos in scan_text(rel, text).items():
            if linenos:
                buckets[tier][rel] = len(linenos)
    return buckets


def totals(buckets: dict[str, dict[str, int]]) -> dict[str, int]:
    return {tier: sum(files.values()) for tier, files in buckets.items()}


def read_baseline() -> dict[str, int]:
    path = REPO / BASELINE
    values: dict[str, int] = {}
    if not path.exists():
        return values
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        match = BASELINE_LINE_RE.match(line)
        if not match:
            print(f"FAIL {BASELINE}: `{line}` 不是 TIER=N", file=sys.stderr)
            raise SystemExit(1)
        values[match.group(1)] = int(match.group(2))
    return values


def write_baseline(current: dict[str, int]) -> None:
    lines = [
        "# 生产路径静默吞错棘轮（见 scripts/ci/check_silent_error_ratchet.py）。",
        "# 仅生产口径：排除路径含 test 的测试域文件与 #[cfg(test)] 项区间。",
        "# 只许下降：任一分档或防作弊守卫增长即红；--update 只收紧、不追认增长。",
        "# 不设总数下降配额（设配额会诱导把 `?` 改写成 `unwrap()`）。",
        "",
    ]
    lines += [f"{tier}={current[tier]}" for tier in TIERS]
    (REPO / BASELINE).write_text("\n".join(lines) + "\n", encoding="utf-8")


def list_sites(tier: str) -> int:
    if tier not in TIERS:
        print(f"FAIL 未知分档 `{tier}`（可用：{', '.join(TIERS)}）", file=sys.stderr)
        return 1
    for rel in tracked_rust_files():
        if not is_production_rel(rel):
            continue
        try:
            text = (REPO / rel).read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        linenos = scan_text(rel, text).get(tier, [])
        source = text.splitlines()
        for lineno in linenos:
            snippet = source[lineno - 1].strip() if lineno <= len(source) else ""
            print(f"{rel}:{lineno}: {snippet}")
    return 0


def main(argv: list[str]) -> int:
    if "--list" in argv:
        index = argv.index("--list")
        if index + 1 >= len(argv):
            print("FAIL --list 需要一个分档名", file=sys.stderr)
            return 1
        return list_sites(argv[index + 1])

    buckets = collect()
    current = totals(buckets)

    if "--print" in argv:
        for tier in TIERS:
            print(f"{tier} = {current[tier]}")
            for rel, count in sorted(buckets[tier].items()):
                print(f"  {count:3d}  {rel}")
        print(f"合计 = {sum(current.values())}")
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
        worse = [tier for tier in TIERS if current[tier] > baseline.get(tier, 0)]
        if worse:
            detail = ", ".join(
                f"{tier} {baseline.get(tier, 0)} → {current[tier]}" for tier in worse
            )
            print(
                f"FAIL --update 只能收紧：{detail}\n"
                "新增静默吞错/panic 不是「更新基线」能批准的事 —— 用 `?` + 上下文传播，"
                "不得改成 `unwrap()` / `expect()` 来消数字。",
                file=sys.stderr,
            )
            return 1
        write_baseline(current)
        print(f"OK 基线已收紧：{current}")
        return 0

    problems: list[str] = []
    for tier in TIERS:
        before = baseline.get(tier, 0)
        after = current[tier]
        if after > before:
            problems.append(f"{tier} 从 {before} 增到 {after}（+{after - before}）")
    if problems:
        print(
            "FAIL 生产路径静默吞错/panic 增加：\n  - " + "\n  - ".join(problems),
            file=sys.stderr,
        )
        print(
            "  定位：`python3 scripts/ci/check_silent_error_ratchet.py --print` 逐文件列出，"
            "或 `--list DB_SWALLOW` 看命中行。\n"
            "  DB 吞错优先改 `?` + 上下文（ApiError::internal_with_cause / tracing::warn），"
            "不得用 `unwrap()` / `expect()` 规避。",
            file=sys.stderr,
        )
        return 1

    lowered = [tier for tier in TIERS if current[tier] < baseline.get(tier, 0)]
    summary = " / ".join(f"{tier} {current[tier]}" for tier in TIERS)
    if lowered:
        print(f"OK 生产静默吞错未增加（{summary}）")
        print("NOTE 有分档下降，可跑 --update 收紧基线：" + ", ".join(lowered))
    else:
        print(f"OK 生产静默吞错未增加（{summary}）")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
