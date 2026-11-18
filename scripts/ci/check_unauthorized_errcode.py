#!/usr/bin/env python3
"""`M_UNAUTHORIZED` may only be produced for NON-access-token credentials (BE-2).

背景
----
`ApiError::unauthorized` 产出 `401 M_UNAUTHORIZED`。这个码在 Matrix 规范里
**不属于** C-S 面：客户端 access token 缺失必须是 `M_MISSING_TOKEN`，无效 /
过期 / 已撤销必须是 `M_UNKNOWN_TOKEN`。合法使用它的只有非 access-token 凭据
（federation X-Matrix 签名、复制密钥、OIDC/SAML/OpenID 流程、as_token）。

这条边界原先只写在 `synapse-common/src/error.rs` 的注释里，于是被突破过一次：
签名媒体下载（`synapse-web/src/routes/media/download.rs`）曾返回自造码
`M_UNAUTHORIZED`，直到 2026-11-15 才修。注释不是门禁 —— 本脚本把它变成门禁。

不变式
------
    `synapse-web/src` 与 `synapse-services/src` 下每个构造 `ApiError::unauthorized`
    的文件，都必须在 `scripts/ci/unauthorized_errcode_allowlist.txt` 里带着理由登记。

    只扫 `synapse-web/src` 是不够的（N-02）：`M_UNAUTHORIZED` 的构造点也在服务层，
    而 appservice `as_token`、space 可选鉴权这类 C-S 语义判断发生在 `synapse-services`，
    漏掉那一半会让门禁在残留存在时仍然发绿。

双向判定
--------
* **漏登记**：文件有调用、白名单里没有 ⇒ 红。
* **陈旧登记**：登记的文件已不存在，或已不再调用 ⇒ 红（否则白名单会退化成一揽子豁免）。
* **格式错误**：字段数 / kind 取值 / 空理由 / 重复条目 ⇒ 红。

只看源码 + 白名单，不与 HEAD 比，因此在"改动了契约链文件"的提交里也照跑。~0.1s。

用法
----
    python3 scripts/ci/check_unauthorized_errcode.py             # 门禁
    python3 scripts/ci/check_unauthorized_errcode.py --self-test  # 红/绿自证
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
SCAN_ROOTS = (ROOT / "synapse-web" / "src", ROOT / "synapse-services" / "src")
ALLOWLIST = ROOT / "scripts" / "ci" / "unauthorized_errcode_allowlist.txt"

# `ApiError::unauthorized(` 是唯一的构造入口（其它写法如 `ApiError::Unauthorized`
# 不存在于本仓）；`\b` 防止误匹配 `unauthorized_xxx`。
PATTERN = re.compile(r"ApiError::unauthorized\b")

KINDS = ("federation", "oidc", "appservice", "other")


def is_comment(line: str) -> bool:
    """只跳过纯注释行：注释里提到该函数不算使用，否则文档会制造假红。"""
    stripped = line.strip()
    return stripped.startswith("//")


def parse_allowlist(text: str) -> tuple[dict[str, tuple[str, str]], list[str]]:
    """`{path: (kind, reason)}` plus format problems."""
    entries: dict[str, tuple[str, str]] = {}
    problems: list[str] = []
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = raw.split("\t")
        if len(parts) != 3:
            problems.append(
                f"line {number}: expected `path<TAB>kind<TAB>reason`, got {len(parts)} field(s)"
            )
            continue
        path, kind, reason = (part.strip() for part in parts)
        if not path:
            problems.append(f"line {number}: empty path")
        elif kind not in KINDS:
            problems.append(f"line {number}: kind {kind!r} not in {KINDS}")
        elif not reason:
            problems.append(f"line {number}: empty reason")
        elif path in entries:
            problems.append(f"line {number}: duplicate entry for {path}")
        else:
            entries[path] = (kind, reason)
    return entries, problems


def scan(root: Path) -> dict[str, list[int]]:
    """`{path relative to repo root: [line numbers]}` for every file that constructs it."""
    hits: dict[str, list[int]] = {}
    for file in sorted(root.rglob("*.rs")):
        numbers = [
            number
            for number, line in enumerate(
                file.read_text(encoding="utf-8").splitlines(), 1
            )
            if PATTERN.search(line) and not is_comment(line)
        ]
        if numbers:
            hits[file.relative_to(ROOT).as_posix()] = numbers
    return hits


def evaluate(
    hits: dict[str, list[int]],
    entries: dict[str, tuple[str, str]],
    existing: set[str],
) -> list[str]:
    """Return every violation; an empty list means green."""
    problems: list[str] = []
    for path in sorted(hits):
        if path not in entries:
            lines = ", ".join(str(n) for n in hits[path][:5])
            problems.append(
                f"UNLISTED {path}:{lines} constructs ApiError::unauthorized "
                "(M_UNAUTHORIZED); use missing_token/unknown_token, or register the "
                "non-access-token credential in unauthorized_errcode_allowlist.txt"
            )
    for path in sorted(entries):
        if path not in existing:
            problems.append(f"STALE {path}: allowlisted but the file does not exist")
        elif path not in hits:
            problems.append(
                f"STALE {path}: allowlisted but no longer constructs ApiError::unauthorized"
            )
    return problems


def self_test() -> int:
    """Prove the checker can fail: each predicate gets a red case and a green case."""
    entries = {"a.rs": ("federation", "X-Matrix signature")}
    failures: list[str] = []

    def expect(label: str, got: list[str], should_be_red: bool) -> None:
        if bool(got) != should_be_red:
            failures.append(
                f"{label}: expected {'red' if should_be_red else 'green'}, got {got}"
            )

    expect("unlisted usage", evaluate({"b.rs": [3]}, entries, {"a.rs", "b.rs"}), True)
    expect("allowlisted usage", evaluate({"a.rs": [3]}, entries, {"a.rs"}), False)
    expect("stale entry (no usage)", evaluate({}, entries, {"a.rs"}), True)
    expect("stale entry (file gone)", evaluate({}, entries, set()), True)
    # N-05: the scan must cover the service layer too, otherwise a services-only
    # violation is green (the original N-02 blind spot in a different guise).
    expect(
        "unlisted service-layer usage",
        evaluate(
            {"synapse-services/src/b.rs": [3]},
            entries,
            {"a.rs", "synapse-services/src/b.rs"},
        ),
        True,
    )
    roots = {root.relative_to(ROOT).as_posix() for root in SCAN_ROOTS}
    if "synapse-services/src" not in roots:
        failures.append(
            f"SCAN_ROOTS must cover synapse-services/src (N-05), got {sorted(roots)}"
        )

    format_cases = {
        "missing tabs": "a.rs federation because",
        "unknown kind": "a.rs xmatrix because",
        "empty reason": "a.rs\tfederation\t",
        "duplicate": "a.rs\tfederation\tok\na.rs\toidc\talso ok",
    }
    for label, text in format_cases.items():
        _, problems = parse_allowlist(text)
        expect(f"format: {label}", problems, True)

    if failures:
        for failure in failures:
            print(f"  FAIL {failure}")
        return 1
    print("  ✅ self-test: 5 verdict cases + 4 format cases behave as declared")
    return 0


def main() -> int:
    if "--self-test" in sys.argv:
        return self_test()

    entries, problems = parse_allowlist(ALLOWLIST.read_text(encoding="utf-8"))
    hits: dict[str, list[int]] = {}
    for root in SCAN_ROOTS:
        hits.update(scan(root))
    existing = {path for path in entries if (ROOT / path).is_file()}
    problems += evaluate(hits, entries, existing)

    if problems:
        print(
            f"❌ {len(problems)} violation(s) — M_UNAUTHORIZED is not a client access-token errcode:"
        )
        for problem in problems:
            print(f"  - {problem}")
        return 1

    total = sum(len(numbers) for numbers in hits.values())
    print(
        f"✅ {total} `ApiError::unauthorized` call(s) in {len(hits)} file(s), "
        f"all allowlisted as non-access-token credentials"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
