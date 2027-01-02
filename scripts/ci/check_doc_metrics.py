#!/usr/bin/env python3
"""文档度量一致性门禁 —— 规模数字只能由脚本从真源算出，文档不得手抄。

── 为什么存在 ──────────────────────────────────────────────────────────────
审计（`docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md` TEST-07 / DOC-02 / DOC-09 /
PERF-12 / DOC-07）的核心判据是「同一事实多份表示」：测试文件数在四处文档里各写一份，
索引数在 `migrations/INDEXES.md` 里手写一份。只要有人新增一个测试文件，四处就开始
说谎，而且**没有任何东西会红** —— 这是本仓最常见的"文档腐烂"形态。

数字漂移史（同一条事实，五个读数）：`342 → 347 → 349 → 351(裸 grep，含注释行)`，
真实值现在是 **343**（口径见 `baseline_index_names()`）。

── 判据 ────────────────────────────────────────────────────────────────────
1. **块**（`<!-- doc-metrics:start --> … :end -->`）内每个 `KEY = VALUE`：
   KEY 必须是已知度量（防"文档自造一个数字"），VALUE 必须等于真源实算值。
2. **受管键**（`BLOCKS` 里列出的）在该块的文档里**必须出现**（防"新增度量后忘了写"）。
3. **内联锚点**（`INLINE_SITES`）：正则里的 `(?P<v>\\d+)` 必须等于度量值。
   正则**不匹配**也算 FAIL —— 说明那句话被改写了，需要同步更新本文件的 spec
   （这是有意的：让"改文案"这件事无法静默抛下数字）。
4. 内联锚点所在文件**不存在**（`.trae/` 被 gitignore，CI checkout 里就没有）⇒ 打印
   `SKIP` 而不失败。这与 `docs-quality-gate.yml` 对 `.trae/` 的既定处理一致：宁可
   在 CI 不检查，也不要为了「看起来覆盖了」写一条永远红的或永远绿的守卫。
5. **快照口径**：内容型度量（行数、逐行扫描）与文档正文**两边都读暂存区**
   （`index_blobs()`），不读工作区。本脚本在 pre-commit 里跑，而工作区常带
   **别人尚未暂存的改动** —— 读磁盘会让同一份提交在不同人的工作区里时红时绿
   （2026-12-04 实测：一次纯文档提交被在途 `.rs` 重构顶红，另有 5 处误报来自
   他人未暂存的文档改动）。未跟踪的文档（`.trae/` 等）仍回退到工作区。
6. **不重抄算法、不跑重工具**：`clippy allow` / `sleep` / 门禁可达性 / `updated_ts` /
   鉴权覆盖各自已有一道门禁在算，本文件一律 import 它们的纯函数（口径不会分叉）；
   依赖分裂与重复率不跑 `cargo tree` / `jscpd`（分钟级，且文档车道零 cargo 依赖），
   读棘轮基线 —— 那两道门禁只在"当前值 == 基线"时绿，基线就是本车道能读的真值。

── 用法 ────────────────────────────────────────────────────────────────────
    python3 scripts/ci/check_doc_metrics.py            # 检查（默认）
    python3 scripts/ci/check_doc_metrics.py --print    # 打印可直接粘贴的块
    python3 scripts/ci/check_doc_metrics.py -v         # 附带每个度量的算法说明

改完文档后**不要手改数字**：跑 `--print` 粘贴，再跑一次本脚本复验。
"""

from __future__ import annotations

import argparse
import functools
import importlib.util
import json
import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
BLOCK_BEGIN = "<!-- doc-metrics:start -->"
BLOCK_END = "<!-- doc-metrics:end -->"

# baseline SQL 的索引解析口径，**逐字镜像**
# `tests/unit/migration_consistency_tests.rs::baseline_declares_each_object_exactly_once`
# 的四种前缀。两处口径一旦分叉，守卫测试与本文档门禁会给出两个"权威"数字，
# 那正是本轮要消灭的东西（判据 1）。
INDEX_PREFIXES = (
    "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS ",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS ",
    "CREATE UNIQUE INDEX IF NOT EXISTS ",
    "CREATE INDEX IF NOT EXISTS ",
)
BASELINE_SQL = "migrations/00000000_unified_schema_v12.sql"
INDEXES_DOC = "migrations/INDEXES.md"
AUDIT_DOC = "docs/audit/COMPREHENSIVE_AUDIT_2026-10-22.md"


def git_files(*pathspecs: str) -> list[str]:
    """受版本控制的文件清单（域与审计口径一致：排除 `target/` 与未跟踪文件）。"""
    proc = subprocess.run(
        ["git", "-C", str(REPO), "ls-files", *pathspecs],
        capture_output=True,
        text=True,
        check=True,
    )
    return [line for line in proc.stdout.splitlines() if line.strip()]


@functools.lru_cache(maxsize=4)
def index_blobs(pathspec: str) -> dict[str, bytes]:
    """按 **暂存区** 取文件内容（一次 `git cat-file --batch`，完全不读磁盘）。

    为什么不是工作区：本脚本在 pre-commit 里跑，而工作区经常带着**别人尚未暂存的
    改动**。2026-12-04 实测：一次纯文档提交被另一进程在途的 `.rs` 重构顶红
    （文档写 545,352，工作区实测 545,327，差的 25 行与本次提交无关），而 545,352
    恰好等于对方**已暂存**的版本。门禁要守的是「文档数字 == 这次提交会包含的版本」，
    不是「== 此刻磁盘上的任何东西」，否则同一提交在不同人的工作区里时红时绿。

    附带修掉一类崩溃：工作区已删除、尚未暂存的文件仍在 `git ls-files` 里，
    读磁盘会 `FileNotFoundError`；index 里它已经不在了。
    """
    listed = subprocess.run(
        ["git", "-C", str(REPO), "ls-files", "-s", "-z", pathspec],
        capture_output=True,
        check=True,
    ).stdout
    entries: dict[str, str] = {}  # 路径 → 对象 id（冲突时优先 stage 0）
    for record in listed.split(b"\0"):
        if not record:
            continue
        meta, _, raw_path = record.partition(b"\t")
        parts = meta.split(b" ")
        if len(parts) != 3:
            continue
        oid, stage = parts[1].decode(), parts[2]
        path = raw_path.decode("utf-8", errors="surrogateescape")
        if stage == b"0" or path not in entries:
            entries[path] = oid
    if not entries:
        return {}
    batch = subprocess.run(
        ["git", "-C", str(REPO), "cat-file", "--batch"],
        input=("\n".join(sorted(set(entries.values()))) + "\n").encode(),
        capture_output=True,
        check=True,
    ).stdout
    body: dict[str, bytes] = {}
    pos = 0
    while pos < len(batch):
        eol = batch.index(b"\n", pos)
        header = batch[pos:eol].split(b" ")
        if len(header) == 3 and header[1] == b"blob":
            size = int(header[2])
            start = eol + 1
            body[header[0].decode()] = batch[start : start + size]
            pos = start + size + 1
        else:  # `missing` / 非 blob：跳过这一条
            pos = eol + 1
    return {path: body[oid] for path, oid in entries.items() if oid in body}


def index_lines(rel_path: str) -> int:
    """单个文件在暂存区的行数（按 `\\n` 计数，等同文档里的 `wc -l`）。"""
    blob = index_blobs(rel_path).get(rel_path)
    if blob is None:
        raise SystemExit(
            f"FAIL {rel_path}: 暂存区里没有这个文件（度量真源变了，先修本脚本）"
        )
    return blob.count(b"\n")


def doc_text(rel_path: str) -> str | None:
    """文档正文：优先取**暂存区**版本（这次提交会写进去的那份），未跟踪时回退工作区。

    与 `index_blobs()` 同一个理由：工作区里可能躺着**别人尚未暂存的文档改动**
    （2026-12-04 实测：审计文档被另一进程改动后，本门禁把 5 处与本次提交无关的
    数字报成漂移）。两边都取同一份快照，比较才有意义。
    """
    blob = index_blobs(rel_path).get(rel_path)
    if blob is not None:
        return blob.decode("utf-8", errors="replace")
    path = REPO / rel_path
    return path.read_text(encoding="utf-8") if path.exists() else None


def _rs_under(prefix: str) -> int:
    return sum(
        1 for p in git_files("tests") if p.startswith(prefix) and p.endswith(".rs")
    )


def baseline_index_names() -> list[str]:
    """按守卫测试口径解析基线 SQL 的索引名（跳过整行注释，只认四种前缀）。"""
    blobs = index_blobs(BASELINE_SQL)
    text = blobs.get(BASELINE_SQL, (REPO / BASELINE_SQL).read_bytes()).decode("utf-8")
    names: list[str] = []
    for line in text.splitlines():
        stripped = line.lstrip()
        if stripped.startswith("--"):
            continue
        for prefix in INDEX_PREFIXES:
            if stripped.startswith(prefix):
                rest = stripped[len(prefix) :]
                m = re.match(r"[^\s(;]+", rest)
                if m:
                    names.append(m.group(0))
                break
    return names


def indexes_doc_rows() -> int:
    """`INDEXES.md` 人工表里登记的索引行数（含划删除线的历史行，它们是文档事实）。"""
    blobs = index_blobs(INDEXES_DOC)
    text = blobs.get(INDEXES_DOC, (REPO / INDEXES_DOC).read_bytes()).decode("utf-8")
    return len(
        re.findall(
            r"^\|\s*[A-Za-z_][A-Za-z0-9_]*\s*\|\s*~{0,2}\s*idx_[A-Za-z0-9_]+\s*~{0,2}\s*\|",
            text,
            re.MULTILINE,
        )
    )


def _json_int(rel: str, dotted: str) -> int:
    """读 JSON 里的整数字段（`dotted` 支持 `counts.routes` 这种一层的点号路径）。"""
    node: object = json.loads((REPO / rel).read_text(encoding="utf-8"))
    for part in dotted.split("."):
        if not isinstance(node, dict) or part not in node:
            raise SystemExit(
                f"FAIL {rel}: 缺少字段 {dotted!r}（度量真源变了，先修本脚本）"
            )
        node = node[part]
    if not isinstance(node, int):
        raise SystemExit(f"FAIL {rel}: {dotted} 不是整数而是 {type(node).__name__}")
    return node


def derived_table_rows() -> int:
    """`derived_route_table_*.inc.rs` 里 `rows.push(DerivedRoute` 的行数（去重前）。

    这个数只出现在文档的"981 行去重为 979 条"这句解释里 —— 它是**生成物**的属性，
    不是路由面的属性，所以不能从 `ROUTE_HANDLERS.json` 推。多 profile 会把同一条
    `(method, path)` 推两次，差额就是文档里说的"孪生行"。
    """
    total = 0
    for path in sorted(
        (REPO / "synapse-web/src/routes").glob("derived_route_table_*.inc.rs")
    ):
        total += sum(
            1
            for line in path.read_text(encoding="utf-8").splitlines()
            if "rows.push(DerivedRoute" in line
        )
    return total


# ── 审计 §0.1 的度量 ────────────────────────────────────────────────────────
# 这些数字各有一道门禁在算（clippy allow / sleep / 门禁可达性 / updated_ts …），
# 但**审计报告里的那一份**以前没有任何东西看着：2026-12 实测已漂到
# clippy 1381 文件（真值 1384）、门禁脚本 72（真值 73）、重复率 5.22（基线 5.13），
# 而所有门禁全绿 —— 又一处"门禁绿、报告假"。
#
# 口径不在这里重写：一律 import 对应门禁脚本的**纯函数**。两份算法从第一行就会
# 分叉，那正是本脚本要消灭的东西。唯一差别是快照：`.rs` 内容读暂存区（见
# `index_blobs()`），因此 clippy / sleep 的扫描包一层"用暂存区文本喂给它的分类器"。

# 审计 §二「>300 行生产函数」的口径：先抹字面量、再抹注释（顺序不能反），再配对
# 花括号。测试上下文按 `#[cfg(test)]` 与 `tests/` 路径识别。
FN_TOKEN_RE = re.compile(
    r"//[^\n]*|/\*[\s\S]*?\*/|b?r(#*)\"[\s\S]*?\"\1|b?\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])'",
    re.S,
)
FN_DECL_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+(\w+)"
)
TEST_PATH_RE = re.compile(
    r"(^|/)tests?/|_tests\.rs|test_isolation|test-utils|derived_route_table"
)

# 审计 §0.1「生产静默吞错」口径已由 `check_silent_error_ratchet.py` 接管：
# 仅生产根、排除测试域与 #[cfg(test)] 项，按风险分档（DB 吞错 / let _ / .ok() /
# if let Ok / unwrap_or_default）并带 panic 防作弊守卫。旧全仓 grep 正则已废弃。


@functools.lru_cache(maxsize=None)
def _gate(name: str, rel: str):
    """按路径加载同仓门禁脚本，只取它的纯函数（不执行它的 main）。"""
    spec = importlib.util.spec_from_file_location(name, REPO / rel)
    if spec is None or spec.loader is None:
        raise SystemExit(f"FAIL 无法加载 {rel}（度量真源变了，先修本脚本）")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@functools.lru_cache(maxsize=1)
def clippy_allow() -> tuple[int, int, int, int]:
    """(allow 处数, 参与扫描的文件数, 无理由处数, 无理由文件数)。

    复用 `check_clippy_allow_ratchet.py` 的分类器（`_scan_text` 是纯函数：文本进、
    站点出），只是把输入换成暂存区快照。
    """
    mod = _gate("clippy_allow_ratchet", "scripts/ci/check_clippy_allow_ratchet.py")
    sites = []
    files = 0
    for rel, blob in index_blobs("*.rs").items():
        if not any(rel.startswith(root + "/") for root in mod.ROOTS):
            continue
        if any(marker in "/" + rel for marker in mod.EXCLUDED):
            continue
        files += 1
        sites.extend(mod._scan_text(blob.decode("utf-8", errors="replace"), rel))
    unjustified = mod.unjustified_counts(sites)
    return len(sites), files, sum(unjustified.values()), len(unjustified)


@functools.lru_cache(maxsize=1)
def sleep_buckets() -> dict[str, int]:
    """`sleep` 站点按 `check_sleep_ratchet.collect()` 的口径分桶（输入为暂存区文本）。"""
    mod = _gate("sleep_ratchet", "scripts/ci/check_sleep_ratchet.py")
    counts = {"PROD": 0, "TEST_INLINE": 0, "TEST_FILE": 0}
    for rel, blob in index_blobs("*.rs").items():
        lines = blob.decode("utf-8", errors="replace").splitlines()
        test_file = mod.is_test_file(rel)
        spans = [] if test_file else mod.cfg_test_spans(lines)
        for lineno, line in enumerate(lines, 1):
            if line.lstrip().startswith("//") or not mod.SLEEP_RE.search(line):
                continue
            if test_file:
                counts["TEST_FILE"] += 1
            elif any(start <= lineno <= end for start, end in spans):
                counts["TEST_INLINE"] += 1
            else:
                counts["PROD"] += 1
    return counts


@functools.lru_cache(maxsize=1)
def big_rs_files() -> tuple[int, int]:
    """>2000 行的 `.rs` 个数，以及其中生产文件（非测试/非生成）的个数。"""
    over = [
        rel for rel, blob in index_blobs("*.rs").items() if blob.count(b"\n") > 2000
    ]
    return len(over), sum(1 for rel in over if not TEST_PATH_RE.search(rel))


@functools.lru_cache(maxsize=1)
def silent_error_prod() -> dict[str, int]:
    """生产口径静默吞错分档计数（输入为暂存区文本，复用新门禁的纯函数）。"""
    mod = _gate("silent_error_ratchet", "scripts/ci/check_silent_error_ratchet.py")
    counts = {tier: 0 for tier in mod.TIERS}
    scanned = 0
    files_with_hits: set[str] = set()
    for rel, blob in index_blobs("*.rs").items():
        if not mod.is_production_rel(rel):
            continue
        scanned += 1
        text = blob.decode("utf-8", errors="replace")
        for tier, linenos in mod.scan_text(rel, text).items():
            counts[tier] += len(linenos)
            if tier in mod.SWALLOW_TIERS and linenos:
                files_with_hits.add(rel)
    counts["SITES"] = sum(counts[tier] for tier in mod.SWALLOW_TIERS)
    counts["FILES"] = len(files_with_hits)
    counts["SCANNED_FILES"] = scanned
    return counts


def _mask_code(text: str) -> str:
    """抹掉字符串/字符字面量与注释（保留换行，行号不变）。"""
    return FN_TOKEN_RE.sub(lambda m: re.sub(r"[^\n]", " ", m.group(0)), text)


def _cfg_test_spans(lines: list[str]) -> list[tuple[int, int]]:
    """`#[cfg(test)]` 标注块的 (起始行, 结束行)，0-based，闭区间。"""
    stack: list[tuple[int, bool]] = []
    spans: list[tuple[int, int]] = []
    pending = False
    for index, line in enumerate(lines):
        if re.match(r"^\s*#\[cfg\(test\)\]", line):
            pending = True
        for char in line:
            if char == "{":
                stack.append((index, pending))
                pending = False
            elif char == "}" and stack:
                open_line, is_test = stack.pop()
                if is_test:
                    spans.append((open_line, index))
        if line.strip() and not line.strip().startswith("#["):
            pending = False
    return spans


def _function_lengths_by_context() -> tuple[list[int], list[int]]:
    """(生产区函数行数, `#[cfg(test)]` 内函数行数)。同一套花括号配对口径，按上下文分桶。"""
    production: list[int] = []
    inline_tests: list[int] = []
    for rel, blob in index_blobs("*.rs").items():
        if TEST_PATH_RE.search(rel):
            continue
        lines = _mask_code(blob.decode("utf-8", errors="replace")).split("\n")
        spans = _cfg_test_spans(lines)
        for index, line in enumerate(lines):
            if not FN_DECL_RE.match(line):
                continue
            # trait 里的签名声明（`fn f(&self) -> T;`）没有函数体，跳过。
            probe, decl = index, False
            while probe < len(lines) and probe < index + 15 and "{" not in lines[probe]:
                decl, probe = decl or ";" in lines[probe], probe + 1
            if decl:
                continue
            depth, started, end = 0, False, None
            for cursor in range(index, len(lines)):
                for char in lines[cursor]:
                    if char == "{":
                        depth, started = depth + 1, True
                    elif char == "}" and started:
                        depth -= 1
                        if depth == 0:
                            end = cursor + 1
                            break
                if end:
                    break
            if not end:
                continue
            target = (
                inline_tests
                if any(start <= index <= stop for start, stop in spans)
                else production
            )
            target.append(end - index)
    return production, inline_tests


@functools.lru_cache(maxsize=1)
def long_production_functions() -> tuple[int, int]:
    """(>300 行的生产函数个数, 其中最长者行数)。口径见审计 §二。"""
    production, _ = _function_lengths_by_context()
    over = [length for length in production if length >= 300]
    return len(over), max(over, default=0)


@functools.lru_cache(maxsize=1)
def max_test_function_lines() -> int:
    """`#[cfg(test)]` 内最长函数行数 —— 支撑审计「测试上下文无 ≥300 行函数」。"""
    _, inline_tests = _function_lengths_by_context()
    return max(inline_tests, default=0)


@functools.lru_cache(maxsize=1)
def schema_timestamp() -> tuple[int, int]:
    """(`updated_ts BIGINT NOT NULL` 列数, 可空 `updated_ts BIGINT` 列数)。"""
    mod = _gate("schema_timestamp", "scripts/ci/check_schema_timestamp_convention.py")
    blob = index_blobs(mod.SCHEMA).get(mod.SCHEMA)
    if blob is None:
        raise SystemExit(f"FAIL 暂存区里没有 {mod.SCHEMA}（度量真源变了，先修本脚本）")
    strict = loose = 0
    for raw in blob.decode("utf-8", errors="replace").splitlines():
        if raw.lstrip().startswith("--"):
            continue
        for match in mod.OCCURRENCE_RE.finditer(raw):
            if "NOT NULL" in match.group("rest").upper():
                strict += 1
            else:
                loose += 1
    return strict, loose


@functools.lru_cache(maxsize=1)
def route_auth() -> tuple[int, int, int, int]:
    """(路由总数, 带标准提取器, 登记条数, kind=public 条数)。

    与 `check_route_auth.main()` 同一组函数；百分比由本脚本现算（文档引用的就是它）。
    """
    mod = _gate("route_auth", "scripts/contract/check_route_auth.py")
    whitelist = REPO / "scripts" / "contract" / "route_auth_public.txt"
    text = whitelist.read_text(encoding="utf-8") if whitelist.exists() else ""
    entries, _problems = mod.parse_entries(text)
    resolver, routes = mod.load_resolver()
    extractor = sum(1 for key in routes if mod.signature_auth(resolver, key))
    public = sum(1 for kind, _reason in entries.values() if kind == "public")
    return len(routes), extractor, len(entries), public


def gate_script_count() -> int:
    """受版本控制的 `check_*` 门禁脚本数（`check_gate_reachability.py` 的受管集合）。"""
    return sum(
        1
        for path in git_files("scripts")
        if Path(path).name.startswith("check_") and Path(path).suffix in {".py", ".sh"}
    )


def split_dep_groups() -> int:
    """依赖版本分裂组数。

    不跑 `cargo tree`：文档车道（`docs-quality-gate.yml`）零 cargo 依赖，而
    `check_duplicate_deps_ratchet.py` 只在"当前值 == 基线"时绿 —— 基线文件就是本
    车道能读到的那份真值。`--update` 收紧基线会同时顶红这里（正是目的）。
    """
    return _gate(
        "duplicate_deps", "scripts/ci/check_duplicate_deps_ratchet.py"
    ).read_baseline()


def duplication_percentage() -> float:
    """jscpd 重复率（%）。同理不跑 jscpd（分钟级 + 需要 npx），读棘轮基线。"""
    value = _gate(
        "duplication", "scripts/ci/check_duplication_ratchet.py"
    ).read_baseline()
    if value is None:
        raise SystemExit("FAIL 缺少 scripts/ci/duplication_baseline")
    return float(value)


@functools.lru_cache(maxsize=1)
def duplication_context() -> tuple[int, int]:
    """(`clones`, `duplicated_lines`) —— `duplication_baseline` 注释里的复核上下文。

    同样不跑 jscpd：这两个数只在 `--update` 时由棘轮脚本写入，属"已记录实测值"，
    文档只能引用、不能另抄一份（2026-12-13 之前审计 §0.1 就是手抄的机会主义者）。
    """
    rel = "scripts/ci/duplication_baseline"
    blob = index_blobs(rel).get(rel)
    if blob is None:
        raise SystemExit(f"FAIL 暂存区里没有 {rel}（度量真源变了，先修本脚本）")
    match = re.search(
        r"clones=(\d+)\s+duplicated_lines=(\d+)", blob.decode("utf-8", errors="replace")
    )
    if match is None:
        raise SystemExit(
            f"FAIL {rel} 缺少 `clones=<n> duplicated_lines=<n>` 复核上下文行"
        )
    return int(match.group(1)), int(match.group(2))


@functools.lru_cache(maxsize=1)
def file_size_ratchet() -> tuple[int, int]:
    """(参与扫描的 .rs 文件数, 超 `THRESHOLD` 行的文件数)。

    口径与 `check_file_size_ratchet.scan()` 逐条相同（ROOTS / EXCLUDED / `.inc.rs`
    生成物不算），输入换成暂存区快照。行数按它那条"末尾无换行也算一行"的规则数，
    否则恰好卡在阈值上的文件会两边读到不同结论。
    """
    mod = _gate("file_size_ratchet", "scripts/ci/check_file_size_ratchet.py")
    scanned = over = 0
    for rel, blob in index_blobs("*.rs").items():
        if not any(rel.startswith(root + "/") for root in mod.ROOTS):
            continue
        if any(marker in "/" + rel for marker in mod.EXCLUDED):
            continue
        if mod._is_generated(Path(rel).name):
            continue
        scanned += 1
        lines = blob.count(b"\n") + (0 if blob.endswith(b"\n") or not blob else 1)
        over += 1 if lines > mod.THRESHOLD else 0
    return scanned, over


METRICS = {
    "TEST_FILES_TESTS_DIR": lambda: len(git_files("tests")),
    "TEST_FILES_TESTS_DIR_RS": lambda: len(
        [p for p in git_files("tests") if p.endswith(".rs")]
    ),
    "TEST_FILES_UNIT": lambda: _rs_under("tests/unit/"),
    "TEST_FILES_INTEGRATION": lambda: _rs_under("tests/integration/"),
    "TEST_FILES_E2E": lambda: _rs_under("tests/e2e/"),
    "TEST_FILES_PERFORMANCE": lambda: _rs_under("tests/performance/"),
    # 代码规模与配置面行数：两者都只增不减地会在文档里腐坏（对比文档曾长期停在旧值）。
    # 与文档里的可复现命令保持一致：按换行符计数，等同 `cat ... | wc -l`。
    # 读**暂存区**而非工作区：见 `index_blobs()` 的说明（工作区带着他人在途改动）。
    "RS_FILES": lambda: len(index_blobs("*.rs")),
    "RS_LINES": lambda: sum(blob.count(b"\n") for blob in index_blobs("*.rs").values()),
    "CONFIG_MOD_LINES": lambda: index_lines("synapse-common/src/config/mod.rs"),
    "BASELINE_INDEXES": lambda: len(baseline_index_names()),
    "INDEXES_DOC_ROWS": indexes_doc_rows,
    # 路由面：`ROUTE_CONTRACT.md` 的附录是"生成时原样保留"的人工段，里面的条数没有任何
    # 门禁看着（R6 只比对 route-table-sdk 与 fixture，不比对文档文字）。
    # 实测过：正文写 975/968、fixture 三连写 1029/1040/1048，而真值早已是 979/899。
    "ROUTE_TABLE_GOLDEN": lambda: _json_int(
        "docs/openapi/route-table.json", "total_routes"
    ),
    "ROUTE_TABLE_SDK": lambda: _json_int(
        "docs/openapi/route-table-sdk.json", "total_routes"
    ),
    "LIVE_ROUTES": lambda: _json_int(
        "docs/synapse-rust/ROUTE_HANDLERS.json", "counts.routes"
    ),
    "DERIVED_TABLE_ROWS": derived_table_rows,
    # 审计 §0.1「数字真值」的其余行 —— 每一行都必须由这个字典现算，表格里不许手抄。
    "CLIPPY_ALLOW_SITES": lambda: clippy_allow()[0],
    "CLIPPY_ALLOW_FILES": lambda: clippy_allow()[1],
    "CLIPPY_UNJUSTIFIED_SITES": lambda: clippy_allow()[2],
    "CLIPPY_UNJUSTIFIED_FILES": lambda: clippy_allow()[3],
    "SLEEP_SITES": lambda: sum(sleep_buckets().values()),
    "SLEEP_PROD": lambda: sleep_buckets()["PROD"],
    "SLEEP_TEST_INLINE": lambda: sleep_buckets()["TEST_INLINE"],
    "SLEEP_TEST_FILE": lambda: sleep_buckets()["TEST_FILE"],
    "BIG_RS_FILES": lambda: big_rs_files()[0],
    "BIG_PROD_RS_FILES": lambda: big_rs_files()[1],
    # `>2000` 行那一行点名了最大的两个文件：行数也现算（改名即红，不许留旧值）。
    "RTS_MIGRATED_LINES": lambda: index_lines(
        "tests/integration/room_service_tests_migrated.rs"
    ),
    "DERIVED_TABLE_INC_LINES": lambda: index_lines(
        "synapse-web/src/routes/derived_route_table_always.inc.rs"
    ),
    "LONG_PROD_FUNCTIONS": lambda: long_production_functions()[0],
    "MAX_PROD_FUNCTION_LINES": lambda: long_production_functions()[1],
    # 「测试上下文无 ≥300 行函数」此前是手抄的 186，实际最长已降到 172（2026-12-13）。
    "MAX_TEST_FUNCTION_LINES": max_test_function_lines,
    "SPLIT_DEPS_GROUPS": split_dep_groups,
    "GATE_SCRIPTS": gate_script_count,
    "UPDATED_TS_NOT_NULL": lambda: schema_timestamp()[0],
    "UPDATED_TS_NULLABLE": lambda: schema_timestamp()[1],
    "SILENT_PROD_SITES": lambda: silent_error_prod()["SITES"],
    "SILENT_PROD_FILES": lambda: silent_error_prod()["FILES"],
    "SILENT_PROD_SCANNED_FILES": lambda: silent_error_prod()["SCANNED_FILES"],
    "SILENT_PROD_DB_SWALLOW": lambda: silent_error_prod()["DB_SWALLOW"],
    "SILENT_PROD_DISCARD_LET": lambda: silent_error_prod()["DISCARD_LET_UNDERSCORE"],
    "SILENT_PROD_SWALLOW_OK": lambda: silent_error_prod()["SWALLOW_OK"],
    "SILENT_PROD_IF_LET_OK": lambda: silent_error_prod()["IF_LET_OK"],
    "SILENT_PROD_FALLBACK_DEFAULT": lambda: silent_error_prod()["FALLBACK_DEFAULT"],
    "SILENT_PROD_PANIC_UNWRAP": lambda: silent_error_prod()["PANIC_UNWRAP"],
    "SILENT_PROD_PANIC_EXPECT": lambda: silent_error_prod()["PANIC_EXPECT"],
    "SILENT_PROD_PANIC_MACRO": lambda: silent_error_prod()["PANIC_MACRO"],
    "AUTH_ROUTES": lambda: route_auth()[0],
    "AUTH_EXTRACTOR_ROUTES": lambda: route_auth()[1],
    "AUTH_DECLARED_ROUTES": lambda: route_auth()[2],
    "AUTH_PUBLIC_ROUTES": lambda: route_auth()[3],
    "AUTH_COVERAGE_PCT": lambda: round(
        (route_auth()[0] - route_auth()[3]) / route_auth()[0] * 100, 1
    ),
    "AUTH_PUBLIC_PCT": lambda: round(route_auth()[3] / route_auth()[0] * 100, 1),
    "DUP_PERCENTAGE": duplication_percentage,
    # 重复率那一行还带了 clones / duplicated_lines：它们是 `--update` 时写入基线的
    # 复核上下文（不参与判据），文档同样只能引用，不许另抄。
    "DUP_CLONES": lambda: duplication_context()[0],
    "DUP_DUPLICATED_LINES": lambda: duplication_context()[1],
    "FILE_SIZE_SCANNED": lambda: file_size_ratchet()[0],
    "FILE_SIZE_OVER_600": lambda: file_size_ratchet()[1],
}

# 块所在文档 → 该块必须出现的受管键。
BLOCKS: dict[str, tuple[str, ...]] = {
    "TESTING.md": (
        "TEST_FILES_TESTS_DIR",
        "TEST_FILES_TESTS_DIR_RS",
        "TEST_FILES_UNIT",
        "TEST_FILES_INTEGRATION",
        "TEST_FILES_E2E",
        "TEST_FILES_PERFORMANCE",
    ),
    INDEXES_DOC: (
        "BASELINE_INDEXES",
        "INDEXES_DOC_ROWS",
    ),
}

# (文档, 度量键, 正则, 说明) —— 正则必须含一个 `(?P<v>\d+)`。
INLINE_SITES: tuple[tuple[str, str, str, str], ...] = (
    (
        "docs/synapse-rust-vs-synapse-comparison.md",
        "TEST_FILES_TESTS_DIR",
        r"(?P<v>\d+) 个文件（`git ls-files tests",
        "对比文档「测试文件数」行：受管文件总数",
    ),
    (
        "docs/synapse-rust-vs-synapse-comparison.md",
        "TEST_FILES_TESTS_DIR_RS",
        r"其中 `\.rs` (?P<v>\d+) 个",
        "对比文档「测试文件数」行：其中 .rs 数",
    ),
    (
        "docs/synapse-rust-vs-synapse-comparison.md",
        "TEST_FILES_UNIT",
        r"`tests/unit`\((?P<v>\d+) 文件\)",
        "对比文档「测试分层」行：unit",
    ),
    (
        "docs/synapse-rust-vs-synapse-comparison.md",
        "TEST_FILES_INTEGRATION",
        r"`tests/integration`\((?P<v>\d+)\)",
        "对比文档「测试分层」行：integration",
    ),
    (
        "docs/synapse-rust-vs-synapse-comparison.md",
        "TEST_FILES_E2E",
        r"`tests/e2e`\((?P<v>\d+)\)",
        "对比文档「测试分层」行：e2e",
    ),
    (
        "docs/synapse-rust-vs-synapse-comparison.md",
        "TEST_FILES_PERFORMANCE",
        r"`tests/performance`\((?P<v>\d+)\)",
        "对比文档「测试分层」行：performance",
    ),
    (
        "docs/synapse-rust-vs-synapse-comparison.md",
        "RS_FILES",
        r"(?P<v>[\d,]+) 个 `\.rs`",
        "对比文档「代码规模」行：.rs 文件数",
    ),
    (
        "docs/synapse-rust-vs-synapse-comparison.md",
        "RS_LINES",
        r"`\.rs` / (?P<v>[\d,]+) 行",
        "对比文档「代码规模」行：.rs 总行数",
    ),
    (
        "docs/synapse-rust-vs-synapse-comparison.md",
        "CONFIG_MOD_LINES",
        r"`config/mod\.rs` 1404 → \d+（当前 (?P<v>\d+)）",
        "§10.1 P4-1 行：config/mod.rs 当前行数",
    ),
    (
        ".trae/rules/project_rules.md",
        "TEST_FILES_UNIT",
        r"unit/ +# 单元测试（约 (?P<v>\d+) 个文件）",
        "工作区规则 §9.1：unit 文件数",
    ),
    (
        ".trae/rules/project_rules.md",
        "TEST_FILES_INTEGRATION",
        r"integration/ +# 集成测试（约 (?P<v>\d+) 个文件）",
        "工作区规则 §9.1：integration 文件数",
    ),
    # `ROUTE_CONTRACT.md` 的附录是"生成时原样保留"的人工段 —— 下面的数字以前没人看，
    # 实测已经腐坏到 975/968（真值 979/899）。只锚定"当前值"的表述，历史增量表
    # （E.13/E.14）用 `⚠️ 历史…当时值` 标注，不做锚点。
    (
        "docs/synapse-rust/ROUTE_CONTRACT.md",
        "ROUTE_TABLE_GOLDEN",
        r"golden × default \| \*\*(?P<v>\d+)\*\*",
        "E.12 表：route-table.json（golden × default）条数",
    ),
    (
        "docs/synapse-rust/ROUTE_CONTRACT.md",
        "ROUTE_TABLE_SDK",
        r"sdk × all \| \*\*(?P<v>\d+)\*\*",
        "E.12 表：route-table-sdk.json（sdk × all）条数",
    ),
    (
        "docs/synapse-rust/ROUTE_CONTRACT.md",
        "LIVE_ROUTES",
        r"本文件路由面（\*\*(?P<v>\d+)\*\* 条",
        "附录 B「后端事实源」：当前路由面条数",
    ),
    (
        "docs/synapse-rust/ROUTE_CONTRACT.md",
        "DERIVED_TABLE_ROWS",
        r"(?P<v>\d+) 行去重为 \d+ 条",
        "总览：派生表行数（去重前）",
    ),
    # ── 审计报告 §0.1「数字真值（一律脚本现算）」 ──────────────────────────────
    # 这张表以前是手抄的，2026-12 实测已经漂移：代码规模 1725/571083、测试文件
    # 416/328/137/180、clippy 1381 文件、门禁脚本 72、重复率 5.22% —— 而所有门禁
    # 全绿。现在每一格都必须等于 `METRICS` 的现算值，改数字等于改门禁。
    (
        AUDIT_DOC,
        "RS_FILES",
        r"\| `\.rs` 文件 / 行数 \| \*\*(?P<v>[\d,]+)\*\* /",
        "§0.1 代码规模：.rs 文件数",
    ),
    (
        AUDIT_DOC,
        "RS_LINES",
        r"`\.rs` 文件 / 行数 \| \*\*[\d,]+\*\* / \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 代码规模：.rs 行数",
    ),
    (
        AUDIT_DOC,
        "TEST_FILES_TESTS_DIR",
        r"\| 测试文件 \| \*\*(?P<v>[\d,]+)\*\*（",
        "§0.1 测试文件：受管文件总数",
    ),
    (
        AUDIT_DOC,
        "TEST_FILES_TESTS_DIR_RS",
        r"测试文件 \| \*\*[\d,]+\*\*（`\.rs` \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 测试文件：其中 .rs 数",
    ),
    (AUDIT_DOC, "TEST_FILES_UNIT", r"；unit \*\*(?P<v>\d+)\*\*", "§0.1 测试分层：unit"),
    (
        AUDIT_DOC,
        "TEST_FILES_INTEGRATION",
        r"integration \*\*(?P<v>\d+)\*\* / e2e",
        "§0.1 测试分层：integration",
    ),
    (
        AUDIT_DOC,
        "TEST_FILES_E2E",
        r"e2e \*\*(?P<v>\d+)\*\* / perf",
        "§0.1 测试分层：e2e",
    ),
    (
        AUDIT_DOC,
        "TEST_FILES_PERFORMANCE",
        r"perf \*\*(?P<v>\d+)\*\*）",
        "§0.1 测试分层：perf",
    ),
    (
        AUDIT_DOC,
        "LIVE_ROUTES",
        r"活路由 / 派生表行 \| \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 活路由条数",
    ),
    (
        AUDIT_DOC,
        "DERIVED_TABLE_ROWS",
        r"派生表行 \| \*\*[\d,]+\*\* / \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 派生表行数",
    ),
    (
        AUDIT_DOC,
        "CLIPPY_ALLOW_SITES",
        r"clippy allow \| \*\*(?P<v>\d+) 处",
        "§0.1 clippy allow 处数",
    ),
    (
        AUDIT_DOC,
        "CLIPPY_ALLOW_FILES",
        r"clippy allow \| \*\*\d+ 处 / (?P<v>\d+) 文件",
        "§0.1 clippy allow 参与文件数",
    ),
    (
        AUDIT_DOC,
        "CLIPPY_UNJUSTIFIED_SITES",
        r"无理由 (?P<v>\d+) / \d+\*\*（棘轮基线）",
        "§0.1 clippy 无理由处数",
    ),
    (
        AUDIT_DOC,
        "CLIPPY_UNJUSTIFIED_FILES",
        r"无理由 \d+ / (?P<v>\d+)\*\*（棘轮基线）",
        "§0.1 clippy 无理由文件数",
    ),
    (
        AUDIT_DOC,
        "SLEEP_SITES",
        r"`tokio::time::sleep` \| \*\*(?P<v>\d+)\*\* 站点",
        "§0.1 sleep 站点总数",
    ),
    (
        AUDIT_DOC,
        "SLEEP_PROD",
        r"PROD \*\*(?P<v>\d+)\*\* / TEST_INLINE",
        "§0.1 sleep：PROD",
    ),
    (
        AUDIT_DOC,
        "SLEEP_TEST_INLINE",
        r"TEST_INLINE \*\*(?P<v>\d+)\*\* / TEST_FILE",
        "§0.1 sleep：TEST_INLINE",
    ),
    (
        AUDIT_DOC,
        "SLEEP_TEST_FILE",
        r"TEST_FILE \*\*(?P<v>\d+)\*\*）",
        "§0.1 sleep：TEST_FILE",
    ),
    (
        AUDIT_DOC,
        "BIG_RS_FILES",
        r"`>2000` 行 `\.rs` \| \*\*(?P<v>\d+)\*\*（",
        "§0.1 >2000 行文件数",
    ),
    (
        AUDIT_DOC,
        "BIG_PROD_RS_FILES",
        r"；\*\*生产 (?P<v>\d+)\*\* \|",
        "§0.1 >2000 行里的生产文件数",
    ),
    (
        AUDIT_DOC,
        "LONG_PROD_FUNCTIONS",
        r"`>300` 行生产函数 \| \*\*(?P<v>\d+)\*\*（最大",
        "§0.1 >300 行生产函数个数",
    ),
    (
        AUDIT_DOC,
        "MAX_PROD_FUNCTION_LINES",
        r"最大 `sync_inner` (?P<v>\d+) 行",
        "§0.1 最长生产函数行数",
    ),
    (
        AUDIT_DOC,
        "SPLIT_DEPS_GROUPS",
        r"\| 依赖分裂 \| \*\*(?P<v>\d+) 组\*\*",
        "§0.1 依赖分裂组数",
    ),
    (
        AUDIT_DOC,
        "GATE_SCRIPTS",
        r"`check_\*` 门禁脚本 \| \*\*(?P<v>\d+) 个",
        "§0.1 门禁脚本数",
    ),
    (
        AUDIT_DOC,
        "GATE_SCRIPTS",
        r"全部 (?P<v>\d+) 个 `check_\*` 门禁脚本绿",
        "开头摘要：门禁脚本数",
    ),
    (
        AUDIT_DOC,
        "UPDATED_TS_NOT_NULL",
        r"基线 SQL `updated_ts` \| \*\*(?P<v>\d+) 列\*\*",
        "§0.1 updated_ts 列数",
    ),
    (
        AUDIT_DOC,
        "UPDATED_TS_NOT_NULL",
        r"`NOT NULL` \*\*(?P<v>\d+)\*\* / 可空",
        "§0.1 updated_ts NOT NULL 列数",
    ),
    (
        AUDIT_DOC,
        "UPDATED_TS_NULLABLE",
        r"可空 \*\*(?P<v>\d+)\*\*（可空列已清零）",
        "§0.1 updated_ts 可空列数",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_SITES",
        r"生产 \*\*(?P<v>[\d,]+)\*\* 站点",
        "§0.1 生产静默吞错站点总数",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_FILES",
        r"/ \*\*(?P<v>[\d,]+)\*\* 个文件有命中",
        "§0.1 生产静默吞错有命中文件数",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_SCANNED_FILES",
        r"/ \*\*(?P<v>[\d,]+)\*\* 个文件参与统计",
        "§0.1 生产静默吞错参与统计文件数",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_DB_SWALLOW",
        r"分档：DB \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 生产静默吞错：DB 吞错",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_DISCARD_LET",
        r"`let _` \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 生产静默吞错：let _ 丢弃",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_SWALLOW_OK",
        r"`\.ok\(\)` \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 生产静默吞错：.ok()",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_IF_LET_OK",
        r"`if let Ok` \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 生产静默吞错：if let Ok",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_FALLBACK_DEFAULT",
        r"`unwrap_or_default\(\)` \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 生产静默吞错：unwrap_or_default",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_PANIC_UNWRAP",
        r"`\.unwrap\(\)` \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 防作弊守卫：.unwrap()",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_PANIC_EXPECT",
        r"`\.expect\(\)` \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 防作弊守卫：.expect()",
    ),
    (
        AUDIT_DOC,
        "SILENT_PROD_PANIC_MACRO",
        r"panic 宏 \*\*(?P<v>[\d,]+)\*\*",
        "§0.1 防作弊守卫：panic 宏",
    ),
    (
        AUDIT_DOC,
        "AUTH_ROUTES",
        r"\| 鉴权覆盖 \| \*\*(?P<v>[\d,]+)\*\* 路由",
        "§0.1 鉴权覆盖：路由总数",
    ),
    (
        AUDIT_DOC,
        "AUTH_EXTRACTOR_ROUTES",
        r"：\*\*(?P<v>[\d,]+)\*\* 带提取器",
        "§0.1 鉴权覆盖：带提取器",
    ),
    (
        AUDIT_DOC,
        "AUTH_DECLARED_ROUTES",
        r"/ \*\*(?P<v>[\d,]+)\*\* 登记",
        "§0.1 鉴权覆盖：登记条数",
    ),
    (
        AUDIT_DOC,
        "AUTH_COVERAGE_PCT",
        r"需凭证 \*\*(?P<v>\d+\.\d+)%\*\*",
        "§0.1 鉴权覆盖：需凭证比例",
    ),
    (
        AUDIT_DOC,
        "AUTH_PUBLIC_ROUTES",
        r"真正公开 \*\*(?P<v>\d+)（",
        "§0.1 鉴权覆盖：真正公开条数",
    ),
    (
        AUDIT_DOC,
        "AUTH_PUBLIC_PCT",
        r"（(?P<v>\d+\.\d+)%）",
        "§0.1 鉴权覆盖：真正公开比例",
    ),
    (AUDIT_DOC, "DUP_PERCENTAGE", r"\| 重复率 \| \*\*(?P<v>\d+\.\d+)%", "§0.1 重复率"),
    # 重复率那一行的 clones / 行数：此前手抄、无人看着（2026-12-13 首次接门禁）。
    (
        AUDIT_DOC,
        "DUP_CLONES",
        r"clones (?P<v>\d+)，",
        "§0.1 重复率：clones",
    ),
    (
        AUDIT_DOC,
        "DUP_DUPLICATED_LINES",
        r"clones \d+，(?P<v>\d+) 行",
        "§0.1 重复率：duplicated lines",
    ),
    # `>2000 行` 那一行点名了两个最大文件，行数此前手抄（2026-12-13 首次接门禁）。
    (
        AUDIT_DOC,
        "RTS_MIGRATED_LINES",
        r"`room_service_tests_migrated\.rs` (?P<v>\d+)",
        "§0.1 大文件：room_service_tests_migrated.rs 行数",
    ),
    (
        AUDIT_DOC,
        "DERIVED_TABLE_INC_LINES",
        r"`derived_route_table_always\.inc\.rs` (?P<v>\d+)",
        "§0.1 大文件：derived_route_table_always.inc.rs 行数",
    ),
    # 「测试上下文无 ≥300 行函数」的最长值：此前写 186，实测已 172（2026-12-13）。
    (
        AUDIT_DOC,
        "MAX_TEST_FUNCTION_LINES",
        r"无 ≥300 行函数\*\*（最长 (?P<v>\d+)）",
        "§0.1 测试上下文最长函数",
    ),
    (
        AUDIT_DOC,
        "MAX_TEST_FUNCTION_LINES",
        r"（最长 (?P<v>\d+) 行）",
        "§二 测试上下文最长函数",
    ),
    (
        AUDIT_DOC,
        "DUP_PERCENTAGE",
        r"重复率 (?P<v>\d+\.\d+)% 与基线一致",
        "开头摘要：重复率",
    ),
    (
        AUDIT_DOC,
        "TEST_FILES_TESTS_DIR",
        r"测试文件 408 → \*\*(?P<v>\d+)\*\*",
        "对比段：测试文件总数",
    ),
    (
        AUDIT_DOC,
        "SPLIT_DEPS_GROUPS",
        r"依赖分裂 31 → \*\*(?P<v>\d+)\*\*",
        "对比段：依赖分裂组数",
    ),
    # 附录 A 的"实测通过清单"同样引用这些读数（2026-12 实测 72 与 5.22% 均已过期）。
    (
        AUDIT_DOC,
        "GATE_SCRIPTS",
        r"完整 (?P<v>\d+) 个 `check_\*` 由",
        "附录 A 标题：门禁脚本数",
    ),
    (
        AUDIT_DOC,
        "GATE_SCRIPTS",
        r"check_gate_reachability\.py\s+(?P<v>\d+) 个 check_\*",
        "附录 A：门禁可达性读数",
    ),
    (
        AUDIT_DOC,
        "CLIPPY_ALLOW_SITES",
        r"check_clippy_allow_ratchet\.py\s+(?P<v>\d+) 处",
        "附录 A：clippy allow 读数",
    ),
    (
        AUDIT_DOC,
        "SLEEP_SITES",
        r"check_sleep_ratchet\.py\s+(?P<v>\d+) 站点",
        "附录 A：sleep 读数",
    ),
    (
        AUDIT_DOC,
        "SPLIT_DEPS_GROUPS",
        r"check_duplicate_deps_ratchet\.py\s+(?P<v>\d+) 组",
        "附录 A：依赖分裂读数",
    ),
    (
        AUDIT_DOC,
        "UPDATED_TS_NOT_NULL",
        r"check_schema_timestamp_convention\.py\s+NOT NULL (?P<v>\d+)",
        "附录 A：updated_ts 读数",
    ),
    (
        AUDIT_DOC,
        "DUP_PERCENTAGE",
        r"check_duplication_ratchet\.py\s+(?P<v>\d+\.\d+)%",
        "附录 A：重复率读数",
    ),
    (
        AUDIT_DOC,
        "FILE_SIZE_SCANNED",
        r"check_file_size_ratchet\.py\s+(?P<v>\d+) 文件",
        "附录 A：文件大小扫描数",
    ),
    (
        AUDIT_DOC,
        "FILE_SIZE_OVER_600",
        r"文件 / (?P<v>\d+) 超 600 行",
        "附录 A：超 600 行文件数",
    ),
    # §二 / §三 / §六 的"同义重复句"：同一个读数在正文里再讲一遍，改一处漏一处就会
    # 自相矛盾（2026-12 实测：§六 仍写 72 个门禁，而 §0.1 已改 73）。
    (
        AUDIT_DOC,
        "LONG_PROD_FUNCTIONS",
        r"\*\*(?P<v>\d+) 个生产函数 >300 行\*\*",
        "§二：>300 行生产函数个数",
    ),
    (
        AUDIT_DOC,
        "MAX_PROD_FUNCTION_LINES",
        r"行\*\*（最大 `sync_inner` (?P<v>\d+) 行）",
        "§二：最长生产函数行数",
    ),
    (
        AUDIT_DOC,
        "AUTH_COVERAGE_PCT",
        r"鉴权覆盖 (?P<v>\d+\.\d+)%，",
        "§三：鉴权覆盖比例",
    ),
    (
        AUDIT_DOC,
        "AUTH_PUBLIC_ROUTES",
        r"，(?P<v>\d+) 条公开端点逐条登记",
        "§三：公开端点条数",
    ),
    (
        AUDIT_DOC,
        "GATE_SCRIPTS",
        r"\*\*(?P<v>\d+) 个 `check_\*` 全部可达或已登记",
        "§六：门禁脚本数",
    ),
    (
        AUDIT_DOC,
        "SPLIT_DEPS_GROUPS",
        r"依赖分裂 31 → \*\*(?P<v>\d+) 组\*\*",
        "§六：依赖分裂组数",
    ),
    (
        AUDIT_DOC,
        "BIG_PROD_RS_FILES",
        r"生产 `>2000` 行文件 \*\*(?P<v>\d+) 个\*\*",
        "§六：生产超大文件数",
    ),
    (
        AUDIT_DOC,
        "CLIPPY_UNJUSTIFIED_SITES",
        r"`#\[allow\]` 无理由 \*\*(?P<v>\d+) 处\*\*",
        "§六：clippy 无理由处数",
    ),
    (
        AUDIT_DOC,
        "AUTH_ROUTES",
        r"check_route_auth\.py\s+(?P<v>\d+) 路由",
        "附录 A：鉴权路由总数",
    ),
    (
        AUDIT_DOC,
        "AUTH_COVERAGE_PCT",
        r"/ (?P<v>\d+\.\d+)% 需凭证",
        "附录 A：鉴权覆盖比例",
    ),
)


def compute() -> dict[str, int | float]:
    return {name: fn() for name, fn in METRICS.items()}


def render_block(values: dict[str, int | float]) -> str:
    lines = [BLOCK_BEGIN]
    lines.append(
        "<!-- 本块由 scripts/ci/check_doc_metrics.py --print 生成；手改必红。 -->"
    )
    lines.append("")
    for name in sorted(values):
        lines.append(f"{name}={values[name]}")
    lines.append("")
    lines.append(BLOCK_END)
    return "\n".join(lines)


def check_blocks(
    values: dict[str, int | float], problems: list[str], notes: list[str]
) -> int:
    checked = 0
    for rel, managed in BLOCKS.items():
        text = doc_text(rel)
        if text is None:
            problems.append(f"{rel}: 块声明在这里，但文件不存在")
            continue
        start = text.find(BLOCK_BEGIN)
        end = text.find(BLOCK_END)
        if start < 0 or end < start:
            problems.append(f"{rel}: 缺少 {BLOCK_BEGIN} … {BLOCK_END} 块")
            continue
        body = text[start + len(BLOCK_BEGIN) : end]
        seen: dict[str, int] = {}
        for raw in body.splitlines():
            line = raw.strip()
            if not line or line.startswith("<!--"):
                continue
            m = re.match(r"([A-Z][A-Z0-9_]*)\s*=\s*(-?\d+)$", line)
            if not m:
                problems.append(
                    f"{rel}: 块内无法解析的行 {line!r}（格式必须是 KEY=VALUE）"
                )
                continue
            key, val = m.group(1), int(m.group(2))
            if key not in METRICS:
                problems.append(f"{rel}: 块里的 {key} 不是已知度量（不许自造数字）")
                continue
            if key in seen:
                problems.append(f"{rel}: {key} 在块里出现了两次")
                continue
            seen[key] = val
            checked += 1
            if val != values[key]:
                problems.append(f"{rel}: {key} 写着 {val}，实测 {values[key]}")
        for key in managed:
            if key not in seen:
                problems.append(f"{rel}: 块里缺受管键 {key}（新增度量后忘了写进文档）")
        notes.append(f"{rel}: 块内 {len(seen)} 个度量，受管 {len(managed)} 个")
    return checked


def check_inline(
    values: dict[str, int | float], problems: list[str], notes: list[str]
) -> int:
    checked = 0
    for rel, key, pattern, desc in INLINE_SITES:
        text = doc_text(rel)
        if text is None:
            notes.append(f"SKIP {desc}: {rel} 不存在（gitignore 或不在此 checkout 中）")
            continue
        m = re.search(pattern, text)
        if m is None:
            problems.append(
                f"{rel}: 锚点失效（{desc}）—— 文案被改写了，请同步更新 check_doc_metrics.py 的 spec"
            )
            continue
        checked += 1
        # 百分比度量（重复率、鉴权覆盖率）带小数；整数度量仍按整数比较。
        written = m.group("v").replace(",", "")
        want: int | float = float(written) if "." in written else int(written)
        if want != values[key]:
            problems.append(f"{rel}: {desc} 写着 {m.group('v')}，实测 {values[key]}")
    return checked


def main() -> int:
    ap = argparse.ArgumentParser(description="文档度量一致性门禁")
    ap.add_argument(
        "--print", action="store_true", help="打印可直接粘贴的 doc-metrics 块"
    )
    ap.add_argument(
        "-v", "--verbose", action="store_true", help="列出参与校验的锚点与算法"
    )
    args = ap.parse_args()

    values = compute()

    if args.print:
        print(render_block(values))
        return 0

    problems: list[str] = []
    notes: list[str] = []
    n_block = check_blocks(values, problems, notes)
    n_inline = check_inline(values, problems, notes)

    if args.verbose:
        for note in notes:
            print(f"  {note}")
        print(f"  块内条目 {n_block} 个 / 内联锚点 {n_inline} 个")

    if problems:
        print(f"FAIL 文档度量与真源不一致（{len(problems)} 处）：", file=sys.stderr)
        for p in problems:
            print(f"  - {p}", file=sys.stderr)
        print(
            "\n修法：python3 scripts/ci/check_doc_metrics.py --print 取最新块并粘贴；\n"
            "      内联数字改成 --print 里的同名键值（不要手算）。\n"
            "      注意：本脚本比较的是**暂存区快照**，改完文档先 git add 再复验。",
            file=sys.stderr,
        )
        return 1

    print(
        f"OK 文档度量一致（块内 {n_block} 项 / 内联 {n_inline} 处；"
        f"测试文件 {values['TEST_FILES_TESTS_DIR_RS']} 个 = "
        f"{values['TEST_FILES_UNIT']}/{values['TEST_FILES_INTEGRATION']}/"
        f"{values['TEST_FILES_E2E']}/{values['TEST_FILES_PERFORMANCE']}；"
        f"基线索引 {values['BASELINE_INDEXES']} 条）"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
